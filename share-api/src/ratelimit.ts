import { isIP } from 'node:net';

interface Bucket {
	timestamps: number[];
}

/** Expand a canonical IPv6 address, including the zero hextets hidden by ::. */
export function expandIpv6Hextets(address: string): number[] {
	const [left, right] = address.split('::');
	const head = left ? left.split(':') : [];
	const tail = right ? right.split(':') : [];
	return [...head, ...Array(8 - head.length - tail.length).fill('0'), ...tail].map((h) => Number.parseInt(h, 16));
}

export function parseClientIp(raw: unknown): string | null {
	if (typeof raw !== 'string' || !raw || raw.length > 64 || /[\s%\x00-\x1f\x7f]/.test(raw)) return null;
	const endpoint = /^\[([^\]]+)\](?::(\d{1,5}))?$/.exec(raw) ?? /^([\d.]+):(\d{1,5})$/.exec(raw);
	if (endpoint && Number(endpoint[2]) > 65535) return null;
	const ip = endpoint?.[1] ?? raw;
	const family = isIP(ip);
	if (family === 4) return ip;
	if (family !== 6) return null;

	// URL canonicalizes both dotted and hexadecimal IPv4-mapped IPv6 suffixes.
	const canonical = new URL('http://[' + ip + ']').hostname.slice(1, -1);
	const mapped = /^::ffff:([\da-f]+):([\da-f]+)$/.exec(canonical);
	if (!mapped) return canonical;
	const hi = Number.parseInt(mapped[1], 16);
	const lo = Number.parseInt(mapped[2], 16);
	return [hi >> 8, hi & 255, lo >> 8, lo & 255].join('.');
}

/** Group IPv6 visitors by subnet only after checking the exact proxy peer. */
export function parseNormalizedIp(rawIp: string): string | null {
	const ip = parseClientIp(rawIp);
	if (!ip?.includes(':')) return ip;
	const prefix = expandIpv6Hextets(ip).slice(0, 4).map((h) => h.toString(16)).join(':');
	return prefix + '::/64';
}

export function normalizeClientIp(rawIp: string): string {
	return parseNormalizedIp(rawIp) ?? 'unknown';
}

const DEFAULT_MAX_BUCKETS = 10_000;
const PRUNE_BATCH_SIZE = 64;

export class SlidingWindowLimiter {
	private readonly buckets = new Map<string, Bucket>();
	private lastCleanup = Date.now();
	private pruneCursor: IterableIterator<[string, Bucket]> | null = null;
	private readonly maxRequests: number;
	private readonly windowMs: number;
	private readonly maxBuckets: number;

	constructor(maxRequests: number, windowMs: number, maxBuckets = DEFAULT_MAX_BUCKETS) {
		this.maxRequests = maxRequests;
		this.windowMs = windowMs;
		this.maxBuckets = Math.max(1, maxBuckets);
	}

	get size(): number {
		return this.buckets.size;
	}

	utilization(key: string): number {
		if (this.maxRequests <= 0) return 1;
		return (this.maxRequests - this.peek(key).remaining) / this.maxRequests;
	}

	peek(key: string): { allowed: boolean; retryAfterSec: number; remaining: number } {
		const now = Date.now();
		this.cleanupChunkIfNeeded(now);

		const bucket = this.buckets.get(key);
		if (!bucket) {
			return { allowed: true, retryAfterSec: 0, remaining: this.maxRequests };
		}

		const cutoff = now - this.windowMs;
		let firstValid = 0;
		while (firstValid < bucket.timestamps.length && bucket.timestamps[firstValid] <= cutoff) {
			firstValid++;
		}
		if (firstValid > 0) {
			bucket.timestamps.splice(0, firstValid);
		}
		if (bucket.timestamps.length === 0) {
			this.buckets.delete(key);
			return { allowed: true, retryAfterSec: 0, remaining: this.maxRequests };
		}

		if (bucket.timestamps.length >= this.maxRequests) {
			const oldest = bucket.timestamps[0] ?? now;
			const retryAfterSec = Math.max(1, Math.ceil((oldest + this.windowMs - now) / 1000));
			return { allowed: false, retryAfterSec, remaining: 0 };
		}

		return {
			allowed: true,
			retryAfterSec: 0,
			remaining: Math.max(0, this.maxRequests - bucket.timestamps.length)
		};
	}

