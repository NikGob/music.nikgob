import { createHash, randomBytes } from 'node:crypto';
import { pickAppOpenUrl, SERVICES } from './services.js';
import type { CardPageData, ParentBreadcrumb, ServiceKey, ServiceLinks, ShareCard } from './types.js';
import {
	deleteExpiredPlaylistByDedupKey,
	enrichCardAtomic,
	findCardByDedupKey,
	findCardById,
	findCardBySlug,
	findPlaylistByDedupKey,
	findPlaylistById,
	insertCard,
	insertSharedPlaylist,
	linkChildTrackCard,
	recordPlaylistView,
	recordView,
	slugExists
} from './db.js';
import { normalizeText, resolveCardMetadata } from './resolver.js';
import { buildBaseSlug, validatePrettySlug } from './slug.js';
import { BASELINE_SEED_ARGB, buildM3Theme, extractSeedFromCoverUrl } from './theme.js';
import {
	hasVerifiedCatalogAnchor,
	sanitizeMusicCdnCoverUrl,
	type PlaylistPayloadInput,
	type SharePayloadInput
} from './validate.js';

const ID_ALPHABET = '0123456789ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz';
const REENRICH_COOLDOWN_MS = 15 * 60 * 1000;
const SEED_REPAIR_FAILURE_COOLDOWN_MS = 15 * 60 * 1000;
const MAX_SEED_REPAIR_COOLDOWN_ENTRIES = 10_000;
const PLAYLIST_VIEW_WRITE_COOLDOWN_MS = 60 * 1000;
const MAX_PLAYLIST_VIEW_COOLDOWN_ENTRIES = 10_000;
const inflightEnrichments = new Map<string, Promise<void>>();
const inflightSeedRepairs = new Map<string, Promise<ShareCard>>();
const seedRepairFailureCooldown = new Map<string, number>();
const playlistViewWriteCooldown = new Map<string, number>();

export function resetPlaylistViewThrottle(): void {
	playlistViewWriteCooldown.clear();
}

export function resetSeedRepairThrottle(): void {
	inflightSeedRepairs.clear();
	seedRepairFailureCooldown.clear();
}

function recordSeedRepairFailure(cardId: string, nowMs: number): void {
	if (seedRepairFailureCooldown.size >= MAX_SEED_REPAIR_COOLDOWN_ENTRIES && !seedRepairFailureCooldown.has(cardId)) {
		let pruned = 0;
		for (const [k, ts] of seedRepairFailureCooldown) {
			if (nowMs - ts >= SEED_REPAIR_FAILURE_COOLDOWN_MS) {
				seedRepairFailureCooldown.delete(k);
			}
			if (++pruned >= 128) break;
		}
		if (seedRepairFailureCooldown.size >= MAX_SEED_REPAIR_COOLDOWN_ENTRIES) {
			const oldest = seedRepairFailureCooldown.keys().next().value;
			if (oldest !== undefined) seedRepairFailureCooldown.delete(oldest);
		}
	}
	seedRepairFailureCooldown.set(cardId, nowMs);
}

function shouldRecordPlaylistViewNow(playlistId: string, nowMs = Date.now()): boolean {
	const prev = playlistViewWriteCooldown.get(playlistId);
	if (prev !== undefined && nowMs - prev < PLAYLIST_VIEW_WRITE_COOLDOWN_MS) {
		return false;
	}
	if (playlistViewWriteCooldown.size >= MAX_PLAYLIST_VIEW_COOLDOWN_ENTRIES) {
		let pruned = 0;
		for (const [k, ts] of playlistViewWriteCooldown) {
			if (nowMs - ts >= PLAYLIST_VIEW_WRITE_COOLDOWN_MS) {
				playlistViewWriteCooldown.delete(k);
			}
			if (++pruned >= 128) break;
		}
		if (playlistViewWriteCooldown.size >= MAX_PLAYLIST_VIEW_COOLDOWN_ENTRIES) {
			const oldest = playlistViewWriteCooldown.keys().next().value;
			if (oldest !== undefined) playlistViewWriteCooldown.delete(oldest);
		}
	}
	playlistViewWriteCooldown.set(playlistId, nowMs);
	return true;
}

