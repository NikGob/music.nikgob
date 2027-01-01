import { SERVICES } from './services.js';
import type { CardKind, ServiceKey, ServiceLinks, TrackItem } from './types.js';
import { isVerifiedCatalogUrl, sanitizeCoverUrl, sanitizeProviderUrl } from './validate.js';

export interface ResolveInput {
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

export interface ResolveOptions {
	/**
	 * When true (untrusted callers), overwrite caller-supplied metadata with canonical
	 * upstream provider metadata and reject verification if no provider confirmed it.
	 */
	canonicalize?: boolean;
}

export interface ResolveResult {
	title: string;
	artist: string;
	album: string | null;
	duration_ms: number | null;
	isrc: string | null;
	cover_url: string | null;
	links: ServiceLinks;
	tracks: TrackItem[];
	/** True when at least one upstream catalog provider confirmed this entity. */
	verified?: boolean;
	/** Catalog links confirmed by upstream providers (excludes unverified caller-supplied links). */
	provider_links?: ServiceLinks;
	/** True when `cover_url` was discovered from an upstream provider rather than echoed from input. */
	cover_from_provider?: boolean;
}

const UA = 'Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36';

export function normalizeText(raw: string): string {
	return raw
		.normalize('NFKC')
		.toLowerCase()
		.replace(/ё/g, 'е')
		.replace(/\(feat\.[^)]*\)|\[feat\.[^\]]*\]/gi, '')
		.replace(/[^\p{L}\p{N}]+/gu, ' ')
		.trim();
}

function cleanAlbumTitle(raw: string): string {
	return raw
		.replace(/\s*[-–—]\s*(ep|single)\s*$/i, '')
		.replace(/\s*\((ep|single)\)\s*$/i, '')
		.trim();
}

function titlesMatch(a: string, b: string): boolean {
	const na = normalizeText(a);
	const nb = normalizeText(b);
	if (!na || !nb) return false;
	if (na === nb) return true;
	const stripEp = (s: string) => s.replace(/\s+(ep|single)$/i, '').trim();
	return stripEp(na) === stripEp(nb);
}

function artistsMatch(want: string, got: string): boolean {
	const nw = normalizeText(want);
	const ng = normalizeText(got);
	if (!nw || !ng) return false;
	if (nw === ng || nw.includes(ng) || ng.includes(nw)) return true;
	const partsW = nw.split(/\s+(?:feat|ft|x|&)\s+|,\s*/).filter((p) => p.length >= 2);
	const partsG = ng.split(/\s+(?:feat|ft|x|&)\s+|,\s*/).filter((p) => p.length >= 2);
	return partsW.some((pw) => partsG.some((pg) => pw === pg));
}

function durationClose(a: number | null, b: number | null): boolean {
	if (!a || !b) return true;
	return Math.abs(a - b) <= 6000;
}

async function fetchText(url: string, timeoutMs: number, ua = UA): Promise<string | null> {
	const ctrl = new AbortController();
	const timer = setTimeout(() => ctrl.abort(), timeoutMs);
	try {
		const res = await fetch(url, {
			signal: ctrl.signal,
			redirect: 'follow',
			headers: {
				'User-Agent': ua,
				Accept: 'text/html,application/json;q=0.9,*/*;q=0.8',
				'Accept-Language': 'ru-RU,ru;q=0.9,en;q=0.8'
			}
		});
		if (!res.ok) return null;
		const text = await res.text();
		return text.length > 0 ? text : null;
	} catch {
		return null;
	} finally {
		clearTimeout(timer);
	}
}

async function fetchJson<T>(url: string, timeoutMs: number): Promise<T | null> {
	const text = await fetchText(url, timeoutMs);
	if (!text) return null;
	try {
		return JSON.parse(text) as T;
	} catch {
		return null;
	}
}

export function classifyServiceUrl(raw: string): [ServiceKey, string] | null {
	let parsed: URL;
	try {
		parsed = new URL(raw);
	} catch {
		return null;
	}
	const host = parsed.hostname.toLowerCase();
	const svc = SERVICES.find((s) => s.hosts.includes(host));
	if (!svc) return null;
	// Avoid matching plain YouTube videos unless they are YouTube Music links.
	if (svc.key === 'youtube_music' && host !== 'music.youtube.com') return null;
	const clean = sanitizeProviderUrl(svc.key, raw);
	return clean ? [svc.key, clean] : null;
}

