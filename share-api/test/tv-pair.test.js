import assert from 'node:assert/strict';
import { createServer } from 'node:http';
import { describe, it } from 'node:test';
import { SlidingWindowLimiter } from '../dist/ratelimit.js';
import { createApiHandler } from '../dist/server.js';
import {
	normalizePairCode,
	TV_PAIR_APPROVED_TTL_MS,
	TV_PAIR_PENDING_TTL_MS,
	TvPairStore,
	validatePairHost,
	validatePairToken
} from '../dist/tv-pair.js';

function createTestHandler(overrides = {}) {
	let clock = overrides.startTime ?? 1_700_000_000_000;
	const store =
		overrides.store ??
		new TvPairStore({
			maxSessions: overrides.maxSessions ?? 2000,
			pendingTtlMs: overrides.pendingTtlMs ?? TV_PAIR_PENDING_TTL_MS,
			approvedTtlMs: overrides.approvedTtlMs ?? TV_PAIR_APPROVED_TTL_MS,
			now: () => clock
		});

	const failDb = async () => {
		throw new Error('MongoDB must never be touched by TV pairing');
	};

	const handler = createApiHandler({
		deps: {
			findCardById: failDb,
			findCardBySlug: failDb,
			findCardByDedupKey: failDb,
			slugExists: failDb,
			insertCard: failDb,
			enrichCardAtomic: failDb,
			linkChildTrackCard: failDb,
			recordView: () => {
				throw new Error('MongoDB must never be touched by TV pairing');
			},
			findPlaylistById: failDb,
			findPlaylistByDedupKey: failDb,
			deleteExpiredPlaylistByDedupKey: failDb,
			insertSharedPlaylist: failDb,
			recordPlaylistView: () => {
				throw new Error('MongoDB must never be touched by TV pairing');
			},
			resolveCardMetadata: failDb,
			extractSeedFromCoverUrl: failDb
		},
		pingDb: failDb,
		tvPairStore: store,
		tvPairStartLimiter: overrides.tvPairStartLimiter ?? new SlidingWindowLimiter(50, 60_000),
		tvPairInfoLimiter: overrides.tvPairInfoLimiter ?? new SlidingWindowLimiter(50, 60_000),
		tvPairApproveLimiter: overrides.tvPairApproveLimiter ?? new SlidingWindowLimiter(50, 60_000),
		tvPairPollLimiter: overrides.tvPairPollLimiter ?? new SlidingWindowLimiter(200, 60_000)
	});

	return {
		handler,
		store,
		advance: (ms) => {
			clock += ms;
		}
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

describe('TV Pairing unit validation & store', () => {
	it('normalizes 6-digit codes with spaces or dashes and rejects invalid codes', () => {
		assert.equal(normalizePairCode('482917'), '482917');
		assert.equal(normalizePairCode(' 482 917 '), '482917');
		assert.equal(normalizePairCode('482-917'), '482917');
		assert.equal(normalizePairCode('000 001'), '000001');
		assert.equal(normalizePairCode('12345'), null);
		assert.equal(normalizePairCode('1234567'), null);
		assert.equal(normalizePairCode('48a917'), null);
		assert.equal(normalizePairCode(null), null);
	});

	it('validates host URLs and guest tokens strictly', () => {
		assert.equal(validatePairHost('http://192.168.1.10:47210'), 'http://192.168.1.10:47210');
		assert.equal(validatePairHost('https://music.local:47210/'), 'https://music.local:47210');
		assert.equal(validatePairHost('ftp://192.168.1.10:47210'), null);
		assert.equal(validatePairHost('javascript:alert(1)'), null);
		assert.equal(validatePairHost('http://user:pass@192.168.1.10:47210'), null);
		assert.equal(validatePairHost('http://192.168.1.10\n:47210'), null);
		assert.equal(validatePairHost('http://' + 'a'.repeat(260) + '.local'), null);

		assert.equal(validatePairToken('nk_abc123XYZ'), 'nk_abc123XYZ');
		assert.equal(validatePairToken('bad_token'), null);
		assert.equal(validatePairToken('nk_'), null);
		assert.equal(validatePairToken('nk_has space'), null);
		assert.equal(validatePairToken('nk_' + 'x'.repeat(260)), null);
	});

	it('enforces max active session limit and reclaims expired slots', () => {
		let now = 100_000;
		const store = new TvPairStore({ maxSessions: 2, pendingTtlMs: 10_000, now: () => now });
		const s1 = store.start({ device: 'TV 1' });
		const s2 = store.start({ device: 'TV 2' });
		assert.equal(s1.ok, true);
		assert.equal(s2.ok, true);
		const s3 = store.start({ device: 'TV 3' });
		assert.equal(s3.ok, false);
		assert.equal(s3.status, 503);

		now += 10_001;
		const s4 = store.start({ device: 'TV 4' });
		assert.equal(s4.ok, true);
		assert.equal(store.size, 1);
	});
});

describe('TV Pairing HTTP relay (/api/tv-pair/*)', () => {
	it('runs full start -> info -> poll(pending) -> approve -> poll(approved one-time) flow with CORS and zero DB writes', async () => {
		const env = createTestHandler();
		await withServer(env.handler, async (base) => {
			// Preflight CORS for TV file:// / null origin
			const preflight = await fetch(`${base}/api/tv-pair/start`, {
				method: 'OPTIONS',
				headers: { Origin: 'null', 'Access-Control-Request-Method': 'POST' }
			});
			assert.equal(preflight.status, 204);
			assert.equal(preflight.headers.get('access-control-allow-origin'), '*');
			assert.match(preflight.headers.get('access-control-allow-methods') || '', /POST/);

			// Start session
			const startRes = await fetch(`${base}/api/tv-pair/start`, {
				method: 'POST',
				headers: { 'Content-Type': 'application/json', Origin: 'null' },
				body: JSON.stringify({ device: 'LG OLED C3' })
			});
			assert.equal(startRes.status, 201);
			assert.equal(startRes.headers.get('access-control-allow-origin'), '*');
			assert.equal(startRes.headers.get('cache-control'), 'no-store');
			const started = await startRes.json();
			assert.match(started.code, /^\d{6}$/);
			assert.equal(started.pair_id.length, 24);
			assert.equal(started.poll_secret.length, 32);
			assert.equal(started.expires_in, 300);

			// Info lookup with spaced/dashed code normalization
			const spaced = `${started.code.slice(0, 3)}-${started.code.slice(3)}`;
			const infoRes = await fetch(`${base}/api/tv-pair/info?code=${encodeURIComponent(spaced)}`);
			assert.equal(infoRes.status, 200);
			const info = await infoRes.json();
			assert.equal(info.valid, true);
			assert.equal(info.device, 'LG OLED C3');
			assert.equal(info.expires_in, 300);

			// Poll while pending
			const pendingRes = await fetch(
				`${base}/api/tv-pair/poll?id=${encodeURIComponent(started.pair_id)}&secret=${encodeURIComponent(started.poll_secret)}`
			);
			assert.equal(pendingRes.status, 200);
			const pending = await pendingRes.json();
			assert.equal(pending.status, 'pending');
			assert.equal(pending.expires_in, 300);

			// Wrong secret -> 403 (does not destroy session)
			const wrongSecretRes = await fetch(
				`${base}/api/tv-pair/poll?id=${encodeURIComponent(started.pair_id)}&secret=${encodeURIComponent('wrong_secret_1234567890123456789')}`
			);
			assert.equal(wrongSecretRes.status, 403);
			assert.equal(env.store.size, 1);

			// Approve session
			const approveRes = await fetch(`${base}/api/tv-pair/approve`, {
				method: 'POST',
				headers: { 'Content-Type': 'application/json' },
				body: JSON.stringify({
					code: `${started.code.slice(0, 3)} ${started.code.slice(3)}`,
					host: 'http://192.168.1.42:47210',
					token: 'nk_guest_full_token_123',
					label: 'Living Room PC',
					slot: 'pc',
					remote: false
				})
			});
			assert.equal(approveRes.status, 200);
			assert.deepEqual(await approveRes.json(), { ok: true });

			// Double-approve rejected with 409
			const doubleApprove = await fetch(`${base}/api/tv-pair/approve`, {
				method: 'POST',
				headers: { 'Content-Type': 'application/json' },
				body: JSON.stringify({
					code: started.code,
					host: 'http://192.168.1.99:47210',
					token: 'nk_other_token_456',
					slot: 'pi'
				})
			});
			assert.equal(doubleApprove.status, 409);

			// Info after approve returns 404 (no longer pending)
			const infoAfterApprove = await fetch(`${base}/api/tv-pair/info?code=${started.code}`);
			assert.equal(infoAfterApprove.status, 404);

			// Poll retrieves payload and atomically deletes session
			const pickupRes = await fetch(
				`${base}/api/tv-pair/poll?id=${encodeURIComponent(started.pair_id)}&secret=${encodeURIComponent(started.poll_secret)}`
			);
			assert.equal(pickupRes.status, 200);
			const pickup = await pickupRes.json();
			assert.deepEqual(pickup, {
				status: 'approved',
				host: 'http://192.168.1.42:47210',
				token: 'nk_guest_full_token_123',
				label: 'Living Room PC',
				slot: 'pc',
				remote: false
			});
			assert.equal(env.store.size, 0);

			// Second poll after consumption -> 404 expired
			const replayPoll = await fetch(
				`${base}/api/tv-pair/poll?id=${encodeURIComponent(started.pair_id)}&secret=${encodeURIComponent(started.poll_secret)}`
			);
			assert.equal(replayPoll.status, 404);
			assert.deepEqual(await replayPoll.json(), { status: 'expired' });
		});
	});

	it('rejects bad URLs, bad tokens, invalid slots, and unknown/expired codes without corrupting pending session', async () => {
		const env = createTestHandler();
		await withServer(env.handler, async (base) => {
			// Start with empty body uses default device name
			const startRes = await fetch(`${base}/api/tv-pair/start`, { method: 'POST' });
			assert.equal(startRes.status, 201);
			const started = await startRes.json();

			const badPayloads = [
				{ code: started.code, host: 'ftp://192.168.1.10:47210', token: 'nk_valid123' },
				{ code: started.code, host: 'not-a-url', token: 'nk_valid123' },
				{ code: started.code, host: 'http://192.168.1.10:47210\r\n', token: 'nk_valid123' },
				{ code: started.code, host: 'http://192.168.1.10:47210', token: 'bad_prefix' },
				{ code: started.code, host: 'http://192.168.1.10:47210', token: 'nk_valid123', slot: 'fridge' },
				{ code: started.code, host: 'http://192.168.1.10:47210', token: 'nk_valid123', remote: 'yes' },
				{ code: 'abc', host: 'http://192.168.1.10:47210', token: 'nk_valid123' }
			];

			for (const payload of badPayloads) {
				const res = await fetch(`${base}/api/tv-pair/approve`, {
					method: 'POST',
					headers: { 'Content-Type': 'application/json' },
					body: JSON.stringify(payload)
				});
				assert.equal(res.status, 400, JSON.stringify(payload));
			}

			// Unknown 6-digit code -> 404
			const unknownCode = started.code === '999999' ? '111111' : '999999';
			const unknownApprove = await fetch(`${base}/api/tv-pair/approve`, {
				method: 'POST',
				headers: { 'Content-Type': 'application/json' },
				body: JSON.stringify({ code: unknownCode, host: 'http://192.168.1.10:47210', token: 'nk_valid123' })
			});
			assert.equal(unknownApprove.status, 404);

			// Original session is still intact and valid
			const info = await (await fetch(`${base}/api/tv-pair/info?code=${started.code}`)).json();
			assert.equal(info.valid, true);
			assert.equal(info.device, 'LG webOS TV');
		});
	});

	it('expires pending sessions after 5 min and approved sessions after 60 sec pickup window', async () => {
		const env = createTestHandler();
		await withServer(env.handler, async (base) => {
			// Pending expiry
			const s1 = await (await fetch(`${base}/api/tv-pair/start`, { method: 'POST' })).json();
			env.advance(TV_PAIR_PENDING_TTL_MS + 1);

			assert.equal((await fetch(`${base}/api/tv-pair/info?code=${s1.code}`)).status, 404);
			const pollExpired = await fetch(`${base}/api/tv-pair/poll?id=${s1.pair_id}&secret=${s1.poll_secret}`);
			assert.equal(pollExpired.status, 404);
			assert.deepEqual(await pollExpired.json(), { status: 'expired' });

			// Approved 60s pickup expiry
			const s2 = await (await fetch(`${base}/api/tv-pair/start`, { method: 'POST' })).json();
			const appRes = await fetch(`${base}/api/tv-pair/approve`, {
				method: 'POST',
				headers: { 'Content-Type': 'application/json' },
				body: JSON.stringify({
					code: s2.code,
					host: 'https://home.example.com:47210',
					token: 'nk_pickup_test',
					slot: 'pi',
					remote: true
				})
			});
			assert.equal(appRes.status, 200);

			env.advance(TV_PAIR_APPROVED_TTL_MS + 1);
			const latePoll = await fetch(`${base}/api/tv-pair/poll?id=${s2.pair_id}&secret=${s2.poll_secret}`);
			assert.equal(latePoll.status, 404);
			assert.deepEqual(await latePoll.json(), { status: 'expired' });
			assert.equal(env.store.size, 0);
		});
	});

	it('enforces per-IP rate limiting with 429 and CORS headers', async () => {
		const env = createTestHandler({
			tvPairStartLimiter: new SlidingWindowLimiter(2, 60_000),
			tvPairInfoLimiter: new SlidingWindowLimiter(2, 60_000),
			tvPairApproveLimiter: new SlidingWindowLimiter(2, 60_000),
			tvPairPollLimiter: new SlidingWindowLimiter(2, 60_000)
		});
		await withServer(env.handler, async (base) => {
			assert.equal((await fetch(`${base}/api/tv-pair/start`, { method: 'POST' })).status, 201);
			const s2 = await fetch(`${base}/api/tv-pair/start`, { method: 'POST' });
			assert.equal(s2.status, 201);
			const started = await s2.json();

			const s3 = await fetch(`${base}/api/tv-pair/start`, { method: 'POST' });
			assert.equal(s3.status, 429);
			assert.equal(s3.headers.get('access-control-allow-origin'), '*');
			assert.ok(Number(s3.headers.get('retry-after')) >= 1);

			assert.equal((await fetch(`${base}/api/tv-pair/info?code=${started.code}`)).status, 200);
			assert.equal((await fetch(`${base}/api/tv-pair/info?code=${started.code}`)).status, 200);
			assert.equal((await fetch(`${base}/api/tv-pair/info?code=${started.code}`)).status, 429);

			assert.equal(
				(await fetch(`${base}/api/tv-pair/poll?id=${started.pair_id}&secret=${started.poll_secret}`)).status,
				200
			);
			assert.equal(
				(await fetch(`${base}/api/tv-pair/poll?id=${started.pair_id}&secret=${started.poll_secret}`)).status,
				200
			);
			assert.equal(
				(await fetch(`${base}/api/tv-pair/poll?id=${started.pair_id}&secret=${started.poll_secret}`)).status,
				429
			);
		});
	});
});
