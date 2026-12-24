interface Bucket {
	timestamps: number[];
}

function expandIpv6Hextets(addr: string): number[] | null {
	let cleaned = addr.toLowerCase().trim();
	const zoneIdx = cleaned.indexOf('%');
	if (zoneIdx !== -1) cleaned = cleaned.slice(0, zoneIdx);

	// Handle embedded IPv4 suffix (e.g. ::ffff:192.0.2.128)
	const lastColon = cleaned.lastIndexOf(':');
	if (lastColon !== -1 && cleaned.slice(lastColon + 1).includes('.')) {
		const v4Part = cleaned.slice(lastColon + 1);
		const octets = /^(\d{1,3})\.(\d{1,3})\.(\d{1,3})\.(\d{1,3})$/.exec(v4Part);
		if (!octets) return null;
		const nums = [Number(octets[1]), Number(octets[2]), Number(octets[3]), Number(octets[4])];
		if (nums.some((n) => n > 255)) return null;
		const hi = ((nums[0] << 8) | nums[1]).toString(16);
		const lo = ((nums[2] << 8) | nums[3]).toString(16);
		cleaned = `${cleaned.slice(0, lastColon)}:${hi}:${lo}`;
	}

	const doubleColonParts = cleaned.split('::');
	if (doubleColonParts.length > 2) return null;

	const left = doubleColonParts[0] ? doubleColonParts[0].split(':') : [];
	const right = doubleColonParts.length === 2 && doubleColonParts[1] ? doubleColonParts[1].split(':') : [];

	const missing = 8 - (left.length + right.length);
	if (doubleColonParts.length === 1 && missing !== 0) return null;
	if (doubleColonParts.length === 2 && missing < 0) return null;

	const full = [...left, ...Array.from({ length: Math.max(0, missing) }, () => '0'), ...right];
	if (full.length !== 8) return null;

	const out: number[] = [];
	for (const part of full) {
		if (!/^[0-9a-f]{1,4}$/.test(part)) return null;
		out.push(Number.parseInt(part, 16));
	}
	return out;
}

/**
 * Strictly parses and normalizes a client IP address for rate limiting:
 * - Unwraps IPv4-mapped IPv6 (`::ffff:1.2.3.4` or `::ffff:0102:0304`) to canonical IPv4.
 * - Masks IPv6 addresses to their `/64` subnet prefix (`h0:h1:h2:h3::/64`) so rotating
 *   interface identifiers within a residential/VPS `/64` cannot bypass rate limits.
 * - Returns `null` for any invalid/unparseable string so spoofed headers never allocate
 *   arbitrary rate-limit buckets.
 */
export function parseNormalizedIp(rawIp: string): string | null {
	let ip = (rawIp || '').trim().toLowerCase();
	if (!ip || ip === 'unknown' || ip.length > 64) return null;

	// Strip brackets and optional port: "[2001:db8::1]:443" or "1.2.3.4:12345"
	if (ip.startsWith('[')) {
		const end = ip.indexOf(']');
		if (end === -1) return null;
		const rest = ip.slice(end + 1);
		if (rest && !/^:\d{1,5}$/.test(rest)) return null;
		ip = ip.slice(1, end);
	} else if (ip.includes('.') && ip.includes(':') && ip.indexOf(':') === ip.lastIndexOf(':')) {
		const colon = ip.indexOf(':');
		const port = ip.slice(colon + 1);
		if (!/^\d{1,5}$/.test(port)) return null;
		ip = ip.slice(0, colon);
	}

	const v4Match = /^(\d{1,3})\.(\d{1,3})\.(\d{1,3})\.(\d{1,3})$/.exec(ip);
	if (v4Match) {
		const octets = [Number(v4Match[1]), Number(v4Match[2]), Number(v4Match[3]), Number(v4Match[4])];
		if (octets.every((n) => n <= 255)) {
			return octets.join('.');
		}
		return null;
	}

	if (ip.includes(':')) {
		const hextets = expandIpv6Hextets(ip);
		if (!hextets) return null;

		// IPv4-mapped IPv6 (::ffff:a.b.c.d) -> canonical IPv4
		if (
			hextets[0] === 0 &&
			hextets[1] === 0 &&
			hextets[2] === 0 &&
			hextets[3] === 0 &&
			hextets[4] === 0 &&
			hextets[5] === 0xffff
		) {
			const a = (hextets[6] >> 8) & 0xff;
			const b = hextets[6] & 0xff;
			const c = (hextets[7] >> 8) & 0xff;
			const d = hextets[7] & 0xff;
			return `${a}.${b}.${c}.${d}`;
		}

		// Mask to /64 subnet prefix (first 4 hextets)
		const prefix = hextets
			.slice(0, 4)
			.map((h) => h.toString(16))
			.join(':');
		return `${prefix}::/64`;
	}

	return null;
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

// Diagnostic log upload limits (`POST /api/logs/upload`)
export const logUploadAuthFailLimiter = new SlidingWindowLimiter(20, 15 * 60 * 1000);
export const logUploadBurstLimiter = new SlidingWindowLimiter(5, 10 * 60 * 1000);
export const logUploadHourlyLimiter = new SlidingWindowLimiter(15, 60 * 60 * 1000);
export const logUploadGlobalDailyLimiter = new SlidingWindowLimiter(
	envPositiveInt('LOG_UPLOAD_DAILY_CAP', 60),
	24 * 60 * 60 * 1000
);
