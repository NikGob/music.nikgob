import { createHash } from 'node:crypto';

export const DEFAULT_POW_BITS = 16;
export const MAX_POW_CLOCK_SKEW_SEC = 60;
export const DEFAULT_REPLAY_TTL_MS = (2 * MAX_POW_CLOCK_SKEW_SEC + 60) * 1000;
const MAX_REPLAY_ENTRIES = 20_000;

export interface ParsedPow {
	version: string;
	timestampSec: number;
	bits: number;
	nonce: string;
}

function configuredBits(raw: string | undefined, max: number): number {
	if (!raw?.trim()) return DEFAULT_POW_BITS;
	const bits = Number(raw);
	return Number.isInteger(bits) ? Math.max(0, Math.min(max, bits)) : DEFAULT_POW_BITS;
}

export function getPowBits(): number {
	return configuredBits(process.env.SHARE_POW_BITS, 24);
}

export function getTvPairPowBits(): number {
	return configuredBits(process.env.TV_PAIR_POW_BITS, 22);
}

export function countLeadingZeroBits(buf: Buffer): number {
	let bits = 0;
	for (let i = 0; i < buf.length; i++) {
		const b = buf[i];
		if (b === 0) {
			bits += 8;
			continue;
		}
		bits += Math.clz32(b) - 24;
		break;
	}
	return bits;
}

export function hashBodyHex(body: string | Buffer): string {
	return createHash('sha256').update(body).digest('hex');
}

export function powPreimage(timestampSec: number, bits: number, bodyHashHex: string, nonce: string): string {
	return `nikgob-pow:v1:${timestampSec}:${bits}:${bodyHashHex}:${nonce}`;
}

export function parsePowHeader(raw: unknown): ParsedPow | null {
	if (typeof raw !== 'string') return null;
	const trimmed = raw.trim();
	if (!trimmed || trimmed.length > 96) return null;
	const parts = trimmed.split(':');
	if (parts.length !== 4) return null;
	const [version, tsStr, bitsStr, nonce] = parts;
	if (version !== 'v1') return null;
	if (!/^\d{9,12}$/.test(tsStr)) return null;
	if (!/^\d{1,2}$/.test(bitsStr)) return null;
	if (!/^[a-zA-Z0-9_-]{1,32}$/.test(nonce)) return null;
	const timestampSec = Number.parseInt(tsStr, 10);
	const bits = Number.parseInt(bitsStr, 10);
	if (!Number.isSafeInteger(timestampSec) || !Number.isSafeInteger(bits) || bits < 0 || bits > 32) {
		return null;
	}
	return { version, timestampSec, bits, nonce };
}

export class PowReplayGuard {
	private readonly seen = new Map<string, number>();
	private nextExpiry = Infinity;
	private readonly maxEntries: number;

	constructor(maxEntries = MAX_REPLAY_ENTRIES) {
		this.maxEntries = Math.max(1, maxEntries);
	}

	get size(): number {
		return this.seen.size;
	}

	get capacity(): number {
		return this.maxEntries;
	}

	fillRatio(nowMs = Date.now()): number {
		this.cleanupIfNeeded(nowMs);
		return this.seen.size / this.capacity;
	}

	has(tokenKey: string, nowMs = Date.now()): boolean {
		const expiry = this.seen.get(tokenKey);
		return expiry !== undefined && expiry > nowMs;
	}

	tryRecord(
		tokenKey: string,
		nowMs = Date.now(),
		expiresAtMs = nowMs + DEFAULT_REPLAY_TTL_MS
	): 'ok' | 'replayed' | 'full' {
		this.cleanupIfNeeded(nowMs);
		if (this.has(tokenKey, nowMs)) return 'replayed';
		// Fail closed instead of evicting valid receipts.
		if (this.seen.size >= this.capacity) return 'full';
		const expiry = Math.max(expiresAtMs, nowMs + 1000);
		this.seen.set(tokenKey, expiry);
		this.nextExpiry = Math.min(this.nextExpiry, expiry);
		return 'ok';
	}

	checkAndRecord(
		tokenKey: string,
		nowMs = Date.now(),
		expiresAtMs = nowMs + DEFAULT_REPLAY_TTL_MS
	): boolean {
		return this.tryRecord(tokenKey, nowMs, expiresAtMs) === 'ok';
	}

	clear(): void {
		this.seen.clear();
		this.nextExpiry = Infinity;
	}

	private cleanupIfNeeded(nowMs: number): void {
		// Expiries depend on client timestamps and can arrive out of order.
		if (nowMs < this.nextExpiry) return;
		this.nextExpiry = Infinity;
		for (const [key, expiry] of this.seen) {
			if (expiry <= nowMs) this.seen.delete(key);
			else this.nextExpiry = Math.min(this.nextExpiry, expiry);
		}
	}
}

