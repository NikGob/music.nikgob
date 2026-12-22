import { randomBytes, randomInt, timingSafeEqual } from 'node:crypto';

export const MAX_TV_PAIR_SESSIONS = 2_000;
export const TV_PAIR_PENDING_TTL_MS = 5 * 60 * 1000;
export const TV_PAIR_APPROVED_TTL_MS = 60 * 1000;
export const MAX_TV_PAIR_BODY_BYTES = 4 * 1024;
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
}

export interface TvPairStoreOptions {
	maxSessions?: number;
	pendingTtlMs?: number;
	approvedTtlMs?: number;
	now?: () => number;
}

export type TvPairStartResult =
	| { ok: true; code: string; pair_id: string; poll_secret: string; expires_in: number }
	| { ok: false; status: number; error: string };

export type TvPairInfoResult =
	| { ok: true; valid: true; device: string; expires_in: number }
	| { ok: false; status: 404; error: string };

export type TvPairApproveResult =
	| { ok: true }
	| { ok: false; status: 400 | 404 | 409; error: string };

export type TvPairPollResult =
	| { ok: true; status: 'pending'; expires_in: number }
	| ({ ok: true; status: 'approved' } & TvPairApprovedPayload)
	| { ok: false; status: 400 | 403; error: string }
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

export function validatePairHost(raw: unknown): string | null {
	if (typeof raw !== 'string') return null;
	if (CONTROL_CHARS_RE.test(raw)) return null;
	const trimmed = raw.trim();
	if (!trimmed || trimmed.length > 256 || CONTROL_OR_SPACE_RE.test(trimmed)) return null;
	let parsed: URL;
	try {
		parsed = new URL(trimmed);
	} catch {
		return null;
	}
	if (parsed.protocol !== 'http:' && parsed.protocol !== 'https:') return null;
	if (!parsed.hostname || parsed.username || parsed.password) return null;
	return trimmed.replace(/\/+$/, '');
}

export function validatePairToken(raw: unknown): string | null {
	if (typeof raw !== 'string') return null;
	if (CONTROL_CHARS_RE.test(raw)) return null;
	const trimmed = raw.trim();
	if (!trimmed.startsWith('nk_') || trimmed.length < 4 || trimmed.length > 256) return null;
	if (CONTROL_OR_SPACE_RE.test(trimmed)) return null;
	return trimmed;
}

export class TvPairStore {
	private readonly byId = new Map<string, TvPairSession>();
	private readonly byCode = new Map<string, TvPairSession>();
	private readonly maxSessions: number;
	private readonly pendingTtlMs: number;
	private readonly approvedTtlMs: number;
	private readonly now: () => number;

	constructor(options: TvPairStoreOptions = {}) {
		this.maxSessions = Math.max(1, options.maxSessions ?? MAX_TV_PAIR_SESSIONS);
		this.pendingTtlMs = Math.max(1_000, options.pendingTtlMs ?? TV_PAIR_PENDING_TTL_MS);
		this.approvedTtlMs = Math.max(1_000, options.approvedTtlMs ?? TV_PAIR_APPROVED_TTL_MS);
		this.now = options.now ?? (() => Date.now());
	}

	get size(): number {
		this.pruneExpired();
		return this.byId.size;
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
		return removed;
	}

	start(input?: unknown): TvPairStartResult {
		this.pruneExpired();

		let device = DEFAULT_DEVICE_NAME;
		if (input !== undefined && input !== null) {
			if (typeof input !== 'object' || Array.isArray(input)) {
				return { ok: false, status: 400, error: 'Invalid request body' };
			}
			const rec = input as Record<string, unknown>;
			if (rec.device !== undefined && rec.device !== null) {
				if (typeof rec.device !== 'string' || CONTROL_CHARS_RE.test(rec.device)) {
					return { ok: false, status: 400, error: 'Invalid device name' };
				}
				const cleaned = rec.device.trim().slice(0, 64);
				if (cleaned) device = cleaned;
			}
		}

		if (this.byId.size >= this.maxSessions) {
			return { ok: false, status: 503, error: 'Too many active pairing sessions' };
		}

		let code = '';
		for (let attempt = 0; attempt < 32; attempt++) {
			const candidate = randomInt(0, 1_000_000).toString().padStart(6, '0');
			if (!this.byCode.has(candidate)) {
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
			device,
			status: 'pending',
			createdAt: ts,
			expiresAt: ts + this.pendingTtlMs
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
		const session = this.byCode.get(code);
		const ts = this.now();
		if (!session || session.expiresAt <= ts) {
			if (session) this.deleteSession(session);
			return { ok: false, status: 404, error: 'Code not found or expired' };
		}
		if (session.status !== 'pending') {
			return { ok: false, status: 404, error: 'Code not found or expired' };
		}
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
		if (!code) {
			return { ok: false, status: 400, error: 'Invalid pairing code' };
		}

		const host = validatePairHost(rec.host);
		if (!host) {
			return { ok: false, status: 400, error: 'Invalid host URL' };
		}

		const token = validatePairToken(rec.token);
		if (!token) {
			return { ok: false, status: 400, error: 'Invalid guest token' };
		}

		let slot: TvPairSlot = 'pc';
		if (rec.slot !== undefined && rec.slot !== null) {
			if (typeof rec.slot !== 'string' || !(TV_PAIR_SLOTS as readonly string[]).includes(rec.slot)) {
				return { ok: false, status: 400, error: 'Invalid device slot' };
			}
			slot = rec.slot as TvPairSlot;
		}

		const label = sanitizeShortText(rec.label, '', 64);
		if (label === null) {
			return { ok: false, status: 400, error: 'Invalid label' };
		}

		let remote = false;
		if (rec.remote !== undefined && rec.remote !== null) {
			if (typeof rec.remote !== 'boolean') {
				return { ok: false, status: 400, error: 'Invalid remote flag' };
			}
			remote = rec.remote;
		}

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
				const hl = sanitizeShortText(hrec.label, '', 64) ?? '';
				parsed.push({ host: h, label: hl, slot: hs });
			}
			if (parsed.length > 0) hosts = parsed;
		}

		const session = this.byCode.get(code);
		const ts = this.now();
		if (!session || session.expiresAt <= ts) {
			if (session) this.deleteSession(session);
			return { ok: false, status: 404, error: 'Code not found or expired' };
		}

		if (session.status !== 'pending') {
			return { ok: false, status: 409, error: 'Code already approved' };
		}

		session.status = 'approved';
		session.payload = hosts ? { host, hosts, token, label, slot, remote } : { host, token, label, slot, remote };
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