function isDuplicateKeyError(err: unknown): boolean {
	if (!err || typeof err !== 'object') return false;
	const e = err as { code?: unknown; message?: unknown };
	if (e.code === 11000) return true;
	return typeof e.message === 'string' && /E11000|duplicate key/i.test(e.message);
}

export class CatalogVerificationError extends Error {
	readonly status = 422;
	constructor(message = 'Could not verify track or album in any supported music catalog') {
		super(message);
		this.name = 'CatalogVerificationError';
	}
}

export class PlaylistIsolationError extends Error {
	readonly status = 400;
	constructor(message = 'Custom playlists must use /api/playlist-share or stateless /pl links') {
		super(message);
		this.name = 'PlaylistIsolationError';
	}
}

export interface CardStoreDeps {
	findCardById: typeof findCardById;
	findCardBySlug: typeof findCardBySlug;
	findCardByDedupKey: typeof findCardByDedupKey;
	slugExists: typeof slugExists;
	insertCard: typeof insertCard;
	enrichCardAtomic: typeof enrichCardAtomic;
	linkChildTrackCard: typeof linkChildTrackCard;
	recordView: typeof recordView;
	findPlaylistById: typeof findPlaylistById;
	findPlaylistByDedupKey: typeof findPlaylistByDedupKey;
	deleteExpiredPlaylistByDedupKey?: typeof deleteExpiredPlaylistByDedupKey;
	insertSharedPlaylist: typeof insertSharedPlaylist;
	recordPlaylistView: typeof recordPlaylistView;
	resolveCardMetadata: typeof resolveCardMetadata;
	extractSeedFromCoverUrl: typeof extractSeedFromCoverUrl;
}

export const defaultCardDeps: CardStoreDeps = {
	findCardById,
	findCardBySlug,
	findCardByDedupKey,
	slugExists,
	insertCard,
	enrichCardAtomic,
	linkChildTrackCard,
	recordView,
	findPlaylistById,
	findPlaylistByDedupKey,
	deleteExpiredPlaylistByDedupKey,
	insertSharedPlaylist,
	recordPlaylistView,
	resolveCardMetadata,
	extractSeedFromCoverUrl
};

export function getPublicOrigin(): string {
	return (process.env.PUBLIC_ORIGIN || 'https://music.nikgob.com').replace(/\/+$/, '');
}

export function cardCanonicalUrl(card: Pick<ShareCard, 'slug' | 'id' | 'ephemeral'>): string {
	if (card.ephemeral || card.slug.startsWith('p/')) {
		return `${getPublicOrigin()}/p/${card.id}`;
	}
	return `${getPublicOrigin()}/${card.slug}`;
}

export function cardShortUrl(card: Pick<ShareCard, 'id' | 'ephemeral' | 'kind'>): string {
	if (card.ephemeral) {
		return `${getPublicOrigin()}/p/${card.id}`;
	}
	return `${getPublicOrigin()}/s/${card.id}`;
}

function generateId(len = 8): string {
	const bytes = randomBytes(len);
	let out = '';
	for (let i = 0; i < len; i++) {
		out += ID_ALPHABET[bytes[i] % ID_ALPHABET.length];
	}
	return out;
}

async function allocateUniqueSlug(
	kind: ShareCard['kind'],
	artist: string,
	title: string,
	id: string,
	deps: Pick<CardStoreDeps, 'slugExists'> = defaultCardDeps
): Promise<string> {
	const base = buildBaseSlug(kind, artist, title, id);
	if (!(await deps.slugExists(base))) return base;

	if (kind === 'album') {
		const withAlbum = `${base}-album`;
		if (!(await deps.slugExists(withAlbum))) return withAlbum;
	} else if (kind === 'track') {
		const withTrack = `${base}-track`;
		if (!(await deps.slugExists(withTrack))) return withTrack;
	}

	for (let n = 2; n <= 20; n++) {
		const cand = `${base}-${n}`;
		if (!(await deps.slugExists(cand))) return cand;
	}
	return `${base}-${id.toLowerCase()}`;
}