export const defaultPowReplayGuard = new PowReplayGuard();

export interface VerifyPowResult {
	ok: boolean;
	reason?: 'missing' | 'malformed' | 'expired' | 'insufficient_bits' | 'invalid_hash' | 'replayed' | 'capacity';
	replayKey?: string;
	receiptExpiresAtMs?: number;
}

export function verifyPowHeader(
	header: unknown,
	rawBody: string | Buffer,
	opts?: {
		requiredBits?: number;
		nowMs?: number;
		replayGuard?: PowReplayGuard | null;
		recordReplay?: boolean;
	}
): VerifyPowResult {
	const requiredBits = opts?.requiredBits ?? getPowBits();
	if (requiredBits <= 0) return { ok: true };

	if (typeof header !== 'string' || !header.trim()) {
		return { ok: false, reason: 'missing' };
	}
	const parsed = parsePowHeader(header);
	if (!parsed) {
		return { ok: false, reason: 'malformed' };
	}

	const nowMs = opts?.nowMs ?? Date.now();
	const nowSec = Math.floor(nowMs / 1000);
	if (Math.abs(nowSec - parsed.timestampSec) > MAX_POW_CLOCK_SKEW_SEC) {
		return { ok: false, reason: 'expired' };
	}

	if (parsed.bits < requiredBits) {
		return { ok: false, reason: 'insufficient_bits' };
	}

	const bodyHash = hashBodyHex(rawBody);
	const preimage = powPreimage(parsed.timestampSec, parsed.bits, bodyHash, parsed.nonce);
	const digest = createHash('sha256').update(preimage).digest();
	if (countLeadingZeroBits(digest) < requiredBits) {
		return { ok: false, reason: 'invalid_hash' };
	}

	const guard = opts?.replayGuard === undefined ? defaultPowReplayGuard : opts.replayGuard;
	const replayKey = `${parsed.timestampSec}:${parsed.bits}:${bodyHash}:${parsed.nonce}`;
	// Keep the receipt through the last second of the timestamp's validity.
	const receiptExpiresAtMs = (parsed.timestampSec + MAX_POW_CLOCK_SKEW_SEC + 2) * 1000;
	if (opts?.recordReplay === false) {
		if (guard?.has(replayKey, nowMs)) return { ok: false, reason: 'replayed' };
		return { ok: true, replayKey, receiptExpiresAtMs };
	}
	if (guard) {
		const status = recordPowReceipt(guard, replayKey, receiptExpiresAtMs, nowMs);
		if (status === 'replayed') return { ok: false, reason: 'replayed' };
		if (status === 'full') return { ok: false, reason: 'capacity' };
	}
	return { ok: true };
}

export function recordPowReceipt(
	guard: PowReplayGuard,
	replayKey: string,
	receiptExpiresAtMs: number,
	nowMs = Date.now()
): 'ok' | 'replayed' | 'full' {
	return guard.tryRecord(replayKey, nowMs, receiptExpiresAtMs);
}

export function computeAdaptivePowBits(
	baseBits: number,
	opts?: { replayGuard?: PowReplayGuard | null; pressureRatio?: number; maxBits?: number; nowMs?: number }
): number {
	if (baseBits <= 0) return 0;
	const maxBits = Math.max(0, opts?.maxBits ?? 22);
	const load = Math.max(opts?.replayGuard?.fillRatio(opts?.nowMs) ?? 0, opts?.pressureRatio ?? 0);
	const increment = load >= 0.75 ? 6 : load >= 0.5 ? 4 : load >= 0.25 ? 2 : 0;
	return Math.min(maxBits, baseBits + increment);
}

/**
 * Solves a Hashcash v1 PoW header for `rawBody` at `bits` leading zero bits.
 * Primarily used by tests and CLI tooling.
 */
export function solvePow(
	rawBody: string | Buffer,
	bits = DEFAULT_POW_BITS,
	timestampSec = Math.floor(Date.now() / 1000)
): string {
	const clampedBits = Math.max(0, Math.min(24, bits));
	const bodyHash = hashBodyHex(rawBody);
	for (let nonce = 0; ; nonce++) {
		const nonceStr = nonce.toString(36);
		const preimage = powPreimage(timestampSec, clampedBits, bodyHash, nonceStr);
		const digest = createHash('sha256').update(preimage).digest();
		if (countLeadingZeroBits(digest) >= clampedBits) {
			return `v1:${timestampSec}:${clampedBits}:${nonceStr}`;
		}
	}
}
