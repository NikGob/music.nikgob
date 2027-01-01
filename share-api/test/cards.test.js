import assert from 'node:assert/strict';
import { afterEach, describe, it } from 'node:test';
import {
	awaitPendingEnrichment,
	buildCardPageData,
	cardCanonicalUrl,
	cardShortUrl,
	computeDedupKey,
	getPublicOrigin,
	normalizeUrlForDedup,
	repairCardSeedIfNeeded,
	resetSeedRepairThrottle
} from '../dist/cards.js';
import { BASELINE_SEED_ARGB } from '../dist/theme.js';

afterEach(() => {
	delete process.env.PUBLIC_ORIGIN;
});

function payload(overrides = {}) {
	return {
		kind: 'track',
		title: 'One More Time',
		artist: 'Daft Punk',
		album: null,
		duration_ms: 320_000,
		isrc: null,
		cover_url: null,
		links: {},
		tracks: [],
		...overrides
	};
}

function card(overrides = {}) {
	return {
		id: 'AbC123xy',
		slug: 'daft-punk/one-more-time',
		kind: 'track',
		title: 'One More Time',
		artist: 'Daft Punk',
		album: 'Discovery',
		duration_ms: 320_000,
		isrc: null,
		cover_url: null,
		seed_argb: BASELINE_SEED_ARGB,
		links: {},
		tracks: [],
		created_at: 0,
		...overrides
	};
}

describe('getPublicOrigin', () => {
	it('defaults to the production origin', () => {
		delete process.env.PUBLIC_ORIGIN;
		assert.equal(getPublicOrigin(), 'https://music.nikgob.com');
	});

	it('trims trailing slashes from the configured origin', () => {
		process.env.PUBLIC_ORIGIN = 'https://stage.nikgob.test///';
		assert.equal(getPublicOrigin(), 'https://stage.nikgob.test');
	});
});

describe('card urls', () => {
	it('builds the canonical and short urls from the public origin', () => {
		delete process.env.PUBLIC_ORIGIN;
		assert.equal(cardCanonicalUrl({ slug: 'daft-punk/one-more-time' }), 'https://music.nikgob.com/daft-punk/one-more-time');
		assert.equal(cardShortUrl({ id: 'AbC123xy' }), 'https://music.nikgob.com/s/AbC123xy');
	});
});

describe('normalizeUrlForDedup', () => {
	it('drops tracking parameters and trailing slashes', () => {
		assert.equal(
			normalizeUrlForDedup('https://open.spotify.com/track/4uLU6hMCjMI75M1A2tKUQC/?si=abc123'),
			'https://open.spotify.com/track/4uLU6hMCjMI75M1A2tKUQC'
		);
		assert.equal(
			normalizeUrlForDedup('https://music.youtube.com/watch?v=dQw4w9WgXcQ&feature=share'),
			'https://music.youtube.com/watch?v=dQw4w9WgXcQ'
		);
	});

	it('lowercases the host but keeps the case sensitive path', () => {
		assert.equal(normalizeUrlForDedup('https://OPEN.Spotify.com/track/AbCdEf'), 'https://open.spotify.com/track/AbCdEf');
	});

	it('sorts the remaining query parameters', () => {
		assert.equal(normalizeUrlForDedup('https://example.com/a?b=2&a=1'), 'https://example.com/a?a=1&b=2');
	});

	it('returns trimmed input that is not a url', () => {
		assert.equal(normalizeUrlForDedup('  not a url  '), 'not a url');
	});
});

