import assert from 'node:assert/strict';
import { EventEmitter } from 'node:events';
import { createServer, request as httpRequest } from 'node:http';
import { beforeEach, describe, it } from 'node:test';
import { resetPlaylistViewThrottle } from '../dist/cards.js';
import { resolveCardMetadata } from '../dist/resolver.js';
import { clientIp, createApiHandler, readBody } from '../dist/server.js';
import { PLAYLIST_TTL_MS } from '../dist/db.js';
import { PowReplayGuard, solvePow } from '../dist/pow.js';
import { SlidingWindowLimiter } from '../dist/ratelimit.js';
import { BASELINE_SEED_ARGB } from '../dist/theme.js';

function createInMemoryEnv(overrides = {}) {
	const cards = new Map();
	const cardsBySlug = new Map();
	const cardsByDedup = new Map();
	const playlists = new Map();
	const playlistsByDedup = new Map();
	let resolveCalls = 0;
	let coverFetchCalls = 0;
	let playlistViewRefreshes = 0;

	const deps = {
		findCardById: async (id) => cards.get(id) ?? null,
		findCardBySlug: async (slug) => cardsBySlug.get(slug.toLowerCase()) ?? null,
		findCardByDedupKey: async (key) => {
			const c = cardsByDedup.get(key);
			return c ? { card: c, resolvedAt: Date.now() } : null;
		},
		slugExists: async (slug) => cardsBySlug.has(slug.toLowerCase()),
		insertCard: async (card, dedupKey) => {
			const saved = { ...card, slug: card.slug.toLowerCase(), created_at: Date.now() };
			cards.set(saved.id, saved);
			cardsBySlug.set(saved.slug, saved);
			cardsByDedup.set(dedupKey, saved);
			return saved;
		},
		enrichCardAtomic: async (id) => cards.get(id) ?? null,
		linkChildTrackCard: async (parentId, trackIndex, childId) => {
			const parent = cards.get(parentId);
			if (!parent) return;
			const tr = parent.tracks.find((t) => t.index === trackIndex);
			if (tr) tr.card_id = childId;
		},
		recordView: () => {},
		findPlaylistById: async (id) => {
			const pl = playlists.get(id);
			if (!pl || (pl.expires_at && pl.expires_at <= Date.now())) return null;
			return pl;
		},
		findPlaylistByDedupKey: async (key) => {
			const pl = playlistsByDedup.get(key);
			if (!pl || (pl.expires_at && pl.expires_at <= Date.now())) return null;
			return pl;
		},
		deleteExpiredPlaylistByDedupKey: async (key) => {
			const pl = playlistsByDedup.get(key);
			if (pl && pl.expires_at && pl.expires_at <= Date.now()) {
				playlistsByDedup.delete(key);
				playlists.delete(pl.id);
			}
		},
		insertSharedPlaylist: async (card, dedupKey) => {
			const existing = playlistsByDedup.get(dedupKey);
			if (existing) {
				const err = new Error('E11000 duplicate key error collection: shared_playlists index: idx_playlist_dedup_key');
				err.code = 11000;
				throw err;
			}
			const now = Date.now();
			const saved = {
				...card,
				slug: `p/${card.id}`,
				kind: 'playlist',
				ephemeral: true,
				created_at: now,
				expires_at: now + PLAYLIST_TTL_MS
			};
			playlists.set(saved.id, saved);
			playlistsByDedup.set(dedupKey, saved);
			return saved;
		},
		recordPlaylistView: (id) => {
			const pl = playlists.get(id);
			if (pl) {
				playlistViewRefreshes++;
				pl.expires_at = Date.now() + PLAYLIST_TTL_MS + 1000;
			}
		},
		resolveCardMetadata: async (input, opts) => {
			resolveCalls++;
			if (overrides.resolveCardMetadata) return overrides.resolveCardMetadata(input, opts);
			return {
				title: input.title || 'Unknown',
				artist: input.artist || '',
				album: input.album,
				duration_ms: input.duration_ms,
				isrc: input.isrc,
				cover_url: input.cover_url,
				links: input.links,
				tracks: input.tracks
			};
		},
		extractSeedFromCoverUrl: async (url, opts) => {
			coverFetchCalls++;
			if (overrides.extractSeedFromCoverUrl) return overrides.extractSeedFromCoverUrl(url, opts);
			return BASELINE_SEED_ARGB;
		}
	};

	const handler = createApiHandler({
		deps,
		pingDb: async () => {},
		shareBurstLimiter: new SlidingWindowLimiter(50, 60_000),
		shareCreateLimiter: new SlidingWindowLimiter(100, 60_000),
		trackResolveLimiter: new SlidingWindowLimiter(50, 60_000),
		playlistBurstLimiter: overrides.playlistBurstLimiter ?? new SlidingWindowLimiter(3, 60_000),
		playlistHourlyLimiter: overrides.playlistHourlyLimiter ?? new SlidingWindowLimiter(10, 3600_000),
		playlistGlobalDailyLimiter: overrides.playlistGlobalDailyLimiter ?? new SlidingWindowLimiter(50, 86400_000),
		powReplayGuard: overrides.powReplayGuard ?? new PowReplayGuard(),
		powBits: overrides.powBits ?? 10
	});

	return {
		cards,
		cardsBySlug,
		playlists,
		playlistsByDedup,
		getResolveCalls: () => resolveCalls,
		getCoverFetchCalls: () => coverFetchCalls,
		getPlaylistViewRefreshes: () => playlistViewRefreshes,
		handler
	};
}

