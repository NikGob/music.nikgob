import { createHash, randomBytes } from 'node:crypto';
import { pickAppOpenUrl, SERVICES } from './services.js';
import type { CardPageData, ParentBreadcrumb, ShareCard } from './types.js';
import {
	enrichCardAtomic,
	findCardByDedupKey,
	findCardById,
	findCardBySlug,
	insertCard,
	linkChildTrackCard,
	recordView,
	slugExists
} from './db.js';
import { normalizeText, resolveCardMetadata } from './resolver.js';
import { buildBaseSlug, validatePrettySlug } from './slug.js';
import { BASELINE_SEED_ARGB, buildM3Theme, extractSeedFromCoverUrl } from './theme.js';
import type { SharePayloadInput } from './validate.js';

const ID_ALPHABET = '0123456789ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz';
const REENRICH_COOLDOWN_MS = 15 * 60 * 1000;
const inflightEnrichments = new Map<string, Promise<void>>();

export function getPublicOrigin(): string {
	return (process.env.PUBLIC_ORIGIN || 'https://music.nikgob.com').replace(/\/+$/, '');
}

export function cardCanonicalUrl(card: Pick<ShareCard, 'slug'>): string {
	return `${getPublicOrigin()}/${card.slug}`;
}

export function cardShortUrl(card: Pick<ShareCard, 'id'>): string {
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
	id: string
): Promise<string> {
	const base = buildBaseSlug(kind, artist, title, id);
	if (!(await slugExists(base))) return base;

	if (kind === 'album') {
		const withAlbum = `${base}-album`;
		if (!(await slugExists(withAlbum))) return withAlbum;
	} else if (kind === 'track') {
		const withTrack = `${base}-track`;
		if (!(await slugExists(withTrack))) return withTrack;
	}

	for (let n = 2; n <= 20; n++) {
		const cand = `${base}-${n}`;
		if (!(await slugExists(cand))) return cand;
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

export function computeDedupKey(input: SharePayloadInput): string {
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
		const trackSig = input.tracks
			.slice(0, 100)
			.map((t) => `${normalizeText(t.artist)}:${normalizeText(t.title)}`)
			.join('|');
		// Include tracklist signature so re-sharing a modified synced playlist creates a fresh snapshot.
		const raw = primaryLink
			? `playlist:url:${primaryLink}:${input.tracks.length}:${trackSig}`
			: `playlist:meta:${normalizeText(input.title)}:${normalizeText(input.artist)}:${input.tracks.length}:${trackSig}`;
		return createHash('sha256').update(raw).digest('hex').slice(0, 32);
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

function isCardIncomplete(card: ShareCard): boolean {
	if (card.cover_url && card.seed_argb === BASELINE_SEED_ARGB) return true;
	if (card.kind === 'playlist') return false;
	return !card.cover_url || !card.links.spotify || !card.links.youtube_music || !card.links.apple_music || !card.links.yandex_music;
}

function scheduleBackgroundEnrichment(cardId: string, input: SharePayloadInput): Promise<void> {
	const existing = inflightEnrichments.get(cardId);
	if (existing) return existing;

	const task = (async () => {
		try {
			const resolved = await resolveCardMetadata(input);
			const coverUrl = resolved.cover_url || input.cover_url;
			const seedArgb = coverUrl ? await extractSeedFromCoverUrl(coverUrl) : BASELINE_SEED_ARGB;
			await enrichCardAtomic(cardId, {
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

export async function repairCardSeedIfNeeded(card: ShareCard): Promise<ShareCard> {
	if (!card.cover_url || card.seed_argb !== BASELINE_SEED_ARGB) return card;
	const seedArgb = await extractSeedFromCoverUrl(card.cover_url);
	if (seedArgb === BASELINE_SEED_ARGB) return card;
	const updated = await enrichCardAtomic(card.id, {
		seedArgbIfBaseline: seedArgb,
		baselineSeedArgb: BASELINE_SEED_ARGB
	});
	return updated ?? { ...card, seed_argb: seedArgb };
}

export async function createOrGetShareCard(
	input: SharePayloadInput,
	opts?: { trusted?: boolean; awaitEnrichment?: boolean }
): Promise<{ card: ShareCard; cached: boolean }> {
	const dedupKey = computeDedupKey(input);
	const found = await findCardByDedupKey(dedupKey);
	if (found) {
		let card = found.card;
		const trusted = Boolean(opts?.trusted);

		// Only merge caller-provided links when the request is authenticated; never let anonymous
		// callers inject arbitrary links into an existing shared card.
		if (trusted) {
			const updated = await enrichCardAtomic(card.id, {
				links: input.links,
				tracksIfEmpty: input.tracks,
				coverUrlIfMissing: !card.cover_url ? input.cover_url : undefined
			});
			if (updated) card = updated;
		}

		// Retry upstream enrichment for incomplete cards after cooldown in the background so
		// POST /api/share responds immediately while missing platforms/colors backfill seamlessly.
		if (isCardIncomplete(card) && Date.now() - found.resolvedAt >= REENRICH_COOLDOWN_MS) {
			const p = scheduleBackgroundEnrichment(card.id, {
				kind: card.kind,
				title: card.title,
				artist: card.artist,
				album: card.album,
				duration_ms: card.duration_ms,
				isrc: card.isrc,
				cover_url: card.cover_url,
				links: card.links,
				tracks: card.tracks
			});
			if (opts?.awaitEnrichment) {
				await p;
				card = (await findCardById(card.id)) ?? card;
			}
		}

		return { card, cached: true };
	}

	const canRespondImmediately = !opts?.awaitEnrichment && Boolean(input.title.trim());

	let title = input.title.trim();
	let artist = input.artist.trim();
	let album = input.album;
	let duration_ms = input.duration_ms;
	let isrc = input.isrc;
	let cover_url = input.cover_url;
	let links = input.links;
	let tracks = input.tracks;
	let seedArgb = BASELINE_SEED_ARGB;

	if (!canRespondImmediately) {
		const resolved = await resolveCardMetadata(input);
		title = resolved.title;
		artist = resolved.artist;
		album = resolved.album;
		duration_ms = resolved.duration_ms;
		isrc = resolved.isrc;
		cover_url = resolved.cover_url;
		links = resolved.links;
		tracks = resolved.tracks;
		seedArgb = await extractSeedFromCoverUrl(cover_url);

		const raceExisting = await findCardByDedupKey(dedupKey);
		if (raceExisting) {
			return { card: raceExisting.card, cached: true };
		}
	}

	let id = generateId(8);
	for (let attempt = 0; attempt < 5; attempt++) {
		if (!(await findCardById(id))) break;
		id = generateId(9);
	}

	const slug = await allocateUniqueSlug(input.kind, artist, title, id);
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
		saved = await insertCard(baseCard, dedupKey, { resolved: !canRespondImmediately });
	} catch {
		const raced = await findCardByDedupKey(dedupKey);
		if (raced) return { card: raced.card, cached: true };
		const uniqueSlug = `${slug}-${id.toLowerCase()}`;
		saved = await insertCard({ ...baseCard, slug: uniqueSlug }, dedupKey, { resolved: !canRespondImmediately });
	}

	if (canRespondImmediately) {
		scheduleBackgroundEnrichment(saved.id, input);
	}

	return { card: saved, cached: false };
}

export async function resolveChildTrackCard(
	parentId: string,
	trackIndex: number
): Promise<{ child: ShareCard; parent: ShareCard } | null> {
	const parent = await findCardById(parentId);
	if (!parent || parent.kind === 'track') return null;
	const item = parent.tracks.find((t) => t.index === trackIndex);
	if (!item) return null;

	if (item.card_id) {
		const existingChild = await findCardById(item.card_id);
		if (existingChild) return { child: existingChild, parent };
	}

	const input: SharePayloadInput = {
		kind: 'track',
		title: item.title,
		artist: item.artist || parent.artist,
		album: parent.kind === 'album' ? parent.title : null,
		duration_ms: item.duration_ms ?? null,
		isrc: item.isrc ?? null,
		cover_url: parent.kind === 'album' ? parent.cover_url : null,
		links: item.links ?? {},
		tracks: []
	};

	const { card: child } = await createOrGetShareCard(input, { trusted: true, awaitEnrichment: true });

	let finalChild = child;
	if (!child.cover_url && parent.kind === 'album' && parent.cover_url) {
		const seed = parent.seed_argb || BASELINE_SEED_ARGB;
		const updated = await enrichCardAtomic(child.id, {
			coverUrlIfMissing: parent.cover_url,
			seedArgbIfBaseline: seed,
			baselineSeedArgb: BASELINE_SEED_ARGB
		});
		if (updated) finalChild = updated;
	}

	await linkChildTrackCard(parent.id, trackIndex, finalChild.id);
	return { child: finalChild, parent };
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
	countView: boolean
): Promise<CardPageData> {
	if (countView) recordView(card.id);

	let parent: ParentBreadcrumb | null = null;
	if (fromParam) {
		let pCard: ShareCard | null = null;
		const shortMatch = /^(a|p)\/([a-zA-Z0-9_-]{6,20})$/.exec(fromParam);
		if (shortMatch) {
			pCard = await findCardById(shortMatch[2]);
		} else if (validatePrettySlug(fromParam.toLowerCase())) {
			pCard = await findCardBySlug(fromParam.toLowerCase());
		}
		if (pCard && (pCard.kind === 'album' || pCard.kind === 'playlist')) {
			parent = {
				id: pCard.id,
				kind: pCard.kind,
				title: pCard.title,
				href: `/${pCard.slug}`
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
