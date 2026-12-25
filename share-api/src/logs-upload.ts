import { createHmac, randomBytes, timingSafeEqual } from 'node:crypto';
import type { IncomingMessage } from 'node:http';
import { isIPv6 } from 'node:net';
import { Readable } from 'node:stream';
import { createGunzip } from 'node:zlib';
import type { SlidingWindowLimiter } from './ratelimit.js';

export const MAX_LOG_UPLOAD_BYTES = 10 * 1024 * 1024;
export const MAX_LOG_LINES = 250_000;
export const MIN_LOG_UPLOAD_BYTES = 32;
export const MAX_UNBROKEN_TOKEN_LEN = 8192;
export const DEFAULT_FS_API_BASE = 'https://fs.nikgob.com';
export const DEFAULT_FS_SHARE_BASE = 'https://share.nikgob.com';
export const DEFAULT_FS_LOG_COLLECTION = 'music-nikgob-logs';
export const DEFAULT_UPSTREAM_TIMEOUT_MS = 30_000;

const EXPECTED_HEADER_BANNER = '=== music.nikgob diagnostic log ===';
const MAX_HEADER_SCAN_LINES = 30;
const BASE64_SMUGGLE_MIN_BODY_BYTES = 256;
const BASE64_TOKEN_MIN_LEN = 64;
const BASE64_LINE_MIN_LEN = 120;
const BASE64_EMBEDDED_TOKEN_MIN_LEN = 256;
const BASE64_MAX_RATIO = 0.25;

