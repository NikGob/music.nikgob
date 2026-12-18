import { createHash } from 'node:crypto';

export const DEFAULT_POW_BITS = 16;
export const MAX_POW_CLOCK_SKEW_SEC = 300;
const DEFAULT_REPLAY_TTL_MS = (2 * MAX_POW_CLOCK_SKEW_SEC + 60) * 1000;
const MAX_REPLAY_ENTRIES = 20_000;

export interface ParsedPow {
	version: string;
	timestampSec: number;
	bits: number;
	nonce: string;
}

export function getPowBits(): number {
	const raw = process.env.SHARE_POW_BITS;
	if (raw === undefined || raw.trim() === '') return DEFAULT_POW_BITS;
	const parsed = Number.parseInt(raw.trim(), 10);
	if (!Number.isFinite(parsed)) return DEFAULT_POW_BITS;
	return Math.max(0, Math.min(24, parsed));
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
	private lastCleanup = Date.now();
	private readonly maxEntries: number;

	constructor(maxEntries = MAX_REPLAY_ENTRIES) {
		this.maxEntries = Math.max(1, maxEntries);
	}

	get size(): number {
		return this.seen.size;
	}

	tryRecord(
		tokenKey: string,
		nowMs = Date.now(),
		expiresAtMs = nowMs + DEFAULT_REPLAY_TTL_MS
	): 'ok' | 'replayed' | 'full' {
		this.cleanupIfNeeded(nowMs);
		const exp = this.seen.get(tokenKey);
		if (exp !== undefined) {
			if (exp > nowMs) return 'replayed';
			this.seen.delete(tokenKey);
		}
		if (this.seen.size >= this.maxEntries) {
			this.evictExpired(nowMs);
			if (this.seen.size >= this.maxEntries) {
				// Never evict unexpired receipts — fail closed instead of allowing replays.
				return 'full';
			}
		}
		this.seen.set(tokenKey, Math.max(expiresAtMs, nowMs + 1000));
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
	}

	private cleanupIfNeeded(nowMs: number): void {
		if (nowMs - this.lastCleanup < 60_000) return;
		this.lastCleanup = nowMs;
		this.evictExpired(nowMs);
	}

	private evictExpired(nowMs: number): void {
		for (const [k, exp] of this.seen) {
			if (exp <= nowMs) this.seen.delete(k);
		}
	}
}

export const defaultPowReplayGuard = new PowReplayGuard();

export interface VerifyPowResult {
	ok: boolean;
	reason?: 'missing' | 'malformed' | 'expired' | 'insufficient_bits' | 'invalid_hash' | 'replayed' | 'capacity';
}

export function verifyPowHeader(
	header: unknown,
	rawBody: string | Buffer,
	opts?: {
		requiredBits?: number;
		nowMs?: number;
		replayGuard?: PowReplayGuard | null;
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
	if (guard) {
		const replayKey = `${parsed.timestampSec}:${parsed.bits}:${bodyHash}:${parsed.nonce}`;
		// Retain the receipt until the token's timestamp + max clock drift window has completely expired.
		const receiptExpiresAtMs = (parsed.timestampSec + MAX_POW_CLOCK_SKEW_SEC + 2) * 1000;
		const status = guard.tryRecord(replayKey, nowMs, receiptExpiresAtMs);
		if (status === 'replayed') {
			return { ok: false, reason: 'replayed' };
		}
		if (status === 'full') {
			return { ok: false, reason: 'capacity' };
		}
	}

	return { ok: true };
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