async function withServer(handler, fn) {
	const server = createServer((req, res) => {
		handler(req, res).catch((err) => {
			res.writeHead(500);
			res.end(String(err));
		});
	});
	await new Promise((resolve) => server.listen(0, '127.0.0.1', resolve));
	const addr = server.address();
	const base = `http://127.0.0.1:${addr.port}`;
	try {
		await fn(base);
	} finally {
		await new Promise((resolve) => server.close(resolve));
	}
}

describe('Anti-DDoS catalog vs playlist separation (HTTP integration)', () => {
	it('Tier 1 rejects unverified garbage tracks/albums without polluting cards or slugs', async () => {
		const env = createInMemoryEnv();
		await withServer(env.handler, async (base) => {
			const res = await fetch(`${base}/api/share`, {
				method: 'POST',
				headers: { 'Content-Type': 'application/json' },
				body: JSON.stringify({
					kind: 'track',
					title: 'Fake Spam Song 999',
					artist: 'Spam Bot'
				})
			});
			assert.equal(res.status, 422);
			assert.equal(env.cards.size, 0);
			assert.equal(env.cardsBySlug.size, 0);
		});
	});

	it('Tier 1 rejects playlist payloads on /api/share', async () => {
		const env = createInMemoryEnv();
		await withServer(env.handler, async (base) => {
			const res = await fetch(`${base}/api/share`, {
				method: 'POST',
				headers: { 'Content-Type': 'application/json' },
				body: JSON.stringify({
					kind: 'playlist',
					title: 'My Custom Mix',
					tracks: [{ title: 'Song 1', artist: 'Artist 1' }]
				})
			});
			assert.equal(res.status, 400);
			assert.equal(env.cards.size, 0);
		});
	});

	it('Tier 1 persists verified catalog tracks with pretty /<artist>/<slug>', async () => {
		const env = createInMemoryEnv();
		await withServer(env.handler, async (base) => {
			const res = await fetch(`${base}/api/share`, {
				method: 'POST',
				headers: { 'Content-Type': 'application/json' },
				body: JSON.stringify({
					kind: 'track',
					title: 'One More Time',
					artist: 'Daft Punk',
					links: { spotify: 'https://open.spotify.com/track/0DiWol3AO6WpXZgp0goxAV' }
				})
			});
			assert.equal(res.status, 201);
			const json = await res.json();
			assert.equal(json.slug, 'daft-punk/one-more-time');
			assert.equal(env.cards.size, 1);
			assert.equal(env.playlists.size, 0);
		});
	});

	it('Tier 2 requires valid non-replayed X-Share-PoW and enforces 48 KB body cap', async () => {
		const env = createInMemoryEnv({
			powBits: 10,
			playlistBurstLimiter: new SlidingWindowLimiter(10, 60_000)
		});
		await withServer(env.handler, async (base) => {
			const payloadStr = JSON.stringify({
				kind: 'playlist',
				title: 'Late Night Drive',
				cover_url: 'https://evil.example.com/ssrf.jpg',
				tracks: [{ title: 'Nightcall', artist: 'Kavinsky' }]
			});

			// Missing PoW -> 403
			const noPow = await fetch(`${base}/api/playlist-share`, {
				method: 'POST',
				headers: { 'Content-Type': 'application/json' },
				body: payloadStr
			});
			assert.equal(noPow.status, 403);
			assert.equal(env.playlists.size, 0);

			// Oversized (> 48 KB) -> 413
			const huge = JSON.stringify({
				kind: 'playlist',
				title: 'Huge',
				tracks: [{ title: 'x'.repeat(50 * 1024), artist: 'A' }]
			});
			const tooBig = await fetch(`${base}/api/playlist-share`, {
				method: 'POST',
				headers: { 'Content-Type': 'application/json', 'X-Share-PoW': solvePow(huge, 10) },
				body: huge
			});
			assert.equal(tooBig.status, 413);

			// Valid PoW -> 201 in isolated `shared_playlists` (NEVER `cards`), `/p/<id>`, non-CDN cover stripped!
			const pow = solvePow(payloadStr, 10);
			const ok = await fetch(`${base}/api/playlist-share`, {
				method: 'POST',
				headers: { 'Content-Type': 'application/json', 'X-Share-PoW': pow },
				body: payloadStr
			});
			assert.equal(ok.status, 201);
			const created = await ok.json();
			assert.match(created.url, /\/p\/[a-zA-Z0-9]{10}$/);
			assert.equal(created.ephemeral, true);
			assert.ok(created.expires_at > Date.now() + 50 * 24 * 3600 * 1000);
			assert.equal(created.cover_url, null, 'non-CDN cover URL must be dropped');
			assert.equal(env.cards.size, 0, 'custom playlist must NEVER enter catalog cards collection');
			assert.equal(env.cardsBySlug.size, 0, 'custom playlist must NEVER steal global /playlist/<slug>');
			assert.equal(env.playlists.size, 1);
			assert.equal(env.getResolveCalls(), 0, 'custom playlist must NEVER trigger upstream scraping');
			assert.equal(env.getCoverFetchCalls(), 0, 'non-CDN cover must NEVER be fetched');

			// Replaying the exact same PoW header -> 403
			const replay = await fetch(`${base}/api/playlist-share`, {
				method: 'POST',
				headers: { 'Content-Type': 'application/json', 'X-Share-PoW': pow },
				body: payloadStr
			});
			assert.equal(replay.status, 403);

			// Viewing refreshes TTL and works on both /api/playlist/:id and /api/card/:id
			const viewRes = await fetch(`${base}/api/playlist/${created.id}?view=1`);
			assert.equal(viewRes.status, 200);
			assert.equal(env.getPlaylistViewRefreshes(), 1);

			const cardFallbackRes = await fetch(`${base}/api/card/${created.id}?fast=1`);
			assert.equal(cardFallbackRes.status, 200);
			const cardFallback = await cardFallbackRes.json();
			assert.equal(cardFallback.id, created.id);
			assert.equal(cardFallback.ephemeral, true);
		});
	});

	it('leaves receipts and the daily cap untouched for malformed JSON and invalid playlists with valid proofs', async () => {
		const guard = new PowReplayGuard();
		const daily = new SlidingWindowLimiter(4, 60_000);
		const env = createInMemoryEnv({ powBits: 6, powReplayGuard: guard, playlistGlobalDailyLimiter: daily });
		await withServer(env.handler, async (base) => {
			for (const body of ['{"kind":', '{"kind":"playlist","tracks":[]}']) {
				const response = await fetch(base + '/api/playlist-share', {
					method: 'POST', headers: { 'X-Share-PoW': solvePow(body, 6) }, body
				});
				assert.equal(response.status, 400);
				assert.equal(guard.size, 0);
				assert.equal(daily.utilization('global'), 0);
				assert.equal(env.playlists.size, 0);
			}
		});
	});

	it('reports adaptive bits and refuses full daily or replay capacity without charging the other limit', async () => {
		const guard = new PowReplayGuard(4);
		const daily = new SlidingWindowLimiter(4, 60_000);
		const env = createInMemoryEnv({
			powBits: 4, powReplayGuard: guard, playlistGlobalDailyLimiter: daily,
			playlistBurstLimiter: new SlidingWindowLimiter(10, 60_000)
		});
		await withServer(env.handler, async (base) => {
			const body = JSON.stringify({ kind: 'playlist', title: 'Mix', tracks: [{ title: 'Song', artist: 'Artist' }] });
			const send = (bits) => fetch(base + '/api/playlist-share', {
				method: 'POST', body, headers: { 'X-Share-PoW': solvePow(body, bits) }
			});
			const challenge = async (required) => {
				const response = await send(4);
				assert.equal(response.status, 403);
				const result = await response.json();
				assert.equal(result.reason, 'insufficient_bits');
				assert.equal(result.pow_bits, required);
			};
			guard.tryRecord('one');
			await challenge(6);
			daily.check('global');
			daily.check('global');
			await challenge(8);
			for (const key of ['two', 'three', 'four']) guard.tryRecord(key);
			await challenge(10);
			const full = await send(10);
			assert.equal(full.status, 503);
			assert.equal(full.headers.get('retry-after'), '60');
			assert.equal(daily.utilization('global'), 0.5);
			guard.clear();
			daily.check('global');
			daily.check('global');
			const capped = await send(10);
			assert.equal(capped.status, 429);
			assert.ok(Number(capped.headers.get('retry-after')) > 0);
			assert.equal(guard.size, 0);
			assert.equal(env.playlists.size, 0);
		});
	});

	it('enforces IPv6 /64 subnet rate limiting and global daily cap on /api/playlist-share', async () => {
		const env = createInMemoryEnv({
			powBits: 8,
			playlistBurstLimiter: new SlidingWindowLimiter(2, 60_000),
			playlistGlobalDailyLimiter: new SlidingWindowLimiter(3, 86400_000)
		});
		await withServer(env.handler, async (base) => {
			const sendFromIp = async (ip, idx, bits) => {
				const body = JSON.stringify({
					kind: 'playlist',
					title: `Mix ${idx}`,
					tracks: [{ title: `Track ${idx}`, artist: 'Artist' }]
				});
				return await fetch(`${base}/api/playlist-share`, {
					method: 'POST',
					headers: {
						'Content-Type': 'application/json',
						'X-Forwarded-For': ip,
						'X-Share-PoW': solvePow(body, bits)
					},
					body
				});
			};

			// Same IPv6 /64 rotating interface IDs -> 3rd request blocked by burst limit (2)!
			assert.equal((await sendFromIp('2001:db8:aaaa:bbbb::1', 1, 8)).status, 201);
			assert.equal((await sendFromIp('2001:db8:aaaa:bbbb:1111:2222:3333:4444', 2, 10)).status, 201);
			assert.equal((await sendFromIp('2001:db8:aaaa:bbbb:ffff::9999', 3, 12)).status, 429);

			// Different IPv4 succeeds (3rd global daily creation)
			assert.equal((await sendFromIp('198.51.100.10', 4, 12)).status, 201);
			// Another different IPv4 hits global daily cap (3)!
			assert.equal((await sendFromIp('198.51.100.11', 5, 14)).status, 429);
		});
	});

	it('kills child-track DB write & scraping amplification on custom playlists', async () => {
		const env = createInMemoryEnv({ powBits: 8 });
		await withServer(env.handler, async (base) => {
			// Seed 1 existing real catalog track card
			const seedRes = await fetch(`${base}/api/share`, {
				method: 'POST',
				headers: { 'Content-Type': 'application/json' },
				body: JSON.stringify({
					kind: 'track',
					title: 'Known Track',
					artist: 'Known Artist',
					links: { spotify: 'https://open.spotify.com/track/4cOdK2wGLETKBW3PvgPWqT' }
				})
			});
			assert.equal(seedRes.status, 201);
			assert.equal(env.cards.size, 1);

			// Create isolated custom playlist with:
			// #1 track with known Spotify link NOT in `cards`
			// #2 track with NO links (fake/arbitrary local track)
			// #3 track whose Spotify link IS already in `cards`
			const plBody = JSON.stringify({
				kind: 'playlist',
				title: 'User Mix',
				cover_url: 'https://i.scdn.co/image/ab67616d0000b273',
				tracks: [
					{
						title: 'External Only',
						artist: 'Someone',
						links: { spotify: 'https://open.spotify.com/track/0DiWol3AO6WpXZgp0goxAV' }
					},
					{
						title: 'Made Up Unlinked Song',
						artist: 'Nobody'
					},
					{
						title: 'Known Track',
						artist: 'Known Artist',
						links: { spotify: 'https://open.spotify.com/track/4cOdK2wGLETKBW3PvgPWqT' }
					}
				]
			});
			const plRes = await fetch(`${base}/api/playlist-share`, {
				method: 'POST',
				headers: { 'Content-Type': 'application/json', 'X-Share-PoW': solvePow(plBody, 8) },
				body: plBody
			});
			assert.equal(plRes.status, 201);
			const pl = await plRes.json();
			assert.equal(pl.cover_url, 'https://i.scdn.co/image/ab67616d0000b273');

			const resolvesBefore = env.getResolveCalls();

			// #1: Returns external link directly — ZERO writes to `cards`, ZERO scraping!
			const t1 = await fetch(`${base}/api/card/${pl.id}/track/1`, { method: 'POST' });
			assert.equal(t1.status, 200);
			const t1Json = await t1.json();
			assert.equal(t1Json.mode, 'external');
			assert.equal(t1Json.externalUrl, 'https://open.spotify.com/track/0DiWol3AO6WpXZgp0goxAV');
			assert.equal(env.cards.size, 1);
			assert.equal(env.getResolveCalls(), resolvesBefore);

			// #2: Unlinked fake track -> 404, ZERO writes to `cards`, ZERO scraping!
			const t2 = await fetch(`${base}/api/card/${pl.id}/track/2`, { method: 'POST' });
			assert.equal(t2.status, 404);
			assert.equal(env.cards.size, 1);
			assert.equal(env.getResolveCalls(), resolvesBefore);

			// #3: Read-only match to existing canonical card -> returns card redirect, ZERO writes/scraping!
			const t3 = await fetch(`${base}/api/card/${pl.id}/track/3`, { method: 'POST' });
			assert.equal(t3.status, 200);
			const t3Json = await t3.json();
			assert.equal(t3Json.mode, 'card');
			assert.equal(t3Json.slug, 'known-artist/known-track');
			assert.equal(env.cards.size, 1);
			assert.equal(env.getResolveCalls(), resolvesBefore);
		});
	});

	it('strips untrusted client album tracklists and rejects unverified fake catalog URLs on /api/share', async () => {
		const seenResolveInputs = [];
		const seenCoverOpts = [];
		const env = createInMemoryEnv({
			resolveCardMetadata: async (input) => {
				seenResolveInputs.push(input);
				if (input.links.spotify?.includes('FAKEALBUM')) {
					return {
						title: input.title,
						artist: input.artist,
						album: null,
						duration_ms: null,
						isrc: null,
						cover_url: null,
						links: input.links,
						tracks: [],
						verified: false,
						provider_links: {}
					};
				}
				return {
					title: 'Discovery',
					artist: 'Daft Punk',
					album: null,
					duration_ms: null,
					isrc: null,
					cover_url: 'https://i.scdn.co/image/ab67616d0000b273',
					links: { spotify: 'https://open.spotify.com/album/2noRn2Aes5aoNVsU6iWThc' },
					provider_links: { spotify: 'https://open.spotify.com/album/2noRn2Aes5aoNVsU6iWThc' },
					tracks: [{ index: 1, title: 'One More Time', artist: 'Daft Punk', card_id: null }],
					verified: true,
					cover_from_provider: true
				};
			},
			extractSeedFromCoverUrl: async (url, opts) => {
				seenCoverOpts.push({ url, opts });
				return BASELINE_SEED_ARGB;
			}
		});

		await withServer(env.handler, async (base) => {
			// Fake syntactically valid Spotify album URL with injected playlist tracks -> 422!
			const fakeRes = await fetch(`${base}/api/share`, {
				method: 'POST',
				headers: { 'Content-Type': 'application/json' },
				body: JSON.stringify({
					kind: 'album',
					title: 'Masquerading Playlist',
					artist: 'Attacker',
					cover_url: 'https://evil.example.com/ssrf.jpg',
					links: { spotify: 'https://open.spotify.com/album/FAKEALBUM0000000000000' },
					tracks: [{ title: 'Injected Song', artist: 'Spam' }]
				})
			});
			assert.equal(fakeRes.status, 422);
			assert.equal(env.cards.size, 0);
			assert.deepEqual(seenResolveInputs[0].tracks, [], 'untrusted client tracks must be stripped before resolution');
			assert.equal(seenResolveInputs[0].cover_url, null, 'untrusted non-CDN cover must be stripped before resolution');

			// Real verified album -> uses canonical provider tracks, never client-injected tracks; CDN check stays true!
			const realRes = await fetch(`${base}/api/share`, {
				method: 'POST',
				headers: { 'Content-Type': 'application/json' },
				body: JSON.stringify({
					kind: 'album',
					title: 'Discovery',
					artist: 'Daft Punk',
					links: { spotify: 'https://open.spotify.com/album/2noRn2Aes5aoNVsU6iWThc' },
					tracks: [
						{ title: 'Fake Track 1', artist: 'Attacker' },
						{ title: 'Fake Track 2', artist: 'Attacker' }
					]
				})
			});
			assert.equal(realRes.status, 201);
			const saved = await realRes.json();
			assert.equal(saved.tracks_count, 1);
			const stored = env.cards.get(saved.id);
			assert.equal(stored.tracks[0].title, 'One More Time');
			assert.equal(seenCoverOpts[0].opts.requireAllowedCdn, true);
		});
	});

	it('recovers cleanly from expired playlist dedup_key TTL lag and throttles repeated playlist views', async () => {
		resetPlaylistViewThrottle();
		const env = createInMemoryEnv({
			powBits: 8,
			playlistBurstLimiter: new SlidingWindowLimiter(10, 60_000)
		});
		await withServer(env.handler, async (base) => {
			const body = JSON.stringify({
				kind: 'playlist',
				title: 'Expiring Mix',
				tracks: [{ title: 'Song A', artist: 'Artist A' }]
			});
			const first = await fetch(`${base}/api/playlist-share`, {
				method: 'POST',
				headers: { 'Content-Type': 'application/json', 'X-Share-PoW': solvePow(body, 8) },
				body
			});
			assert.equal(first.status, 201);
			const created1 = await first.json();

			// Repeated public views within cooldown must only trigger 1 DB write!
			assert.equal((await fetch(`${base}/api/playlist/${created1.id}?view=1`)).status, 200);
			assert.equal((await fetch(`${base}/api/playlist/${created1.id}?view=1`)).status, 200);
			assert.equal((await fetch(`${base}/api/playlist/${created1.id}?view=1`)).status, 200);
			assert.equal(env.getPlaylistViewRefreshes(), 1);

			// Simulate TTL expiry while doc still lingers in Mongo unique dedup_key index before TTL monitor sweep.
			const stored = env.playlists.get(created1.id);
			stored.expires_at = Date.now() - 10_000;

			// Viewing expired playlist returns 404 and never revives it.
			assert.equal((await fetch(`${base}/api/playlist/${created1.id}?view=1`)).status, 404);
			assert.equal(env.getPlaylistViewRefreshes(), 1);

			// Re-sharing the exact same playlist with a fresh PoW reclaims the expired doc instead of failing with 500!
			const second = await fetch(`${base}/api/playlist-share`, {
				method: 'POST',
				headers: {
					'Content-Type': 'application/json',
					'X-Share-PoW': solvePow(body, 8, Math.floor(Date.now() / 1000) + 1)
				},
				body
			});
			assert.equal(second.status, 201);
			const created2 = await second.json();
			assert.notEqual(created2.id, created1.id);
		});
	});
});