const HEADER_KV_RE = /^([a-z][a-z0-9_]{1,31}):\s*(.*)$/;
const APP_VERSION_RE = /^[0-9]+\.[0-9]+\.[0-9]+(?:[-+][0-9A-Za-z._-]+)?$/;
const DEVICE_TYPE_RE = /^(desktop|mobile|android|daemon|windows|linux|macos)$/;
const ISO_TIMESTAMP_RE = /^\d{4}-\d{2}-\d{2}[T ]\d{2}:\d{2}:\d{2}(?:\.\d{1,9})?(?:Z|[+-]\d{2}:?\d{2})?$/;
const SECTION_MARKER_RE = /^---\s*(?:nikgob\.log|crash\.log|logcat|logs)\s*---$/;
const RECOGNIZABLE_LOG_LINE_RE = /^\[20\d\d|\b(?:INFO|WARN|ERROR|DEBUG|TRACE|PANIC)\b|\(no log entries\)|^\.\.\.\s*\[truncated/;
const STRUCTURED_BODY_LINE_RE =
	/^\[20\d\d|^\d{4}-\d{2}-\d{2}[T ]\d{2}:\d{2}:\d{2}|\b(?:INFO|WARN|ERROR|DEBUG|TRACE|PANIC)\b|^---\s*(?:nikgob\.log|crash\.log|logcat|logs)\s*---$|\(no log entries\)|^\.\.\.\s*\[truncated|^\s+(?:at\b|\d+:|note:|caused by:|in\b)|^(?:thread '|stack backtrace:|note:|Caused by:|Location:|Backtrace:)/;
const BASE64_BINARY_PREFIX_RE =
	/(?:^|\s)(?:iVBORw0KGgo|\/9j\/4AAQ|R0lGOD(?:lh|dh)|JVBERi0|UEsDB|GkXfo|AAAA(?:IGZ0eXA|FGZ0eXA|HGZ0eXA)|f0VMRg|TVqQAA)[A-Za-z0-9+/=_-]{16,}/;
const FORBIDDEN_MARKUP_RE = /<!doctype|<html|<script|<svg|data:image\/|data:video\/|data:audio\/|data:application\//i;
const URL_RE = /^(?:https?|wss?|file|nikgob):\/\//i;
const FILE_PATH_RE = /^(?:[a-z]:[\\/]|\\\\|(?:~|\.{1,2})\/)|[\\/][^\\/]+\.[a-z0-9]{1,8}(?::\d+)*$/i;
const BENIGN_TOKEN_RE = /^(?:[a-f0-9]{64}|[a-f0-9]{96}|[a-f0-9]{128}|nk[mj]1[a-z2-7]{20,}|nklg_[a-z0-9_-]{16,})$/i;
const SAFE_SLUG_RE = /^[A-Za-z0-9_-]{2,64}$/;

const ALLOWED_CONTENT_TYPES = new Set(['text/plain', 'application/octet-stream']);

// Per-process ephemeral HMAC key for fixed-width constant-time key comparisons regardless of key length.
const AUTH_HMAC_KEY = randomBytes(32);

interface MagicSignature {
	readonly label: string;
	readonly offset: number;
	readonly bytes: readonly number[];
}

const BINARY_MAGIC_SIGNATURES: readonly MagicSignature[] = [
	{ label: 'JPEG', offset: 0, bytes: [0xff, 0xd8, 0xff] },
	{ label: 'PNG', offset: 0, bytes: [0x89, 0x50, 0x4e, 0x47] },
	{ label: 'GIF', offset: 0, bytes: [0x47, 0x49, 0x46, 0x38] },
	{ label: 'RIFF/WebP', offset: 0, bytes: [0x52, 0x49, 0x46, 0x46] },
	{ label: 'MP4/MOV', offset: 4, bytes: [0x66, 0x74, 0x79, 0x70] }, // ftyp
	{ label: 'WebM/MKV', offset: 0, bytes: [0x1a, 0x45, 0xdf, 0xa3] },
	{ label: 'MP3/ID3', offset: 0, bytes: [0x49, 0x44, 0x33] }, // ID3
	{ label: 'MP3', offset: 0, bytes: [0xff, 0xfb] },
	{ label: 'MP3', offset: 0, bytes: [0xff, 0xf3] },
	{ label: 'MP3', offset: 0, bytes: [0xff, 0xf2] },
	{ label: 'OGG', offset: 0, bytes: [0x4f, 0x67, 0x67, 0x53] }, // OggS
	{ label: 'FLAC', offset: 0, bytes: [0x66, 0x4c, 0x61, 0x43] }, // fLaC
	{ label: 'PDF', offset: 0, bytes: [0x25, 0x50, 0x44, 0x46] }, // %PDF
	{ label: 'ZIP/APK', offset: 0, bytes: [0x50, 0x4b, 0x03, 0x04] },
	{ label: 'ZIP', offset: 0, bytes: [0x50, 0x4b, 0x05, 0x06] },
	{ label: 'ZIP', offset: 0, bytes: [0x50, 0x4b, 0x07, 0x08] },
	{ label: 'RAR', offset: 0, bytes: [0x52, 0x61, 0x72, 0x21] }, // Rar!
	{ label: '7z', offset: 0, bytes: [0x37, 0x7a, 0xbc, 0xaf, 0x27, 0x1c] },
	{ label: 'GZIP', offset: 0, bytes: [0x1f, 0x8b] },
	{ label: 'BZIP2', offset: 0, bytes: [0x42, 0x5a, 0x68] }, // BZh
	{ label: 'XZ', offset: 0, bytes: [0xfd, 0x37, 0x7a, 0x58, 0x5a, 0x00] },
	{ label: 'ELF', offset: 0, bytes: [0x7f, 0x45, 0x4c, 0x46] },
	{ label: 'PE', offset: 0, bytes: [0x4d, 0x5a] }, // MZ
	{ label: 'Mach-O', offset: 0, bytes: [0xfe, 0xed, 0xfa, 0xce] },
	{ label: 'Mach-O', offset: 0, bytes: [0xce, 0xfa, 0xed, 0xfe] },
	{ label: 'Mach-O', offset: 0, bytes: [0xfe, 0xed, 0xfa, 0xcf] },
	{ label: 'Mach-O', offset: 0, bytes: [0xcf, 0xfa, 0xed, 0xfe] },
	{ label: 'Mach-O', offset: 0, bytes: [0xca, 0xfe, 0xba, 0xbe] },
	{
		label: 'SQLite',
		offset: 0,
		bytes: [0x53, 0x51, 0x4c, 0x69, 0x74, 0x65, 0x20, 0x66, 0x6f, 0x72, 0x6d, 0x61, 0x74, 0x20, 0x33, 0x00]
	}
];

export interface LogUploadEnvConfig {
	keys: string[];
	fsApiToken: string;
	fsApiBase: string;
	fsShareBase: string;
	fsLogCollection: string;
}

export interface LogUploadDeps {
	getConfig?: () => LogUploadEnvConfig;
	fetchImpl?: typeof fetch;
	now?: () => Date;
	uploadTimeoutMs?: number;
}

export interface LogUploadContext {
	ip: string;
	authFailLimiter: SlidingWindowLimiter;
	burstLimiter: SlidingWindowLimiter;
	hourlyLimiter: SlidingWindowLimiter;
	globalDailyLimiter: SlidingWindowLimiter;
	deps?: LogUploadDeps;
}

export interface LogUploadResponse {
	status: number;
	body: Record<string, unknown>;
	headers?: Record<string, string>;
	closeConnection?: boolean;
}

export interface ParsedDiagnosticHeader {
	appVersion: string;
	deviceType: string;
	platform: string;
	exportedAt: string;
	bodyStartLine: number;
}

export type LogValidationResult =
	| { ok: true; text: string; header: ParsedDiagnosticHeader }
	| { ok: false; status: 400; error: string };

export function readLogUploadConfig(env: NodeJS.ProcessEnv = process.env): LogUploadEnvConfig {
	const keys = (env.LOG_UPLOAD_KEYS ?? '')
		.split(',')
		.map((k) => k.trim())
		.filter((k) => k.length > 0);
	const fsApiToken = (env.FS_API_TOKEN ?? '').trim();
	const fsApiBase = ((env.FS_API_BASE ?? '').trim() || DEFAULT_FS_API_BASE).replace(/\/+$/, '');
	const fsShareBase = ((env.FS_SHARE_BASE ?? '').trim() || DEFAULT_FS_SHARE_BASE).replace(/\/+$/, '');
	const fsLogCollection = (env.FS_LOG_COLLECTION ?? '').trim() || DEFAULT_FS_LOG_COLLECTION;
	return { keys, fsApiToken, fsApiBase, fsShareBase, fsLogCollection };
}

export function extractLogUploadKey(req: IncomingMessage): string {
	const headerKey = req.headers['x-log-key'];
	if (typeof headerKey === 'string') {
		const trimmed = headerKey.trim();
		if (trimmed.length > 0) return trimmed;
	}
	const auth = req.headers.authorization;
	if (typeof auth === 'string') {
		const match = /^Bearer\s+(.+)$/i.exec(auth.trim());
		if (match) {
			const token = match[1].trim();
			if (token.length > 0) return token;
		}
	}
	return '';
}

/**
 * Evaluates the supplied key against EVERY configured key using fixed-width HMAC digests
 * and `timingSafeEqual` so neither key length nor position leaks through timing.
 */
export function verifyLogUploadKey(supplied: string, configuredKeys: readonly string[]): string | null {
	if (!supplied || supplied.length > 512 || configuredKeys.length === 0) {
		return null;
	}
	const suppliedDigest = createHmac('sha256', AUTH_HMAC_KEY).update(supplied, 'utf8').digest();
	let matched = 0;
	let matchedKey: string | null = null;
	for (const expected of configuredKeys) {
		const expectedDigest = createHmac('sha256', AUTH_HMAC_KEY).update(expected, 'utf8').digest();
		if (timingSafeEqual(suppliedDigest, expectedDigest)) {
			matched |= 1;
			matchedKey = expected;
		}
	}
	return matched === 1 ? matchedKey : null;
}

export function validateContentTypeHeader(raw: string | string[] | undefined): boolean {
	if (raw === undefined) return true;
	if (Array.isArray(raw)) return false;
	const trimmed = raw.trim();
	if (!trimmed) return true;
	const mediaType = trimmed.split(';', 1)[0].trim().toLowerCase();
	return ALLOWED_CONTENT_TYPES.has(mediaType);
}

export function parseContentEncodingHeader(
	raw: string | string[] | undefined
): { ok: true; encoding: 'identity' | 'gzip' } | { ok: false } {
	if (raw === undefined) return { ok: true, encoding: 'identity' };
	if (Array.isArray(raw)) return { ok: false };
	const normalized = raw.trim().toLowerCase();
	if (!normalized || normalized === 'identity') return { ok: true, encoding: 'identity' };
	if (normalized === 'gzip') return { ok: true, encoding: 'gzip' };
	return { ok: false };
}

function matchesMagicAt(buf: Buffer, baseOffset: number, sig: MagicSignature): boolean {
	const start = baseOffset + sig.offset;
	if (buf.byteLength < start + sig.bytes.length) return false;
	for (let i = 0; i < sig.bytes.length; i++) {
		if (buf[start + i] !== sig.bytes[i]) return false;
	}
	return true;
}

export function detectBinaryMagic(buf: Buffer): string | null {
	const offsets =
		buf.byteLength >= 3 && buf[0] === 0xef && buf[1] === 0xbb && buf[2] === 0xbf ? [0, 3] : [0];
	for (const baseOffset of offsets) {
		for (const sig of BINARY_MAGIC_SIGNATURES) {
			if (matchesMagicAt(buf, baseOffset, sig)) {
				return sig.label;
			}
		}
	}
	return null;
}

export async function readRawBodyWithLimit(
	req: IncomingMessage,
	maxBytes = MAX_LOG_UPLOAD_BYTES
): Promise<{ ok: true; data: Buffer } | { ok: false; status: 400 | 413; error: string; closeConnection?: boolean }> {
	const rawCl = req.headers['content-length'];
	if (rawCl !== undefined) {
		if (Array.isArray(rawCl) || !/^\d+$/.test(rawCl.trim())) {
			return { ok: false, status: 400, error: 'Invalid Content-Length header' };
		}
		const contentLength = Number.parseInt(rawCl.trim(), 10);
		if (!Number.isSafeInteger(contentLength) || contentLength < 0) {
			return { ok: false, status: 400, error: 'Invalid Content-Length header' };
		}
		if (contentLength > maxBytes) {
			return {
				ok: false,
				status: 413,
				error: 'Log payload exceeds 10 MiB limit',
				closeConnection: true
			};
		}
	}

	return await new Promise((resolve) => {
		const chunks: Buffer[] = [];
		let total = 0;
		let settled = false;

		const cleanup = () => {
			req.off('data', onData);
			req.off('end', onEnd);
			req.off('aborted', onAborted);
			req.off('error', onError);
		};

		const finish = (
			result: { ok: true; data: Buffer } | { ok: false; status: 400 | 413; error: string; closeConnection?: boolean }
		) => {
			if (settled) return;
			settled = true;
			cleanup();
			resolve(result);
		};

		const onData = (chunk: Buffer) => {
			if (settled) return;
			total += chunk.byteLength;
			if (total > maxBytes) {
				chunks.length = 0;
				req.pause();
				finish({
					ok: false,
					status: 413,
					error: 'Log payload exceeds 10 MiB limit',
					closeConnection: true
				});
				return;
			}
			chunks.push(chunk);
		};

		const onEnd = () => {
			if (settled) return;
			finish({ ok: true, data: Buffer.concat(chunks, total) });
		};

		const onAborted = () => {
			if (settled) return;
			chunks.length = 0;
			finish({ ok: false, status: 400, error: 'Request stream aborted' });
		};

		const onError = () => {
			if (settled) return;
			chunks.length = 0;
			finish({ ok: false, status: 400, error: 'Failed to read request body' });
		};

		req.on('data', onData);
		req.on('end', onEnd);
		req.on('aborted', onAborted);
		req.on('error', onError);
	});
}

export async function gunzipWithLimit(
	compressed: Buffer,
	maxBytes = MAX_LOG_UPLOAD_BYTES
): Promise<{ ok: true; data: Buffer } | { ok: false; status: 400 | 413; error: string }> {
	if (compressed.byteLength === 0) {
		return { ok: false, status: 400, error: 'Invalid gzip payload' };
	}

	return await new Promise((resolve) => {
		const gunzip = createGunzip({ chunkSize: 16 * 1024 });
		const source = Readable.from(
			(function* () {
				const step = 16 * 1024;
				for (let offset = 0; offset < compressed.byteLength; offset += step) {
					yield compressed.subarray(offset, Math.min(offset + step, compressed.byteLength));
				}
			})()
		);

		const chunks: Buffer[] = [];
		let total = 0;
		let settled = false;

		const finish = (result: { ok: true; data: Buffer } | { ok: false; status: 400 | 413; error: string }) => {
			if (settled) return;
			settled = true;
			resolve(result);
		};

		gunzip.on('data', (chunk: Buffer) => {
			if (settled) return;
			total += chunk.byteLength;
			if (total > maxBytes) {
				finish({ ok: false, status: 413, error: 'Decompressed log payload exceeds 10 MiB limit' });
				source.unpipe(gunzip);
				source.destroy();
				gunzip.destroy();
				return;
			}
			chunks.push(chunk);
		});

		gunzip.on('end', () => {
			if (settled) return;
			finish({ ok: true, data: Buffer.concat(chunks, total) });
		});

		gunzip.on('error', () => {
			if (settled) return;
			source.unpipe(gunzip);
			source.destroy();
			finish({ ok: false, status: 400, error: 'Invalid gzip payload' });
		});

		source.on('error', () => {
			if (settled) return;
			gunzip.destroy();
			finish({ ok: false, status: 400, error: 'Invalid gzip payload' });
		});

		source.pipe(gunzip);
	});
}

function looksEncoded(token: string, stackSymbol: boolean, wholeLine: boolean): boolean {
	if (!/[a-z0-9]/i.test(token) || BENIGN_TOKEN_RE.test(token)) return false;
	if (token.length >= (wholeLine ? BASE64_LINE_MIN_LEN : BASE64_EMBEDDED_TOKEN_MIN_LEN)) return true;

	// A repeated base64 block can have very little variation, even in a large payload.
	if (/^(.{4,16})\1+$/.test(token)) return true;
	// Slashes occur in both paths and base64. Require more character diversity
	// in path-like runs and stack symbols than in ordinary log fields.
	if (stackSymbol || token.startsWith('/') || /\/.*\//.test(token)) return new Set(token).size >= 36;
	return (/[A-Z]/.test(token) && /[a-z]/.test(token) && /\d/.test(token)) || new Set(token).size >= 24;
}

function base64PayloadBytes(line: string): number {
	if (line.length < BASE64_TOKEN_MIN_LEN) return 0;

	let bytes = 0;
	const stackFrame = /^(?:at\s|\d+:\s)/.test(line);
	for (const [field] of line.matchAll(/[^\s"',;()<>{}]{64,}/g)) {
		const value = field.replace(/^[a-z_][\w.-]{0,31}=/i, '');
		const location = URL_RE.test(value) || FILE_PATH_RE.test(value);
		const symbol = stackFrame || field.includes('::');
		for (const [token] of value.matchAll(/[A-Za-z0-9+/=_-]+/g)) {
			if (token.length < BASE64_TOKEN_MIN_LEN) continue;
			// Ordinary URLs and filenames can contain opaque IDs. Still check oversized components.
			if (location && token.length < BASE64_EMBEDDED_TOKEN_MIN_LEN) continue;
			if (looksEncoded(token, symbol, token.length === line.length)) bytes += token.length;
		}
	}
	return bytes;
}

export function validateDiagnosticLogPayload(buf: Buffer): LogValidationResult {
	if (buf.byteLength < MIN_LOG_UPLOAD_BYTES) {
		return { ok: false, status: 400, error: 'Log payload is too small' };
	}

	const magic = detectBinaryMagic(buf);
	if (magic) {
		return { ok: false, status: 400, error: `Binary or non-log content rejected (${magic})` };
	}

	if (buf.includes(0x00)) {
		return { ok: false, status: 400, error: 'Binary NUL bytes are not allowed in log payloads' };
	}

	let text: string;
	try {
		text = new TextDecoder('utf-8', { fatal: true }).decode(buf);
	} catch {
		return { ok: false, status: 400, error: 'Log payload must be valid UTF-8 text' };
	}

	// Bound individual tokens before matching headers, paths and encoded data.
	let tokenLen = 0;
	for (let i = 0; i < text.length; i++) {
		const code = text.charCodeAt(i);
		if (code === 0x20 || code === 0x09 || code === 0x0a || code === 0x0d) {
			tokenLen = 0;
		} else if (code < 0x20 || code === 0x7f) {
			return { ok: false, status: 400, error: 'Forbidden control characters are not allowed in log payloads' };
		} else if (++tokenLen > MAX_UNBROKEN_TOKEN_LEN) {
			return { ok: false, status: 400, error: 'Log payload contains an oversized unbroken token' };
		}
	}

	if (FORBIDDEN_MARKUP_RE.test(text)) {
		return { ok: false, status: 400, error: 'HTML, script, SVG, or embedded data URI content is not allowed' };
	}

	if (text.startsWith('\uFEFF')) {
		text = text.slice(1);
	}

	// A newline flood must not allocate an array entry for every byte.
	let offset = 0;
	const nextLine = (): string | undefined => {
		if (offset >= text.length) return undefined;
		const start = offset;
		const end = text.indexOf('\n', start);
		if (end === -1) {
			offset = text.length;
			return text.slice(start);
		}
		offset = end + 1;
		return text.slice(start, text[end - 1] === '\r' ? end - 1 : end);
	};
	if (nextLine()?.trim() !== EXPECTED_HEADER_BANNER) {
		return { ok: false, status: 400, error: 'Missing required music.nikgob diagnostic log header' };
	}

	const headerFields = new Map<string, string>();
	let bodyStartLine = 1;
	let rawLine = nextLine();
	while (rawLine !== undefined && bodyStartLine < MAX_HEADER_SCAN_LINES) {
		const trimmed = rawLine.trim();
		if (trimmed) {
			const match = HEADER_KV_RE.exec(trimmed);
			if (!match) break; // Keep the first section marker or log entry for the body scan.
			if (!headerFields.has(match[1])) headerFields.set(match[1], match[2].trim());
		}
		bodyStartLine++;
		rawLine = nextLine();
		if (!trimmed && headerFields.size > 0) break;
	}

	const appVersion = headerFields.get('app_version') ?? '';
	if (!appVersion || appVersion.length > 64 || !APP_VERSION_RE.test(appVersion)) {
		return { ok: false, status: 400, error: 'Missing or invalid app_version in diagnostic log header' };
	}

	const deviceType = headerFields.get('device_type') ?? '';
	if (!DEVICE_TYPE_RE.test(deviceType)) {
		return { ok: false, status: 400, error: 'Missing or invalid device_type in diagnostic log header' };
	}

	const platform = headerFields.get('platform') ?? '';
	if (!platform || platform.length > 120) {
		return { ok: false, status: 400, error: 'Missing or invalid platform in diagnostic log header' };
	}

	const exportedAt = headerFields.get('exported_at') ?? '';
	if (
		!exportedAt ||
		exportedAt.length > 64 ||
		!ISO_TIMESTAMP_RE.test(exportedAt) ||
		Number.isNaN(Date.parse(exportedAt))
	) {
		return { ok: false, status: 400, error: 'Missing or invalid exported_at timestamp in diagnostic log header' };
	}

	// Verify recognizable log body after header and reject payloads stuffed with arbitrary non-log / base64 content.
	let hasRecognizableBody = false;
	let nonEmptyBodyLines = 0;
	let structuredBodyLines = 0;
	let bodyBytes = 0;
	let base64BlobBytes = 0;
	for (let i = bodyStartLine; rawLine !== undefined; i++, rawLine = nextLine()) {
		if (i >= MAX_LOG_LINES) {
			return { ok: false, status: 400, error: 'Log payload contains too many lines' };
		}
		const trimmed = rawLine.trim();
		if (!trimmed) continue;
		nonEmptyBodyLines++;
		bodyBytes += Buffer.byteLength(trimmed, 'utf8');
		if (SECTION_MARKER_RE.test(trimmed) || RECOGNIZABLE_LOG_LINE_RE.test(trimmed)) {
			hasRecognizableBody = true;
		}
		if (STRUCTURED_BODY_LINE_RE.test(rawLine)) {
			structuredBodyLines++;
		}
		if (BASE64_BINARY_PREFIX_RE.test(trimmed)) {
			return { ok: false, status: 400, error: 'Log payload appears to contain base64-encoded binary data' };
		}
		base64BlobBytes += base64PayloadBytes(trimmed);
	}
	if (!hasRecognizableBody) {
		return { ok: false, status: 400, error: 'Diagnostic log body is missing recognizable log entries or section markers' };
	}
	if (nonEmptyBodyLines >= 4 && structuredBodyLines / nonEmptyBodyLines < 0.35) {
		return { ok: false, status: 400, error: 'Log payload does not match diagnostic log format' };
	}

	// Anti-smuggling: reject bodies >= 256 B where > 25% of body bytes are long base64-like blobs.
	if (bodyBytes >= BASE64_SMUGGLE_MIN_BODY_BYTES && base64BlobBytes / bodyBytes > BASE64_MAX_RATIO) {
		return { ok: false, status: 400, error: 'Log payload appears to contain base64-encoded binary data' };
	}

	return {
		ok: true,
		text,
		header: {
			appVersion,
			deviceType,
			platform,
			exportedAt,
			bodyStartLine
		}
	};
}

function escapeRegExp(value: string): string {
	return value.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
}

function scrubIpv6Addresses(text: string): string {
	// Scan candidate runs containing hex/colon/dot (plus optional %zone) and validate via RFC 4291 parser.
	return text.replace(/(?<![A-Za-z0-9_])[0-9A-Fa-f:][0-9A-Fa-f:.]*(?:%[A-Za-z0-9._-]+)?(?![A-Za-z0-9_])/g, (match) => {
		if (!match.includes(':')) return match;
		let prefix = '';
		let suffix = '';
		let body = match;
		if (body.length >= 2 && body[0] === ':' && body[1] !== ':') {
			prefix = ':';
			body = body.slice(1);
		}
		const zoneIdx = body.indexOf('%');
		let core = zoneIdx === -1 ? body : body.slice(0, zoneIdx);
		const zone = zoneIdx === -1 ? '' : body.slice(zoneIdx);
		if (!zone) {
			while (core.length >= 2 && core[core.length - 1] === '.') {
				suffix = `.${suffix}`;
				core = core.slice(0, -1);
			}
			if (core.length >= 2 && core[core.length - 1] === ':' && core[core.length - 2] !== ':') {
				suffix = `:${suffix}`;
				core = core.slice(0, -1);
			}
		}
		if (core === '::' || !isIPv6(core)) return match;
		// Avoid redacting short hex-only Rust module paths like `a::b` or `dead::beef`.
		const colons = core.match(/:/g)?.length ?? 0;
		if (!/\d/.test(core) && colons < 4) return match;
		return `${prefix}<ip>${suffix}`;
	});
}

export function scrubDiagnosticLog(text: string, secretsToScrub: readonly string[] = []): string {
	// Match whole tokens (including after single/double percent-encoded delimiters like %23/%2F/%3D/%2523) before configured values.
	let out = text.replace(
		/(?:(?<![A-Za-z0-9_])|(?<=%[0-9A-Fa-f]{2})|(?<=%25[0-9A-Fa-f]{2}))nklg_[a-z0-9_-]{16,}/gi,
		'nklg_<redacted>'
	);
	out = out.replace(
		/(?:(?<![A-Za-z0-9_])|(?<=%[0-9A-Fa-f]{2})|(?<=%25[0-9A-Fa-f]{2}))(nk[mj]1)[a-z2-7]{20,}/gi,
		(_, prefix: string) => `${prefix.toLowerCase()}<redacted>`
	);
	out = out.replace(
		/(?:(?<![A-Za-z0-9_])|(?<=%[0-9A-Fa-f]{2})|(?<=%25[0-9A-Fa-f]{2}))nk_[A-Za-z0-9]{20,64}(?![A-Za-z0-9_])/g,
		'nk_<redacted>'
	);

	// Scrub explicit secret values (submitted upload key, configured keys, upstream token).
	const uniqueSecrets = new Set<string>();
	for (const raw of secretsToScrub) {
		const s = raw.trim();
		if (s.length > 0) uniqueSecrets.add(s);
	}
	for (const secret of uniqueSecrets) {
		if (secret.length >= 6) {
			out = out.replaceAll(secret, '<redacted>');
			const encoded = encodeURIComponent(secret);
			if (encoded !== secret && encoded.length >= 6) {
				out = out.replaceAll(encoded, '<redacted>');
			}
		} else {
			out = out.replace(
				new RegExp(`(?<![A-Za-z0-9_])${escapeRegExp(secret)}(?![A-Za-z0-9_])`, 'g'),
				'<redacted>'
			);
		}
	}

	// Scrub plaintext 6-digit pairing codes (plain, spaced/dashed, or JSON).
	out = out.replace(
		/(\bpairing[ \t_-]+code(?:[ \t]*[:=])?[ \t]*)(?:\d{6}|\d{3}[ \t-]\d{3})(?!\d)/gi,
		'$1<redacted>'
	);
	out = out.replace(
		/("pairing_code"[ \t]*:[ \t]*")(?:\d{6}|\d{3}[ \t-]\d{3})(")/gi,
		'$1<redacted>$2'
	);

	// Scrub HTTP authentication & cookie headers (plain text and JSON-serialized).
	out = out.replace(
		/(\bAuthorization[ \t]*:[ \t]*(?:(?:Bearer|Basic|Token)[ \t]+)?)([^\s"',;}\r\n]+)/gi,
		'$1<redacted>'
	);
	out = out.replace(
		/("authorization"[ \t]*:[ \t]*"(?:(?:Bearer|Basic|Token)[ \t]+)?)([^"]+)(")/gi,
		'$1<redacted>$3'
	);
	out = out.replace(/(\bX-(?:Log-Key|Share-Token)[ \t]*:[ \t]*)([^\s"',;}\r\n]+)/gi, '$1<redacted>');
	out = out.replace(/("(?:x-log-key|x-share-token)"[ \t]*:[ \t]*")([^"]+)(")/gi, '$1<redacted>$3');
	out = out.replace(/(\b(?:Set-)?Cookie[ \t]*:[ \t]*)([^\r\n]+)/gi, '$1<redacted>');
	out = out.replace(/("(?:set-)?cookie"[ \t]*:[ \t]*")([^"]+)(")/gi, '$1<redacted>$3');

	// Scrub query/body key=value and JSON secrets.
	out = out.replace(
		/\b((?:access_|refresh_|auth_|session_|client_|id_|oauth_)?(?:token|api_?key|password|passwd|secret|log_upload_key|log_key)[ \t]*=[ \t]*)([^\s&"'`,;}\])>\r\n]+)/gi,
		'$1<redacted>'
	);
	out = out.replace(
		/("(?:access_|refresh_|auth_|session_|client_|id_|oauth_)?(?:token|api_?key|password|passwd|secret|log_upload_key|log_key)"[ \t]*:[ \t]*")([^"]+)(")/gi,
		'$1<redacted>$3'
	);

	// Scrub email addresses.
	out = out.replace(/\b[A-Za-z0-9._%+-]+@[A-Za-z0-9.-]+\.[A-Za-z]{2,}\b/g, '<email>');

	// Scrub IPv6 addresses before IPv4 so IPv4-mapped IPv6 (`::ffff:192.168.1.42`) becomes a single `<ip>`.
	out = scrubIpv6Addresses(out);

	// Scrub IPv4 addresses (guarded against matching inside longer dotted identifiers).
	out = out.replace(
		/(?<![.\d])(?:(?:25[0-5]|2[0-4]\d|1\d\d|[1-9]?\d)\.){3}(?:25[0-5]|2[0-4]\d|1\d\d|[1-9]?\d)(?![.\d])/g,
		'<ip>'
	);

	// Scrub user home directories (Windows escaped/unescaped, macOS, Linux).
	out = out.replace(/[A-Za-z]:\\\\Users\\\\[^\\\s"'<>|]+(?=[\\\s"'<>|,;)\]}]|$)/gi, '~');
	out = out.replace(/[A-Za-z]:\\Users\\[^\\\s"'<>|]+(?=[\\\s"'<>|,;)\]}]|$)/gi, '~');
	out = out.replace(/[A-Za-z]:\/Users\/[^\/\s"'<>|]+(?=[\/\s"'<>|,;)\]}]|$)/gi, '~');
	out = out.replace(/(?<![A-Za-z0-9._-])\/(?:Users|home)\/[^\/\s"'<>|]+(?=[\/\s"'<>|,;)\]}]|$)/g, '~');

	return out;
}

function formatCompactUtcTimestamp(date: Date): string {
	const pad = (n: number) => String(n).padStart(2, '0');
	return (
		`${date.getUTCFullYear()}` +
		`${pad(date.getUTCMonth() + 1)}` +
		`${pad(date.getUTCDate())}T` +
		`${pad(date.getUTCHours())}` +
		`${pad(date.getUTCMinutes())}` +
		`${pad(date.getUTCSeconds())}Z`
	);
}

function sanitizeFilenameSegment(raw: string, maxLen: number): string {
	return raw.replace(/[^0-9A-Za-z._-]/g, '-').replace(/-+/g, '-').slice(0, maxLen) || 'unknown';
}

export function extractUpstreamSlug(payload: unknown): string | null {
	if (!payload || typeof payload !== 'object' || Array.isArray(payload)) return null;
	const rec = payload as Record<string, unknown>;
	const fileRec = rec.file && typeof rec.file === 'object' && !Array.isArray(rec.file)
		? (rec.file as Record<string, unknown>)
		: null;
	const dataRec = rec.data && typeof rec.data === 'object' && !Array.isArray(rec.data)
		? (rec.data as Record<string, unknown>)
		: null;

	const directCandidates = [rec.slug, fileRec?.slug, dataRec?.slug];
	for (const candidate of directCandidates) {
		if (typeof candidate === 'string') {
			const trimmed = candidate.trim();
			if (SAFE_SLUG_RE.test(trimmed)) return trimmed;
		}
	}

	const urlCandidates = [rec.shareUrl, rec.url, fileRec?.shareUrl, fileRec?.url, dataRec?.shareUrl, dataRec?.url];
	for (const rawUrl of urlCandidates) {
		if (typeof rawUrl !== 'string' || !rawUrl.trim()) continue;
		try {
			const parsed = new URL(rawUrl.trim());
			const segments = parsed.pathname.split('/').filter(Boolean);
			const last = segments[segments.length - 1]?.trim() ?? '';
			if (SAFE_SLUG_RE.test(last)) return last;
		} catch {
			// Ignore malformed fallback URLs
		}
	}

	return null;
}

function dailyLimitExceeded(retryAfterSec: number): LogUploadResponse {
	return {
		status: 429,
		body: { error: 'Daily log upload capacity reached' },
		headers: { 'Retry-After': String(retryAfterSec) }
	};
}

export async function handleLogUploadRequest(
	req: IncomingMessage,
	ctx: LogUploadContext
): Promise<LogUploadResponse> {
	const cfg = ctx.deps?.getConfig ? ctx.deps.getConfig() : readLogUploadConfig();

	// 1. Fail-closed if server is not configured.
	if (cfg.keys.length === 0 || !cfg.fsApiToken) {
		return { status: 503, body: { error: 'Log upload is not configured' } };
	}

	// 2. Check auth-fail rate limiter first (before validating key or reading body).
	const authGate = ctx.authFailLimiter.peek(ctx.ip);
	if (!authGate.allowed) {
		return {
			status: 429,
			body: { error: 'Too many failed authentication attempts' },
			headers: { 'Retry-After': String(authGate.retryAfterSec) }
		};
	}

	// 3. Constant-time authentication against all configured keys before reading body.
	const suppliedKey = extractLogUploadKey(req);
	const matchedKey = verifyLogUploadKey(suppliedKey, cfg.keys);
	if (!matchedKey) {
		const failCheck = ctx.authFailLimiter.check(ctx.ip);
		if (!failCheck.allowed) {
			return {
				status: 429,
				body: { error: 'Too many failed authentication attempts' },
				headers: { 'Retry-After': String(failCheck.retryAfterSec) }
			};
		}
		return { status: 401, body: { error: 'Invalid or missing log upload key' } };
	}

	// 4. Per-IP burst, hourly, and global daily pre-check before reading body.
	const burst = ctx.burstLimiter.check(ctx.ip);
	if (!burst.allowed) {
		return {
			status: 429,
			body: { error: 'Too many log uploads, retry shortly' },
			headers: { 'Retry-After': String(burst.retryAfterSec) }
		};
	}
	const hourly = ctx.hourlyLimiter.check(ctx.ip);
	if (!hourly.allowed) {
		return {
			status: 429,
			body: { error: 'Hourly log upload limit exceeded' },
			headers: { 'Retry-After': String(hourly.retryAfterSec) }
		};
	}
	let daily = ctx.globalDailyLimiter.peek('global');
	if (!daily.allowed) return dailyLimitExceeded(daily.retryAfterSec);

	// 5. Reject unsupported Content-Type and Content-Encoding immediately before reading body.
	if (!validateContentTypeHeader(req.headers['content-type'])) {
		return {
			status: 415,
			body: { error: 'Unsupported Media Type: expected text/plain or application/octet-stream' }
		};
	}

	const encodingCheck = parseContentEncodingHeader(req.headers['content-encoding']);
	if (!encodingCheck.ok) {
		return {
			status: 415,
			body: { error: 'Unsupported Content-Encoding: expected identity or gzip' }
		};
	}

	// 6. Stream-read raw body enforcing hard 10 MiB limit.
	const rawBody = await readRawBodyWithLimit(req, MAX_LOG_UPLOAD_BYTES);
	if (!rawBody.ok) {
		return {
			status: rawBody.status,
			body: { error: rawBody.error },
			closeConnection: rawBody.closeConnection
		};
	}

	// 7. Decompress gzip if requested, enforcing hard 10 MiB decompressed cap.
	let payloadBytes: Buffer;
	if (encodingCheck.encoding === 'gzip') {
		// Another upload may have used the last slot while the request was streaming.
		daily = ctx.globalDailyLimiter.peek('global');
		if (!daily.allowed) return dailyLimitExceeded(daily.retryAfterSec);
		const gunzipped = await gunzipWithLimit(rawBody.data, MAX_LOG_UPLOAD_BYTES);
		if (!gunzipped.ok) {
			return { status: gunzipped.status, body: { error: gunzipped.error } };
		}
		payloadBytes = gunzipped.data;
	} else {
		payloadBytes = rawBody.data;
	}

	// 8. Strict log-only validation (anti-media / anti-malware / anti-smuggling).
	daily = ctx.globalDailyLimiter.peek('global');
	if (!daily.allowed) return dailyLimitExceeded(daily.retryAfterSec);
	const validated = validateDiagnosticLogPayload(payloadBytes);
	if (!validated.ok) {
		return { status: validated.status, body: { error: validated.error } };
	}

	// 9. Defense-in-depth server-side secret scrubbing.
	const scrubbedText = scrubDiagnosticLog(validated.text, [matchedKey, ...cfg.keys, cfg.fsApiToken]);
	const scrubbedBytes = Buffer.from(scrubbedText, 'utf8');
	if (scrubbedBytes.byteLength > MAX_LOG_UPLOAD_BYTES) {
		return { status: 413, body: { error: 'Scrubbed log payload exceeds 10 MiB limit' } };
	}

	// 10. Consume global daily quota only for validated payloads right before upstream upload.
	daily = ctx.globalDailyLimiter.check('global');
	if (!daily.allowed) return dailyLimitExceeded(daily.retryAfterSec);

	// 11. Upload scrubbed .log file to upstream GDrive API.
	const safeVersion = sanitizeFilenameSegment(validated.header.appVersion, 32);
	const safeDevice = sanitizeFilenameSegment(validated.header.deviceType, 16);
	const compactTimestamp = formatCompactUtcTimestamp(ctx.deps?.now ? ctx.deps.now() : new Date());
	const filename = `music-nikgob-${safeVersion}-${safeDevice}-${compactTimestamp}.log`;
	const title = `music.nikgob v${safeVersion} (${safeDevice}) diagnostic log`;

	const form = new FormData();
	form.set('File', new Blob([new Uint8Array(scrubbedBytes)], { type: 'text/plain; charset=utf-8' }), filename);
	form.set('Collection', cfg.fsLogCollection);
	form.set('Title', title);
	form.set('CustomFileName', filename);
	form.set('RenameFile', 'true');
	form.set('Crawlable', 'false');
	form.set('SkipImageServing', 'true');
	form.set('SlugLength', '8');

	const fetchImpl = ctx.deps?.fetchImpl ?? globalThis.fetch;
	const timeoutMs = ctx.deps?.uploadTimeoutMs ?? DEFAULT_UPSTREAM_TIMEOUT_MS;

	let upstreamRes: Response;
	try {
		upstreamRes = await fetchImpl(`${cfg.fsApiBase}/api/v1/files/upload`, {
			method: 'POST',
			headers: {
				Authorization: `Bearer ${cfg.fsApiToken}`
			},
			body: form,
			signal: AbortSignal.timeout(timeoutMs)
		});
	} catch {
		return { status: 502, body: { error: 'Upstream storage upload failed' } };
	}

	if (!upstreamRes.ok) {
		await upstreamRes.body?.cancel().catch(() => {});
		return { status: 502, body: { error: 'Upstream storage upload failed' } };
	}

	let upstreamJson: unknown;
	try {
		upstreamJson = await upstreamRes.json();
	} catch {
		return { status: 502, body: { error: 'Upstream storage upload failed' } };
	}

	const slug = extractUpstreamSlug(upstreamJson);
	if (!slug) {
		return { status: 502, body: { error: 'Upstream storage upload failed' } };
	}

	return {
		status: 201,
		body: {
			ok: true,
			slug,
			url: `${cfg.fsShareBase}/${slug}`,
			bytes: scrubbedBytes.byteLength
		}
	};
}
