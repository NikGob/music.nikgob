interface Bucket {
	timestamps: number[];
}

export class SlidingWindowLimiter {
	private readonly buckets = new Map<string, Bucket>();
	private lastCleanup = Date.now();
	private readonly maxRequests: number;
	private readonly windowMs: number;

	constructor(maxRequests: number, windowMs: number) {
		this.maxRequests = maxRequests;
		this.windowMs = windowMs;
	}

	check(key: string): { allowed: boolean; retryAfterSec: number; remaining: number } {
		const now = Date.now();
		this.cleanupIfNeeded(now);

		const cutoff = now - this.windowMs;
		let bucket = this.buckets.get(key);
		if (!bucket) {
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

	private cleanupIfNeeded(now: number): void {
		if (now - this.lastCleanup < 60_000 && this.buckets.size < 5000) return;
		this.lastCleanup = now;
		const cutoff = now - this.windowMs;
		for (const [k, b] of this.buckets) {
			if (b.timestamps.length === 0 || b.timestamps[b.timestamps.length - 1] <= cutoff) {
				this.buckets.delete(k);
			}
		}
	}
}

export const shareCreateLimiter = new SlidingWindowLimiter(30, 10 * 60 * 1000);
export const shareBurstLimiter = new SlidingWindowLimiter(8, 30 * 1000);
export const trackResolveLimiter = new SlidingWindowLimiter(40, 10 * 60 * 1000);
