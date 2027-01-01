import { lookup } from 'node:dns/promises';
import http from 'node:http';
import https from 'node:https';
import {
	Hct,
	MaterialDynamicColors,
	QuantizerCelebi,
	SchemeContent,
	SchemeMonochrome,
	Score,
	argbFromRgb,
	hexFromArgb
} from '@material/material-color-utilities';
import sharp from 'sharp';
import type { M3Palette, M3ThemeTokens } from './types.js';
import { isAllowedMusicCdnHost, isPrivateOrUnsafeHost, isPrivateOrUnsafeIp } from './validate.js';

export const BASELINE_SEED_ARGB = 0xff6750a4;
export const MONOCHROME_SEED_ARGB = 0xff777777;
const MAX_COVER_BYTES = 5 * 1024 * 1024;
const MAX_COVER_INPUT_PIXELS = 25_000_000;
const COVER_TIMEOUT_MS = 2500;
const MAX_REDIRECTS = 3;

function buildPalette(seedArgb: number, isDark: boolean): M3Palette {
	const hct = Hct.fromInt(seedArgb >>> 0);
	const scheme =
		hct.chroma < 5
			? new SchemeMonochrome(hct, isDark, 0.0)
			: new SchemeContent(hct, isDark, 0.0);
	const hex = (role: { getArgb: (s: SchemeContent | SchemeMonochrome) => number }) => hexFromArgb(role.getArgb(scheme));
	return {
		surface: hex(MaterialDynamicColors.surface),
		surfaceDim: hex(MaterialDynamicColors.surfaceDim),
		surfaceContainerLowest: hex(MaterialDynamicColors.surfaceContainerLowest),
		surfaceContainerLow: hex(MaterialDynamicColors.surfaceContainerLow),
		surfaceContainer: hex(MaterialDynamicColors.surfaceContainer),
		surfaceContainerHigh: hex(MaterialDynamicColors.surfaceContainerHigh),
		surfaceContainerHighest: hex(MaterialDynamicColors.surfaceContainerHighest),
		onSurface: hex(MaterialDynamicColors.onSurface),
		onSurfaceVariant: hex(MaterialDynamicColors.onSurfaceVariant),
		primary: hex(MaterialDynamicColors.primary),
		onPrimary: hex(MaterialDynamicColors.onPrimary),
		primaryContainer: hex(MaterialDynamicColors.primaryContainer),
		onPrimaryContainer: hex(MaterialDynamicColors.onPrimaryContainer),
		secondary: hex(MaterialDynamicColors.secondary),
		onSecondary: hex(MaterialDynamicColors.onSecondary),
		secondaryContainer: hex(MaterialDynamicColors.secondaryContainer),
		onSecondaryContainer: hex(MaterialDynamicColors.onSecondaryContainer),
		tertiary: hex(MaterialDynamicColors.tertiary),
		onTertiary: hex(MaterialDynamicColors.onTertiary),
		tertiaryContainer: hex(MaterialDynamicColors.tertiaryContainer),
		onTertiaryContainer: hex(MaterialDynamicColors.onTertiaryContainer),
		outline: hex(MaterialDynamicColors.outline),
		outlineVariant: hex(MaterialDynamicColors.outlineVariant),
		inverseSurface: hex(MaterialDynamicColors.inverseSurface),
		inverseOnSurface: hex(MaterialDynamicColors.inverseOnSurface),
		inversePrimary: hex(MaterialDynamicColors.inversePrimary)
	};
}

export function buildM3Theme(seedArgb: number): M3ThemeTokens {
	const safeSeed = seedArgb ? seedArgb >>> 0 : BASELINE_SEED_ARGB;
	return {
		seedHex: hexFromArgb(safeSeed),
		dark: buildPalette(safeSeed, true),
		light: buildPalette(safeSeed, false)
	};
}

export async function extractSeedFromBuffer(buffer: Buffer): Promise<number> {
	try {
		const { data } = await sharp(buffer, { limitInputPixels: MAX_COVER_INPUT_PIXELS })
			.resize(64, 64, { fit: 'cover' })
			.removeAlpha()
			.raw()
			.toBuffer({ resolveWithObject: true });

		const pixels: number[] = [];
		for (let i = 0; i + 2 < data.length; i += 3) {
			pixels.push(argbFromRgb(data[i], data[i + 1], data[i + 2]));
		}
		if (pixels.length === 0) return BASELINE_SEED_ARGB;

		const quantized = QuantizerCelebi.quantize(pixels, 128);
		const ranked = Score.score(quantized, {
			desired: 1,
			fallbackColorARGB: 0,
			filter: true
		});
		const best = ranked[0] ?? 0;
		if (best === 0) return MONOCHROME_SEED_ARGB;
		return Hct.fromInt(best >>> 0).chroma < 12 ? MONOCHROME_SEED_ARGB : best >>> 0;
	} catch {
		return BASELINE_SEED_ARGB;
	}
}

async function resolveSafePublicIp(hostname: string): Promise<{ address: string; family: 4 | 6 } | null> {
	if (isPrivateOrUnsafeHost(hostname)) return null;
	try {
		const addrs = await lookup(hostname, { all: true, verbatim: true });
		if (!addrs || addrs.length === 0) return null;
		// Reject if ANY resolved address is private/internal to prevent DNS rebinding/dual-stack SSRF.
		for (const a of addrs) {
			if (isPrivateOrUnsafeIp(a.address)) return null;
		}
		const chosen = addrs.find((a) => a.family === 4) ?? addrs[0];
		return { address: chosen.address, family: chosen.family === 6 ? 6 : 4 };
	} catch {
		return null;
	}
}