/**
 * Normalizes a service URL for deduplication while PRESERVING case-sensitive
 * path and query IDs (e.g. Spotify base62 IDs, YouTube video IDs).
 */
export function normalizeUrlForDedup(raw: string): string {
	try {
		const u = new URL(raw);
		const host = u.hostname.toLowerCase();
		const path = u.pathname.replace(/\/+$/, '');
		const keptParams = [...u.searchParams.entries()]
			.filter(([k]) => !/^(si|utm_.+|fbclid|gclid|feature|ref|uo)$/i.test(k))
			.sort(([a], [b]) => a.localeCompare(b));
		const qs = keptParams.length > 0 ? `?${new URLSearchParams(keptParams).toString()}` : '';
		return `https://${host}${path}${qs}`;
	} catch {
		return raw.trim();
	}
}

function canonicalLinksEntries(links?: ServiceLinks): Array<[string, string]> {
	if (!links) return [];
	return (Object.entries(links) as Array<[string, string | undefined]>)
		.filter((pair): pair is [string, string] => Boolean(pair[1]))
		.map(([k, v]) => [k, normalizeUrlForDedup(v)] as [string, string])
		.sort(([a], [b]) => a.localeCompare(b));
}

export function computeDedupKey(
	input: Pick<SharePayloadInput, 'kind' | 'title' | 'artist' | 'duration_ms' | 'isrc' | 'links' | 'tracks'> & {
		cover_url?: string | null;
	}
): string {
	const primaryRaw =
		input.links.spotify ||
		input.links.youtube_music ||
		input.links.deezer ||
		input.links.apple_music ||
		input.links.soundcloud ||
		input.links.yandex_music ||
		'';
	const primaryLink = primaryRaw ? normalizeUrlForDedup(primaryRaw) : '';

	if (input.kind === 'playlist') {
		const canonical = {
			title: normalizeText(input.title) || input.title.trim(),
			artist: normalizeText(input.artist) || input.artist.trim(),
			cover: input.cover_url ? normalizeUrlForDedup(input.cover_url) : '',
			links: canonicalLinksEntries(input.links),
			tracks: input.tracks.slice(0, 200).map((t) => ({
				artist: normalizeText(t.artist) || t.artist.trim(),
				title: normalizeText(t.title) || t.title.trim(),
				duration: t.duration_ms ? Math.round(t.duration_ms / 1000) : 0,
				isrc: t.isrc ? t.isrc.trim().toUpperCase() : '',
				links: canonicalLinksEntries(t.links)
			}))
		};
		return createHash('sha256').update(`playlist:v2:${JSON.stringify(canonical)}`).digest('hex').slice(0, 32);
	}

	if (primaryLink) {
		return createHash('sha256').update(`${input.kind}:url:${primaryLink}`).digest('hex').slice(0, 32);
	}
	if (input.isrc && input.kind === 'track') {
		return createHash('sha256').update(`track:isrc:${input.isrc.toUpperCase()}`).digest('hex').slice(0, 32);
	}
	const normArtist = normalizeText(input.artist) || input.artist.trim();
	const normTitle = normalizeText(input.title) || input.title.trim();
	const fallback = `${input.kind}:meta:${normArtist}:${normTitle}:${input.duration_ms ? Math.round(input.duration_ms / 2000) : 0}`;
	return createHash('sha256').update(fallback).digest('hex').slice(0, 32);
}

export function computePlaylistDedupKey(input: PlaylistPayloadInput): string {
	return computeDedupKey({
		kind: 'playlist',
		title: input.title,
		artist: input.artist,
		duration_ms: null,
		isrc: null,
		cover_url: input.cover_url,
		links: input.links,
		tracks: input.tracks
	});
}