export function parseMusicLinkHtml(html: string, kind: CardKind): {
	links: ServiceLinks;
	title?: string;
	artist?: string;
	album?: string;
	isrc?: string;
	cover?: string;
} {
	const links: ServiceLinks = {};
	let title: string | undefined;
	let artist: string | undefined;
	let album: string | undefined;
	let isrc: string | undefined;
	let cover: string | undefined;

	const ldRegex = /<script[^>]*type=["']application\/ld\+json["'][^>]*>([\s\S]*?)<\/script>/gi;
	let match: RegExpExecArray | null;
	while ((match = ldRegex.exec(html)) !== null) {
		try {
			const parsed = JSON.parse(match[1]) as Record<string, unknown>;
			const items = Array.isArray(parsed)
				? parsed
				: Array.isArray(parsed['@graph'])
					? (parsed['@graph'] as unknown[])
					: [parsed];
			for (const obj of items) {
				if (!obj || typeof obj !== 'object') continue;
				const rec = obj as Record<string, unknown>;
				const typ = String(rec['@type'] || '');
				const matchesKind =
					(kind === 'track' && typ === 'MusicRecording') ||
					(kind === 'album' && typ === 'MusicAlbum');
				if (!matchesKind && !Array.isArray(rec.sameAs)) continue;

				if (matchesKind) {
					if (typeof rec.name === 'string' && !title) title = rec.name.trim();
					if (typeof rec.isrcCode === 'string' && !isrc) isrc = rec.isrcCode.trim();
					if (typeof rec.image === 'string' && !cover) {
						cover = sanitizeCoverUrl(rec.image) ?? undefined;
					}
					if (rec.byArtist && typeof rec.byArtist === 'object' && !artist) {
						const by = rec.byArtist as Record<string, unknown>;
						if (typeof by.name === 'string') artist = by.name.trim();
					}
					if (rec.inAlbum && typeof rec.inAlbum === 'object' && !album) {
						const al = rec.inAlbum as Record<string, unknown>;
						if (typeof al.name === 'string') album = al.name.trim();
					}
				}
				if (Array.isArray(rec.sameAs)) {
					for (const u of rec.sameAs) {
						if (typeof u !== 'string') continue;
						const isrcMatch = /musicbrainz\.org\/isrc\/([A-Z0-9]{12})/i.exec(u);
						if (isrcMatch && !isrc) isrc = isrcMatch[1].toUpperCase();
						const classified = classifyServiceUrl(u);
						if (classified && !links[classified[0]]) {
							links[classified[0]] = classified[1];
						}
					}
				}
			}
		} catch {
			// Ignore malformed JSON-LD
		}
	}

	if (!links.youtube_music) {
		const ytPat =
			kind === 'album'
				? /https:\/\/music\.youtube\.com\/(?:playlist\?list=|browse\/)[A-Za-z0-9_-]+/
				: /https:\/\/music\.youtube\.com\/watch\?v=[A-Za-z0-9_-]{11}/;
		const ym = ytPat.exec(html);
		if (ym) {
			const clean = sanitizeProviderUrl('youtube_music', ym[0]);
			if (clean) links.youtube_music = clean;
		}
	}

	return { links, title, artist, album, isrc, cover };
}

export function parseSongLinkHtml(html: string): ServiceLinks {
	const links: ServiceLinks = {};
	const m = /<script id="__NEXT_DATA__"[^>]*>([\s\S]*?)<\/script>/i.exec(html);
	if (!m) return links;
	try {
		const doc = JSON.parse(m[1]) as {
			props?: {
				pageProps?: {
					pageData?: {
						sections?: Array<{ links?: Array<{ platform?: string; url?: string | null }> }>;
					};
				};
			};
		};
		const sections = doc.props?.pageProps?.pageData?.sections ?? [];
		const mapKey: Record<string, ServiceKey> = {
			spotify: 'spotify',
			youtubeMusic: 'youtube_music',
			appleMusic: 'apple_music',
			soundcloud: 'soundcloud',
			deezer: 'deezer',
			yandex: 'yandex_music'
		};
		for (const sec of sections) {
			for (const entry of sec.links ?? []) {
				if (!entry.platform || !entry.url) continue;
				const target = mapKey[entry.platform];
				if (!target || links[target]) continue;
				const clean = sanitizeProviderUrl(target, entry.url);
				if (clean) links[target] = clean;
			}
		}
	} catch {
		// Ignore
	}
	return links;
}

function songLinkUrlFor(url: string, kind: CardKind): string | null {
	try {
		const u = new URL(url);
		const host = u.hostname.toLowerCase();
		const segs = u.pathname.split('/').filter(Boolean);
		const prefix = kind === 'album' ? 'https://album.link' : 'https://song.link';
		if (host === 'open.spotify.com') {
			const idx = segs[0]?.startsWith('intl-') ? 1 : 0;
			const id = segs[idx + 1];
			if (id) return `${prefix}/s/${id}`;
		}
		if ((host === 'music.youtube.com' || host === 'www.youtube.com') && kind === 'track') {
			const v = u.searchParams.get('v');
			if (v) return `${prefix}/y/${v}`;
		}
		if (host === 'www.deezer.com' || host === 'deezer.com') {
			const id = segs[segs.length - 1];
			if (id && /^\d+$/.test(id)) return `${prefix}/d/${id}`;
		}
		if (host === 'music.apple.com' || host === 'geo.music.apple.com') {
			const trackId = u.searchParams.get('i');
			if (kind === 'track' && trackId) return `${prefix}/i/${trackId}`;
			const last = segs[segs.length - 1];
			if (kind === 'album' && last && /^\d+$/.test(last)) return `${prefix}/i/${last}`;
		}
	} catch {
		return null;
	}
	return null;
}

interface ItunesResult {
	wrapperType?: string;
	kind?: string;
	collectionId?: number;
	trackId?: number;
	artistName?: string;
	collectionName?: string;
	trackName?: string;
	trackViewUrl?: string;
	collectionViewUrl?: string;
	artworkUrl100?: string;
	trackTimeMillis?: number;
	trackNumber?: number;
}

function upgradeItunesArtwork(url: string | undefined): string | null {
	if (!url) return null;
	const upgraded = url.replace(/\/\d+x\d+bb\.(jpg|png|webp)$/i, '/1000x1000bb.jpg');
	return sanitizeCoverUrl(upgraded);
}

interface ItunesResolved {
	appleUrl?: string;
	coverUrl?: string;
	title?: string;
	artist?: string;
	album?: string;
	duration_ms?: number;
	tracks?: TrackItem[];
	direct?: boolean;
}

function extractAppleMusicLookupId(kind: CardKind, rawUrl: string): string | null {
	try {
		const u = new URL(rawUrl);
		const host = u.hostname.toLowerCase();
		if (host !== 'music.apple.com' && host !== 'geo.music.apple.com' && host !== 'itunes.apple.com') {
			return null;
		}
		if (kind === 'track') {
			const iParam = u.searchParams.get('i');
			if (iParam && /^\d+$/.test(iParam)) return iParam;
			const songMatch = /\/song\/(?:[^/]+\/)?(\d+)/i.exec(u.pathname);
			return songMatch ? songMatch[1] : null;
		}
		if (kind === 'album') {
			if (u.searchParams.get('i')) return null;
			const albumMatch = /\/album\/(?:[^/]+\/)?(\d+)/i.exec(u.pathname);
			return albumMatch ? albumMatch[1] : null;
		}
	} catch {
		return null;
	}
	return null;
}

async function resolveItunes(
	kind: CardKind,
	artist: string,
	title: string,
	durationMs: number | null,
	needTracks: boolean,
	existingAppleUrl?: string
): Promise<ItunesResolved> {
	if (kind === 'playlist') return {};

	if (existingAppleUrl) {
		const id = extractAppleMusicLookupId(kind, existingAppleUrl);
		if (id) {
			const lookupUrl =
				kind === 'album'
					? `https://itunes.apple.com/lookup?id=${id}&entity=song&limit=100`
					: `https://itunes.apple.com/lookup?id=${id}`;
			const lookup = await fetchJson<{ results?: ItunesResult[] }>(lookupUrl, 3000);
			const results = lookup?.results ?? [];
			if (kind === 'album') {
				const collection = results.find((r) => r.wrapperType === 'collection' && r.collectionName);
				const songs = results.filter((r) => r.wrapperType === 'track' && r.trackName);
				if (collection) {
					const rawUrl = collection.collectionViewUrl;
					const appleUrl = rawUrl
						? sanitizeProviderUrl('apple_music', rawUrl.replace(/^https?:\/\/itunes\.apple\.com/i, 'https://music.apple.com')) ?? undefined
						: sanitizeProviderUrl('apple_music', existingAppleUrl) ?? undefined;
					const coverUrl = upgradeItunesArtwork(collection.artworkUrl100) ?? undefined;
					let tracks: TrackItem[] | undefined;
					if (needTracks && songs.length > 0) {
						tracks = songs.map((s, idx) => {
							const trackApple = s.trackViewUrl
								? sanitizeProviderUrl('apple_music', s.trackViewUrl.replace(/^https?:\/\/itunes\.apple\.com/i, 'https://music.apple.com'))
								: null;
							return {
								index: idx + 1,
								title: s.trackName!.trim(),
								artist: (s.artistName || collection.artistName || artist).trim(),
								duration_ms: s.trackTimeMillis ?? null,
								isrc: null,
								links: trackApple ? { apple_music: trackApple } : undefined,
								card_id: null
							};
						});
					}
					return {
						appleUrl,
						coverUrl,
						title: collection.collectionName?.trim() || undefined,
						artist: collection.artistName?.trim() || undefined,
						tracks,
						direct: true
					};
				}
			} else {
				const song = results.find((r) => r.wrapperType === 'track' && r.trackName);
				if (song) {
					const rawUrl = song.trackViewUrl;
					const appleUrl = rawUrl
						? sanitizeProviderUrl('apple_music', rawUrl.replace(/^https?:\/\/itunes\.apple\.com/i, 'https://music.apple.com')) ?? undefined
						: sanitizeProviderUrl('apple_music', existingAppleUrl) ?? undefined;
					const coverUrl = upgradeItunesArtwork(song.artworkUrl100) ?? undefined;
					return {
						appleUrl,
						coverUrl,
						title: song.trackName?.trim() || undefined,
						artist: song.artistName?.trim() || undefined,
						album: song.collectionName?.trim() || undefined,
						duration_ms: song.trackTimeMillis ?? undefined,
						direct: true
					};
				}
			}
		}
	}

	if (!title) return {};
	const searchTitle = kind === 'album' ? cleanAlbumTitle(title) || title : title;
	const query = [artist, searchTitle].filter(Boolean).join(' ').trim();
	if (!query) return {};
	const entity = kind === 'album' ? 'album' : 'song';
	const queryOnce = async (country?: string) => {
		const c = country ? `&country=${country}` : '';
		const url = `https://itunes.apple.com/search?term=${encodeURIComponent(query)}&entity=${entity}&limit=8${c}`;
		const data = await fetchJson<{ results?: ItunesResult[] }>(url, 3200);
		return (data?.results ?? []).find((r) => {
			const gotTitle = kind === 'album' ? r.collectionName || '' : r.trackName || '';
			const gotArtist = r.artistName || '';
			if (!titlesMatch(title, gotTitle)) return false;
			if (artist && !artistsMatch(artist, gotArtist)) return false;
			if (kind === 'track' && !durationClose(durationMs, r.trackTimeMillis ?? null)) return false;
			return true;
		});
	};
	const hit = (await queryOnce()) || (/[а-яё]/i.test(query) ? await queryOnce('RU') : undefined);
	if (!hit) return {};

	const rawUrl = kind === 'album' ? hit.collectionViewUrl : hit.trackViewUrl;
	const appleUrl = rawUrl
		? sanitizeProviderUrl('apple_music', rawUrl.replace(/^https?:\/\/itunes\.apple\.com/i, 'https://music.apple.com')) ?? undefined
		: undefined;
	const coverUrl = upgradeItunesArtwork(hit.artworkUrl100) ?? undefined;

	let tracks: TrackItem[] | undefined;
	if (kind === 'album' && needTracks && hit.collectionId) {
		const lookup = await fetchJson<{ results?: ItunesResult[] }>(
			`https://itunes.apple.com/lookup?id=${hit.collectionId}&entity=song&limit=100`,
			3000
		);
		const songs = (lookup?.results ?? []).filter((r) => r.wrapperType === 'track' && r.trackName);
		if (songs.length > 0) {
			tracks = songs.map((s, idx) => {
				const trackApple = s.trackViewUrl
					? sanitizeProviderUrl('apple_music', s.trackViewUrl.replace(/^https?:\/\/itunes\.apple\.com/i, 'https://music.apple.com'))
					: null;
				return {
					index: idx + 1,
					title: s.trackName!.trim(),
					artist: (s.artistName || hit.artistName || artist).trim(),
					duration_ms: s.trackTimeMillis ?? null,
					isrc: null,
					links: trackApple ? { apple_music: trackApple } : undefined,
					card_id: null
				};
			});
		}
	}

	return {
		appleUrl,
		coverUrl,
		title: (kind === 'album' ? hit.collectionName : hit.trackName)?.trim() || undefined,
		artist: hit.artistName?.trim() || undefined,
		album: kind === 'track' ? hit.collectionName?.trim() || undefined : undefined,
		duration_ms: kind === 'track' ? hit.trackTimeMillis ?? undefined : undefined,
		tracks,
		direct: false
	};
}

async function resolveItunesByUpc(
	kind: CardKind,
	upc: string,
	title: string,
	artist: string,
	durationMs: number | null,
	needTracks: boolean
): Promise<ItunesResolved> {
	if (!upc || kind === 'playlist') return {};
	const lookupOnce = async (country?: string) => {
		const c = country ? `&country=${country}` : '';
		return await fetchJson<{ results?: ItunesResult[] }>(
			`https://itunes.apple.com/lookup?upc=${encodeURIComponent(upc)}&entity=song${c}`,
			3200
		);
	};
	const first = await lookupOnce();
	const data = first?.results?.length ? first : await lookupOnce('RU');
	const results = data?.results ?? [];
	if (results.length === 0) return {};

	const collection = results.find((r) => r.wrapperType === 'collection');
	const songs = results.filter((r) => r.wrapperType === 'track' && r.trackName);

	if (kind === 'album') {
		const rawUrl = collection?.collectionViewUrl;
		const appleUrl = rawUrl
			? sanitizeProviderUrl('apple_music', rawUrl.replace(/^https?:\/\/itunes\.apple\.com/i, 'https://music.apple.com')) ?? undefined
			: undefined;
		const coverUrl = upgradeItunesArtwork(collection?.artworkUrl100) ?? undefined;
		let tracks: TrackItem[] | undefined;
		if (needTracks && songs.length > 0) {
			tracks = songs.map((s, idx) => {
				const trackApple = s.trackViewUrl
					? sanitizeProviderUrl('apple_music', s.trackViewUrl.replace(/^https?:\/\/itunes\.apple\.com/i, 'https://music.apple.com'))
					: null;
				return {
					index: idx + 1,
					title: s.trackName!.trim(),
					artist: (s.artistName || collection?.artistName || artist).trim(),
					duration_ms: s.trackTimeMillis ?? null,
					isrc: null,
					links: trackApple ? { apple_music: trackApple } : undefined,
					card_id: null
				};
			});
		}
		return {
			appleUrl,
			coverUrl,
			title: collection?.collectionName?.trim() || undefined,
			artist: collection?.artistName?.trim() || undefined,
			tracks
		};
	}

	const matchedSong = songs.find((s) => {
		if (!s.trackName || !titlesMatch(title, s.trackName)) return false;
		if (!durationClose(durationMs, s.trackTimeMillis ?? null)) return false;
		return true;
	});
	if (!matchedSong?.trackViewUrl) return {};
	const appleUrl =
		sanitizeProviderUrl(
			'apple_music',
			matchedSong.trackViewUrl.replace(/^https?:\/\/itunes\.apple\.com/i, 'https://music.apple.com')
		) ?? undefined;
	const coverUrl = upgradeItunesArtwork(matchedSong.artworkUrl100) ?? undefined;
	return {
		appleUrl,
		coverUrl,
		title: matchedSong.trackName?.trim() || undefined,
		artist: matchedSong.artistName?.trim() || undefined,
		album: matchedSong.collectionName?.trim() || undefined,
		duration_ms: matchedSong.trackTimeMillis ?? undefined
	};
}

interface DeezerTrack {
	id?: number;
	title?: string;
	duration?: number;
	isrc?: string;
	link?: string;
	artist?: { name?: string };
	album?: { id?: number; title?: string; cover_xl?: string; cover_big?: string };
}

interface DeezerAlbum {
	id?: number;
	title?: string;
	upc?: string;
	link?: string;
	cover_xl?: string;
	cover_big?: string;
	artist?: { name?: string };
	tracks?: { data?: DeezerTrack[] };
}

interface DeezerResolved {
	deezerUrl?: string;
	coverUrl?: string;
	title?: string;
	artist?: string;
	album?: string;
	duration_ms?: number;
	isrc?: string;
	upc?: string;
	albumId?: number;
	tracks?: TrackItem[];
	albumTrackUrls?: string[];
	direct?: boolean;
}

async function resolveDeezer(
	kind: CardKind,
	artist: string,
	title: string,
	isrc: string | null,
	durationMs: number | null,
	existingDeezerUrl: string | undefined,
	needTracks: boolean
): Promise<DeezerResolved> {
	if (kind === 'playlist') return {};

	const mapDeezerAlbum = (al: DeezerAlbum, direct: boolean): DeezerResolved => {
		const coverUrl = sanitizeCoverUrl(al.cover_xl || al.cover_big) ?? undefined;
		const rawTracks = (al.tracks?.data ?? []).filter((t) => t.title);
		const albumTrackUrls = rawTracks
			.filter((t) => t.id)
			.slice(0, 3)
			.map((t) => `https://www.deezer.com/track/${t.id}`);
		let tracks: TrackItem[] | undefined;
		if (needTracks && rawTracks.length > 0) {
			tracks = rawTracks.map((t, idx) => ({
				index: idx + 1,
				title: t.title!.trim(),
				artist: (t.artist?.name || al.artist?.name || artist).trim(),
				duration_ms: t.duration ? t.duration * 1000 : null,
				isrc: t.isrc || null,
				links: t.id ? { deezer: `https://www.deezer.com/track/${t.id}` } : undefined,
				card_id: null
			}));
		}
		return {
			deezerUrl: `https://www.deezer.com/album/${al.id}`,
			coverUrl,
			title: al.title?.trim() || undefined,
			artist: al.artist?.name?.trim() || undefined,
			upc: al.upc || undefined,
			tracks,
			albumTrackUrls,
			direct
		};
	};

	if (kind === 'album' && existingDeezerUrl) {
		const m = /deezer\.com\/(?:[a-z]{2}\/)?album\/(\d+)/i.exec(existingDeezerUrl);
		if (m) {
			const al = await fetchJson<DeezerAlbum>(`https://api.deezer.com/album/${m[1]}`, 3000);
			if (al && al.id) return mapDeezerAlbum(al, true);
		}
	}

	if (kind === 'track' && isrc) {
		const tr = await fetchJson<DeezerTrack & { error?: unknown }>(
			`https://api.deezer.com/track/isrc:${encodeURIComponent(isrc)}`,
			2800
		);
		if (tr && tr.id && !tr.error) {
			return {
				deezerUrl: `https://www.deezer.com/track/${tr.id}`,
				coverUrl: sanitizeCoverUrl(tr.album?.cover_xl || tr.album?.cover_big) ?? undefined,
				title: tr.title?.trim() || undefined,
				artist: tr.artist?.name?.trim() || undefined,
				album: tr.album?.title?.trim() || undefined,
				duration_ms: tr.duration ? tr.duration * 1000 : undefined,
				isrc: tr.isrc || isrc,
				albumId: tr.album?.id,
				direct: true
			};
		}
	}

	if (kind === 'track' && existingDeezerUrl) {
		const m = /deezer\.com\/(?:[a-z]{2}\/)?track\/(\d+)/i.exec(existingDeezerUrl);
		if (m) {
			const tr = await fetchJson<DeezerTrack & { error?: unknown }>(`https://api.deezer.com/track/${m[1]}`, 2800);
			if (tr && tr.id && !tr.error) {
				return {
					deezerUrl: `https://www.deezer.com/track/${tr.id}`,
					coverUrl: sanitizeCoverUrl(tr.album?.cover_xl || tr.album?.cover_big) ?? undefined,
					title: tr.title?.trim() || undefined,
					artist: tr.artist?.name?.trim() || undefined,
					album: tr.album?.title?.trim() || undefined,
					duration_ms: tr.duration ? tr.duration * 1000 : undefined,
					isrc: tr.isrc || undefined,
					albumId: tr.album?.id,
					direct: true
				};
			}
		}
	}

	if (!title) return {};
	const searchTitle = kind === 'album' ? cleanAlbumTitle(title) || title : title;
	const query = [artist, searchTitle].filter(Boolean).join(' ').trim();
	if (kind === 'track') {
		const res = await fetchJson<{ data?: DeezerTrack[] }>(
			`https://api.deezer.com/search/track?q=${encodeURIComponent(query)}&limit=8`,
			3000
		);
		const hit = (res?.data ?? []).find((t) => {
			if (!t.title || !titlesMatch(title, t.title)) return false;
			if (artist && !artistsMatch(artist, t.artist?.name || '')) return false;
			if (!durationClose(durationMs, t.duration ? t.duration * 1000 : null)) return false;
			return true;
		});
		if (!hit?.id) return {};
		return {
			deezerUrl: `https://www.deezer.com/track/${hit.id}`,
			coverUrl: sanitizeCoverUrl(hit.album?.cover_xl || hit.album?.cover_big) ?? undefined,
			title: hit.title?.trim() || undefined,
			artist: hit.artist?.name?.trim() || undefined,
			album: hit.album?.title?.trim() || undefined,
			duration_ms: hit.duration ? hit.duration * 1000 : undefined,
			isrc: hit.isrc || undefined,
			albumId: hit.album?.id,
			direct: false
		};
	}

	if (kind === 'album') {
		const res = await fetchJson<{ data?: DeezerAlbum[] }>(
			`https://api.deezer.com/search/album?q=${encodeURIComponent(query)}&limit=8`,
			3000
		);
		const hit = (res?.data ?? []).find((a) => {
			if (!a.title || !titlesMatch(title, a.title)) return false;
			if (artist && !artistsMatch(artist, a.artist?.name || '')) return false;
			return true;
		});
		if (!hit?.id) return {};
		// Always fetch full album details to obtain UPC and track IDs for cross-platform resolution.
		const full = await fetchJson<DeezerAlbum>(`https://api.deezer.com/album/${hit.id}`, 3000);
		if (full && full.id) return mapDeezerAlbum(full, false);
		return {
			deezerUrl: `https://www.deezer.com/album/${hit.id}`,
			coverUrl: sanitizeCoverUrl(hit.cover_xl || hit.cover_big) ?? undefined,
			title: hit.title?.trim() || undefined,
			artist: hit.artist?.name?.trim() || undefined,
			direct: false
		};
	}

	return {};
}

interface YouTubeMusicResolved {
	url: string;
	title?: string;
	artist?: string;
}

async function resolveYouTubeMusic(
	kind: CardKind,
	artist: string,
	title: string,
	durationMs: number | null
): Promise<YouTubeMusicResolved | null> {
	if (kind === 'playlist' || !title) return null;
	const searchTitle = kind === 'album' ? cleanAlbumTitle(title) || title : title;
	const query = [artist, searchTitle].filter(Boolean).join(' ').trim();
	if (!query) return null;

	const params =
		kind === 'album'
			? 'EgWKAQIYAWoMEAMQBBAJEAoQBRAV' // Albums filter
			: 'EgWKAQIIAWoMEAMQBBAJEAoQBRAV'; // Songs filter

	const ctrl = new AbortController();
	const timer = setTimeout(() => ctrl.abort(), 3200);
	try {
		const res = await fetch('https://music.youtube.com/youtubei/v1/search?prettyPrint=false', {
			method: 'POST',
			signal: ctrl.signal,
			headers: {
				'Content-Type': 'application/json',
				'User-Agent': UA,
				Origin: 'https://music.youtube.com'
			},
			body: JSON.stringify({
				context: {
					client: {
						clientName: 'WEB_REMIX',
						clientVersion: '1.20241101.01.00',
						hl: 'ru',
						gl: 'RU'
					}
				},
				query,
				params
			})
		});
		if (!res.ok) return null;
		const data = (await res.json()) as {
			contents?: {
				tabbedSearchResultsRenderer?: {
					tabs?: Array<{
						tabRenderer?: {
							content?: {
								sectionListRenderer?: {
									contents?: Array<{
										musicShelfRenderer?: {
											contents?: Array<{
												musicResponsiveListItemRenderer?: {
													flexColumns?: Array<{
														musicResponsiveListItemFlexColumnRenderer?: {
															text?: { runs?: Array<{ text?: string }> };
														};
													}>;
													playlistItemData?: { videoId?: string };
													navigationEndpoint?: { browseEndpoint?: { browseId?: string } };
													overlay?: {
														musicItemThumbnailOverlayRenderer?: {
															content?: {
																musicPlayButtonRenderer?: {
																	playNavigationEndpoint?: {
																		watchEndpoint?: { videoId?: string };
																		watchPlaylistEndpoint?: { playlistId?: string };
																	};
																};
															};
														};
													};
												};
											}>;
										};
									}>;
								};
							};
						};
					}>;
				};
			};
		};

		const sections =
			data.contents?.tabbedSearchResultsRenderer?.tabs?.[0]?.tabRenderer?.content?.sectionListRenderer?.contents ?? [];
		const items = sections.flatMap((s) => s.musicShelfRenderer?.contents ?? []);

		for (const item of items.slice(0, 8)) {
			const r = item.musicResponsiveListItemRenderer;
			if (!r) continue;
			const cols = (r.flexColumns ?? []).map((c) =>
				(c.musicResponsiveListItemFlexColumnRenderer?.text?.runs ?? []).map((x) => x.text || '').join('').trim()
			);
			const gotTitle = cols[0] || '';
			const sub = cols[1] || '';
			if (!titlesMatch(title, gotTitle)) continue;

			const subParts = sub.split(/\s*[•·]\s*/).filter(Boolean);
			let matchedArtist: string | undefined;
			if (artist) {
				matchedArtist = subParts.find((p) => artistsMatch(artist, p));
				if (!matchedArtist) continue;
			} else {
				matchedArtist = subParts.find(
					(p) => !/^\d+:\d{2}$/.test(p) && !/^(song|album|single|ep|песня|альбом|сингл)$/i.test(p)
				);
			}

			if (kind === 'track') {
				// Optional duration check from subtitle like "2:51"
				const durPart = subParts.find((p) => /^\d+:\d{2}$/.test(p));
				if (durPart && durationMs) {
					const [m, s] = durPart.split(':').map(Number);
					if (!durationClose(durationMs, (m * 60 + s) * 1000)) continue;
				}
				const vid =
					r.playlistItemData?.videoId ||
					r.overlay?.musicItemThumbnailOverlayRenderer?.content?.musicPlayButtonRenderer?.playNavigationEndpoint
						?.watchEndpoint?.videoId;
				if (vid && /^[A-Za-z0-9_-]{11}$/.test(vid)) {
					const clean = sanitizeProviderUrl('youtube_music', `https://music.youtube.com/watch?v=${vid}`);
					if (clean) return { url: clean, title: gotTitle || undefined, artist: matchedArtist || undefined };
				}
			} else {
				const pl =
					r.overlay?.musicItemThumbnailOverlayRenderer?.content?.musicPlayButtonRenderer?.playNavigationEndpoint
						?.watchPlaylistEndpoint?.playlistId;
				if (pl && /^[A-Za-z0-9_-]+$/.test(pl)) {
					const clean = sanitizeProviderUrl('youtube_music', `https://music.youtube.com/playlist?list=${pl}`);
					if (clean) return { url: clean, title: gotTitle || undefined, artist: matchedArtist || undefined };
				}
				const browse = r.navigationEndpoint?.browseEndpoint?.browseId;
				if (browse && /^[A-Za-z0-9_-]+$/.test(browse)) {
					const clean = sanitizeProviderUrl('youtube_music', `https://music.youtube.com/browse/${browse}`);
					if (clean) return { url: clean, title: gotTitle || undefined, artist: matchedArtist || undefined };
				}
			}
		}
		return null;
	} catch {
		return null;
	} finally {
		clearTimeout(timer);
	}
}

async function resolveSpotifyAlbumFromTrackUrl(spotifyTrackUrl: string): Promise<string | null> {
	const html = await fetchText(spotifyTrackUrl, 2800, 'TelegramBot (like TwitterBot)');
	if (!html) return null;
	const m = /https:\/\/open\.spotify\.com\/album\/([A-Za-z0-9]{22})/.exec(html);
	return m ? sanitizeProviderUrl('spotify', m[0]) : null;
}

interface SpotifyEmbedTrack {
	title?: string;
	uri?: string;
}

async function fetchSpotifyEmbedAlbumTracks(spotifyAlbumId: string): Promise<Array<{ title: string; url: string }>> {
	const html = await fetchText(`https://open.spotify.com/embed/album/${spotifyAlbumId}`, 3200);
	if (!html) return [];
	const m = /<script id="__NEXT_DATA__"[^>]*>([\s\S]*?)<\/script>/i.exec(html);
	if (!m) return [];
	try {
		const doc = JSON.parse(m[1]) as {
			props?: {
				pageProps?: {
					state?: {
						data?: {
							entity?: {
								trackList?: SpotifyEmbedTrack[];
							};
						};
					};
				};
			};
		};
		const list = doc.props?.pageProps?.state?.data?.entity?.trackList ?? [];
		const out: Array<{ title: string; url: string }> = [];
		for (const item of list) {
			if (!item.title || !item.uri) continue;
			const idMatch = /^spotify:track:([A-Za-z0-9]{22})$/.exec(item.uri);
			if (!idMatch) continue;
			out.push({
				title: item.title.trim(),
				url: `https://open.spotify.com/track/${idMatch[1]}`
			});
		}
		return out;
	} catch {
		return [];
	}
}

async function resolveSpotifyViaHarmonyUpc(
	kind: CardKind,
	upc: string,
	trackTitle: string
): Promise<{ spotifyUrl?: string; albumTrackUrls?: Array<{ title: string; url: string }> }> {
	if (!upc || kind === 'playlist') return {};
	const html = await fetchText(
		`https://harmony.pulsewidth.org.uk/release?gtin=${encodeURIComponent(upc)}&spotify=`,
		4500
	);
	if (!html) return {};
	const m = /https:\/\/open\.spotify\.com\/album\/([A-Za-z0-9]{22})/.exec(html);
	if (!m) return {};
	const albumId = m[1];
	const albumUrl = sanitizeProviderUrl('spotify', `https://open.spotify.com/album/${albumId}`);
	if (!albumUrl) return {};

	const embedTracks = await fetchSpotifyEmbedAlbumTracks(albumId);
	if (kind === 'album') {
		return { spotifyUrl: albumUrl, albumTrackUrls: embedTracks };
	}

	const matched = embedTracks.find((t) => titlesMatch(trackTitle, t.title));
	if (!matched) return {};
	return { spotifyUrl: sanitizeProviderUrl('spotify', matched.url) ?? undefined };
}

function buildVkSearchUrl(artist: string, title: string): string | null {
	const q = [artist, title].filter(Boolean).join(' — ').trim();
	if (!q) return null;
	return `https://vk.com/audio?q=${encodeURIComponent(q)}`;
}

export async function resolveCardMetadata(input: ResolveInput, opts?: ResolveOptions): Promise<ResolveResult> {
	const canonicalize = Boolean(opts?.canonicalize);
	const links: ServiceLinks = canonicalize ? {} : { ...input.links };
	const providerLinks: ServiceLinks = {};
	let verifiedByProvider = false;
	let coverFromProvider = false;
	let title = input.title;
	let artist = input.artist;
	let album = canonicalize ? null : input.album;
	let duration_ms = canonicalize ? null : input.duration_ms;
	let isrc = canonicalize ? null : input.isrc;
	let cover_url = canonicalize ? null : input.cover_url;
	let tracks = canonicalize ? [] : input.tracks.slice();

	let canonicalTitle: string | undefined;
	let canonicalArtist: string | undefined;
	let canonicalAlbum: string | undefined;
	let canonicalDurationMs: number | undefined;
	let directMetadataMismatch = false;
	let searchMatchedCaller = false;

	const adoptCanonical = (
		meta: { title?: string; artist?: string; album?: string; duration_ms?: number } | null | undefined
	) => {
		if (!meta) return;
		if (!canonicalTitle && meta.title) canonicalTitle = meta.title;
		if (!canonicalArtist && meta.artist) canonicalArtist = meta.artist;
		if (input.kind === 'track' && !canonicalAlbum && meta.album) canonicalAlbum = meta.album;
		if (input.kind === 'track' && canonicalDurationMs === undefined && meta.duration_ms) {
			canonicalDurationMs = meta.duration_ms;
		}
	};

	const recordProviderLink = (k: ServiceKey, v: string | undefined | null) => {
		if (!v) return;
		if (!links[k]) links[k] = v;
		if (!providerLinks[k]) providerLinks[k] = v;
		if (isVerifiedCatalogUrl(k, v, input.kind)) {
			verifiedByProvider = true;
		}
	};

	if (input.kind === 'playlist') {
		return {
			title: title || 'Плейлист',
			artist,
			album: null,
			duration_ms: input.duration_ms,
			isrc: null,
			cover_url: input.cover_url,
			links: { ...input.links },
			tracks: input.tracks.slice(),
			verified: false,
			provider_links: {},
			cover_from_provider: false
		};
	}

	const seedUrl =
		input.links.spotify ||
		input.links.deezer ||
		input.links.youtube_music ||
		input.links.apple_music ||
		input.links.soundcloud;
	const existingDeezerUrl = canonicalize
		? seedUrl && seedUrl === input.links.deezer
			? input.links.deezer
			: undefined
		: input.links.deezer;
	const existingAppleUrl = canonicalize
		? seedUrl && seedUrl === input.links.apple_music
			? input.links.apple_music
			: undefined
		: input.links.apple_music;
	const deezerIsrcArg = canonicalize && seedUrl ? null : input.isrc;

	const needTracks = input.kind === 'album' && tracks.length === 0;
	const triedCross = new Set<string>();
	// Keep total synchronous resolution within ~7.5s so the player's 12s timeout never fires prematurely.
	const deadline = Date.now() + 7500;
	const budget = (maxMs: number) => Math.max(0, Math.min(maxMs, deadline - Date.now()));

	const runCrossResolvers = async (url: string) => {
		if (triedCross.has(url)) return [null, null] as const;
		const mlMs = budget(3400);
		const slMs = budget(3200);
		if (mlMs < 400 && slMs < 400) return [null, null] as const;
		triedCross.add(url);
		const sl = songLinkUrlFor(url, input.kind);
		return await Promise.all([
			mlMs >= 400
				? fetchText(`https://musiclink.one/resolve?q=${encodeURIComponent(url)}`, mlMs).then((html) =>
						html ? parseMusicLinkHtml(html, input.kind) : null
					)
				: Promise.resolve(null),
			sl && slMs >= 400
				? fetchText(sl, slMs).then((html) => (html ? parseSongLinkHtml(html) : null))
				: Promise.resolve(null)
		]);
	};

	const [cross1, itRes, dzRes, ytmRes] = await Promise.all([
		seedUrl ? runCrossResolvers(seedUrl) : Promise.resolve([null, null] as const),
		resolveItunes(input.kind, artist, title, input.duration_ms, needTracks, existingAppleUrl),
		resolveDeezer(input.kind, artist, title, deezerIsrcArg, input.duration_ms, existingDeezerUrl, needTracks),
		!input.links.youtube_music || canonicalize
			? resolveYouTubeMusic(input.kind, artist, title, input.duration_ms)
			: Promise.resolve(null)
	]);

	let [mlRes, slRes] = cross1;
	let effectiveDzRes: DeezerResolved = dzRes;
	let effectiveItRes: ItunesResolved = itRes;

	const mergeCross = (
		ml: ReturnType<typeof parseMusicLinkHtml> | null,
		sl: ServiceLinks | null
	) => {
		if (ml) {
			for (const [k, v] of Object.entries(ml.links) as Array<[ServiceKey, string]>) {
				recordProviderLink(k, v);
			}
			adoptCanonical(ml);
			if (!title && ml.title) title = ml.title;
			if (!artist && ml.artist) artist = ml.artist;
			if (!album && ml.album) album = ml.album;
			if (!isrc && ml.isrc) isrc = ml.isrc;
		}
		if (sl) {
			for (const [k, v] of Object.entries(sl) as Array<[ServiceKey, string]>) {
				recordProviderLink(k, v);
			}
		}
	};

	mergeCross(mlRes, slRes);

	// Adopt direct anchor lookups first so canonical metadata from a direct URL/ISRC
	// takes precedence over untrusted caller text-search results.
	if (dzRes.direct) {
		recordProviderLink('deezer', dzRes.deezerUrl);
		adoptCanonical(dzRes);
		if (dzRes.isrc) {
			if (!isrc) isrc = dzRes.isrc;
			if (input.kind === 'track') verifiedByProvider = true;
		}
	}
	if (itRes.direct) {
		recordProviderLink('apple_music', itRes.appleUrl);
		adoptCanonical(itRes);
	}

	// If canonicalizing an untrusted request and direct cross-resolvers only returned links
	// (e.g. song.link without metadata), fetch canonical metadata from a verified provider link
	// BEFORE checking for metadata mismatch or considering text-search results.
	if (canonicalize && !canonicalTitle && budget(1000) >= 600) {
		if (providerLinks.deezer && !effectiveDzRes.direct) {
			const dzFallback = await resolveDeezer(input.kind, '', '', null, null, providerLinks.deezer, needTracks);
			if (dzFallback.deezerUrl || dzFallback.title) {
				effectiveDzRes = dzFallback;
				recordProviderLink('deezer', dzFallback.deezerUrl);
				adoptCanonical(dzFallback);
				if (dzFallback.isrc) {
					if (!isrc) isrc = dzFallback.isrc;
					if (input.kind === 'track') verifiedByProvider = true;
				}
			}
		}
		if (!canonicalTitle && providerLinks.apple_music && !effectiveItRes.direct && budget(1000) >= 600) {
			const itFallback = await resolveItunes(input.kind, '', '', null, needTracks, providerLinks.apple_music);
			if (itFallback.appleUrl || itFallback.title) {
				effectiveItRes = itFallback;
				recordProviderLink('apple_music', itFallback.appleUrl);
				adoptCanonical(itFallback);
			}
		}
	}

	if (canonicalize && (canonicalTitle || canonicalArtist)) {
		const titleDiff = Boolean(input.title && canonicalTitle && !titlesMatch(input.title, canonicalTitle));
		const artistDiff = Boolean(input.artist && canonicalArtist && !artistsMatch(input.artist, canonicalArtist));
		directMetadataMismatch = titleDiff || artistDiff;
		if (canonicalTitle) title = canonicalTitle;
		if (canonicalArtist) artist = canonicalArtist;
		else if (directMetadataMismatch) artist = '';
		if (input.kind === 'track') {
			album = canonicalAlbum ?? null;
			duration_ms = canonicalDurationMs ?? null;
		}
	}

	const blockUntrustedTextSearch =
		directMetadataMismatch || (canonicalize && Boolean(seedUrl) && !canonicalTitle);

	if (blockUntrustedTextSearch) {
		if (!effectiveDzRes.direct) effectiveDzRes = {};
		if (!effectiveItRes.direct) effectiveItRes = {};
	} else {
		if (!effectiveItRes.direct) {
			recordProviderLink('apple_music', effectiveItRes.appleUrl);
			if (effectiveItRes.appleUrl) {
				adoptCanonical(effectiveItRes);
				searchMatchedCaller = true;
			}
		}
		if (!effectiveDzRes.direct) {
			recordProviderLink('deezer', effectiveDzRes.deezerUrl);
			if (effectiveDzRes.deezerUrl) {
				adoptCanonical(effectiveDzRes);
				searchMatchedCaller = true;
			}
			if (effectiveDzRes.isrc) {
				if (!isrc) isrc = effectiveDzRes.isrc;
				if (input.kind === 'track') verifiedByProvider = true;
			}
		}
		if (ytmRes) {
			recordProviderLink('youtube_music', ytmRes.url);
			adoptCanonical(ytmRes);
			searchMatchedCaller = true;
		}
	}

	if (canonicalize && canonicalTitle) {
		const titleDiff = Boolean(input.title && !titlesMatch(input.title, canonicalTitle));
		const artistDiff = Boolean(input.artist && canonicalArtist && !artistsMatch(input.artist, canonicalArtist));
		if (titleDiff || artistDiff) directMetadataMismatch = true;
		title = canonicalTitle;
		artist = canonicalArtist ?? (searchMatchedCaller ? input.artist : '');
		if (input.kind === 'track') {
			album = canonicalAlbum ?? null;
			duration_ms = canonicalDurationMs ?? null;
		}
	}

	// Pass 1b: UPC/GTIN lookup via iTunes (Apple Music) and Harmony (Spotify) in parallel.
	// Catches regional & new releases where text search or song.link/musiclink.one miss Spotify or Apple Music.
	let upcItRes: ItunesResolved = {};
	let harmonySpTracks: Array<{ title: string; url: string }> = [];
	if ((!links.apple_music || !links.spotify) && budget(1000) >= 800) {
		let upc = effectiveDzRes.upc;
		if (!upc && input.kind === 'track' && effectiveDzRes.albumId && budget(1500) >= 600) {
			const dzAl = await fetchJson<DeezerAlbum>(`https://api.deezer.com/album/${effectiveDzRes.albumId}`, budget(2200));
			if (dzAl?.upc) upc = dzAl.upc;
		}
		if (upc && budget(1000) >= 600) {
			const [itUpc, spUpc] = await Promise.all([
				!links.apple_music
					? resolveItunesByUpc(input.kind, upc, title, artist, duration_ms, input.kind === 'album' && tracks.length === 0)
					: Promise.resolve({} as ItunesResolved),
				!links.spotify
					? resolveSpotifyViaHarmonyUpc(input.kind, upc, title)
					: Promise.resolve({} as { spotifyUrl?: string; albumTrackUrls?: Array<{ title: string; url: string }> })
			]);
			upcItRes = itUpc;
			recordProviderLink('apple_music', upcItRes.appleUrl);
			adoptCanonical(upcItRes);
			recordProviderLink('spotify', spUpc.spotifyUrl);
			if (spUpc.albumTrackUrls?.length) harmonySpTracks = spUpc.albumTrackUrls;
		}
	}

	// Pass 2: Fan out cross-resolvers from newly discovered catalog URLs (Spotify, Apple Music, Deezer)
	// whenever major services are still missing and time budget remains.
	const needsMore = () => !links.spotify || !links.yandex_music || !links.soundcloud || !links.apple_music;
	if (needsMore() && budget(1000) >= 600) {
		const candidates = [links.spotify, links.apple_music, links.deezer].filter(
			(u): u is string => Boolean(u && !triedCross.has(u))
		);
		if (candidates.length > 0) {
			const results = await Promise.all(candidates.slice(0, 2).map((u) => runCrossResolvers(u)));
			for (const [ml2, sl2] of results) {
				mergeCross(ml2, sl2);
				if (!mlRes && ml2) mlRes = ml2;
				if (!slRes && sl2) slRes = sl2;
			}
		}
	}

	// Pass 3 (Albums): If Spotify album URL is still missing and budget remains, resolve via a track.
	if (input.kind === 'album' && !links.spotify && budget(1500) >= 800) {
		const sampleTrackUrl =
			effectiveDzRes.albumTrackUrls?.[0] ||
			tracks.find((t) => t.links?.spotify || t.links?.deezer || t.links?.apple_music)?.links?.spotify ||
			tracks.find((t) => t.links?.deezer)?.links?.deezer ||
			tracks.find((t) => t.links?.apple_music)?.links?.apple_music;

		if (sampleTrackUrl) {
			let spTrackUrl = sampleTrackUrl.includes('open.spotify.com/track/') ? sampleTrackUrl : undefined;
			if (!spTrackUrl && budget(1000) >= 600) {
				const trHtml = await fetchText(`https://musiclink.one/resolve?q=${encodeURIComponent(sampleTrackUrl)}`, budget(2600));
				if (trHtml) {
					const parsedTr = parseMusicLinkHtml(trHtml, 'track');
					spTrackUrl = parsedTr.links.spotify;
				}
			}
			if (spTrackUrl && budget(1000) >= 600) {
				const spAlbumUrl = await resolveSpotifyAlbumFromTrackUrl(spTrackUrl);
				if (spAlbumUrl) {
					recordProviderLink('spotify', spAlbumUrl);
					if ((!links.yandex_music || !links.soundcloud) && budget(1000) >= 600) {
						const [ml3, sl3] = await runCrossResolvers(spAlbumUrl);
						mergeCross(ml3, sl3);
					}
				}
			}
		}
	}

	if ((!input.title || directMetadataMismatch) && title && !links.apple_music) {
		const retryIt = await resolveItunes(input.kind, artist, title, duration_ms, input.kind === 'album' && tracks.length === 0);
		recordProviderLink('apple_music', retryIt.appleUrl);
		adoptCanonical(retryIt);
		if (!cover_url && retryIt.coverUrl) {
			cover_url = retryIt.coverUrl;
			coverFromProvider = true;
		}
		if (tracks.length === 0 && retryIt.tracks?.length) tracks = retryIt.tracks;
	}

	if ((!input.title || directMetadataMismatch) && title && !links.youtube_music) {
		const retryYtm = await resolveYouTubeMusic(input.kind, artist, title, duration_ms);
		if (retryYtm) {
			recordProviderLink('youtube_music', retryYtm.url);
			adoptCanonical(retryYtm);
		}
	}

	if (!cover_url) {
		const foundCover = effectiveDzRes.coverUrl || effectiveItRes.coverUrl || upcItRes.coverUrl || mlRes?.cover || null;
		if (foundCover) {
			cover_url = foundCover;
			coverFromProvider = true;
		}
	}

	if (input.kind === 'album' && tracks.length === 0) {
		if (effectiveDzRes.tracks && effectiveDzRes.tracks.length > 0) tracks = effectiveDzRes.tracks;
		else if (effectiveItRes.tracks && effectiveItRes.tracks.length > 0) tracks = effectiveItRes.tracks;
		else if (upcItRes.tracks && upcItRes.tracks.length > 0) tracks = upcItRes.tracks;
	}

	// Enrich album tracks with Spotify track links discovered via Harmony/embed so child clicks open instantly.
	if (input.kind === 'album' && tracks.length > 0 && harmonySpTracks.length > 0) {
		tracks = tracks.map((t) => {
			if (t.links?.spotify) return t;
			const match = harmonySpTracks.find((s) => titlesMatch(t.title, s.title));
			if (!match) return t;
			return { ...t, links: { ...(t.links ?? {}), spotify: match.url } };
		});
	}

	if (canonicalize) {
		if (canonicalTitle) {
			title = canonicalTitle;
			artist = canonicalArtist ?? (searchMatchedCaller ? input.artist : '');
			album = input.kind === 'track' ? canonicalAlbum ?? null : null;
			duration_ms = input.kind === 'track' ? canonicalDurationMs ?? null : null;
		} else if (!searchMatchedCaller) {
			verifiedByProvider = false;
		}
	}

	if (!links.vk_music && title) {
		const vkSearch = buildVkSearchUrl(artist, title);
		if (vkSearch) {
			links.vk_music = vkSearch;
			if (!providerLinks.vk_music) providerLinks.vk_music = vkSearch;
		}
	}

	return {
		title: title || (input.kind === 'album' ? 'Альбом' : 'Трек'),
		artist,
		album,
		duration_ms,
		isrc,
		cover_url,
		links,
		tracks,
		verified: verifiedByProvider,
		provider_links: providerLinks,
		cover_from_provider: coverFromProvider
	};
}
