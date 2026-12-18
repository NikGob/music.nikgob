import type { CardPageData, M3ThemeTokens, ServiceKey, ServiceLinks, ShareCard, TrackItem } from './types';

export const MAX_STATELESS_TOKEN_LEN = 2800;
export const MAX_STATELESS_DECOMPRESSED_BYTES = 32 * 1024;
export const MAX_STATELESS_TRACKS = 200;

const SERVICE_HOSTS: Record<ServiceKey, readonly string[]> = {
	spotify: ['open.spotify.com', 'play.spotify.com', 'spotify.link'],
	youtube_music: ['music.youtube.com', 'www.youtube.com', 'youtube.com', 'm.youtube.com', 'youtu.be'],
	apple_music: ['music.apple.com', 'geo.music.apple.com', 'itunes.apple.com'],
	soundcloud: ['soundcloud.com', 'www.soundcloud.com', 'm.soundcloud.com', 'on.soundcloud.com'],
	deezer: ['www.deezer.com', 'deezer.com', 'deezer.page.link'],
	yandex_music: ['music.yandex.ru', 'music.yandex.com', 'music.yandex.by', 'music.yandex.kz'],
	vk_music: ['vk.com', 'm.vk.com', 'music.vk.com', 'share.boom.ru', 'boom.ru']
};

const COMPACT_LINK_KEYS: Record<string, ServiceKey> = {
	sp: 'spotify',
	yt: 'youtube_music',
	am: 'apple_music',
	sc: 'soundcloud',
	dz: 'deezer',
	ym: 'yandex_music',
	vk: 'vk_music',
	spotify: 'spotify',
	youtube_music: 'youtube_music',
	apple_music: 'apple_music',
	soundcloud: 'soundcloud',
	deezer: 'deezer',
	yandex_music: 'yandex_music',
	vk_music: 'vk_music'
};

const ALLOWED_MUSIC_CDN_SUFFIXES: readonly string[] = [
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
	'bcbits.com'
];

const ALLOWED_MUSIC_CDN_EXACT = new Set<string>([
	'coverartarchive.org',
	'lastfm.freetls.fastly.net',
	'resources.tidal.com',
	'static.qobuz.com'
]);

export interface StatelessPlaylistPayloadV1 {
	v: 1;
	n: string;
	a?: string;
	c?: string;
	l?: Record<string, string>;
	t?: Array<[string, string, number?, string?]>;
}

function cleanText(raw: unknown, maxLen: number): string {
	if (typeof raw !== 'string') return '';
	return raw.replace(/[\u0000-\u001F\u007F]/g, ' ').replace(/\s+/g, ' ').trim().slice(0, maxLen);
}

export function isAllowedMusicCdnHost(hostname: string): boolean {
	const h = hostname.toLowerCase().replace(/^\[|\]$/g, '').replace(/\.+$/, '');
	if (!h || h === 'localhost' || h.endsWith('.local') || h.endsWith('.internal')) return false;
	if (ALLOWED_MUSIC_CDN_EXACT.has(h)) return true;
	for (const suffix of ALLOWED_MUSIC_CDN_SUFFIXES) {
		if (h === suffix || h.endsWith(`.${suffix}`)) return true;
	}
	return false;
}

export function sanitizeMusicCdnCoverUrl(raw: unknown): string | null {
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
	if (!isAllowedMusicCdnHost(parsed.hostname)) return null;
	parsed.protocol = 'https:';
	return parsed.toString();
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
	if (!SERVICE_HOSTS[service].includes(host)) return null;
	parsed.protocol = 'https:';
	return parsed.toString();
}

function classifyProviderUrl(raw: string): [ServiceKey, string] | null {
	let parsed: URL;
	try {
		parsed = new URL(raw);
	} catch {
		return null;
	}
	const host = parsed.hostname.toLowerCase();
	for (const [key, hosts] of Object.entries(SERVICE_HOSTS) as Array<[ServiceKey, readonly string[]]>) {
		if (hosts.includes(host)) {
			const clean = sanitizeProviderUrl(key, raw);
			return clean ? [key, clean] : null;
		}
	}
	return null;
}