function isCardIncomplete(card: ShareCard): boolean {
	if (card.cover_url && card.seed_argb === BASELINE_SEED_ARGB) return true;
	if (card.kind === 'playlist') return false;
	return !card.cover_url || !card.links.spotify || !card.links.youtube_music || !card.links.apple_music || !card.links.yandex_music;
}

function scheduleBackgroundEnrichment(
	cardId: string,
	input: SharePayloadInput,
	deps: CardStoreDeps = defaultCardDeps,
	trusted = false
): Promise<void> {
	const existing = inflightEnrichments.get(cardId);
	if (existing) return existing;

	const task = (async () => {
		try {
			const resolved = await deps.resolveCardMetadata(input);
			const coverUrl = resolved.cover_url || input.cover_url;
			// Keep strict CDN allowlist on any cover that was not supplied by a trusted caller
			// or freshly returned by an upstream provider (resolver echoes `input.cover_url`).
			const requireAllowedCdn = !trusted || !resolved.cover_from_provider;
			const seedArgb = coverUrl
				? await deps.extractSeedFromCoverUrl(coverUrl, { requireAllowedCdn })
				: BASELINE_SEED_ARGB;
			await deps.enrichCardAtomic(cardId, {
				links: resolved.links,
				tracksIfEmpty: resolved.tracks,
				coverUrlIfMissing: coverUrl,
				seedArgbIfBaseline: seedArgb,
				baselineSeedArgb: BASELINE_SEED_ARGB,
				albumIfMissing: resolved.album,
				durationIfMissing: resolved.duration_ms,
				isrcIfMissing: resolved.isrc,
				markResolved: true
			});
		} catch (err) {
			console.error(`background enrichment failed for ${cardId}:`, err);
		} finally {
			inflightEnrichments.delete(cardId);
		}
	})();

	inflightEnrichments.set(cardId, task);
	return task;
}

export async function awaitPendingEnrichment(cardId: string, maxWaitMs = 5500): Promise<boolean> {
	const pending = inflightEnrichments.get(cardId);
	if (!pending) return false;
	await Promise.race([pending, new Promise<void>((resolve) => setTimeout(resolve, maxWaitMs))]);
	return true;
}

export async function repairCardSeedIfNeeded(
	card: ShareCard,
	deps: Pick<CardStoreDeps, 'extractSeedFromCoverUrl' | 'enrichCardAtomic'> = defaultCardDeps,
	nowMs?: number
): Promise<ShareCard> {
	if (!card.cover_url || card.seed_argb !== BASELINE_SEED_ARGB) return card;
	if (card.ephemeral) return card;

	const now = nowMs ?? Date.now();
	const failedAt = seedRepairFailureCooldown.get(card.id);
	if (failedAt !== undefined) {
		if (now - failedAt < SEED_REPAIR_FAILURE_COOLDOWN_MS) return card;
		seedRepairFailureCooldown.delete(card.id);
	}

	const inflight = inflightSeedRepairs.get(card.id);
	if (inflight) return await inflight;

	const task = (async (): Promise<ShareCard> => {
		try {
			const seedArgb = await deps.extractSeedFromCoverUrl(card.cover_url, { requireAllowedCdn: true });
			if (seedArgb === BASELINE_SEED_ARGB) {
				recordSeedRepairFailure(card.id, nowMs ?? Date.now());
				return card;
			}
			const updated = await deps.enrichCardAtomic(card.id, {
				seedArgbIfBaseline: seedArgb,
				baselineSeedArgb: BASELINE_SEED_ARGB
			});
			seedRepairFailureCooldown.delete(card.id);
			return updated ?? { ...card, seed_argb: seedArgb };
		} catch {
			recordSeedRepairFailure(card.id, nowMs ?? Date.now());
			return card;
		} finally {
			inflightSeedRepairs.delete(card.id);
		}
	})();

	inflightSeedRepairs.set(card.id, task);
	return await task;
}

