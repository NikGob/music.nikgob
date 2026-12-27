import assert from 'node:assert/strict';
import { createServer } from 'node:http';
import { describe, it } from 'node:test';
import { PowReplayGuard, solvePow } from '../dist/pow.js';
import { SlidingWindowLimiter } from '../dist/ratelimit.js';
import { createApiHandler } from '../dist/server.js';
import {
	MAX_TV_PAIR_BODY_BYTES,
	MAX_TV_PAIR_CODE_ATTEMPTS,
	MAX_TV_PAIR_POLL_FAILURES,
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
		tvPairPollLimiter: overrides.tvPairPollLimiter ?? new SlidingWindowLimiter(200, 60_000),
		tvPairPowReplayGuard: overrides.tvPairPowReplayGuard,
		tvPairCodeMissLimiter: overrides.tvPairCodeMissLimiter ?? new SlidingWindowLimiter(5, 600_000),
		tvPairAllowedOrigins: overrides.tvPairAllowedOrigins,
		tvPairPowBits: overrides.tvPairPowBits ?? 0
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

function pollRequest(base, pairId, pollSecret) {
	return fetch(`${base}/api/tv-pair/poll`, {
		method: 'POST',
		headers: { 'Content-Type': 'application/json' },
		body: JSON.stringify({ pair_id: pairId, poll_secret: pollSecret })
	});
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

	it('allows only private LAN addresses and explicitly configured HTTPS domain boundaries', () => {
		const previous = process.env.TV_PAIR_ALLOWED_HOST_DOMAINS;
		try {
			delete process.env.TV_PAIR_ALLOWED_HOST_DOMAINS;
			for (const host of ['10.0.0.1', '172.16.0.1', '172.31.255.255', '192.168.1.1', '[fc00::1]',
				'[fdff:abcd:1:2:3:4:5:6]', 'a.local', 'nas.lan', 'pc-1.home', 'room.a.home.arpa']) {
				assert.equal(validatePairHost('http://' + host + ':47210/'), 'http://' + host + ':47210', host);
			}
			assert.equal(validatePairHost('https://PC.Local:443/'), 'https://pc.local');
			for (const host of ['localhost', 'dev.localhost', '127.99.0.2', '0.0.0.0', '169.254.1.1', '224.1.1.1',
				'100.64.0.1', '198.19.1.1', '172.32.0.1', '172.15.0.1', '8.8.8.8', 'evil.com', 'home.example.com',
				'[::1]', '[0:0:0:0:0:0:0:1]', '[::]', '[fe80::2]', '[ff00::1]', '[::ffff:127.0.0.1]',
				'[::ffff:10.0.0.1]', '[::192.168.1.1]', '[64:ff9b::a00:1]', '[2002:a00:1::]', '[2001:db8::1]',
				'[2606:4700:4700::1111]', '[fd00:1:2:3:4:5:6:7::]', '-pc.local', 'pc-.local', 'a..lan',
				'bad_name.home', 'a'.repeat(64) + '.local', '10.1', '0x0a000001']) {
				assert.equal(validatePairHost('https://' + host + ':47210'), null, host);
			}
			for (const url of ['http://pc.local?', 'http://pc.local/#', 'http://pc.local/foo', 'http://pc.local/..',
				'http://pc.local?x=1', 'http://pc.local#frag', 'http://@pc.local', ' http://pc.local', 'http://pc.local ']) {
				assert.equal(validatePairHost(url), null, url);
			}
			process.env.TV_PAIR_ALLOWED_HOST_DOMAINS = ' Proxy.Example.com, .other.example.org, 8.8.8.8, a.localhost';
			assert.equal(validatePairHost('https://proxy.example.com/'), 'https://proxy.example.com');
			assert.equal(validatePairHost('https://a.other.example.org:47210'), 'https://a.other.example.org:47210');
			for (const url of ['http://proxy.example.com', 'https://badproxy.example.com', 'https://proxy.example.com.evil',
				'https://8.8.8.8', 'https://a.localhost']) assert.equal(validatePairHost(url), null);
		} finally {
			if (previous === undefined) delete process.env.TV_PAIR_ALLOWED_HOST_DOMAINS;
			else process.env.TV_PAIR_ALLOWED_HOST_DOMAINS = previous;
		}
	});

	it('locks a pending code on lookup six, blocks approval and forgets the lock on expiry', () => {
		let clock = 0;
		const store = new TvPairStore({ maxSessions: 2, now: () => clock });
		assert.equal(store.capacity, 2);
		assert.equal(MAX_TV_PAIR_CODE_ATTEMPTS, 5);
		const session = store.start();
		for (let i = 0; i < 5; i++) assert.equal(store.info(session.code).ok, true);
		const locked = { ok: false, status: 429, error: 'Too many attempts for this code' };
		assert.deepEqual(store.info(session.code), locked);
		assert.deepEqual(store.approve({ code: session.code, host: 'http://pc.local', token: 'nk_test' }), locked);
		assert.equal(store.size, 0);
		assert.equal(store.poll(session.pair_id, session.poll_secret).status, 404);
		clock += TV_PAIR_PENDING_TTL_MS;
		store.pruneExpired();
		assert.equal(store.info(session.code).status, 404);
	});

	it('counts invalid approvals separately from lookups and deletes sessions on repeated wrong secrets', () => {
		const store = new TvPairStore({ maxCodeAttempts: 2, maxPollFailures: 2 });
		const first = store.start();
		assert.equal(store.info(first.code).ok, true);
		assert.equal(store.approve({ code: first.code }).status, 400);
		assert.equal(store.approve({ code: first.code, host: 'http://pc.local', token: 'bad' }).status, 429);
		assert.equal(store.info(first.code).status, 429);
		const second = store.start();
		assert.equal(store.poll(second.pair_id, 'wrong').status, 403);
		assert.deepEqual(store.poll(second.pair_id, 'wrong'), {
			ok: false, status: 429, error: 'Too many invalid poll attempts'
		});
		assert.equal(store.poll(second.pair_id, second.poll_secret).status, 404);
		assert.equal(store.size, 0);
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
			// Preflight from packaged webOS TV (Origin: null) and local preview on client endpoints (/start, /poll)
			const preflightStart = await fetch(`${base}/api/tv-pair/start`, {
				method: 'OPTIONS',
				headers: { Origin: 'null', 'Access-Control-Request-Method': 'POST' }
			});
			assert.equal(preflightStart.status, 204);
			assert.equal(preflightStart.headers.get('access-control-allow-origin'), '*');
			assert.equal(preflightStart.headers.get('access-control-allow-methods'), 'POST, OPTIONS');
			assert.equal(preflightStart.headers.get('access-control-allow-credentials'), null);

			const preflightPoll = await fetch(`${base}/api/tv-pair/poll`, {
				method: 'OPTIONS',
				headers: { Origin: 'http://127.0.0.1:4173', 'Access-Control-Request-Method': 'POST' }
			});
			assert.equal(preflightPoll.status, 204);
			assert.equal(preflightPoll.headers.get('access-control-allow-origin'), '*');
			assert.equal(preflightPoll.headers.get('access-control-allow-methods'), 'POST, OPTIONS');

			// Preflight from the allowed web origin on /info and /approve
			const preflightApprove = await fetch(`${base}/api/tv-pair/approve`, {
				method: 'OPTIONS',
				headers: { Origin: 'https://music.nikgob.com', 'Access-Control-Request-Method': 'POST' }
			});
			assert.equal(preflightApprove.status, 204);
			assert.equal(preflightApprove.headers.get('access-control-allow-origin'), 'https://music.nikgob.com');
			assert.equal(preflightApprove.headers.get('vary'), 'Origin');
			assert.match(preflightApprove.headers.get('access-control-allow-methods') || '', /POST/);

			// Start session (simulating packaged webOS TV running from file:// -> Origin: null)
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

			// Info lookup with spaced/dashed code normalization from allowed web origin
			const spaced = `${started.code.slice(0, 3)}-${started.code.slice(3)}`;
			const infoRes = await fetch(`${base}/api/tv-pair/info?code=${encodeURIComponent(spaced)}`, {
				headers: { Origin: 'https://music.nikgob.com' }
			});
			assert.equal(infoRes.status, 200);
			assert.equal(infoRes.headers.get('access-control-allow-origin'), 'https://music.nikgob.com');
			assert.equal(infoRes.headers.get('vary'), 'Origin');
			const info = await infoRes.json();
			assert.equal(info.valid, true);
			assert.equal(info.device, 'LG OLED C3');
			assert.equal(info.expires_in, 300);

			// Poll while pending
			const pendingRes = await pollRequest(base, started.pair_id, started.poll_secret);
			assert.equal(pendingRes.status, 200);
			const pending = await pendingRes.json();
			assert.equal(pending.status, 'pending');
			assert.equal(pending.expires_in, 300);

			// Wrong secret -> 403 (does not destroy session)
			const wrongSecretRes = await pollRequest(base, started.pair_id, 'wrong_secret_1234567890123456789');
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
			const pickupRes = await pollRequest(base, started.pair_id, started.poll_secret);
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
			const replayPoll = await pollRequest(base, started.pair_id, started.poll_secret);
			assert.equal(replayPoll.status, 404);
			assert.deepEqual(await replayPoll.json(), { status: 'expired' });
		});
	});

	it('locks a code on its fifth invalid approval while other codes remain independent', async () => {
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
				{ code: started.code, host: 'http://192.168.1.10:47210', token: 'nk_valid123', remote: 'yes' }
			];

			for (const [index, payload] of badPayloads.entries()) {
				const res = await fetch(`${base}/api/tv-pair/approve`, {
					method: 'POST',
					headers: { 'Content-Type': 'application/json' },
					body: JSON.stringify(payload)
				});
				assert.equal(res.status, index + 1 >= MAX_TV_PAIR_CODE_ATTEMPTS ? 429 : 400, JSON.stringify(payload));
			}

			// Unknown 6-digit code -> 404
			const unknownCode = started.code === '999999' ? '111111' : '999999';
			const unknownApprove = await fetch(`${base}/api/tv-pair/approve`, {
				method: 'POST',
				headers: { 'Content-Type': 'application/json' },
				body: JSON.stringify({ code: unknownCode, host: 'http://192.168.1.10:47210', token: 'nk_valid123' })
			});
			assert.equal(unknownApprove.status, 404);

			// A locked code can no longer be looked up or polled.
			assert.equal(env.store.size, 0);
			const infoRes = await fetch(`${base}/api/tv-pair/info?code=${started.code}`);
			assert.equal(infoRes.status, 429);
		});
	});

	it('expires pending sessions after 5 min and approved sessions after 60 sec pickup window', async () => {
		const env = createTestHandler();
		await withServer(env.handler, async (base) => {
			// Pending expiry
			const s1 = await (await fetch(`${base}/api/tv-pair/start`, { method: 'POST' })).json();
			env.advance(TV_PAIR_PENDING_TTL_MS + 1);

			assert.equal((await fetch(`${base}/api/tv-pair/info?code=${s1.code}`)).status, 404);
			const pollExpired = await pollRequest(base, s1.pair_id, s1.poll_secret);
			assert.equal(pollExpired.status, 404);
			assert.deepEqual(await pollExpired.json(), { status: 'expired' });

			// Approved 60s pickup expiry
			const s2 = await (await fetch(`${base}/api/tv-pair/start`, { method: 'POST' })).json();
			const appRes = await fetch(`${base}/api/tv-pair/approve`, {
				method: 'POST',
				headers: { 'Content-Type': 'application/json' },
				body: JSON.stringify({
					code: s2.code,
					host: 'https://home.local:47210',
					token: 'nk_pickup_test',
					slot: 'pi',
					remote: true
				})
			});
			assert.equal(appRes.status, 200);

			env.advance(TV_PAIR_APPROVED_TTL_MS + 1);
			const latePoll = await pollRequest(base, s2.pair_id, s2.poll_secret);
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
			const info429 = await fetch(`${base}/api/tv-pair/info?code=${started.code}`, {
				headers: { Origin: 'https://evil.example' }
			});
			assert.equal(info429.status, 429);
			assert.equal(info429.headers.get('access-control-allow-origin'), null);

			assert.equal((await pollRequest(base, started.pair_id, started.poll_secret)).status, 200);
			assert.equal((await pollRequest(base, started.pair_id, started.poll_secret)).status, 200);
			const poll429 = await pollRequest(base, started.pair_id, started.poll_secret);
			assert.equal(poll429.status, 429);
			assert.equal(poll429.headers.get('access-control-allow-origin'), '*');
		});
	});

	it('rejects GET /poll, untrusted origins, missing/replayed PoW, and repeated unknown code guesses', async () => {
		const guard = new PowReplayGuard();
		const env = createTestHandler({
			tvPairPowBits: 6,
			tvPairPowReplayGuard: guard,
			tvPairCodeMissLimiter: new SlidingWindowLimiter(5, 600_000),
			tvPairAllowedOrigins: ['https://music.nikgob.com']
		});
		await withServer(env.handler, async (base) => {
			// GET /api/tv-pair/poll must be rejected with 405 so poll_secret never travels in query strings
			const getPoll = await fetch(`${base}/api/tv-pair/poll?id=abc&secret=xyz`);
			assert.equal(getPoll.status, 405);
			assert.equal(getPoll.headers.get('allow'), 'POST');

			// TV client endpoints (/start, /poll) allow CORS preflight for packaged webOS IPKs (Origin: null)
			// and local previews via ACAO: * (no credentials), while /info and /approve stay locked to tvPairOrigins.
			for (const clientPath of ['/api/tv-pair/start', '/api/tv-pair/poll']) {
				for (const origin of ['null', 'http://127.0.0.1:4173']) {
					const opt = await fetch(`${base}${clientPath}`, {
						method: 'OPTIONS',
						headers: { Origin: origin, 'Access-Control-Request-Method': 'POST' }
					});
					assert.equal(opt.status, 204);
					assert.equal(opt.headers.get('access-control-allow-origin'), '*');
					assert.equal(opt.headers.get('access-control-allow-methods'), 'POST, OPTIONS');
					assert.equal(opt.headers.get('access-control-allow-credentials'), null);
				}
			}

			// Disallowed origins (including null and third-party domains) are rejected on /info and /approve preflight
			for (const lockedPath of ['/api/tv-pair/info', '/api/tv-pair/approve']) {
				for (const origin of ['null', 'https://evil.example']) {
					const opt = await fetch(`${base}${lockedPath}`, {
						method: 'OPTIONS',
						headers: { Origin: origin, 'Access-Control-Request-Method': 'POST' }
					});
					assert.equal(opt.status, 403);
					assert.equal(opt.headers.get('access-control-allow-origin'), null);
					assert.equal(opt.headers.get('vary'), 'Origin');
				}
			}

			// Missing PoW on /start -> 403 with pow_bits (and ACAO: * so TV client can read adaptive pow_bits)
			const startBody = JSON.stringify({ device: 'LG OLED' });
			const noPowStart = await fetch(`${base}/api/tv-pair/start`, {
				method: 'POST',
				headers: { 'Content-Type': 'application/json', Origin: 'null' },
				body: startBody
			});
			assert.equal(noPowStart.status, 403);
			assert.equal(noPowStart.headers.get('access-control-allow-origin'), '*');
			assert.equal((await noPowStart.json()).pow_bits, 6);

			// Invalid JSON with valid PoW does not consume replay guard
			const badJson = '{broken';
			const badStart = await fetch(`${base}/api/tv-pair/start`, {
				method: 'POST',
				headers: { 'Content-Type': 'application/json', 'X-Share-PoW': solvePow(badJson, 6) },
				body: badJson
			});
			assert.equal(badStart.status, 400);
			assert.equal(guard.size, 0);

			// Valid PoW on /start succeeds, replay fails
			const startPow = solvePow(startBody, 6);
			const okStart = await fetch(`${base}/api/tv-pair/start`, {
				method: 'POST',
				headers: { 'Content-Type': 'application/json', 'X-Share-PoW': startPow },
				body: startBody
			});
			assert.equal(okStart.status, 201);
			const started = await okStart.json();
			const replayStart = await fetch(`${base}/api/tv-pair/start`, {
				method: 'POST',
				headers: { 'Content-Type': 'application/json', 'X-Share-PoW': startPow },
				body: startBody
			});
			assert.equal(replayStart.status, 403);

			// Missing PoW on /approve -> 403 with pow_bits (and untrusted origins never get ACAO); valid PoW succeeds
			const approveBody = JSON.stringify({
				code: started.code,
				host: 'http://192.168.1.42:47210',
				token: 'nk_guest_pow_token',
				slot: 'pc',
				remote: false
			});
			const noPowApprove = await fetch(`${base}/api/tv-pair/approve`, {
				method: 'POST',
				headers: { 'Content-Type': 'application/json', Origin: 'https://evil.example' },
				body: approveBody
			});
			assert.equal(noPowApprove.status, 403);
			assert.equal(noPowApprove.headers.get('access-control-allow-origin'), null);
			assert.equal((await noPowApprove.json()).pow_bits, 6);

			// Untrusted origins on /info never get ACAO either
			const evilInfo = await fetch(`${base}/api/tv-pair/info?code=${started.code}`, {
				headers: { Origin: 'null' }
			});
			assert.equal(evilInfo.status, 200);
			assert.equal(evilInfo.headers.get('access-control-allow-origin'), null);
			assert.equal(evilInfo.headers.get('vary'), 'Origin');

			const okApprove = await fetch(`${base}/api/tv-pair/approve`, {
				method: 'POST',
				headers: { 'Content-Type': 'application/json', 'X-Share-PoW': solvePow(approveBody, 6) },
				body: approveBody
			});
			assert.equal(okApprove.status, 200);

			// 5 unknown code guesses lock out the IP via tvPairCodeMissLimiter -> 429
			for (let i = 1; i <= 4; i++) {
				const miss = await fetch(`${base}/api/tv-pair/info?code=00000${i}`);
				assert.equal(miss.status, 404);
			}
			const fifthMiss = await fetch(`${base}/api/tv-pair/info?code=000005`);
			assert.equal(fifthMiss.status, 429);
			assert.ok(Number(fifthMiss.headers.get('retry-after')) >= 1);
		});
	});
});