export async function fetchCoverOncePinned(
	parsed: URL,
	pinned: { address: string; family: 4 | 6 },
	timeoutMs: number
): Promise<{ kind: 'ok'; buf: Buffer } | { kind: 'redirect'; location: string } | { kind: 'fail' }> {
	return await new Promise((resolve) => {
		const mod = parsed.protocol === 'https:' ? https : http;
		let settled = false;
		let activeRes: http.IncomingMessage | null = null;
		const finish = (val: { kind: 'ok'; buf: Buffer } | { kind: 'redirect'; location: string } | { kind: 'fail' }) => {
			if (settled) return;
			settled = true;
			clearTimeout(timer);
			resolve(val);
		};
		const abortStream = (res: http.IncomingMessage) => {
			res.on('error', () => {});
			res.destroy();
			req.destroy();
		};

		const req = mod.request(
			{
				protocol: parsed.protocol,
				hostname: parsed.hostname,
				port: parsed.port || (parsed.protocol === 'https:' ? 443 : 80),
				path: `${parsed.pathname}${parsed.search}`,
				method: 'GET',
				headers: {
					Host: parsed.host,
					Accept: 'image/*',
					'User-Agent': 'music-nikgob/1.0'
				},
				servername: parsed.protocol === 'https:' ? parsed.hostname : undefined,
				lookup: (_h, opts, cb) => {
					if (opts && typeof opts === 'object' && 'all' in opts && opts.all) {
						(cb as unknown as (err: null, addresses: Array<{ address: string; family: number }>) => void)(null, [
							{ address: pinned.address, family: pinned.family }
						]);
					} else {
						cb(null, pinned.address, pinned.family);
					}
				}
			},
			(res) => {
				activeRes = res;
				const status = res.statusCode ?? 0;
				if (status >= 300 && status < 400 && typeof res.headers.location === 'string') {
					const location = res.headers.location;
					abortStream(res);
					finish({ kind: 'redirect', location });
					return;
				}
				if (status < 200 || status >= 300) {
					abortStream(res);
					finish({ kind: 'fail' });
					return;
				}
				const ct = String(res.headers['content-type'] || '').trim().toLowerCase();
				if (!ct || !ct.startsWith('image/') || ct.startsWith('image/svg')) {
					abortStream(res);
					finish({ kind: 'fail' });
					return;
				}
				const cl = Number(res.headers['content-length'] || '0');
				if (Number.isFinite(cl) && cl > MAX_COVER_BYTES) {
					abortStream(res);
					finish({ kind: 'fail' });
					return;
				}
				const chunks: Buffer[] = [];
				let total = 0;
				res.on('data', (chunk: Buffer) => {
					total += chunk.byteLength;
					if (total > MAX_COVER_BYTES) {
						abortStream(res);
						finish({ kind: 'fail' });
						return;
					}
					chunks.push(chunk);
				});
				res.on('end', () => finish({ kind: 'ok', buf: Buffer.concat(chunks, total) }));
				res.on('error', () => finish({ kind: 'fail' }));
			}
		);

		const timer = setTimeout(() => {
			if (activeRes) {
				activeRes.on('error', () => {});
				activeRes.destroy();
			}
			req.destroy();
			finish({ kind: 'fail' });
		}, timeoutMs);

		req.on('error', () => finish({ kind: 'fail' }));
		req.end();
	});
}

export async function extractSeedFromCoverUrl(
	coverUrl: string | null,
	opts?: { requireAllowedCdn?: boolean }
): Promise<number> {
	if (!coverUrl) return BASELINE_SEED_ARGB;
	const requireAllowedCdn = Boolean(opts?.requireAllowedCdn);
	let currentUrl = coverUrl;
	const deadline = Date.now() + COVER_TIMEOUT_MS;

	for (let hop = 0; hop <= MAX_REDIRECTS; hop++) {
		const remaining = deadline - Date.now();
		if (remaining <= 150) return BASELINE_SEED_ARGB;

		let parsed: URL;
		try {
			parsed = new URL(currentUrl);
		} catch {
			return BASELINE_SEED_ARGB;
		}
		if (parsed.protocol !== 'https:' && parsed.protocol !== 'http:') return BASELINE_SEED_ARGB;
		if (parsed.username || parsed.password) return BASELINE_SEED_ARGB;
		if (requireAllowedCdn && !isAllowedMusicCdnHost(parsed.hostname)) return BASELINE_SEED_ARGB;

		const pinned = await resolveSafePublicIp(parsed.hostname);
		if (!pinned) return BASELINE_SEED_ARGB;

		const res = await fetchCoverOncePinned(parsed, pinned, Math.max(200, deadline - Date.now()));
		if (res.kind === 'ok') {
			return await extractSeedFromBuffer(res.buf);
		}
		if (res.kind === 'redirect') {
			if (hop >= MAX_REDIRECTS) return BASELINE_SEED_ARGB;
			let nextParsed: URL;
			try {
				nextParsed = new URL(res.location, parsed);
			} catch {
				return BASELINE_SEED_ARGB;
			}
			if (nextParsed.protocol !== 'https:' && nextParsed.protocol !== 'http:') return BASELINE_SEED_ARGB;
			if (nextParsed.username || nextParsed.password) return BASELINE_SEED_ARGB;
			if (requireAllowedCdn && !isAllowedMusicCdnHost(nextParsed.hostname)) return BASELINE_SEED_ARGB;
			currentUrl = nextParsed.toString();
			continue;
		}
		return BASELINE_SEED_ARGB;
	}
	return BASELINE_SEED_ARGB;
}