/**
 * Tier 1: Canonical real-catalog `track` and `album` cards in `cards`.
 * Requires at least one verified catalog URL (Spotify/Deezer/Apple/YTM/SoundCloud/Yandex)
 * or ISRC — either supplied directly or verified via upstream catalog resolution —
 * BEFORE persisting to MongoDB or allocating a pretty `/<artist>/<slug>`.
 */
export async function createOrGetShareCard(
	input: SharePayloadInput,
	opts?: { trusted?: boolean; awaitEnrichment?: boolean; deps?: CardStoreDeps }
): Promise<{ card: ShareCard; cached: boolean }> {
	if (input.kind === 'playlist') {
		throw new PlaylistIsolationError();
	}

	const deps = opts?.deps ?? defaultCardDeps;
	const dedupKey = computeDedupKey(input);
	const found = await deps.findCardByDedupKey(dedupKey);
	if (found) {
		let card = found.card;
		const trusted = Boolean(opts?.trusted);

		// Only merge caller-provided links when the request is authenticated; never let anonymous
		// callers inject arbitrary links into an existing shared card.
		if (trusted) {
			const updated = await deps.enrichCardAtomic(card.id, {
				links: input.links,
				tracksIfEmpty: input.tracks,
				coverUrlIfMissing: !card.cover_url ? input.cover_url : undefined
			});
			if (updated) card = updated;
		}

		if (isCardIncomplete(card) && Date.now() - found.resolvedAt >= REENRICH_COOLDOWN_MS) {
			const p = scheduleBackgroundEnrichment(
				card.id,
				{
					kind: card.kind,
					title: card.title,
					artist: card.artist,
					album: card.album,
					duration_ms: card.duration_ms,
					isrc: card.isrc,
					cover_url: card.cover_url,
					links: card.links,
					tracks: card.tracks
				},
				deps,
				trusted
			);
			if (opts?.awaitEnrichment) {
				await p;
				card = (await deps.findCardById(card.id)) ?? card;
			}
		}

		return { card, cached: true };
	}

	const trusted = Boolean(opts?.trusted);
	const hasCallerCatalogAnchor = hasVerifiedCatalogAnchor(input.links, input.isrc, input.kind);
	// Fast unverified path is ONLY permitted for trusted (API-key authenticated) callers.
	// Public untrusted callers MUST pass upstream catalog verification before persisting to `cards`.
	const canRespondImmediately =
		trusted && !opts?.awaitEnrichment && hasCallerCatalogAnchor && Boolean(input.title.trim());

	let title = input.title.trim();
	let artist = input.artist.trim();
	let album = input.album;
	let duration_ms = input.duration_ms;
	let isrc = input.isrc;
	// For untrusted callers, always strip caller-supplied cover_url before resolution so
	// arbitrary CDN URLs cannot override official provider covers.
	let cover_url = trusted ? input.cover_url : null;
	let links = input.links;
	let tracks = trusted ? input.tracks : [];
	let seedArgb = BASELINE_SEED_ARGB;
	let effectiveDedupKey = dedupKey;

	if (!canRespondImmediately) {
		// For untrusted callers, strip client-supplied album tracklists and cover_url before
		// resolution so arbitrary payloads cannot masquerade as catalog entities or inject covers.
		const resolveInput: SharePayloadInput = trusted
			? input
			: {
					...input,
					cover_url: null,
					tracks: []
				};
		const resolved = await deps.resolveCardMetadata(resolveInput, trusted ? undefined : { canonicalize: true });
		const verifiedLinks = !trusted && resolved.provider_links ? resolved.provider_links : resolved.links;
		if (
			(!trusted && resolved.verified === false) ||
			!hasVerifiedCatalogAnchor(verifiedLinks, resolved.isrc, input.kind)
		) {
			throw new CatalogVerificationError();
		}
		title = resolved.title;
		artist = resolved.artist;
		album = resolved.album;
		duration_ms = resolved.duration_ms;
		isrc = resolved.isrc;
		cover_url = trusted
			? resolved.cover_url
			: resolved.cover_from_provider
				? sanitizeMusicCdnCoverUrl(resolved.cover_url)
				: null;
		links = verifiedLinks;
		tracks = resolved.tracks;
		seedArgb = await deps.extractSeedFromCoverUrl(cover_url, {
			requireAllowedCdn: !trusted || !resolved.cover_from_provider
		});

		// Recompute dedup key using the verified catalog link/ISRC so title-only lookups
		// deduplicate cleanly against link-based catalog cards.
		effectiveDedupKey = computeDedupKey({
			kind: input.kind,
			title,
			artist,
			duration_ms,
			isrc,
			links,
			tracks
		});
		const raceExisting =
			(await deps.findCardByDedupKey(effectiveDedupKey)) ??
			(effectiveDedupKey !== dedupKey ? await deps.findCardByDedupKey(dedupKey) : null);
		if (raceExisting) {
			return { card: raceExisting.card, cached: true };
		}
	}

	let id = generateId(8);
	for (let attempt = 0; attempt < 5; attempt++) {
		if (!(await deps.findCardById(id))) break;
		id = generateId(9);
	}

	const slug = await allocateUniqueSlug(input.kind, artist, title, id, deps);
	const baseCard: ShareCard = {
		id,
		slug,
		kind: input.kind,
		title,
		artist,
		album,
		duration_ms,
		isrc,
		cover_url,
		seed_argb: seedArgb,
		links,
		tracks,
		created_at: Date.now()
	};

	let saved: ShareCard;
	try {
		saved = await deps.insertCard(baseCard, effectiveDedupKey, { resolved: !canRespondImmediately });
	} catch {
		const raced = await deps.findCardByDedupKey(effectiveDedupKey);
		if (raced) return { card: raced.card, cached: true };
		const uniqueSlug = `${slug}-${id.toLowerCase()}`;
		saved = await deps.insertCard({ ...baseCard, slug: uniqueSlug }, effectiveDedupKey, {
			resolved: !canRespondImmediately
		});
	}

	if (canRespondImmediately) {
		scheduleBackgroundEnrichment(saved.id, input, deps, trusted);
	}

	return { card: saved, cached: false };
}

