import assert from 'node:assert/strict';
import { describe, it } from 'node:test';
import {
	computeAdaptivePowBits,
	countLeadingZeroBits,
	DEFAULT_REPLAY_TTL_MS,
	getTvPairPowBits,
	MAX_POW_CLOCK_SKEW_SEC,
	recordPowReceipt,
	parsePowHeader,
	PowReplayGuard,
	solvePow,
	verifyPowHeader
} from '../dist/pow.js';

describe('Hashcash PoW (X-Share-PoW)', () => {
	it('counts leading zero bits accurately', () => {
		assert.equal(countLeadingZeroBits(Buffer.from([0x00, 0x00, 0x0f])), 20);
		assert.equal(countLeadingZeroBits(Buffer.from([0x00, 0x80, 0x00])), 8);
		assert.equal(countLeadingZeroBits(Buffer.from([0xff])), 0);
		assert.equal(countLeadingZeroBits(Buffer.from([0x00, 0x00])), 16);
	});

	it('parses valid v1 headers and rejects malformed ones', () => {
		assert.deepEqual(parsePowHeader('v1:1750000000:16:abc12'), {
			version: 'v1',
			timestampSec: 1750000000,
			bits: 16,
			nonce: 'abc12'
		});
		assert.equal(parsePowHeader('v2:1750000000:16:abc'), null);
		assert.equal(parsePowHeader('v1:not-a-ts:16:abc'), null);
		assert.equal(parsePowHeader('v1:1750000000:16:bad space'), null);
		assert.equal(parsePowHeader(''), null);
		assert.equal(parsePowHeader(null), null);
	});

	it('solves and verifies a PoW token bound to the request body', () => {
		const body = JSON.stringify({ kind: 'playlist', title: 'Test', tracks: [{ title: 'Song' }] });
		const nowMs = 1_750_000_000_000;
		const header = solvePow(body, 12, Math.floor(nowMs / 1000));
		const guard = new PowReplayGuard();

		assert.deepEqual(verifyPowHeader(header, body, { requiredBits: 12, nowMs, replayGuard: guard }), { ok: true });
		// Replaying the exact same token must fail
		assert.deepEqual(verifyPowHeader(header, body, { requiredBits: 12, nowMs, replayGuard: guard }), {
			ok: false,
			reason: 'replayed'
		});
	});

	it('rejects tampered bodies, expired timestamps, insufficient difficulty, and missing headers', () => {
		const body = '{"kind":"playlist","title":"Original"}';
		const nowMs = 1_750_000_000_000;
		const header = solvePow(body, 10, Math.floor(nowMs / 1000));

		assert.deepEqual(
			verifyPowHeader(header, '{"kind":"playlist","title":"Tampered"}', { requiredBits: 10, nowMs, replayGuard: null }),
			{ ok: false, reason: 'invalid_hash' }
		);
		assert.deepEqual(
			verifyPowHeader(header, body, { requiredBits: 10, nowMs: nowMs + 400_000, replayGuard: null }),
			{ ok: false, reason: 'expired' }
		);
		assert.deepEqual(
			verifyPowHeader(header, body, { requiredBits: 14, nowMs, replayGuard: null }),
			{ ok: false, reason: 'insufficient_bits' }
		);
		assert.deepEqual(verifyPowHeader(undefined, body, { requiredBits: 10, nowMs, replayGuard: null }), {
			ok: false,
			reason: 'missing'
		});
		assert.deepEqual(verifyPowHeader('garbage', body, { requiredBits: 10, nowMs, replayGuard: null }), {
			ok: false,
			reason: 'malformed'
		});
	});

	it('allows exactly 60 seconds of clock skew in either direction', () => {
		const nowMs = 1_750_000_000_000;
		const header = solvePow('body', 8, nowMs / 1000);
		assert.equal(MAX_POW_CLOCK_SKEW_SEC, 60);
		assert.equal(DEFAULT_REPLAY_TTL_MS, 180_000);
		for (const delta of [-61, -60, 60, 61]) {
			const result = verifyPowHeader(header, 'body', { requiredBits: 8, nowMs: nowMs + delta * 1000, replayGuard: null });
			assert.deepEqual(result, Math.abs(delta) === 60 ? { ok: true } : { ok: false, reason: 'expired' });
		}
	});

	it('checks a proof without mutating receipts and detects replays at both verification and commit', () => {
		const nowMs = 1_750_000_000_000;
		const guard = new PowReplayGuard(2);
		guard.tryRecord('expired', nowMs - 200_000);
		assert.equal(guard.has('expired', nowMs), false);
		const header = solvePow('body', 8, nowMs / 1000);
		const check = () => verifyPowHeader(header, 'body', {
			requiredBits: 8, replayGuard: guard, nowMs, recordReplay: false
		});
		const receipt = check();
		assert.ok(receipt.ok && receipt.replayKey && receipt.receiptExpiresAtMs > nowMs + 60_000);
		assert.deepEqual(check(), receipt);
		assert.equal(guard.has(receipt.replayKey, nowMs), false);
		assert.equal(guard.size, 1, 'read-only verification must not prune even an expired entry');
		const record = () => recordPowReceipt(guard, receipt.replayKey, receipt.receiptExpiresAtMs, nowMs);
		assert.equal(record(), 'ok');
		assert.equal(guard.has(receipt.replayKey, nowMs), true);
		assert.equal(record(), 'replayed');
		assert.deepEqual(check(), { ok: false, reason: 'replayed' });
		assert.equal(guard.size, 1);
	});

	it('scales with the greater of replay fill and external utilization, respecting caps and expiry', () => {
		const guard = new PowReplayGuard(4);
		const nowMs = 10_000;
		assert.equal(guard.capacity, 4);
		for (const [pressureRatio, bits] of [[0, 16], [0.249, 16], [0.25, 18], [0.5, 20], [0.75, 22], [1, 22]]) {
			assert.equal(computeAdaptivePowBits(16, { pressureRatio }), bits);
		}
		guard.tryRecord('one', nowMs, nowMs + 2000);
		guard.tryRecord('two', nowMs, nowMs + 1000);
		assert.equal(guard.fillRatio(nowMs), 0.5);
		const opts = { nowMs, replayGuard: guard, pressureRatio: 0.25 };
		assert.equal(computeAdaptivePowBits(16, opts), 20);
		assert.equal(computeAdaptivePowBits(16, { ...opts, pressureRatio: 0.75 }), 22);
		assert.equal(computeAdaptivePowBits(19, { ...opts, maxBits: 20 }), 20);
		assert.equal(computeAdaptivePowBits(24), 22);
		assert.equal(computeAdaptivePowBits(0, opts), 0);
		assert.equal(guard.fillRatio(nowMs + 1000), 0.25);
		assert.equal(guard.fillRatio(nowMs + 2000), 0);
	});

	it('defaults TV pairing to 16 bits and clamps overrides', () => {
		const previous = process.env.TV_PAIR_POW_BITS;
		try {
			delete process.env.TV_PAIR_POW_BITS;
			assert.equal(getTvPairPowBits(), 16);
			for (const [value, expected] of [['', 16], ['bad', 16], ['-1', 0], ['0', 0], ['9', 9], ['32', 22]]) {
				process.env.TV_PAIR_POW_BITS = value;
				assert.equal(getTvPairPowBits(), expected);
			}
		} finally {
			if (previous === undefined) delete process.env.TV_PAIR_POW_BITS;
			else process.env.TV_PAIR_POW_BITS = previous;
		}
	});

	it('retains receipts across the full future-skew validity window and never evicts unexpired receipts', () => {
		const body = '{"kind":"playlist","title":"Skew"}';
		const t0Sec = 1_750_000_000;
		// Client mints a PoW timestamped +60s in the future.
		const futureHeader = solvePow(body, 10, t0Sec + 60);
		const guard = new PowReplayGuard(2);

		assert.deepEqual(
			verifyPowHeader(futureHeader, body, { requiredBits: 10, nowMs: t0Sec * 1000, replayGuard: guard }),
			{ ok: true }
		);
		// Shortly later it remains within the tightened skew window and MUST stay rejected as replayed.
		assert.deepEqual(
			verifyPowHeader(futureHeader, body, { requiredBits: 10, nowMs: (t0Sec + 90) * 1000, replayGuard: guard }),
			{ ok: false, reason: 'replayed' }
		);

		// Fill the guard to capacity (2 entries) with a second valid token.
		const secondHeader = solvePow(body + '2', 10, t0Sec + 60);
		assert.deepEqual(
			verifyPowHeader(secondHeader, body + '2', { requiredBits: 10, nowMs: t0Sec * 1000, replayGuard: guard }),
			{ ok: true }
		);

		// A third distinct unexpired token must fail closed with 'capacity' instead of evicting the first receipt.
		const thirdHeader = solvePow(body + '3', 10, t0Sec + 60);
		assert.deepEqual(
			verifyPowHeader(thirdHeader, body + '3', { requiredBits: 10, nowMs: t0Sec * 1000, replayGuard: guard }),
			{ ok: false, reason: 'capacity' }
		);
		// Original receipt must still be present and rejected as replayed!
		assert.deepEqual(
			verifyPowHeader(futureHeader, body, { requiredBits: 10, nowMs: (t0Sec + 100) * 1000, replayGuard: guard }),
			{ ok: false, reason: 'replayed' }
		);
	});
});