function expandTrackRef(ref: unknown): { links?: ServiceLinks; isrc?: string | null } {
	if (typeof ref !== 'string') return {};
	const trimmed = ref.trim();
	if (!trimmed || trimmed.length > 512) return {};

	if (trimmed.startsWith('sp:')) {
		const id = trimmed.slice(3);
		if (/^[A-Za-z0-9]{10,32}$/.test(id)) {
			return { links: { spotify: `https://open.spotify.com/track/${id}` } };
		}
		return {};
	}
	if (trimmed.startsWith('yt:')) {
		const id = trimmed.slice(3);
		if (/^[A-Za-z0-9_-]{8,16}$/.test(id)) {
			return { links: { youtube_music: `https://music.youtube.com/watch?v=${id}` } };
		}
		return {};
	}
	if (trimmed.startsWith('dz:')) {
		const id = trimmed.slice(3);
		if (/^\d{4,16}$/.test(id)) {
			return { links: { deezer: `https://www.deezer.com/track/${id}` } };
		}
		return {};
	}
	if (trimmed.startsWith('isrc:')) {
		const code = trimmed.slice(5).replace(/[^a-zA-Z0-9]/g, '').toUpperCase();
		if (code.length === 12) return { isrc: code };
		return {};
	}

	const classified = classifyProviderUrl(trimmed);
	if (classified) {
		return { links: { [classified[0]]: classified[1] } };
	}
	return {};
}

export function base64UrlToBytes(token: string): Uint8Array | null {
	const cleaned = token.trim();
	if (!cleaned || cleaned.length > MAX_STATELESS_TOKEN_LEN) return null;
	if (!/^[A-Za-z0-9_-]+$/.test(cleaned)) return null;
	const b64 = cleaned.replace(/-/g, '+').replace(/_/g, '/');
	const padLen = (4 - (b64.length % 4)) % 4;
	const padded = b64 + '='.repeat(padLen);
	try {
		if (typeof Buffer !== 'undefined') {
			return new Uint8Array(Buffer.from(padded, 'base64'));
		}
		const bin = atob(padded);
		const out = new Uint8Array(bin.length);
		for (let i = 0; i < bin.length; i++) out[i] = bin.charCodeAt(i);
		return out;
	} catch {
		return null;
	}
}