describe('computeDedupKey', () => {
	it('is stable for identical payloads', () => {
		const first = computeDedupKey(payload());
		assert.equal(first, computeDedupKey(payload()));
		assert.match(first, /^[0-9a-f]{32}$/);
	});

	it('ignores tracking parameters on the primary link', () => {
		const clean = computeDedupKey(payload({ links: { spotify: 'https://open.spotify.com/track/4uLU6hMCjMI75M1A2tKUQC' } }));
		const tracked = computeDedupKey(
			payload({ links: { spotify: 'https://open.spotify.com/track/4uLU6hMCjMI75M1A2tKUQC?si=xyz' } })
		);
		assert.equal(clean, tracked);
	});

	it('separates kinds that share a link', () => {
		const links = { spotify: 'https://open.spotify.com/album/4uLU6hMCjMI75M1A2tKUQC' };
		assert.notEqual(computeDedupKey(payload({ kind: 'track', links })), computeDedupKey(payload({ kind: 'album', links })));
	});

	it('uses the isrc when no link is present', () => {
		const upper = computeDedupKey(payload({ isrc: 'USRC17607839' }));
		assert.equal(upper, computeDedupKey(payload({ isrc: 'usrc17607839' })));
		assert.notEqual(upper, computeDedupKey(payload({ isrc: 'GBAYE0601498' })));
	});

	it('rounds the duration into two second buckets in the metadata fallback', () => {
		assert.equal(computeDedupKey(payload({ duration_ms: 1000 })), computeDedupKey(payload({ duration_ms: 1500 })));
		assert.notEqual(computeDedupKey(payload({ duration_ms: 1000 })), computeDedupKey(payload({ duration_ms: 5000 })));
	});

	it('includes the full tracklist (up to 200 tracks), links, and ISRC in playlist dedup keys', () => {
		const one = [{ index: 1, title: 'One More Time', artist: 'Daft Punk', card_id: null }];
		const two = [{ index: 1, title: 'Aerodynamic', artist: 'Daft Punk', card_id: null }];
		const first = computeDedupKey(payload({ kind: 'playlist', tracks: one }));
		assert.notEqual(first, computeDedupKey(payload({ kind: 'playlist', tracks: two })));
		assert.equal(
			first,
			computeDedupKey(payload({ kind: 'playlist', tracks: [{ index: 1, title: 'One More Time', artist: 'Daft Punk', card_id: null }] }))
		);

		// Mutating track #150 (past index 100) must produce a different dedup key.
		const make180 = (overrideIdx, patch) =>
			Array.from({ length: 180 }, (_, i) => ({
				index: i + 1,
				title: `Song ${i + 1}`,
				artist: 'Artist',
				isrc: null,
				links: undefined,
				card_id: null,
				...(i === overrideIdx ? patch : {})
			}));
		const base180 = computeDedupKey(payload({ kind: 'playlist', tracks: make180(-1, {}) }));
		assert.notEqual(
			base180,
			computeDedupKey(payload({ kind: 'playlist', tracks: make180(149, { title: 'Different Tail Song' }) }))
		);
		assert.notEqual(
			base180,
			computeDedupKey(payload({ kind: 'playlist', tracks: make180(149, { isrc: 'USRC17607839' }) }))
		);
		const withCleanLink = computeDedupKey(
			payload({
				kind: 'playlist',
				tracks: make180(149, { links: { spotify: 'https://open.spotify.com/track/4uLU6hMCjMI75M1A2tKUQC' } })
			})
		);
		const withTrackedLink = computeDedupKey(
			payload({
				kind: 'playlist',
				tracks: make180(149, { links: { spotify: 'https://open.spotify.com/track/4uLU6hMCjMI75M1A2tKUQC?si=abc' } })
			})
		);
		assert.notEqual(base180, withCleanLink);
		assert.equal(withCleanLink, withTrackedLink);
	});
});

describe('buildCardPageData', () => {
	it('builds urls, theme and description for a track', async () => {
		delete process.env.PUBLIC_ORIGIN;
		const data = await buildCardPageData(
			card({
				links: {
					spotify: 'https://open.spotify.com/track/4uLU6hMCjMI75M1A2tKUQC',
					youtube_music: 'https://music.youtube.com/watch?v=dQw4w9WgXcQ'
				}
			}),
			null,
			false
		);
		assert.equal(data.canonicalUrl, 'https://music.nikgob.com/daft-punk/one-more-time');
		assert.equal(data.openAppUrl, `nikgob://open?url=${encodeURIComponent('https://music.nikgob.com/s/AbC123xy')}`);
		assert.equal(data.parent, null);
		assert.equal(data.theme.seedHex, '#6750a4');
		assert.equal(data.ogDescription, 'Трек · Discovery — слушать в music.nikgob, Spotify, YT Music');
	});

	it('labels albums and playlists with their track counts', async () => {
		const tracks = [
			{ index: 1, title: 'One More Time', artist: 'Daft Punk', card_id: null },
			{ index: 2, title: 'Aerodynamic', artist: 'Daft Punk', card_id: null },
			{ index: 3, title: 'Digital Love', artist: 'Daft Punk', card_id: null }
		];
		const album = await buildCardPageData(card({ kind: 'album', album: null, tracks }), null, false);
		assert.equal(album.ogDescription, 'Альбом · 3 треков — слушать в music.nikgob');

		const playlist = await buildCardPageData(card({ kind: 'playlist', album: null, tracks: [] }), null, false);
		assert.equal(playlist.ogDescription, 'Плейлист — слушать в music.nikgob');
	});

	it('ignores a from parameter that is not a card reference', async () => {
		assert.equal((await buildCardPageData(card(), 'not a card', false)).parent, null);
		assert.equal((await buildCardPageData(card(), 't/AbC123xy', false)).parent, null);
		assert.equal((await buildCardPageData(card(), 'a/abc', false)).parent, null);
	});
});

