import { isIP } from 'node:net';
import { expandIpv6Hextets } from './ratelimit.js';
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

export interface PlaylistPayloadInput {
	kind: 'playlist';
	title: string;
	artist: string;
	cover_url: string | null;
	links: ServiceLinks;
	tracks: TrackItem[];
}

const VALID_CATALOG_KINDS = new Set<CardKind>(['track', 'album']);
const MAX_TRACKS = 200;

/**
 * Streaming providers that serve as authoritative music catalog anchors for
 * canonical `track` and `album` cards in `cards`.
 */
export const CATALOG_ANCHOR_SERVICES: readonly ServiceKey[] = [
	'spotify',
	'deezer',
	'apple_music',
	'youtube_music',
	'soundcloud',
	'yandex_music'
] as const;

/**
 * Strict music-CDN hostname allowlist for server-side cover fetching (`extractSeedFromCoverUrl`)
 * and untrusted/custom playlist covers. Prevents SSRF and image-fetch CPU amplification.
 */
export const ALLOWED_MUSIC_CDN_SUFFIXES: readonly string[] = [
	'scdn.co',
	'spotifycdn.com',
	'dzcdn.net',
	'mzstatic.com',
	'googleusercontent.com',
	'ytimg.com',
	'ggpht.com',
	'sndcdn.com',
	'yandex.net',
	'coverartarchive.org',
	'archive.org',
	'bcbits.com',
	'tidal.com',
	'qobuz.com',
	'fastly.net'
] as const;

const ALLOWED_MUSIC_CDN_EXACT = new Set<string>([
	'coverartarchive.org',
	'lastfm.freetls.fastly.net',
	'resources.tidal.com',
	'static.qobuz.com'
]);

export function isAllowedMusicCdnHost(hostname: string): boolean {
	const h = hostname.toLowerCase().replace(/^\[|\]$/g, '').replace(/\.+$/, '');
	if (!h || isPrivateOrUnsafeHost(h)) return false;
	if (ALLOWED_MUSIC_CDN_EXACT.has(h)) return true;
	for (const suffix of ALLOWED_MUSIC_CDN_SUFFIXES) {
		if (suffix === 'fastly.net' || suffix === 'tidal.com' || suffix === 'qobuz.com') {
			// Only allow the exact image CDN hostnames above for broad CDN domains.
			continue;
		}
		if (h === suffix || h.endsWith(`.${suffix}`)) {
			return true;
		}
	}
	return false;
}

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

/**
 * Checks that a sanitized provider URL actually points to a concrete music catalog
 * entity (not a bare homepage like `https://open.spotify.com/` or a user playlist).
 * When `kind` is supplied (`track` or `album`), enforces that the URL matches that entity kind.
 */
export function isVerifiedCatalogUrl(service: ServiceKey, raw: unknown, kind?: CardKind): boolean {
	if (!CATALOG_ANCHOR_SERVICES.includes(service)) return false;
	if (kind === 'playlist') return false;
	const clean = sanitizeProviderUrl(service, raw);
	if (!clean) return false;
	let parsed: URL;
	try {
		parsed = new URL(clean);
	} catch {
		return false;
	}
	const segs = parsed.pathname.split('/').filter(Boolean);
	switch (service) {
		case 'spotify': {
			if (parsed.hostname.toLowerCase() === 'spotify.link') return segs.length >= 1 && segs[0].length >= 4;
			const slice = segs[0]?.startsWith('intl-') ? segs.slice(1) : segs;
			const expectedKind = kind ? slice[0] === kind : slice[0] === 'track' || slice[0] === 'album';
			return expectedKind && Boolean(slice[1] && /^[A-Za-z0-9]{10,32}$/.test(slice[1]));
		}
		case 'deezer': {
			if (parsed.hostname.toLowerCase() === 'deezer.page.link') return segs.length >= 1;
			const idx = segs.findIndex((s) => (kind ? s === kind : s === 'track' || s === 'album'));
			return idx !== -1 && Boolean(segs[idx + 1] && /^\d{4,16}$/.test(segs[idx + 1]));
		}
		case 'apple_music': {
			if (segs.length < 2) return false;
			const hasAlbum = segs.includes('album');
			const hasSong = segs.includes('song');
			const hasTrackParam = Boolean(parsed.searchParams.get('i'));
			if (kind === 'track') return hasSong || (hasAlbum && hasTrackParam);
			if (kind === 'album') return hasAlbum && !hasTrackParam;
			return hasAlbum || hasSong;
		}
		case 'youtube_music': {
			const host = parsed.hostname.toLowerCase();
			const isTrack =
				(host === 'youtu.be' && segs.length >= 1 && /^[A-Za-z0-9_-]{8,16}$/.test(segs[0])) ||
				(segs[0] === 'watch' && Boolean(parsed.searchParams.get('v') && /^[A-Za-z0-9_-]{8,16}$/.test(parsed.searchParams.get('v')!)));
			const listParam = parsed.searchParams.get('list') || '';
			const isAlbum =
				(segs[0] === 'browse' && Boolean(segs[1] && /^MPREb_[A-Za-z0-9_-]{4,}$/.test(segs[1]))) ||
				(segs[0] === 'playlist' && /^(OLAK5uy_|MPREb_)[A-Za-z0-9_-]{4,}$/.test(listParam));
			if (kind === 'track') return isTrack;
			if (kind === 'album') return isAlbum;
			return isTrack || isAlbum;
		}
		case 'soundcloud': {
			if (parsed.hostname.toLowerCase() === 'on.soundcloud.com') return segs.length >= 1 && segs[0].length >= 4;
			if (kind === 'album') return segs.length >= 3 && segs[1] === 'sets' && segs[2].length >= 1;
			if (kind === 'track') return segs.length >= 2 && segs[0].length >= 1 && segs[1].length >= 1 && segs[1] !== 'sets';
			return segs.length >= 2 && segs[0].length >= 1 && segs[1].length >= 1;
		}
		case 'yandex_music': {
			const hasAlbum = segs.includes('album') && segs.some((s) => /^\d{3,16}$/.test(s));
			const hasTrack = segs.includes('track');
			if (kind === 'track') return hasAlbum && hasTrack;
			if (kind === 'album') return hasAlbum && !hasTrack;
			return hasAlbum;
		}
		default:
			return false;
	}
}

