import assert from 'node:assert/strict';
import { describe, it } from 'node:test';
import {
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
		assert.equal(shareBurstLimiter.check('singleton-probe').allowed, true);
	});
});