describe('clientIp trust boundaries', () => {
	const settings = ['TRUST_CLOUDFLARE', 'TRUST_PROXY', 'TRUST_PROXY_HOPS', 'TRUSTED_PROXY_IPS', 'INTERNAL_WEB_TOKEN'];
	const ip = (headers, remoteAddress = '127.0.0.1') => clientIp({ headers, socket: { remoteAddress } });

	beforeEach((t) => {
		for (const key of settings) {
			const previous = process.env[key];
			delete process.env[key];
			t.after(() => {
				if (previous === undefined) delete process.env[key];
				else process.env[key] = previous;
			});
		}
	});

	it('requires explicit Cloudflare trust and a trusted TCP peer', () => {
		const headers = { 'cf-connecting-ip': '2001:db8:aaaa:bbbb::1234' };
		assert.equal(ip(headers), '127.0.0.1');
		for (const value of ['0', 'false', 'yes']) {
			process.env.TRUST_CLOUDFLARE = value;
			assert.equal(ip(headers), '127.0.0.1');
		}
		headers['x-forwarded-for'] = '203.0.113.99';
		assert.equal(ip(headers), '203.0.113.99');
		for (const value of ['1', 'TrUe']) {
			process.env.TRUST_CLOUDFLARE = value;
			assert.equal(ip(headers), '2001:db8:aaaa:bbbb::/64');
			assert.equal(ip(headers, '192.0.2.44'), '192.0.2.44');
		}
		process.env.TRUSTED_PROXY_IPS = '2001:db8::7';
		assert.equal(ip(headers, '2001:db8::8'), '2001:db8:0:0::/64');
		assert.equal(ip(headers, '2001:db8::7'), '2001:db8:aaaa:bbbb::/64');
		process.env.TRUST_PROXY = '1';
		assert.equal(ip(headers, '192.0.2.44'), '2001:db8:aaaa:bbbb::/64');
	});

	it('selects only the configured hop from the right and fails closed on short or malformed chains', () => {
		const forward = (xff) => ip({ 'x-forwarded-for': xff }, '::ffff:127.0.0.1');
		assert.equal(forward('1.2.3.4, 198.51.100.7'), '198.51.100.7');
		assert.equal(forward('1.2.3.4, bad'), '127.0.0.1');
		process.env.TRUST_PROXY_HOPS = '';
		assert.equal(forward(['1.2.3.4', ' 198.51.100.7, ,']), '198.51.100.7');
		process.env.TRUST_PROXY_HOPS = '2';
		assert.equal(forward('1.2.3.4, 198.51.100.7, 10.0.0.5'), '198.51.100.7');
		assert.equal(forward('1.2.3.4'), '127.0.0.1');
		assert.equal(forward('1.2.3.4, ::1%fake, 10.0.0.5'), '127.0.0.1');
		process.env.TRUST_PROXY_HOPS = '999';
		assert.equal(forward('1.2.3.4,198.51.100.7' + ',10.0.0.5'.repeat(31)), '198.51.100.7');
		process.env.TRUST_PROXY_HOPS = '0';
		assert.equal(forward('1.2.3.4, 198.51.100.7'), '127.0.0.1');
	});

	it('accepts only authenticated, valid internal visitor addresses', () => {
		process.env.INTERNAL_WEB_TOKEN = 'internal-test-token';
		const headers = { 'x-client-ip': '::ffff:198.51.100.7', 'x-internal-token': 'wrong' };
		assert.equal(ip(headers, '192.0.2.44'), '192.0.2.44');
		headers['x-internal-token'] = process.env.INTERNAL_WEB_TOKEN;
		assert.equal(ip(headers, '192.0.2.44'), '198.51.100.7');
		headers['x-client-ip'] = 'garbage';
		assert.equal(ip(headers, '192.0.2.44'), '192.0.2.44');
	});
});

