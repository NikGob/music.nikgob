import assert from 'node:assert/strict';
import { describe, it } from 'node:test';
import {
	normalizeClientIp,
	parseNormalizedIp,
	playlistBurstLimiter,
	playlistGlobalDailyLimiter,
	playlistHourlyLimiter,
	shareBurstLimiter,
	shareCreateLimiter,
	SlidingWindowLimiter,
	trackResolveLimiter
} from '../dist/ratelimit.js';

const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms));

describe('SlidingWindowLimiter', () => {
	it('allows requests up to the limit and counts down the remainder', () => {
		const limiter = new SlidingWindowLimiter(3, 60_000);
		assert.deepEqual(limiter.check('ip-a'), { allowed: true, retryAfterSec: 0, remaining: 2 });
		assert.deepEqual(limiter.check('ip-a'), { allowed: true, retryAfterSec: 0, remaining: 1 });
		assert.deepEqual(limiter.check('ip-a'), { allowed: true, retryAfterSec: 0, remaining: 0 });
	});

	it('rejects the request that exhausts the burst', () => {
		const limiter = new SlidingWindowLimiter(2, 60_000);
		limiter.check('ip-b');
		limiter.check('ip-b');
		const blocked = limiter.check('ip-b');
		assert.equal(blocked.allowed, false);
		assert.equal(blocked.remaining, 0);
		assert.ok(blocked.retryAfterSec >= 1 && blocked.retryAfterSec <= 60, String(blocked.retryAfterSec));
	});

	it('keeps buckets isolated per key', () => {
		const limiter = new SlidingWindowLimiter(1, 60_000);
		assert.equal(limiter.check('ip-c').allowed, true);
		assert.equal(limiter.check('ip-d').allowed, true);
		assert.equal(limiter.check('ip-c').allowed, false);
		assert.equal(limiter.check('ip-d').allowed, false);
	});

	it('frees the window once it has elapsed', async () => {
		const limiter = new SlidingWindowLimiter(1, 40);
		assert.equal(limiter.check('ip-e').allowed, true);
		assert.equal(limiter.check('ip-e').allowed, false);
		await sleep(60);
		assert.equal(limiter.check('ip-e').allowed, true);
	});

	it('reports a retry delay that shrinks as the window drains', async () => {
		const limiter = new SlidingWindowLimiter(1, 1200);
		limiter.check('ip-f');
		const first = limiter.check('ip-f').retryAfterSec;
		await sleep(700);
		const second = limiter.check('ip-f').retryAfterSec;
		assert.ok(first >= 1, String(first));
		assert.ok(second <= first, `${second} > ${first}`);
	});

	it('exposes the shared limiters used by the server', () => {
		assert.ok(shareCreateLimiter instanceof SlidingWindowLimiter);
		assert.ok(shareBurstLimiter instanceof SlidingWindowLimiter);
		assert.ok(trackResolveLimiter instanceof SlidingWindowLimiter);
		assert.ok(playlistBurstLimiter instanceof SlidingWindowLimiter);
		assert.ok(playlistHourlyLimiter instanceof SlidingWindowLimiter);
		assert.ok(playlistGlobalDailyLimiter instanceof SlidingWindowLimiter);
		assert.equal(shareBurstLimiter.check('singleton-probe').allowed, true);
	});
});

describe('normalizeClientIp', () => {
	it('normalizes IPv6 addresses to /64 subnets so low-bit rotation shares one bucket', () => {
		assert.equal(normalizeClientIp('2001:db8:abcd:0001::1'), '2001:db8:abcd:1::/64');
		assert.equal(normalizeClientIp('2001:db8:abcd:1:ffff:eeee:dddd:cccc'), '2001:db8:abcd:1::/64');
		assert.equal(normalizeClientIp('[2001:DB8:ABCD:1::42]:54321'), '2001:db8:abcd:1::/64');
		assert.notEqual(normalizeClientIp('2001:db8:abcd:1::1'), normalizeClientIp('2001:db8:abcd:2::1'));
	});

	it('unwraps IPv4-mapped IPv6 and strips ports on IPv4', () => {
		assert.equal(normalizeClientIp('::ffff:203.0.113.7'), '203.0.113.7');
		assert.equal(normalizeClientIp('::ffff:cb00:7107'), '203.0.113.7');
		assert.equal(normalizeClientIp('203.0.113.7:8080'), '203.0.113.7');
		assert.equal(normalizeClientIp(''), 'unknown');
	});

	it('strictly rejects malformed IP strings instead of creating arbitrary bucket keys', () => {
		assert.equal(parseNormalizedIp('not-an-ip'), null);
		assert.equal(parseNormalizedIp('2001:db8:::1'), null);
		assert.equal(parseNormalizedIp('999.1.2.3'), null);
		assert.equal(parseNormalizedIp('1.2.3.4:notaport'), null);
		assert.equal(normalizeClientIp('spoofed-garbage-key'), 'unknown');
	});

	it('bounds SlidingWindowLimiter map size with chunked pruning', () => {
		const limiter = new SlidingWindowLimiter(2, 60_000, 100);
		for (let i = 0; i < 350; i++) {
			limiter.check(`198.51.100.${i}`);
		}
		assert.ok(limiter.size <= 100, `expected bounded size <= 100, got ${limiter.size}`);
	});
});
