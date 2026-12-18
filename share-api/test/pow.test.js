import assert from 'node:assert/strict';
import { describe, it } from 'node:test';
import {
	countLeadingZeroBits,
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

	it('retains receipts across the full future-skew validity window and never evicts unexpired receipts', () => {
		const body = '{"kind":"playlist","title":"Skew"}';
		const t0Sec = 1_750_000_000;
		// Client mints a PoW timestamped +300s in the future (still valid at t0 and up to t0 + 600s).
		const futureHeader = solvePow(body, 10, t0Sec + 300);
		const guard = new PowReplayGuard(2);

		assert.deepEqual(
			verifyPowHeader(futureHeader, body, { requiredBits: 10, nowMs: t0Sec * 1000, replayGuard: guard }),
			{ ok: true }
		);
		// 450 seconds later (past the old 360s TTL!), the token is still within timestamp + 300s and MUST stay rejected as replayed.
		assert.deepEqual(
			verifyPowHeader(futureHeader, body, { requiredBits: 10, nowMs: (t0Sec + 450) * 1000, replayGuard: guard }),
			{ ok: false, reason: 'replayed' }
		);

		// Fill the guard to capacity (2 entries) with a second valid token.
		const secondHeader = solvePow(body + '2', 10, t0Sec + 300);
		assert.deepEqual(
			verifyPowHeader(secondHeader, body + '2', { requiredBits: 10, nowMs: t0Sec * 1000, replayGuard: guard }),
			{ ok: true }
		);

		// A third distinct unexpired token must fail closed with 'capacity' instead of evicting the first receipt.
		const thirdHeader = solvePow(body + '3', 10, t0Sec + 300);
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