describe('Untrusted POST /api/share anti-poisoning & anti-squatting', () => {
	it('prevents untrusted caller with real catalog URL/ISRC + spoofed title/artist/cover from poisoning card or squatting slug', async (t) => {
		const realFetch = globalThis.fetch;
		t.after(() => {
			globalThis.fetch = realFetch;
		});

		const musicLinkHtml = `<script type="application/ld+json">${JSON.stringify({
			'@type': 'MusicRecording',
			name: 'One More Time',
			isrcCode: 'GBDUW0000053',
			byArtist: { name: 'Daft Punk' },
			inAlbum: { name: 'Discovery' },
			image: 'https://i.scdn.co/image/ab67616d0000b273canonical',
			sameAs: [
				'https://open.spotify.com/track/0DiWol3AO6WpXZgp0goxAV',
				'https://www.deezer.com/track/3135553'
			]
		})}</script>`;

		globalThis.fetch = async (url, init) => {
			const href = String(url);
			if (href.startsWith('http://127.0.0.1:')) {
				return await realFetch(url, init);
			}
			if (href.startsWith('https://musiclink.one/resolve')) {
				return new Response(musicLinkHtml, { status: 200, headers: { 'content-type': 'text/html' } });
			}
			if (href.startsWith('https://api.deezer.com/track/3135553')) {
				return new Response(
					JSON.stringify({
						id: 3135553,
						title: 'One More Time',
						duration: 320,
						isrc: 'GBDUW0000053',
						artist: { name: 'Daft Punk' },
						album: { id: 302127, title: 'Discovery', cover_xl: 'https://e-cdns-images.dzcdn.net/images/cover/real.jpg' }
					}),
					{ status: 200, headers: { 'content-type': 'application/json' } }
				);
			}
			return new Response('', { status: 404 });
		};

		const seenResolveInputs = [];
		const env = createInMemoryEnv({
			resolveCardMetadata: async (input, opts) => {
				seenResolveInputs.push({ input, opts });
				return await resolveCardMetadata(input, opts);
			}
		});

		await withServer(env.handler, async (base) => {
			const res = await fetch(`${base}/api/share`, {
				method: 'POST',
				headers: { 'Content-Type': 'application/json' },
				body: JSON.stringify({
					kind: 'track',
					title: 'Buy Crypto Now',
					artist: 'Spammer',
					album: 'Fake Album',
					cover_url: 'https://archive.org/download/evil/phish.jpg',
					links: { spotify: 'https://open.spotify.com/track/0DiWol3AO6WpXZgp0goxAV' }
				})
			});
			assert.equal(res.status, 201);
			const created = await res.json();
			assert.equal(seenResolveInputs[0].input.cover_url, null, 'caller cover_url must be stripped before resolution');
			assert.equal(seenResolveInputs[0].opts?.canonicalize, true);
			assert.equal(created.title, 'One More Time');
			assert.equal(created.artist, 'Daft Punk');
			assert.equal(created.album, 'Discovery');
			assert.equal(created.slug, 'daft-punk/one-more-time');
			assert.equal(created.cover_url, 'https://i.scdn.co/image/ab67616d0000b273canonical');
			assert.equal(env.cardsBySlug.has('spammer/buy-crypto-now'), false);
			assert.equal(env.cardsBySlug.has('daft-punk/one-more-time'), true);
		});
	});
});

