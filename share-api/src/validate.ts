import { SERVICE_MAP } from './services.js';
import type { CardKind, ServiceKey, ServiceLinks, TrackItem } from './types.js';

export interface SharePayloadInput {
	kind: CardKind;
	title: string;
	artist: string;
	album: string | null;
	duration_ms: number | null;
	isrc: string | null;
	cover_url: string | null;
	links: ServiceLinks;
	tracks: TrackItem[];
}

const VALID_KINDS = new Set<CardKind>(['track', 'album', 'playlist']);
const MAX_TRACKS = 200;

function cleanText(raw: unknown, maxLen: number): string {
	if (typeof raw !== 'string') return '';
	return raw.replace(/[\u0000-\u001F\u007F]/g, ' ').replace(/\s+/g, ' ').trim().slice(0, maxLen);
}

export function sanitizeProviderUrl(service: ServiceKey, raw: unknown): string | null {
	if (typeof raw !== 'string') return null;
	const trimmed = raw.trim();
	if (!trimmed || trimmed.length > 512) return null;
	let parsed: URL;
	try {
		parsed = new URL(trimmed);
	} catch {
		return null;
	}
	if (parsed.protocol !== 'https:' && parsed.protocol !== 'http:') return null;
	const host = parsed.hostname.toLowerCase();
	const allowed = SERVICE_MAP[service].hosts;
	if (!allowed.includes(host)) return null;
	parsed.protocol = 'https:';
	return parsed.toString();
}

export function isPrivateOrUnsafeIp(ip: string): boolean {
	const h = ip.toLowerCase().replace(/^\[|\]$/g, '');
	const ipv4 = /^(\d{1,3})\.(\d{1,3})\.(\d{1,3})\.(\d{1,3})$/.exec(h);
	if (ipv4) {
		const [a, b, c, d] = [Number(ipv4[1]), Number(ipv4[2]), Number(ipv4[3]), Number(ipv4[4])];
		if (a > 255 || b > 255 || c > 255 || d > 255) return true;
		if (a === 0 || a === 10 || a === 127) return true;
		if (a === 169 && b === 254) return true;
		if (a === 172 && b >= 16 && b <= 31) return true;
		if (a === 192 && b === 168) return true;
		if (a === 100 && b >= 64 && b <= 127) return true;
		if (a === 198 && (b === 18 || b === 19)) return true;
		if (a >= 224) return true; // multicast + reserved + broadcast
		return false;
	}
	if (h.includes(':')) {
		if (h === '::' || h === '::1' || h === '0:0:0:0:0:0:0:1' || h === '0:0:0:0:0:0:0:0') return true;
		if (h.startsWith('fc') || h.startsWith('fd') || h.startsWith('fe8') || h.startsWith('fe9') || h.startsWith('fea') || h.startsWith('feb') || h.startsWith('ff')) {
			return true;
		}
		// IPv4-mapped IPv6 (dotted or hex form)
		const v4Mapped = /^::ffff:(\d{1,3}\.\d{1,3}\.\d{1,3}\.\d{1,3})$/.exec(h);
		if (v4Mapped) return isPrivateOrUnsafeIp(v4Mapped[1]);
		if (h.startsWith('::ffff:')) return true;
		return false;
	}
	return true;
}

export function isPrivateOrUnsafeHost(hostname: string): boolean {
	const h = hostname.toLowerCase().replace(/^\[|\]$/g, '');
	if (
		!h ||
		h === 'localhost' ||
		h.endsWith('.local') ||
		h.endsWith('.internal') ||
		h.endsWith('.localhost')
	) {
		return true;
	}
	if (/^\d{1,3}(?:\.\d{1,3}){3}$/.test(h) || h.includes(':')) {
		return isPrivateOrUnsafeIp(h);
	}
	return false;
}

export function sanitizeCoverUrl(raw: unknown): string | null {
	if (typeof raw !== 'string') return null;
	const trimmed = raw.trim();
	if (!trimmed || trimmed.length > 768) return null;
	let parsed: URL;
	try {
		parsed = new URL(trimmed);
	} catch {
		return null;
	}
	if (parsed.protocol !== 'https:' && parsed.protocol !== 'http:') return null;
	if (parsed.username || parsed.password) return null;
	if (isPrivateOrUnsafeHost(parsed.hostname)) return null;
	return parsed.toString();
}

function sanitizeLinks(raw: unknown): ServiceLinks {
	const out: ServiceLinks = {};
	if (!raw || typeof raw !== 'object') return out;
	const obj = raw as Record<string, unknown>;
	for (const key of Object.keys(SERVICE_MAP) as ServiceKey[]) {
		const clean = sanitizeProviderUrl(key, obj[key]);
		if (clean) out[key] = clean;
	}
	return out;
}

function sanitizeIsrc(raw: unknown): string | null {
	if (typeof raw !== 'string') return null;
	const clean = raw.replace(/[^a-zA-Z0-9]/g, '').toUpperCase();
	return clean.length === 12 ? clean : null;
}

function sanitizeDuration(raw: unknown): number | null {
	if (typeof raw !== 'number' || !Number.isFinite(raw)) return null;
	const v = Math.round(raw);
	return v > 0 && v < 12 * 3600 * 1000 ? v : null;
}

export function validateSharePayload(
	body: unknown
): { ok: true; data: SharePayloadInput } | { ok: false; error: string } {
	if (!body || typeof body !== 'object') {
		return { ok: false, error: 'Expected JSON object' };
	}
	const obj = body as Record<string, unknown>;
	const rawKind = typeof obj.kind === 'string' ? obj.kind.toLowerCase().trim() : 'track';
	if (!VALID_KINDS.has(rawKind as CardKind)) {
		return { ok: false, error: 'Invalid kind (expected track, album, or playlist)' };
	}
	const kind = rawKind as CardKind;
	const title = cleanText(obj.title, 200);
	const artist = cleanText(obj.artist, 200);
	const album = cleanText(obj.album, 200) || null;
	const duration_ms = sanitizeDuration(obj.duration_ms);
	const isrc = sanitizeIsrc(obj.isrc);
	const cover_url = sanitizeCoverUrl(obj.cover_url);
	const links = sanitizeLinks(obj.links);

	if (!title && Object.keys(links).length === 0) {
		return { ok: false, error: 'Provide either a title or at least one valid service link' };
	}

	const tracks: TrackItem[] = [];
	if (Array.isArray(obj.tracks) && kind !== 'track') {
		for (let i = 0; i < Math.min(obj.tracks.length, MAX_TRACKS); i++) {
			const item = obj.tracks[i];
			if (!item || typeof item !== 'object') continue;
			const t = item as Record<string, unknown>;
			const tTitle = cleanText(t.title, 180);
			if (!tTitle) continue;
			const tArtist = cleanText(t.artist, 180) || artist;
			const tLinks = sanitizeLinks(t.links);
			tracks.push({
				index: tracks.length + 1,
				title: tTitle,
				artist: tArtist,
				duration_ms: sanitizeDuration(t.duration_ms),
				isrc: sanitizeIsrc(t.isrc),
				links: Object.keys(tLinks).length > 0 ? tLinks : undefined,
				card_id: null
			});
		}
	}

	return {
		ok: true,
		data: { kind, title, artist, album, duration_ms, isrc, cover_url, links, tracks }
	};
}

export function validateCardId(id: string): boolean {
	return /^[a-zA-Z0-9_-]{6,20}$/.test(id);
}