export function bytesToBase64Url(bytes: Uint8Array): string {
	let b64: string;
	if (typeof Buffer !== 'undefined') {
		b64 = Buffer.from(bytes).toString('base64');
	} else {
		let bin = '';
		for (let i = 0; i < bytes.length; i++) bin += String.fromCharCode(bytes[i]);
		b64 = btoa(bin);
	}
	return b64.replace(/\+/g, '-').replace(/\//g, '_').replace(/=+$/, '');
}

export function parseStatelessPlaylistObject(raw: unknown): ShareCard | null {
	if (!raw || typeof raw !== 'object') return null;
	const obj = raw as Record<string, unknown>;
	if (obj.v !== 1) return null;

	const title = cleanText(obj.n, 150);
	if (!title) return null;
	const artist = cleanText(obj.a, 120);
	const cover_url = sanitizeMusicCdnCoverUrl(obj.c);

	const links: ServiceLinks = {};
	if (obj.l && typeof obj.l === 'object') {
		for (const [k, v] of Object.entries(obj.l as Record<string, unknown>)) {
			const service = COMPACT_LINK_KEYS[k];
			if (!service) continue;
			const clean = sanitizeProviderUrl(service, v);
			if (clean) links[service] = clean;
		}
	}

	const tracks: TrackItem[] = [];
	if (Array.isArray(obj.t)) {
		for (let i = 0; i < Math.min(obj.t.length, MAX_STATELESS_TRACKS); i++) {
			const entry = obj.t[i];
			if (!Array.isArray(entry) || entry.length < 2) continue;
			const tArtist = cleanText(entry[0], 180);
			const tTitle = cleanText(entry[1], 180);
			if (!tTitle) continue;
			const rawSec = entry[2];
			const duration_ms =
				typeof rawSec === 'number' && Number.isFinite(rawSec) && rawSec > 0 && rawSec < 12 * 3600
					? Math.round(rawSec * 1000)
					: null;
			const extra = expandTrackRef(entry[3]);
			tracks.push({
				index: tracks.length + 1,
				title: tTitle,
				artist: tArtist,
				duration_ms,
				isrc: extra.isrc ?? null,
				links: extra.links,
				card_id: null
			});
		}
	}

	if (tracks.length === 0 && Object.keys(links).length === 0) {
		return null;
	}

	return {
		id: 'stateless',
		slug: 'pl',
		kind: 'playlist',
		title,
		artist,
		album: null,
		duration_ms: null,
		isrc: null,
		cover_url,
		seed_argb: 0,
		links,
		tracks,
		created_at: 0,
		ephemeral: true,
		stateless: true
	};
}

export function pickDeterministicTheme(
	card: Pick<ShareCard, 'title' | 'tracks'>,
	themes: readonly M3ThemeTokens[]
): M3ThemeTokens {
	const key = `${card.title}|${card.tracks.length}|${card.tracks[0]?.title ?? ''}`;
	let hash = 2166136261;
	for (let i = 0; i < key.length; i++) {
		hash ^= key.charCodeAt(i);
		hash = Math.imul(hash, 16777619);
	}
	return themes[(hash >>> 0) % themes.length];
}

function isValidStatelessOpenUrl(raw: string): boolean {
	let parsed: URL;
	try {
		parsed = new URL(raw);
	} catch {
		return false;
	}
	if (parsed.protocol !== 'https:' && parsed.protocol !== 'http:') return false;
	if (parsed.pathname.replace(/\/+$/, '') !== '/pl') return false;
	const d = parsed.searchParams.get('d')?.trim() || '';
	const hashToken = parsed.hash.replace(/^#/, '').replace(/^d=/, '').trim();
	const token = d || hashToken;
	return Boolean(token && token.length <= MAX_STATELESS_TOKEN_LEN && /^[A-Za-z0-9_-]+$/.test(token));
}

export function buildStatelessCardPageData(
	card: ShareCard,
	canonicalUrl: string,
	theme: M3ThemeTokens,
	ogDescription: string
): CardPageData {
	return {
		card,
		canonicalUrl,
		openAppUrl: isValidStatelessOpenUrl(canonicalUrl)
			? `nikgob://open?url=${encodeURIComponent(canonicalUrl)}`
			: null,
		theme,
		parent: null,
		ogDescription
	};
}

/**
 * Decodes a stateless `/pl#<token>` payload in the browser using Web `DecompressionStream('deflate-raw')`
 * with a strict 32 KB output cap to prevent zip-bomb DoS.
 */
export async function decodeStatelessTokenBrowser(token: string): Promise<ShareCard | null> {
	const compressed = base64UrlToBytes(token);
	if (!compressed || typeof DecompressionStream === 'undefined') return null;

	try {
		const stream = new Blob([compressed as unknown as BlobPart])
			.stream()
			.pipeThrough(new DecompressionStream('deflate-raw'));
		const reader = stream.getReader();
		const chunks: Uint8Array[] = [];
		let total = 0;
		while (true) {
			const { value, done } = await reader.read();
			if (done) break;
			if (!value) continue;
			total += value.byteLength;
			if (total > MAX_STATELESS_DECOMPRESSED_BYTES) {
				await reader.cancel();
				return null;
			}
			chunks.push(value);
		}
		const merged = new Uint8Array(total);
		let offset = 0;
		for (const c of chunks) {
			merged.set(c, offset);
			offset += c.byteLength;
		}
		const text = new TextDecoder('utf-8', { fatal: true }).decode(merged);
		return parseStatelessPlaylistObject(JSON.parse(text));
	} catch {
		return null;
	}
}