/**
 * Tier 2: Isolated ephemeral custom playlists stored in `shared_playlists` with a
 * 60-day TTL index and random short IDs only (`/p/<id>`).
 * - Never writes to `cards` and never allocates a `/playlist/<slug>` global slug.
 * - Strictly enforces music-CDN hostname allowlist before extracting cover color seed.
 * - Performs ZERO upstream scraping.
 */
export async function createOrGetSharedPlaylist(
	input: PlaylistPayloadInput,
	opts?: { deps?: CardStoreDeps }
): Promise<{ card: ShareCard; cached: boolean }> {
	const deps = opts?.deps ?? defaultCardDeps;
	const dedupKey = computePlaylistDedupKey(input);
	const existing = await deps.findPlaylistByDedupKey(dedupKey);
	if (existing) {
		return { card: existing, cached: true };
	}

	// Enforce strict music-CDN allowlist on cover_url even if caller bypassed validatePlaylistPayload.
	const safeCoverUrl = sanitizeMusicCdnCoverUrl(input.cover_url);
	const seedArgb = safeCoverUrl
		? await deps.extractSeedFromCoverUrl(safeCoverUrl, { requireAllowedCdn: true })
		: BASELINE_SEED_ARGB;

	let id = generateId(10);
	for (let attempt = 0; attempt < 5; attempt++) {
		if (!(await deps.findPlaylistById(id)) && !(await deps.findCardById(id))) break;
		id = generateId(11);
	}

	const baseCard: ShareCard = {
		id,
		slug: `p/${id}`,
		kind: 'playlist',
		title: input.title,
		artist: input.artist,
		album: null,
		duration_ms: null,
		isrc: null,
		cover_url: safeCoverUrl,
		seed_argb: seedArgb,
		links: input.links,
		tracks: input.tracks,
		created_at: Date.now(),
		ephemeral: true
	};

	try {
		const saved = await deps.insertSharedPlaylist(baseCard, dedupKey);
		return { card: saved, cached: false };
	} catch (err) {
		const raced = await deps.findPlaylistByDedupKey(dedupKey);
		if (raced) return { card: raced, cached: true };
		// Handle MongoDB TTL-monitor lag where an expired doc still owns the unique `dedup_key`.
		if (isDuplicateKeyError(err)) {
			if (deps.deleteExpiredPlaylistByDedupKey) {
				await deps.deleteExpiredPlaylistByDedupKey(dedupKey);
			}
			try {
				const retried = await deps.insertSharedPlaylist(baseCard, dedupKey);
				return { card: retried, cached: false };
			} catch {
				const racedAgain = await deps.findPlaylistByDedupKey(dedupKey);
				if (racedAgain) return { card: racedAgain, cached: true };
			}
		}
		throw new Error('Failed to save shared playlist');
	}
}

