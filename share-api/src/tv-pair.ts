import { randomBytes, randomInt, timingSafeEqual } from 'node:crypto';
import { isIPv4 } from 'node:net';
import { expandIpv6Hextets } from './ratelimit.js';

export const MAX_TV_PAIR_SESSIONS = 2_000;
export const TV_PAIR_PENDING_TTL_MS = 5 * 60 * 1000;
export const TV_PAIR_APPROVED_TTL_MS = 60 * 1000;
export const MAX_TV_PAIR_BODY_BYTES = 4 * 1024;
export const MAX_TV_PAIR_CODE_ATTEMPTS = 5;
export const MAX_TV_PAIR_POLL_FAILURES = 5;
export const TV_PAIR_SLOTS = ['pc', 'pi', 'phone'] as const;
export type TvPairSlot = (typeof TV_PAIR_SLOTS)[number];

const CONTROL_CHARS_RE = /[\x00-\x1f\x7f]/;
const CONTROL_OR_SPACE_RE = /[\s\x00-\x1f\x7f]/;
const DEFAULT_DEVICE_NAME = 'LG webOS TV';

export interface TvPairHostEntry {
	host: string;
	label: string;
	slot: TvPairSlot;
}

export interface TvPairApprovedPayload {
	host: string;
	hosts?: TvPairHostEntry[];
	token: string;
	label: string;
	slot: TvPairSlot;
	remote: boolean;
}

interface TvPairSession {
	code: string;
	pairId: string;
	pollSecret: string;
	device: string;
	status: 'pending' | 'approved';
	createdAt: number;
	expiresAt: number;
	payload?: TvPairApprovedPayload;
	infoAttempts: number;
	failedApproveAttempts: number;
	pollFailures: number;
}

export interface TvPairStoreOptions {
	maxSessions?: number;
	pendingTtlMs?: number;
	approvedTtlMs?: number;
	maxCodeAttempts?: number;
	maxPollFailures?: number;
	now?: () => number;
}

export type TvPairStartResult =
	| { ok: true; code: string; pair_id: string; poll_secret: string; expires_in: number }
	| { ok: false; status: number; error: string };

export type TvPairInfoResult =
	| { ok: true; valid: true; device: string; expires_in: number }
	| { ok: false; status: 404 | 429; error: string };

export type TvPairApproveResult =
	| { ok: true }
	| { ok: false; status: 400 | 404 | 409 | 429; error: string };

export type TvPairPollResult =
	| { ok: true; status: 'pending'; expires_in: number }
	| ({ ok: true; status: 'approved' } & TvPairApprovedPayload)
	| { ok: false; status: 400 | 403 | 429; error: string }
	| { ok: false; status: 404; body: { status: 'expired' } };

function constantTimeEquals(a: string, b: string): boolean {
	const ba = Buffer.from(a, 'utf8');
	const bb = Buffer.from(b, 'utf8');
	if (ba.length !== bb.length) return false;
	return timingSafeEqual(ba, bb);
}

export function normalizePairCode(raw: unknown): string | null {
	if (typeof raw !== 'string') return null;
	const cleaned = raw.replace(/[\s-]+/g, '');
	return /^\d{6}$/.test(cleaned) ? cleaned : null;
}

function sanitizeShortText(raw: unknown, fallback: string, maxLen = 64): string | null {
	if (raw === undefined || raw === null) return fallback;
	if (typeof raw !== 'string') return null;
	const cleaned = raw.replace(/[\x00-\x1f\x7f]+/g, ' ').trim();
	if (!cleaned) return fallback;
	return cleaned.slice(0, maxLen);
}