describe('awaitPendingEnrichment', () => {
	it('reports no pending work for an unknown card', async () => {
		assert.equal(await awaitPendingEnrichment('missing1'), false);
	});
});

describe('repairCardSeedIfNeeded', () => {
	it('leaves cards without a cover untouched', async () => {
		const input = card({ cover_url: null });
		assert.equal(await repairCardSeedIfNeeded(input), input);
	});

	it('leaves cards that already have a colour seed untouched', async () => {
		const input = card({ cover_url: 'https://cdn.example.com/cover.jpg', seed_argb: 0xff1db954 });
		assert.equal(await repairCardSeedIfNeeded(input), input);
	});

	it('deduplicates concurrent in-flight seed repairs for the same card id', async () => {
		resetSeedRepairThrottle();
		const input = card({ id: 'dedup001', cover_url: 'https://i.scdn.co/image/cover.jpg', seed_argb: BASELINE_SEED_ARGB });
		let extractCalls = 0;
		let enrichCalls = 0;
		let release;
		const gate = new Promise((resolve) => {
			release = resolve;
		});
		const deps = {
			extractSeedFromCoverUrl: async () => {
				extractCalls++;
				await gate;
				return 0xff1db954;
			},
			enrichCardAtomic: async (_id, patch) => {
				enrichCalls++;
				return { ...input, seed_argb: patch.seedArgbIfBaseline };
			}
		};

		const pending = Array.from({ length: 5 }, () => repairCardSeedIfNeeded(input, deps));
		release();
		const results = await Promise.all(pending);

		assert.equal(extractCalls, 1);
		assert.equal(enrichCalls, 1);
		for (const res of results) {
			assert.equal(res.seed_argb, 0xff1db954);
		}
	});

	it('enforces a failure cooldown before retrying failed seed repairs', async () => {
		resetSeedRepairThrottle();
		const input = card({ id: 'fail0001', cover_url: 'https://i.scdn.co/image/broken.jpg', seed_argb: BASELINE_SEED_ARGB });
		let extractCalls = 0;
		let failMode = true;
		const deps = {
			extractSeedFromCoverUrl: async () => {
				extractCalls++;
				return failMode ? BASELINE_SEED_ARGB : 0xff22aa55;
			},
			enrichCardAtomic: async (_id, patch) => ({ ...input, seed_argb: patch.seedArgbIfBaseline })
		};

		const t0 = 1_700_000_000_000;
		assert.equal((await repairCardSeedIfNeeded(input, deps, t0)).seed_argb, BASELINE_SEED_ARGB);
		assert.equal(extractCalls, 1);

		// Repeated calls within 15-minute cooldown must not re-fetch.
		assert.equal((await repairCardSeedIfNeeded(input, deps, t0 + 60_000)).seed_argb, BASELINE_SEED_ARGB);
		assert.equal((await repairCardSeedIfNeeded(input, deps, t0 + 14 * 60_000)).seed_argb, BASELINE_SEED_ARGB);
		assert.equal(extractCalls, 1);

		// Once cooldown elapses, repair retries and succeeds.
		failMode = false;
		const repaired = await repairCardSeedIfNeeded(input, deps, t0 + 15 * 60_000 + 1);
		assert.equal(repaired.seed_argb, 0xff22aa55);
		assert.equal(extractCalls, 2);
	});
});