const DIRECT_LINK_PRIORITY: readonly ServiceKey[] = [
	'spotify',
	'youtube_music',
	'apple_music',
	'deezer',
	'soundcloud',
	'yandex_music',
	'vk_music'
];

export function pickDirectTrackLink(links?: ServiceLinks): string | null {
	if (!links) return null;
	for (const key of DIRECT_LINK_PRIORITY) {
		const url = links[key];
		if (url) return url;
	}
	return null;
}

export type ChildTrackResolution =
	| { mode: 'card'; child: ShareCard; parent: ShareCard }
	| { mode: 'external'; url: string; parent: ShareCard };

/**
 * Resolves a track clicked inside an album or playlist.
 * - For playlists (both isolated `shared_playlists` and any legacy playlist in `cards`):
 *   STRICTLY READ-ONLY — ZERO DB writes, ZERO `trusted: true` child-card creation, ZERO scraping!
 *   Returns an existing canonical card if already persisted, otherwise the track's direct known link.
 * - For canonical catalog albums: resolves verified catalog tracks (never bypassing catalog verification).
 */
export async function resolveChildTrackCard(
	parentId: string,
	trackIndex: number,
	deps: CardStoreDeps = defaultCardDeps
): Promise<ChildTrackResolution | null> {
	const parent = (await deps.findCardById(parentId)) ?? (await deps.findPlaylistById(parentId));
	if (!parent || parent.kind === 'track') return null;
	const item = parent.tracks.find((t) => t.index === trackIndex);
	if (!item) return null;

	// Tier 2 anti-amplification guard: NEVER create/scrape/persist child cards for playlists.
	if (parent.kind === 'playlist' || parent.ephemeral) {
		if (item.card_id) {
			const existingChild = await deps.findCardById(item.card_id);
			if (existingChild) return { mode: 'card', child: existingChild, parent };
		}
		if (hasVerifiedCatalogAnchor(item.links ?? {}, item.isrc ?? null, 'track')) {
			const dedupKey = computeDedupKey({
				kind: 'track',
				title: item.title,
				artist: item.artist,
				duration_ms: item.duration_ms ?? null,
				isrc: item.isrc ?? null,
				links: item.links ?? {},
				tracks: []
			});
			const existing = await deps.findCardByDedupKey(dedupKey);
			if (existing) return { mode: 'card', child: existing.card, parent };
		}
		const directUrl = pickDirectTrackLink(item.links);
		if (directUrl) {
			return { mode: 'external', url: directUrl, parent };
		}
		return null;
	}

	// Tier 1 catalog album track resolution:
	if (item.card_id) {
		const existingChild = await deps.findCardById(item.card_id);
		if (existingChild) return { mode: 'card', child: existingChild, parent };
	}

	const input: SharePayloadInput = {
		kind: 'track',
		title: item.title,
		artist: item.artist || parent.artist,
		album: parent.title,
		duration_ms: item.duration_ms ?? null,
		isrc: item.isrc ?? null,
		cover_url: parent.cover_url,
		links: item.links ?? {},
		tracks: []
	};

	let child: ShareCard;
	try {
		const created = await createOrGetShareCard(input, { trusted: false, awaitEnrichment: true, deps });
		child = created.card;
	} catch (err) {
		if (err instanceof CatalogVerificationError) {
			const directUrl = pickDirectTrackLink(item.links);
			if (directUrl) return { mode: 'external', url: directUrl, parent };
			return null;
		}
		throw err;
	}

	let finalChild = child;
	if (!child.cover_url && parent.cover_url) {
		const seed = parent.seed_argb || BASELINE_SEED_ARGB;
		const updated = await deps.enrichCardAtomic(child.id, {
			coverUrlIfMissing: parent.cover_url,
			seedArgbIfBaseline: seed,
			baselineSeedArgb: BASELINE_SEED_ARGB
		});
		if (updated) finalChild = updated;
	}

	await deps.linkChildTrackCard(parent.id, trackIndex, finalChild.id);
	return { mode: 'card', child: finalChild, parent };
}