export function hasVerifiedCatalogAnchor(
	links: ServiceLinks,
	isrc: string | null | undefined,
	kind: CardKind
): boolean {
	if (kind === 'track' && typeof isrc === 'string' && /^[A-Z0-9]{12}$/i.test(isrc.trim())) {
		return true;
	}
	for (const svc of CATALOG_ANCHOR_SERVICES) {
		if (links[svc] && isVerifiedCatalogUrl(svc, links[svc], kind)) {
			return true;
		}
	}
	return false;
}

function isPrivateOrUnsafeIpv4Octets(a: number, b: number, c: number, d: number): boolean {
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

export function isPrivateOrUnsafeIp(ip: string): boolean {
	const h = ip.trim().toLowerCase().replace(/^\[|\]$/g, '');
	const ipv4 = /^(\d{1,3})\.(\d{1,3})\.(\d{1,3})\.(\d{1,3})$/.exec(h);
	if (ipv4) {
		return isPrivateOrUnsafeIpv4Octets(Number(ipv4[1]), Number(ipv4[2]), Number(ipv4[3]), Number(ipv4[4]));
	}
	if (h.includes(':')) {
		if (isIP(h) !== 6) return true;
		let canonical: string;
		try {
			canonical = new URL(`http://[${h}]`).hostname.slice(1, -1);
		} catch {
			return true;
		}
		const hextets = expandIpv6Hextets(canonical);
		if (hextets.length !== 8 || hextets.some((n) => !Number.isInteger(n) || n < 0 || n > 0xffff)) {
			return true;
		}
		const [h0, h1, h2, h3, h4, h5, h6, h7] = hextets;

		// Unspecified (::), loopback (::1), and deprecated IPv4-compatible (::/96)
		if (h0 === 0 && h1 === 0 && h2 === 0 && h3 === 0 && h4 === 0 && h5 === 0) return true;
		// IPv4-mapped IPv6 (::ffff:0:0/96) in any representation (dotted, hex, or uncollapsed)
		if (h0 === 0 && h1 === 0 && h2 === 0 && h3 === 0 && h4 === 0 && h5 === 0xffff) {
			return isPrivateOrUnsafeIpv4Octets(h6 >> 8, h6 & 0xff, h7 >> 8, h7 & 0xff);
		}
		// IPv4-translated (::ffff:0:0:0/96)
		if (h0 === 0 && h1 === 0 && h2 === 0 && h3 === 0 && h4 === 0xffff && h5 === 0) return true;
		// Discard-Only (100::/64)
		if (h0 === 0x0100 && h1 === 0 && h2 === 0 && h3 === 0) return true;
		// NAT64 well-known prefix (64:ff9b::/96) & local-use NAT64 (64:ff9b:1::/48)
		if (h0 === 0x0064 && h1 === 0xff9b) {
			if ((h2 === 0 && h3 === 0 && h4 === 0 && h5 === 0) || h2 === 0x0001) return true;
		}
		// Teredo (2001:0::/32)
		if (h0 === 0x2001 && h1 === 0x0000) return true;
		// 6to4 (2002::/16)
		if (h0 === 0x2002) return true;
		// Unique local (fc00::/7)
		if ((h0 & 0xfe00) === 0xfc00) return true;
		// Link-local (fe80::/10)
		if ((h0 & 0xffc0) === 0xfe80) return true;
		// Site-local (fec0::/10)
		if ((h0 & 0xffc0) === 0xfec0) return true;
		// Multicast (ff00::/8)
		if ((h0 & 0xff00) === 0xff00) return true;
		return false;
	}
	return true;
}

export function isPrivateOrUnsafeHost(hostname: string): boolean {
	const h = hostname.trim().toLowerCase().replace(/^\[|\]$/g, '').replace(/\.+$/, '');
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

export function sanitizeMusicCdnCoverUrl(raw: unknown): string | null {
	const base = sanitizeCoverUrl(raw);
	if (!base) return null;
	let parsed: URL;
	try {
		parsed = new URL(base);
	} catch {
		return null;
	}
	if (!isAllowedMusicCdnHost(parsed.hostname)) return null;
	parsed.protocol = 'https:';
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

function sanitizeTracks(rawTracks: unknown, fallbackArtist: string): TrackItem[] {
	const tracks: TrackItem[] = [];
	if (!Array.isArray(rawTracks)) return tracks;
	for (let i = 0; i < Math.min(rawTracks.length, MAX_TRACKS); i++) {
		const item = rawTracks[i];
		if (!item || typeof item !== 'object') continue;
		const t = item as Record<string, unknown>;
		const tTitle = cleanText(t.title, 180);
		if (!tTitle) continue;
		const tArtist = cleanText(t.artist, 180) || fallbackArtist;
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
	return tracks;
}

/**
 * Validates Tier 1 canonical catalog payloads (`track` and `album` only).
 * Custom playlists are explicitly rejected here and must use `POST /api/playlist-share`.
 */
export function validateSharePayload(
	body: unknown
): { ok: true; data: SharePayloadInput } | { ok: false; error: string } {
	if (!body || typeof body !== 'object') {
		return { ok: false, error: 'Expected JSON object' };
	}
	const obj = body as Record<string, unknown>;
	const rawKind = typeof obj.kind === 'string' ? obj.kind.toLowerCase().trim() : 'track';
	if (rawKind === 'playlist') {
		return { ok: false, error: 'Playlists must use /api/playlist-share or stateless /pl links' };
	}
	if (!VALID_CATALOG_KINDS.has(rawKind as CardKind)) {
		return { ok: false, error: 'Invalid kind (expected track or album)' };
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

	const tracks = kind === 'album' ? sanitizeTracks(obj.tracks, artist) : [];

	return {
		ok: true,
		data: { kind, title, artist, album, duration_ms, isrc, cover_url, links, tracks }
	};
}

/**
 * Validates Tier 2 isolated custom playlist payloads (`POST /api/playlist-share`).
 * Enforces strict music-CDN cover allowlist and requires a title + at least one track or playlist link.
 */
export function validatePlaylistPayload(
	body: unknown
): { ok: true; data: PlaylistPayloadInput } | { ok: false; error: string } {
	if (!body || typeof body !== 'object') {
		return { ok: false, error: 'Expected JSON object' };
	}
	const obj = body as Record<string, unknown>;
	const rawKind = typeof obj.kind === 'string' ? obj.kind.toLowerCase().trim() : 'playlist';
	if (rawKind !== 'playlist') {
		return { ok: false, error: 'Expected kind "playlist"' };
	}
	const title = cleanText(obj.title, 150);
	if (!title) {
		return { ok: false, error: 'Playlist title is required' };
	}
	const artist = cleanText(obj.artist, 120);
	// Strictly restrict cover_url on custom playlists to allowlisted music CDNs.
	const cover_url = sanitizeMusicCdnCoverUrl(obj.cover_url);
	const links = sanitizeLinks(obj.links);
	const tracks = sanitizeTracks(obj.tracks, '');

	if (tracks.length === 0 && Object.keys(links).length === 0) {
		return { ok: false, error: 'Provide at least one track or an upstream playlist link' };
	}

	return {
		ok: true,
		data: {
			kind: 'playlist',
			title,
			artist,
			cover_url,
			links,
			tracks
		}
	};
}

export function validateCardId(id: string): boolean {
	return /^[a-zA-Z0-9_-]{6,20}$/.test(id);
}