function validDomain(name: string): boolean {
	const labels = name.split('.');
	return labels.length > 1 && labels.every((label) => /^[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?$/.test(label));
}

export function validatePairHost(raw: unknown): string | null {
	if (typeof raw !== 'string' || raw.length > 256 || CONTROL_OR_SPACE_RE.test(raw)) return null;
	// Reject userinfo, escapes and paths before URL can normalize them away.
	const authority = /^https?:\/\/(\[[a-f\d:.]+\]|[a-z\d.-]+)(?::\d{1,5})?\/?$/i.exec(raw);
	if (!authority) return null;
	let parsed: URL;
	try {
		parsed = new URL(raw);
	} catch {
		return null;
	}
	if (parsed.port === '0') return null;
	const host = parsed.hostname;
	if (isIPv4(host)) {
		// Exclude alternate numeric forms such as octal or abbreviated addresses.
		if (host !== authority[1]) return null;
		const [a, b] = host.split('.').map(Number);
		const lan = a === 10 || (a === 172 && b >= 16 && b <= 31) || (a === 192 && b === 168);
		return lan ? parsed.origin : null;
	}
	if (host.startsWith('[')) {
		const [first] = expandIpv6Hextets(host.slice(1, -1));
		return (first & 0xfe00) === 0xfc00 ? parsed.origin : null;
	}
	if (!validDomain(host) || host.endsWith('.localhost')) return null;
	if (/\.(?:local|lan|home|home\.arpa)$/.test(host)) return parsed.origin;
	if (parsed.protocol !== 'https:') return null;
	for (const entry of (process.env.TV_PAIR_ALLOWED_HOST_DOMAINS ?? '').split(',')) {
		const domain = entry.trim().toLowerCase().replace(/^\./, '');
		if (validDomain(domain) && (host === domain || host.endsWith('.' + domain))) return parsed.origin;
	}
	return null;
}

export function validatePairToken(raw: unknown): string | null {
	if (typeof raw !== 'string') return null;
	if (CONTROL_CHARS_RE.test(raw)) return null;
	const trimmed = raw.trim();
	if (!trimmed.startsWith('nk_') || trimmed.length < 4 || trimmed.length > 256) return null;
	if (CONTROL_OR_SPACE_RE.test(trimmed)) return null;
	return trimmed;
}

export function validatePairStart(input: unknown): { ok: true; device: string } | { ok: false; status: 400; error: string } {
	if (input === undefined) return { ok: true, device: DEFAULT_DEVICE_NAME };
	if (!input || typeof input !== 'object' || Array.isArray(input)) {
		return { ok: false, status: 400, error: 'Invalid request body' };
	}
	const device = (input as Record<string, unknown>).device;
	if (device == null) return { ok: true, device: DEFAULT_DEVICE_NAME };
	if (typeof device !== 'string' || CONTROL_CHARS_RE.test(device)) {
		return { ok: false, status: 400, error: 'Invalid device name' };
	}
	return { ok: true, device: device.trim().slice(0, 64) || DEFAULT_DEVICE_NAME };
}

const CODE_LOCKED = { ok: false, status: 429, error: 'Too many attempts for this code' } as const;

export class TvPairStore {
	private readonly byId = new Map<string, TvPairSession>();
	private readonly byCode = new Map<string, TvPairSession>();
	private readonly maxSessions: number;
	private readonly pendingTtlMs: number;
	private readonly approvedTtlMs: number;
	private readonly now: () => number;
	private readonly maxCodeAttempts: number;
	private readonly maxPollFailures: number;
	private readonly lockedCodes = new Map<string, number>();

	constructor(options: TvPairStoreOptions = {}) {
		this.maxSessions = Math.max(1, options.maxSessions ?? MAX_TV_PAIR_SESSIONS);
		this.pendingTtlMs = Math.max(1_000, options.pendingTtlMs ?? TV_PAIR_PENDING_TTL_MS);
		this.approvedTtlMs = Math.max(1_000, options.approvedTtlMs ?? TV_PAIR_APPROVED_TTL_MS);
		this.now = options.now ?? (() => Date.now());
		this.maxCodeAttempts = Math.max(1, options.maxCodeAttempts ?? MAX_TV_PAIR_CODE_ATTEMPTS);
		this.maxPollFailures = Math.max(1, options.maxPollFailures ?? MAX_TV_PAIR_POLL_FAILURES);
	}

	get size(): number {
		this.pruneExpired();
		return this.byId.size;
	}

	get capacity(): number {
		return this.maxSessions;
	}

	private deleteSession(session: TvPairSession): void {
		if (this.byId.get(session.pairId) === session) {
			this.byId.delete(session.pairId);
		}
		if (this.byCode.get(session.code) === session) {
			this.byCode.delete(session.code);
		}
	}

	pruneExpired(): number {
		const ts = this.now();
		let removed = 0;
		for (const session of this.byId.values()) {
			if (session.expiresAt <= ts) {
				this.deleteSession(session);
				removed++;
			}
		}
		for (const [code, expiresAt] of this.lockedCodes) {
			if (expiresAt <= ts) this.lockedCodes.delete(code);
		}
		return removed;
	}

	private isLocked(code: string): boolean {
		return (this.lockedCodes.get(code) ?? 0) > this.now();
	}

	private lockCode(session: TvPairSession): typeof CODE_LOCKED {
		if (this.lockedCodes.size >= this.maxSessions * 2) {
			const oldest = this.lockedCodes.keys().next().value;
			if (oldest !== undefined) this.lockedCodes.delete(oldest);
		}
		this.lockedCodes.set(session.code, session.expiresAt);
		this.deleteSession(session);
		return CODE_LOCKED;
	}

	start(input?: unknown): TvPairStartResult {
		const validated = validatePairStart(input);
		if (!validated.ok) return validated;
		this.pruneExpired();

		if (this.byId.size >= this.maxSessions) {
			return { ok: false, status: 503, error: 'Too many active pairing sessions' };
		}

		let code = '';
		for (let attempt = 0; attempt < 32; attempt++) {
			const candidate = randomInt(0, 1_000_000).toString().padStart(6, '0');
			if (!this.byCode.has(candidate) && !this.lockedCodes.has(candidate)) {
				code = candidate;
				break;
			}
		}
		if (!code) {
			return { ok: false, status: 503, error: 'Unable to allocate pairing code' };
		}

		let pairId = '';
		for (let attempt = 0; attempt < 8; attempt++) {
			const candidate = randomBytes(18).toString('base64url');
			if (!this.byId.has(candidate)) {
				pairId = candidate;
				break;
			}
		}
		if (!pairId) {
			return { ok: false, status: 503, error: 'Unable to allocate session id' };
		}

		const pollSecret = randomBytes(24).toString('base64url');
		const ts = this.now();
		const session: TvPairSession = {
			code,
			pairId,
			pollSecret,
			device: validated.device,
			status: 'pending',
			createdAt: ts,
			expiresAt: ts + this.pendingTtlMs,
			infoAttempts: 0,
			failedApproveAttempts: 0,
			pollFailures: 0
		};

		this.byId.set(pairId, session);
		this.byCode.set(code, session);

		return {
			ok: true,
			code,
			pair_id: pairId,
			poll_secret: pollSecret,
			expires_in: Math.max(1, Math.round(this.pendingTtlMs / 1000))
		};
	}

	info(rawCode: unknown): TvPairInfoResult {
		const code = normalizePairCode(rawCode);
		if (!code) {
			return { ok: false, status: 404, error: 'Code not found or expired' };
		}
		if (this.isLocked(code)) return CODE_LOCKED;
		const session = this.byCode.get(code);
		const ts = this.now();
		if (!session || session.expiresAt <= ts) {
			if (session) this.deleteSession(session);
			return { ok: false, status: 404, error: 'Code not found or expired' };
		}
		if (session.status !== 'pending') {
			return { ok: false, status: 404, error: 'Code not found or expired' };
		}
		if (++session.infoAttempts > this.maxCodeAttempts) return this.lockCode(session);
		return {
			ok: true,
			valid: true,
			device: session.device,
			expires_in: Math.max(1, Math.ceil((session.expiresAt - ts) / 1000))
		};
	}

	approve(input: unknown): TvPairApproveResult {
		if (!input || typeof input !== 'object' || Array.isArray(input)) {
			return { ok: false, status: 400, error: 'Invalid request body' };
		}
		const rec = input as Record<string, unknown>;
		const code = normalizePairCode(rec.code);
		if (!code) return { ok: false, status: 400, error: 'Invalid pairing code' };
		if (this.isLocked(code)) return CODE_LOCKED;
		const session = this.byCode.get(code);
		const ts = this.now();
		if (!session || session.expiresAt <= ts) {
			if (session) this.deleteSession(session);
			return { ok: false, status: 404, error: 'Code not found or expired' };
		}
		if (session.status !== 'pending') return { ok: false, status: 409, error: 'Code already approved' };

		const failure = (error: string): TvPairApproveResult => {
			if (++session.failedApproveAttempts >= this.maxCodeAttempts) return this.lockCode(session);
			return { ok: false, status: 400, error };
		};
		const host = validatePairHost(rec.host);
		if (!host) return failure('Invalid host URL');
		const token = validatePairToken(rec.token);
		if (!token) return failure('Invalid guest token');
		const slot = rec.slot ?? 'pc';
		if (typeof slot !== 'string' || !(TV_PAIR_SLOTS as readonly string[]).includes(slot)) {
			return failure('Invalid device slot');
		}
		const label = sanitizeShortText(rec.label, '', 64);
		if (label === null) return failure('Invalid label');
		const remote = rec.remote ?? false;
		if (typeof remote !== 'boolean') return failure('Invalid remote flag');

		let hosts: TvPairHostEntry[] | undefined;
		if (Array.isArray(rec.hosts)) {
			const parsed: TvPairHostEntry[] = [];
			for (const item of rec.hosts.slice(0, 12)) {
				if (!item || typeof item !== 'object' || Array.isArray(item)) continue;
				const hrec = item as Record<string, unknown>;
				const h = validatePairHost(hrec.host);
				if (!h || parsed.some((x) => x.host === h)) continue;
				const hs: TvPairSlot =
					typeof hrec.slot === 'string' && (TV_PAIR_SLOTS as readonly string[]).includes(hrec.slot)
						? (hrec.slot as TvPairSlot)
						: 'pc';
				parsed.push({ host: h, label: sanitizeShortText(hrec.label, '', 64) ?? '', slot: hs });
			}
			if (parsed.length) hosts = parsed;
		}

		session.status = 'approved';
		session.payload = { host, ...(hosts && { hosts }), token, label, slot: slot as TvPairSlot, remote };
		session.expiresAt = ts + this.approvedTtlMs;
		return { ok: true };
	}

	poll(pairId: unknown, pollSecret: unknown): TvPairPollResult {
		if (
			typeof pairId !== 'string' ||
			!pairId ||
			pairId.length > 64 ||
			typeof pollSecret !== 'string' ||
			!pollSecret ||
			pollSecret.length > 128
		) {
			return { ok: false, status: 400, error: 'Missing id or secret' };
		}

		const session = this.byId.get(pairId);
		const ts = this.now();
		if (!session || session.expiresAt <= ts) {
			if (session) this.deleteSession(session);
			return { ok: false, status: 404, body: { status: 'expired' } };
		}

		if (!constantTimeEquals(pollSecret, session.pollSecret)) {
			session.pollFailures++;
			if (session.pollFailures >= this.maxPollFailures) {
				this.deleteSession(session);
				return { ok: false, status: 429, error: 'Too many invalid poll attempts' };
			}
			return { ok: false, status: 403, error: 'Invalid poll secret' };
		}

		if (session.status === 'approved' && session.payload) {
			const payload = session.payload;
			this.deleteSession(session);
			return {
				ok: true,
				status: 'approved',
				host: payload.host,
				...(payload.hosts ? { hosts: payload.hosts } : {}),
				token: payload.token,
				label: payload.label,
				slot: payload.slot,
				remote: payload.remote
			};
		}

		return {
			ok: true,
			status: 'pending',
			expires_in: Math.max(1, Math.ceil((session.expiresAt - ts) / 1000))
		};
	}
}

export const defaultTvPairStore = new TvPairStore();