function buildOgDescription(card: ShareCard): string {
	const available = SERVICES.filter((s) => Boolean(card.links[s.key])).map((s) => s.shortName);
	const kindLabel =
		card.kind === 'album'
			? card.tracks.length > 0
				? `Альбом · ${card.tracks.length} треков`
				: 'Альбом'
			: card.kind === 'playlist'
				? card.tracks.length > 0
					? `Плейлист · ${card.tracks.length} треков`
					: 'Плейлист'
				: card.album
					? `Трек · ${card.album}`
					: 'Трек';
	const list = ['music.nikgob', ...available.slice(0, 4)].join(', ');
	return `${kindLabel} — слушать в ${list}`;
}

export async function buildCardPageData(
	card: ShareCard,
	fromParam: string | null,
	countView: boolean,
	deps: Pick<CardStoreDeps, 'findCardById' | 'findCardBySlug' | 'findPlaylistById' | 'recordView' | 'recordPlaylistView'> = defaultCardDeps
): Promise<CardPageData> {
	if (countView) {
		if (card.ephemeral) {
			const nowMs = Date.now();
			const notExpired = card.expires_at == null || card.expires_at > nowMs;
			if (notExpired && shouldRecordPlaylistViewNow(card.id, nowMs)) {
				deps.recordPlaylistView(card.id);
			}
		} else {
			deps.recordView(card.id);
		}
	}

	let parent: ParentBreadcrumb | null = null;
	if (fromParam) {
		let pCard: ShareCard | null = null;
		const shortMatch = /^(a|p)\/([a-zA-Z0-9_-]{6,20})$/.exec(fromParam);
		if (shortMatch) {
			pCard =
				shortMatch[1] === 'p'
					? (await deps.findPlaylistById(shortMatch[2])) ?? (await deps.findCardById(shortMatch[2]))
					: await deps.findCardById(shortMatch[2]);
		} else if (validatePrettySlug(fromParam.toLowerCase())) {
			pCard = await deps.findCardBySlug(fromParam.toLowerCase());
		}
		if (pCard && (pCard.kind === 'album' || pCard.kind === 'playlist')) {
			parent = {
				id: pCard.id,
				kind: pCard.kind,
				title: pCard.title,
				href: pCard.ephemeral || pCard.slug.startsWith('p/') ? `/p/${pCard.id}` : `/${pCard.slug}`
			};
		}
	}

	const canonicalUrl = cardCanonicalUrl(card);
	const shortUrl = cardShortUrl(card);
	return {
		card,
		canonicalUrl,
		// Point nikgob:// to the card URL so the player fetches all platforms and selects
		// the user's own local library or enabled streaming service.
		openAppUrl: pickAppOpenUrl(shortUrl),
		theme: buildM3Theme(card.seed_argb),
		parent,
		ogDescription: buildOgDescription(card)
	};
}