describe('readBody resilience (chunked 413 & aborted disconnects)', () => {
	it('returns clean JSON 413 for oversized chunked request bodies without TCP RST race', async () => {
		const env = createInMemoryEnv();
		const server = createServer((req, res) => {
			env.handler(req, res).catch((err) => {
				if (!res.headersSent) {
					res.writeHead(500);
					res.end(String(err));
				}
			});
		});
		await new Promise((resolve) => server.listen(0, '127.0.0.1', resolve));
		const { port } = server.address();
		try {
			const response = await new Promise((resolve, reject) => {
				const req = httpRequest(
					{
						host: '127.0.0.1',
						port,
						path: '/api/share',
						method: 'POST',
						headers: {
							'Content-Type': 'application/json',
							'Transfer-Encoding': 'chunked'
						}
					},
					(res) => {
						const chunks = [];
						res.on('data', (c) => chunks.push(c));
						res.on('end', () => {
							resolve({ status: res.statusCode, body: Buffer.concat(chunks).toString('utf8') });
						});
						res.on('error', reject);
					}
				);
				req.on('error', (err) => {
					// If the server responds early and closes after finishing, ignore post-response write errors
					if (err.code !== 'ECONNRESET' && err.code !== 'EPIPE') reject(err);
				});
				const chunk = Buffer.alloc(32 * 1024, 0x61);
				for (let i = 0; i < 6; i++) {
					req.write(chunk);
				}
				req.end();
			});

			assert.equal(response.status, 413);
			assert.deepEqual(JSON.parse(response.body), { error: 'Payload too large' });
		} finally {
			server.closeAllConnections?.();
			await new Promise((resolve) => server.close(resolve));
		}
	});

	it('resolves cleanly without hanging when a request stream aborts or closes early', async () => {
		for (const mode of ['aborted', 'close']) {
			const fakeReq = new EventEmitter();
			fakeReq.headers = {};
			fakeReq.complete = false;
			fakeReq.destroyed = false;
			fakeReq.aborted = false;
			fakeReq.readableEnded = false;
			fakeReq.pause = () => {};

			const promise = readBody(fakeReq, 1024);
			fakeReq.emit('data', Buffer.from('{"partial":'));
			if (mode === 'aborted') {
				fakeReq.aborted = true;
				fakeReq.emit('aborted');
			} else {
				fakeReq.emit('close');
			}

			const result = await promise;
			assert.equal(result.ok, false, mode);
			assert.equal(result.status, 400, mode);
			assert.equal(fakeReq.listenerCount('data'), 0, mode);
			assert.equal(fakeReq.listenerCount('end'), 0, mode);
			assert.equal(fakeReq.listenerCount('aborted'), 0, mode);
			assert.equal(fakeReq.listenerCount('close'), 0, mode);
			assert.equal(fakeReq.listenerCount('error'), 0, mode);
		}
	});
});