	check(key: string): { allowed: boolean; retryAfterSec: number; remaining: number } {
		const now = Date.now();
		this.cleanupChunkIfNeeded(now);

		const cutoff = now - this.windowMs;
		let bucket = this.buckets.get(key);
		if (!bucket) {
			if (this.buckets.size >= this.maxBuckets) {
				this.pruneChunk(now, PRUNE_BATCH_SIZE * 2);
				if (this.buckets.size >= this.maxBuckets) {
					const oldestKey = this.buckets.keys().next().value;
					if (oldestKey !== undefined) this.buckets.delete(oldestKey);
				}
			}
			bucket = { timestamps: [] };
			this.buckets.set(key, bucket);
		}

		let firstValid = 0;
		while (firstValid < bucket.timestamps.length && bucket.timestamps[firstValid] <= cutoff) {
			firstValid++;
		}
		if (firstValid > 0) {
			bucket.timestamps.splice(0, firstValid);
		}

		if (bucket.timestamps.length >= this.maxRequests) {
			const oldest = bucket.timestamps[0] ?? now;
			const retryAfterSec = Math.max(1, Math.ceil((oldest + this.windowMs - now) / 1000));
			return { allowed: false, retryAfterSec, remaining: 0 };
		}

		bucket.timestamps.push(now);
		return {
			allowed: true,
			retryAfterSec: 0,
			remaining: Math.max(0, this.maxRequests - bucket.timestamps.length)
		};
	}

	private cleanupChunkIfNeeded(now: number): void {
		if (!this.pruneCursor && now - this.lastCleanup < 60_000) return;
		this.pruneChunk(now, PRUNE_BATCH_SIZE);
		if (!this.pruneCursor) {
			this.lastCleanup = now;
		}
	}

	private pruneChunk(now: number, maxSteps: number): void {
		if (this.buckets.size === 0) {
			this.pruneCursor = null;
			return;
		}
		if (!this.pruneCursor) {
			this.pruneCursor = this.buckets.entries();
		}
		const cutoff = now - this.windowMs;
		for (let i = 0; i < maxSteps; i++) {
			const next = this.pruneCursor.next();
			if (next.done) {
				this.pruneCursor = null;
				break;
			}
			const [k, b] = next.value;
			if (b.timestamps.length === 0 || b.timestamps[b.timestamps.length - 1] <= cutoff) {
				this.buckets.delete(k);
			}
		}
	}
}

function envPositiveInt(name: string, fallback: number): number {
	const raw = process.env[name];
	if (!raw) return fallback;
	const n = Number.parseInt(raw.trim(), 10);
	return Number.isFinite(n) && n > 0 ? n : fallback;
}

export const shareCreateLimiter = new SlidingWindowLimiter(30, 10 * 60 * 1000);
export const shareBurstLimiter = new SlidingWindowLimiter(8, 30 * 1000);
export const trackResolveLimiter = new SlidingWindowLimiter(40, 10 * 60 * 1000);
export const viewCountLimiter = new SlidingWindowLimiter(20, 60 * 1000);

// Stricter anti-DDoS limits for isolated ephemeral custom playlists (`POST /api/playlist-share`)
export const playlistBurstLimiter = new SlidingWindowLimiter(3, 60 * 1000);
export const playlistHourlyLimiter = new SlidingWindowLimiter(10, 60 * 60 * 1000);
export const playlistGlobalDailyLimiter = new SlidingWindowLimiter(
	envPositiveInt('PLAYLIST_DAILY_CAP', 500),
	24 * 60 * 60 * 1000
);

// Ephemeral in-memory TV Quick Connect pairing limits (`/api/tv-pair/*`)
export const tvPairStartLimiter = new SlidingWindowLimiter(15, 10 * 60 * 1000);
export const tvPairInfoLimiter = new SlidingWindowLimiter(30, 5 * 60 * 1000);
export const tvPairApproveLimiter = new SlidingWindowLimiter(15, 10 * 60 * 1000);
export const tvPairPollLimiter = new SlidingWindowLimiter(240, 5 * 60 * 1000);
export const tvPairCodeMissLimiter = new SlidingWindowLimiter(5, 10 * 60 * 1000);

// Diagnostic log upload limits (`POST /api/logs/upload`)
export const logUploadAuthFailLimiter = new SlidingWindowLimiter(20, 15 * 60 * 1000);
export const logUploadBurstLimiter = new SlidingWindowLimiter(5, 10 * 60 * 1000);
export const logUploadHourlyLimiter = new SlidingWindowLimiter(15, 60 * 60 * 1000);
export const logUploadGlobalDailyLimiter = new SlidingWindowLimiter(
	envPositiveInt('LOG_UPLOAD_DAILY_CAP', 60),
	24 * 60 * 60 * 1000
);
