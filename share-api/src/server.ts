import { timingSafeEqual } from 'node:crypto';
import { createServer, type IncomingMessage, type ServerResponse } from 'node:http';
import { pathToFileURL } from 'node:url';
import {
	awaitPendingEnrichment,
	buildCardPageData,
	cardCanonicalUrl,
	cardShortUrl,
	CatalogVerificationError,
	createOrGetShareCard,
	createOrGetSharedPlaylist,
	defaultCardDeps,
	PlaylistIsolationError,
	repairCardSeedIfNeeded,
	resolveChildTrackCard,
	type CardStoreDeps
} from './cards.js';
import { initDb, pingDb } from './db.js';
import { handleLogUploadRequest, type LogUploadDeps } from './logs-upload.js';
import { androidAssetLinks, renderPairPage } from './pair.js';
import {
	computeAdaptivePowBits,
	defaultPowReplayGuard,
	getPowBits,
	getTvPairPowBits,
	PowReplayGuard,
	recordPowReceipt,
	verifyPowHeader,
	type VerifyPowResult
} from './pow.js';
import {
	logUploadAuthFailLimiter,
	logUploadBurstLimiter,
	logUploadGlobalDailyLimiter,
	logUploadHourlyLimiter,
	parseClientIp,
	parseNormalizedIp,
	playlistBurstLimiter,
	playlistGlobalDailyLimiter,
	playlistHourlyLimiter,
	shareBurstLimiter,
	shareCreateLimiter,
	SlidingWindowLimiter,
	trackResolveLimiter,
	tvPairApproveLimiter,
	tvPairCodeMissLimiter,
	tvPairInfoLimiter,
	tvPairPollLimiter,
	tvPairStartLimiter,
	viewCountLimiter
} from './ratelimit.js';
import { validatePrettySlug } from './slug.js';
import {
	defaultTvPairStore,
	MAX_TV_PAIR_BODY_BYTES,
	normalizePairCode,
	TvPairStore,
	validatePairStart
} from './tv-pair.js';
import { validateCardId, validatePlaylistPayload, validateSharePayload } from './validate.js';

const PORT = Number(process.env.PORT || 3000);
const HOST = process.env.HOST || '0.0.0.0';
export const MAX_BODY_BYTES = 128 * 1024;
export const MAX_PLAYLIST_BODY_BYTES = 48 * 1024;

export interface ApiRuntimeConfig {
	androidAppSha256?: string;
	deps?: CardStoreDeps;
	pingDb?: () => Promise<void>;
	shareBurstLimiter?: SlidingWindowLimiter;
	shareCreateLimiter?: SlidingWindowLimiter;
	trackResolveLimiter?: SlidingWindowLimiter;
	playlistBurstLimiter?: SlidingWindowLimiter;
	playlistHourlyLimiter?: SlidingWindowLimiter;
	playlistGlobalDailyLimiter?: SlidingWindowLimiter;
	viewCountLimiter?: SlidingWindowLimiter;
	tvPairStore?: TvPairStore;
	tvPairStartLimiter?: SlidingWindowLimiter;
	tvPairInfoLimiter?: SlidingWindowLimiter;
	tvPairApproveLimiter?: SlidingWindowLimiter;
	tvPairPollLimiter?: SlidingWindowLimiter;
	tvPairPowBits?: number;
	tvPairPowReplayGuard?: PowReplayGuard | null;
	tvPairCodeMissLimiter?: SlidingWindowLimiter;
	tvPairAllowedOrigins?: string[];
	logUploadAuthFailLimiter?: SlidingWindowLimiter;
	logUploadBurstLimiter?: SlidingWindowLimiter;
	logUploadHourlyLimiter?: SlidingWindowLimiter;
	logUploadGlobalDailyLimiter?: SlidingWindowLimiter;
	logUploadDeps?: LogUploadDeps;
	powReplayGuard?: PowReplayGuard | null;
	powBits?: number;
}

function resolveTvPairOrigins(configured?: string[]): Set<string> {
	const values = configured ?? (
		process.env.TV_PAIR_ALLOWED_ORIGINS || process.env.SHARE_WEB_ORIGIN || 'https://music.nikgob.com'
	).split(',');
	const origins = new Set<string>();
	for (const value of values) {
		try {
			const url = new URL(value.trim());
			if (url.protocol === 'https:' || url.protocol === 'http:') origins.add(url.origin);
		} catch {
			// Ignore malformed entries without broadening the allowlist.
		}
	}
	return origins;
}

function isTvPairClientEndpoint(path: string): boolean {
	return path === '/api/tv-pair/start' || path === '/api/tv-pair/poll';
}

function tvPairHeadersFor(
	req: IncomingMessage,
	path: string,
	allowedOrigins: Set<string>
): Record<string, string> {
	// Packaged webOS TV apps run from file:// (Origin: null) and local previews run from
	// http://127.0.0.1:*. /start and /poll use credentials: 'omit' and are protected by
	// Hashcash PoW (/start) and 256-bit poll_secret in the POST body (/poll), so ACAO: *
	// supports Origin: null without ever echoing Access-Control-Allow-Origin: null.
	if (isTvPairClientEndpoint(path)) {
		return {
			'Cache-Control': 'no-store',
			'Access-Control-Allow-Origin': '*',
			'Access-Control-Allow-Methods': 'POST, OPTIONS',
			'Access-Control-Allow-Headers': 'Content-Type, X-Share-PoW',
			'Access-Control-Max-Age': '600'
		};
	}
	const headers: Record<string, string> = { 'Cache-Control': 'no-store', Vary: 'Origin' };
	const origin = req.headers.origin;
	if (origin && allowedOrigins.has(origin)) {
		headers['Access-Control-Allow-Origin'] = origin;
		headers['Access-Control-Allow-Methods'] = 'GET, POST, OPTIONS';
		headers['Access-Control-Allow-Headers'] = 'Content-Type, X-Share-PoW';
		headers['Access-Control-Max-Age'] = '600';
	}
	return headers;
}

function constantTimeEquals(a: string, b: string): boolean {
	const ba = Buffer.from(a, 'utf8');
	const bb = Buffer.from(b, 'utf8');
	if (ba.length !== bb.length) return false;
	return timingSafeEqual(ba, bb);
}

function isTrustedInternalWeb(req: IncomingMessage): boolean {
	const expected = process.env.INTERNAL_WEB_TOKEN?.trim();
	if (!expected) return false;
	const supplied = typeof req.headers['x-internal-token'] === 'string' ? req.headers['x-internal-token'].trim() : '';
	return supplied.length > 0 && constantTimeEquals(supplied, expected);
}

function isLoopbackAddress(raw: string): boolean {
	const cleaned = raw.trim().toLowerCase().replace(/^::ffff:/, '');
	return cleaned === '::1' || cleaned === '0:0:0:0:0:0:0:1' || /^127\.\d{1,3}\.\d{1,3}\.\d{1,3}$/.test(cleaned);
}

function isTrustedProxyPeer(rawRemoteAddress: string | undefined): boolean {
	const trustEnv = process.env.TRUST_PROXY?.trim().toLowerCase();
	if (trustEnv === '1' || trustEnv === 'true') return true;
	if (!rawRemoteAddress) return false;
	const normalizedPeer = parseClientIp(rawRemoteAddress);
	const extraList = process.env.TRUSTED_PROXY_IPS?.trim();
	if (extraList && normalizedPeer) {
		for (const entry of extraList.split(',')) {
			const parsed = parseClientIp(entry.trim());
			if (parsed && parsed === normalizedPeer) return true;
		}
	}
	if (trustEnv === '0' || trustEnv === 'false') return false;
	return isLoopbackAddress(rawRemoteAddress);
}

export function clientIp(req: IncomingMessage): string {
	const socketRaw = req.socket?.remoteAddress || '';
	const socketIp = parseNormalizedIp(socketRaw) ?? 'unknown';

	// Authenticated internal SSR frontend (`X-Internal-Token`) may forward the visitor IP.
	if (isTrustedInternalWeb(req)) {
		const forwardedVisitor = typeof req.headers['x-client-ip'] === 'string' ? req.headers['x-client-ip'].trim() : '';
		const parsedVisitor = parseNormalizedIp(forwardedVisitor);
		if (parsedVisitor) return parsedVisitor;
	}

	if (!isTrustedProxyPeer(socketRaw)) return socketIp;

	if (/^(1|true)$/i.test(process.env.TRUST_CLOUDFLARE ?? '')) {
		const raw = req.headers['cf-connecting-ip'];
		const cf = typeof raw === 'string' ? parseNormalizedIp(raw) : null;
		if (cf) return cf;
	}

	const rawHops = process.env.TRUST_PROXY_HOPS?.trim() || '1';
	const hops = /^\d+$/.test(rawHops) ? Math.min(32, Number(rawHops)) : 0;
	const xff = req.headers['x-forwarded-for'];
	if (!hops || !xff) return socketIp;
	const parts = (Array.isArray(xff) ? xff.join(',') : xff).split(',').map((part) => part.trim()).filter(Boolean);
	// Never search past an invalid trusted hop into the client-controlled prefix.
	if (parts.length < hops) return socketIp;
	return parseNormalizedIp(parts[parts.length - hops]) ?? socketIp;
}

function isTrustedShareApiKey(req: IncomingMessage): { requiredKey: string | undefined; trusted: boolean } {
	const requiredKey = process.env.SHARE_API_KEY?.trim() || undefined;
	const auth = (req.headers.authorization || '').replace(/^Bearer\s+/i, '').trim();
	const tok = typeof req.headers['x-share-token'] === 'string' ? req.headers['x-share-token'].trim() : '';
	const trusted = Boolean(
		requiredKey && ((auth && constantTimeEquals(auth, requiredKey)) || (tok && constantTimeEquals(tok, requiredKey)))
	);
	return { requiredKey, trusted };
}

function sendJson(res: ServerResponse, status: number, body: unknown, extraHeaders?: Record<string, string>): void {
	if (res.writableEnded || res.destroyed) return;
	const data = JSON.stringify(body);
	res.writeHead(status, {
		'Content-Type': 'application/json; charset=utf-8',
		'Content-Length': String(Buffer.byteLength(data, 'utf8')),
		'X-Content-Type-Options': 'nosniff',
		'Referrer-Policy': 'strict-origin-when-cross-origin',
		...extraHeaders
	});
	res.end(data);
}

function scheduleUnreadBodyTeardown(req: IncomingMessage, res: ServerResponse): void {
	// RFC 9112 §9.6 graceful teardown: let the client read the error response before
	// bounding/discarding unread bytes so TCP RST does not race the 401/413/415/429 JSON.
	req.on('error', () => {});
	res.once('finish', () => {
		if (req.readableEnded || req.destroyed) return;
		let discarded = 0;
		const maxDiscardBytes = 16 * 1024 * 1024;
		const teardown = () => {
			clearTimeout(timer);
			req.off('data', onDiscard);
			req.socket?.destroy();
		};
		const onDiscard = (chunk: Buffer) => {
			discarded += chunk.byteLength;
			if (discarded > maxDiscardBytes) teardown();
		};
		const timer = setTimeout(teardown, 250);
		timer.unref();
		const cleanup = () => {
			clearTimeout(timer);
			req.off('data', onDiscard);
		};
		req.on('data', onDiscard);
		req.once('end', cleanup);
		req.once('close', cleanup);
		req.resume();
	});
}

function sendPowError(
	res: ServerResponse,
	reason: VerifyPowResult['reason'],
	bits: number,
	headers?: Record<string, string>
): void {
	if (reason === 'capacity') {
		return sendJson(res, 503, {
			error: 'PoW replay protection capacity temporarily full, retry shortly', reason, pow_bits: bits
		}, { ...headers, 'Retry-After': '60' });
	}
	sendJson(res, 403, {
		error: 'Invalid or missing X-Share-PoW proof-of-work', reason, pow_bits: bits
	}, headers);
}

function acceptPowReceipt(
	res: ServerResponse,
	guard: PowReplayGuard | null,
	proof: VerifyPowResult | undefined,
	bits: number,
	headers?: Record<string, string>
): boolean {
	if (!guard || !proof?.replayKey || proof.receiptExpiresAtMs === undefined) return true;
	const status = recordPowReceipt(guard, proof.replayKey, proof.receiptExpiresAtMs);
	if (status === 'ok') return true;
	sendPowError(res, status === 'full' ? 'capacity' : 'replayed', bits, headers);
	return false;
}

export async function readBody(
	req: IncomingMessage,
	maxBytes: number
): Promise<
	{ ok: true; text: string } | { ok: false; status: number; error: string; closeConnection?: boolean }
> {
	const cl = Number(req.headers['content-length'] || '0');
	if (cl > maxBytes) return { ok: false, status: 413, error: 'Payload too large', closeConnection: true };
	if (req.destroyed || req.aborted) {
		return { ok: false, status: 400, error: 'Request stream aborted' };
	}
	if (req.readableEnded) {
		return { ok: true, text: '' };
	}

	return await new Promise((resolve) => {
		const chunks: Buffer[] = [];
		let total = 0;
		let done = false;

		const cleanup = () => {
			req.off('data', onData);
			req.off('end', onEnd);
			req.off('aborted', onAborted);
			req.off('close', onClose);
			req.off('error', onError);
		};

		const finish = (
			result:
				| { ok: true; text: string }
				| { ok: false; status: number; error: string; closeConnection?: boolean }
		) => {
			if (done) return;
			done = true;
			cleanup();
			resolve(result);
		};

		const onData = (chunk: Buffer) => {
			if (done) return;
			total += chunk.byteLength;
			if (total > maxBytes) {
				chunks.length = 0;
				req.pause();
				finish({ ok: false, status: 413, error: 'Payload too large', closeConnection: true });
				return;
			}
			chunks.push(chunk);
		};

		const onEnd = () => {
			finish({ ok: true, text: Buffer.concat(chunks, total).toString('utf8') });
		};

		const onAborted = () => {
			chunks.length = 0;
			finish({ ok: false, status: 400, error: 'Request stream aborted' });
		};

		const onClose = () => {
			if (!req.complete) {
				chunks.length = 0;
				finish({ ok: false, status: 400, error: 'Request stream aborted' });
			}
		};

		const onError = () => {
			chunks.length = 0;
			finish({ ok: false, status: 400, error: 'Failed to read body' });
		};

		req.on('data', onData);
		req.on('end', onEnd);
		req.on('aborted', onAborted);
		req.on('close', onClose);
		req.on('error', onError);
	});
}

async function respondWithCard(
	res: ServerResponse,
	initialCard: Awaited<ReturnType<CardStoreDeps['findCardById']>>,
	fromParam: string | null,
	countView: boolean,
	fast: boolean,
	deps: CardStoreDeps
): Promise<void> {
	if (!initialCard) {
		sendJson(res, 404, { error: 'Not found' });
		return;
	}
	let card = initialCard;
	// Lightweight player lookup (`?fast=1`): return immediately if the card already
	// has usable links/tracks and skip web-only M3E palette generation.
	const hasPlayerPayload = Object.keys(card.links).length > 0 || card.tracks.length > 0;
	if (!card.ephemeral && (!fast || !hasPlayerPayload)) {
		if (await awaitPendingEnrichment(card.id)) {
			card = (await deps.findCardById(card.id)) ?? card;
		}
	}
	if (fast) {
		sendJson(
			res,
			200,
			{
				id: card.id,
				slug: card.slug,
				kind: card.kind,
				url: cardCanonicalUrl(card),
				short_url: cardShortUrl(card),
				title: card.title,
				artist: card.artist,
				album: card.album,
				duration_ms: card.duration_ms,
				isrc: card.isrc,
				cover_url: card.cover_url,
				links: card.links,
				tracks: card.tracks,
				ephemeral: Boolean(card.ephemeral),
				expires_at: card.expires_at ?? null
			},
			{ 'Cache-Control': 'no-store' }
		);
		return;
	}

	card = await repairCardSeedIfNeeded(card, deps);
	const pageData = await buildCardPageData(card, fromParam, countView, deps);
	sendJson(
		res,
		200,
		{
			...pageData,
			// Flat aliases for lightweight player clients
			id: card.id,
			slug: card.slug,
			kind: card.kind,
			url: pageData.canonicalUrl,
			short_url: cardShortUrl(card),
			title: card.title,
			artist: card.artist,
			album: card.album,
			duration_ms: card.duration_ms,
			isrc: card.isrc,
			cover_url: card.cover_url,
			links: card.links,
			tracks: card.tracks,
			ephemeral: Boolean(card.ephemeral),
			expires_at: card.expires_at ?? null
		},
		{
			'Cache-Control': countView || card.ephemeral ? 'no-store' : 'public, max-age=300'
		}
	);
}

export function createApiHandler(config?: ApiRuntimeConfig) {
	const assetLinks = androidAssetLinks(config?.androidAppSha256 ?? process.env.ANDROID_APP_SHA256);
	const deps = config?.deps ?? defaultCardDeps;
	const ping = config?.pingDb ?? pingDb;
	const burstLim = config?.shareBurstLimiter ?? shareBurstLimiter;
	const createLim = config?.shareCreateLimiter ?? shareCreateLimiter;
	const trackLim = config?.trackResolveLimiter ?? trackResolveLimiter;
	const plBurstLim = config?.playlistBurstLimiter ?? playlistBurstLimiter;
	const plHourlyLim = config?.playlistHourlyLimiter ?? playlistHourlyLimiter;
	const plDailyLim = config?.playlistGlobalDailyLimiter ?? playlistGlobalDailyLimiter;
	const viewLim = config?.viewCountLimiter ?? viewCountLimiter;
	const tvPair = config?.tvPairStore ?? defaultTvPairStore;
	const tvPairOrigins = resolveTvPairOrigins(config?.tvPairAllowedOrigins);
	const tvStartLim = config?.tvPairStartLimiter ?? tvPairStartLimiter;
	const tvInfoLim = config?.tvPairInfoLimiter ?? tvPairInfoLimiter;
	const tvApproveLim = config?.tvPairApproveLimiter ?? tvPairApproveLimiter;
	const tvPollLim = config?.tvPairPollLimiter ?? tvPairPollLimiter;
	const tvCodeMissLim = config?.tvPairCodeMissLimiter ?? tvPairCodeMissLimiter;
	const tvPairReplayGuard = config?.tvPairPowReplayGuard === undefined ? new PowReplayGuard() : config.tvPairPowReplayGuard;
	const tvPairBasePowBits = config?.tvPairPowBits ?? getTvPairPowBits();
	const logAuthFailLim = config?.logUploadAuthFailLimiter ?? logUploadAuthFailLimiter;
	const logBurstLim = config?.logUploadBurstLimiter ?? logUploadBurstLimiter;
	const logHourlyLim = config?.logUploadHourlyLimiter ?? logUploadHourlyLimiter;
	const logDailyLim = config?.logUploadGlobalDailyLimiter ?? logUploadGlobalDailyLimiter;
	const logUploadDeps = config?.logUploadDeps;
	const replayGuard = config?.powReplayGuard === undefined ? defaultPowReplayGuard : config.powReplayGuard;

	return async function handleRequest(req: IncomingMessage, res: ServerResponse): Promise<void> {
		const method = (req.method || 'GET').toUpperCase();
		// Avoid URL exceptions carrying the raw request (including query secrets) into error logs.
		let url: URL;
		try {
			url = new URL(req.url || '/', 'http://localhost');
		} catch {
			sendJson(res, 400, { error: 'Invalid URL' });
			return;
		}
		const path = url.pathname;

		if (path === '/pair' && (method === 'GET' || method === 'HEAD')) {
			const { headers, html } = renderPairPage(req.headers['accept-language']);
			res.writeHead(200, headers);
			res.end(method === 'HEAD' ? undefined : html);
			return;
		}

		if (path === '/.well-known/assetlinks.json' && method === 'GET') {
			if (assetLinks.length === 0) {
				sendJson(res, 404, { error: 'Not found' }, { 'Cache-Control': 'no-store' });
				return;
			}
			sendJson(res, 200, assetLinks, { 'Cache-Control': 'public, max-age=3600' });
			return;
		}

		// Health check
		if ((path === '/api/health' || path === '/health') && method === 'GET') {
			await ping();
			sendJson(res, 200, { ok: true, service: 'music-api.nikgob', db: 'mongodb' });
			return;
		}

		// Secure diagnostic log upload (`POST /api/logs/upload`)
		if (path === '/api/logs/upload' && method === 'POST') {
			const result = await handleLogUploadRequest(req, {
				ip: clientIp(req),
				authFailLimiter: logAuthFailLim,
				burstLimiter: logBurstLim,
				hourlyLimiter: logHourlyLim,
				globalDailyLimiter: logDailyLim,
				deps: logUploadDeps
			});
			const hasUnconsumedBody = Boolean(result.closeConnection) || !req.readableEnded;
			if (hasUnconsumedBody) {
				scheduleUnreadBodyTeardown(req, res);
			}
			sendJson(res, result.status, result.body, {
				'Cache-Control': 'no-store',
				...result.headers
			});
			return;
		}

		// Ephemeral in-memory TV Quick Connect relay.
		if (path.startsWith('/api/tv-pair/')) {
			const headers = tvPairHeadersFor(req, path, tvPairOrigins);
			const reply = (status: number, data: unknown, extra?: Record<string, string>) =>
				sendJson(res, status, data, { ...headers, ...extra });
			if (method === 'OPTIONS') {
				if (req.headers.origin !== undefined && !headers['Access-Control-Allow-Origin']) {
					return reply(403, { error: 'Origin not allowed' });
				}
				res.writeHead(204, headers);
				res.end();
				return;
			}
			if (path === '/api/tv-pair/poll' && method === 'GET') {
				return reply(405, { error: 'Use POST /api/tv-pair/poll with JSON body' }, { Allow: 'POST' });
			}

			const ip = clientIp(req);
			const tooMany = (retryAfterSec: number) =>
				reply(429, { error: 'Too many requests' }, { 'Retry-After': String(retryAfterSec) });
			const codeFailure = (result: { status: number; error: string }) => {
				if (result.status === 404 && tvCodeMissLim.check(ip).remaining === 0) {
					return tooMany(tvCodeMissLim.peek(ip).retryAfterSec);
				}
				return reply(result.status, { error: result.error });
			};

			if (path === '/api/tv-pair/info' && method === 'GET') {
				const limit = tvInfoLim.check(ip);
				if (!limit.allowed) return tooMany(limit.retryAfterSec);
				const miss = tvCodeMissLim.peek(ip);
				if (!miss.allowed) return tooMany(miss.retryAfterSec);
				const result = tvPair.info(url.searchParams.get('code'));
				if (!result.ok) return codeFailure(result);
				return reply(200, { valid: result.valid, device: result.device, expires_in: result.expires_in });
			}

			const start = path === '/api/tv-pair/start';
			const approve = path === '/api/tv-pair/approve';
			const poll = path === '/api/tv-pair/poll';
			if (method !== 'POST' || !(start || approve || poll)) return reply(404, { error: 'Not found' });
			const limit = (start ? tvStartLim : approve ? tvApproveLim : tvPollLim).check(ip);
			if (!limit.allowed) return tooMany(limit.retryAfterSec);
			const body = await readBody(req, MAX_TV_PAIR_BODY_BYTES);
			if (!body.ok) {
				if (body.closeConnection || !req.readableEnded) {
					scheduleUnreadBodyTeardown(req, res);
				}
				return reply(body.status, { error: body.error });
			}
			if (approve) {
				const miss = tvCodeMissLim.peek(ip);
				if (!miss.allowed) return tooMany(miss.retryAfterSec);
			}

			let powBits = 0;
			let proof: VerifyPowResult | undefined;
			if (!poll) {
				powBits = computeAdaptivePowBits(tvPairBasePowBits, {
					replayGuard: tvPairReplayGuard,
					pressureRatio: tvPair.size / tvPair.capacity,
					maxBits: start ? 20 : 22
				});
				proof = verifyPowHeader(req.headers['x-share-pow'], body.text, {
					requiredBits: powBits,
					replayGuard: tvPairReplayGuard,
					recordReplay: false
				});
				if (!proof.ok) return sendPowError(res, proof.reason, powBits, headers);
			}

			let parsed: unknown;
			try {
				// An empty start request uses the default TV name.
				parsed = start && !body.text.length ? {} : JSON.parse(body.text);
			} catch {
				return reply(400, { error: 'Invalid JSON' });
			}
			if (!parsed || typeof parsed !== 'object' || Array.isArray(parsed)) {
				return reply(400, { error: 'Invalid request body' });
			}
			const input = parsed as Record<string, unknown>;
			if (poll) {
				const result = tvPair.poll(input.pair_id, input.poll_secret);
				if (!result.ok) {
					if (result.status === 404) return reply(404, result.body);
					if (result.status === 429) return tooMany(60);
					return reply(result.status, { error: result.error });
				}
				const { ok, ...payload } = result;
				return reply(200, payload);
			}

			if (start) {
				const validated = validatePairStart(input);
				if (!validated.ok) return reply(400, { error: validated.error });
			} else if (!normalizePairCode(input.code) || typeof input.host !== 'string' || typeof input.token !== 'string') {
				return reply(400, { error: 'Invalid request body' });
			}

			if (!acceptPowReceipt(res, tvPairReplayGuard, proof, powBits, headers)) return;
			if (start) {
				const result = tvPair.start(input);
				if (!result.ok) return reply(result.status, { error: result.error });
				const { ok, ...payload } = result;
				return reply(201, payload);
			}

			const result = tvPair.approve(input);
			if (!result.ok) return codeFailure(result);
			return reply(200, { ok: true });
		}

		// Tier 1: Create or fetch canonical catalog share card (`track` and `album` only)
		if (path === '/api/share' && method === 'POST') {
			const { requiredKey, trusted } = isTrustedShareApiKey(req);
			if (requiredKey && !trusted) {
				sendJson(res, 401, { error: 'Unauthorized' });
				return;
			}

			const ip = clientIp(req);
			const burst = burstLim.check(ip);
			if (!burst.allowed) {
				sendJson(res, 429, { error: 'Too many requests' }, { 'Retry-After': String(burst.retryAfterSec) });
				return;
			}
			const sustained = createLim.check(ip);
			if (!sustained.allowed) {
				sendJson(res, 429, { error: 'Rate limit exceeded' }, { 'Retry-After': String(sustained.retryAfterSec) });
				return;
			}

			const body = await readBody(req, MAX_BODY_BYTES);
			if (!body.ok) {
				if (body.closeConnection || !req.readableEnded) {
					scheduleUnreadBodyTeardown(req, res);
				}
				sendJson(res, body.status, { error: body.error });
				return;
			}

			let parsed: unknown;
			try {
				parsed = JSON.parse(body.text);
			} catch {
				sendJson(res, 400, { error: 'Invalid JSON' });
				return;
			}

			const validated = validateSharePayload(parsed);
			if (!validated.ok) {
				sendJson(res, 400, { error: validated.error });
				return;
			}

			try {
				const { card, cached } = await createOrGetShareCard(validated.data, { trusted, deps });
				sendJson(res, cached ? 200 : 201, {
					id: card.id,
					slug: card.slug,
					kind: card.kind,
					url: cardCanonicalUrl(card),
					short_url: cardShortUrl(card),
					title: card.title,
					artist: card.artist,
					album: card.album,
					cover_url: card.cover_url,
					seed_argb: card.seed_argb,
					links: card.links,
					tracks_count: card.tracks.length,
					cached
				});
			} catch (err) {
				if (err instanceof CatalogVerificationError) {
					sendJson(res, err.status, { error: err.message });
					return;
				}
				if (err instanceof PlaylistIsolationError) {
					sendJson(res, err.status, { error: err.message });
					return;
				}
				throw err;
			}
			return;
		}

		// Tier 2: Isolated ephemeral custom playlist sharing (48 KB max, IPv6 /64 + global daily cap, Hashcash PoW, TTL 60d)
		if (path === '/api/playlist-share' && method === 'POST') {
			const { requiredKey, trusted } = isTrustedShareApiKey(req);
			if (requiredKey && !trusted) {
				sendJson(res, 401, { error: 'Unauthorized' });
				return;
			}

			const ip = clientIp(req);
			const burst = plBurstLim.check(ip);
			if (!burst.allowed) {
				sendJson(res, 429, { error: 'Too many playlist requests' }, { 'Retry-After': String(burst.retryAfterSec) });
				return;
			}
			const hourly = plHourlyLim.check(ip);
			if (!hourly.allowed) {
				sendJson(res, 429, { error: 'Playlist rate limit exceeded' }, { 'Retry-After': String(hourly.retryAfterSec) });
				return;
			}

			const body = await readBody(req, MAX_PLAYLIST_BODY_BYTES);
			if (!body.ok) {
				if (body.closeConnection || !req.readableEnded) {
					scheduleUnreadBodyTeardown(req, res);
				}
				sendJson(res, body.status, { error: body.error });
				return;
			}

			const powBits = computeAdaptivePowBits(config?.powBits ?? getPowBits(), {
				replayGuard,
				pressureRatio: plDailyLim.utilization('global'),
				maxBits: 22
			});
			let proof: VerifyPowResult | undefined;
			if (!trusted) {
				proof = verifyPowHeader(req.headers['x-share-pow'], body.text, {
					requiredBits: powBits,
					replayGuard,
					recordReplay: false
				});
				if (!proof.ok) return sendPowError(res, proof.reason, powBits);
			}

			let parsed: unknown;
			try {
				parsed = JSON.parse(body.text);
			} catch {
				sendJson(res, 400, { error: 'Invalid JSON' });
				return;
			}

			const validated = validatePlaylistPayload(parsed);
			if (!validated.ok) {
				sendJson(res, 400, { error: validated.error });
				return;
			}

			const dailyLimitReached = (retryAfterSec: number) => sendJson(
				res,
				429,
				{ error: 'Daily playlist share capacity reached, use stateless /pl link instead' },
				{ 'Retry-After': String(retryAfterSec) }
			);
			const dailyPeek = plDailyLim.peek('global');
			if (!dailyPeek.allowed) return dailyLimitReached(dailyPeek.retryAfterSec);
			if (!trusted && !acceptPowReceipt(res, replayGuard, proof, powBits)) return;
			const daily = plDailyLim.check('global');
			if (!daily.allowed) return dailyLimitReached(daily.retryAfterSec);

			const { card, cached } = await createOrGetSharedPlaylist(validated.data, { deps });
			sendJson(res, cached ? 200 : 201, {
				id: card.id,
				slug: card.slug,
				kind: card.kind,
				url: cardCanonicalUrl(card),
				short_url: cardShortUrl(card),
				title: card.title,
				artist: card.artist,
				cover_url: card.cover_url,
				seed_argb: card.seed_argb,
				links: card.links,
				tracks_count: card.tracks.length,
				ephemeral: true,
				expires_at: card.expires_at ?? null,
				cached
			});
			return;
		}

		// Resolve child track from an album or playlist card: GET/POST /api/card/:id/track/:index
		const trackMatch = /^\/api\/card\/([a-zA-Z0-9_-]{6,20})\/track\/(\d+)$/.exec(path);
		if (trackMatch && (method === 'GET' || method === 'POST')) {
			const parentId = trackMatch[1];
			const trackIndex = Number.parseInt(trackMatch[2], 10);
			if (!validateCardId(parentId) || !Number.isFinite(trackIndex) || trackIndex < 1 || trackIndex > 200) {
				sendJson(res, 404, { error: 'Track not found' });
				return;
			}
			const ip = clientIp(req);
			const lim = trackLim.check(ip);
			if (!lim.allowed) {
				sendJson(res, 429, { error: 'Too many requests' }, { 'Retry-After': String(lim.retryAfterSec) });
				return;
			}
			const resolved = await resolveChildTrackCard(parentId, trackIndex, deps);
			if (!resolved) {
				sendJson(res, 404, { error: 'Track not found in parent card' });
				return;
			}
			if (resolved.mode === 'external') {
				sendJson(res, 200, {
					mode: 'external',
					parentKind: resolved.parent.kind,
					externalUrl: resolved.url,
					url: resolved.url
				});
				return;
			}
			const fromRef =
				resolved.parent.ephemeral || resolved.parent.slug.startsWith('p/')
					? `p/${resolved.parent.id}`
					: resolved.parent.slug;
			sendJson(res, 200, {
				mode: 'card',
				id: resolved.child.id,
				slug: resolved.child.slug,
				parentKind: resolved.parent.kind,
				redirectPath: `/${resolved.child.slug}?from=${encodeURIComponent(fromRef)}`,
				url: cardCanonicalUrl(resolved.child)
			});
			return;
		}

		// Fetch ephemeral custom playlist by short id: GET /api/playlist/:id
		const playlistMatch = /^\/api\/playlist\/([a-zA-Z0-9_-]{6,20})$/.exec(path);
		if (playlistMatch && method === 'GET') {
			const id = playlistMatch[1];
			if (!validateCardId(id)) {
				sendJson(res, 400, { error: 'Invalid id' });
				return;
			}
			const card = await deps.findPlaylistById(id);
			const wantsView = url.searchParams.get('view') === '1';
			const countView = wantsView && viewLim.check(clientIp(req)).allowed;
			const fromParam = url.searchParams.get('from');
			const fast = url.searchParams.get('fast') === '1';
			await respondWithCard(res, card, fromParam, countView, fast, deps);
			return;
		}

		// Fetch canonical catalog card by pretty slug: GET /api/card-by-slug?slug=artist/title&view=1&from=...
		if (path === '/api/card-by-slug' && method === 'GET') {
			const slug = (url.searchParams.get('slug') || '').trim().toLowerCase();
			if (!validatePrettySlug(slug)) {
				sendJson(res, 400, { error: 'Invalid slug' });
				return;
			}
			const card = await deps.findCardBySlug(slug);
			const wantsView = url.searchParams.get('view') === '1';
			const countView = wantsView && viewLim.check(clientIp(req)).allowed;
			const fromParam = url.searchParams.get('from');
			const fast = url.searchParams.get('fast') === '1';
			await respondWithCard(res, card, fromParam, countView, fast, deps);
			return;
		}

		// Fetch card by short id: GET /api/card/:id (checks `cards`, then isolated `shared_playlists` for /p/<id> player deep-links)
		const cardMatch = /^\/api\/card\/([a-zA-Z0-9_-]{6,20})$/.exec(path);
		if (cardMatch && method === 'GET') {
			const id = cardMatch[1];
			if (!validateCardId(id)) {
				sendJson(res, 400, { error: 'Invalid id' });
				return;
			}
			const card = (await deps.findCardById(id)) ?? (await deps.findPlaylistById(id));
			const wantsView = url.searchParams.get('view') === '1';
			const countView = wantsView && viewLim.check(clientIp(req)).allowed;
			const fromParam = url.searchParams.get('from');
			const fast = url.searchParams.get('fast') === '1';
			await respondWithCard(res, card, fromParam, countView, fast, deps);
			return;
		}

		sendJson(res, 404, { error: 'Not found' });
	};
}

const isMain = process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href;
if (isMain) {
	await initDb();
	const handleRequest = createApiHandler();
	const server = createServer((req, res) => {
		handleRequest(req, res).catch((err) => {
			console.error('Unhandled API error:', err);
			if (!res.headersSent) {
				sendJson(res, 500, { error: 'Internal server error' });
			}
		});
	});

	server.listen(PORT, HOST, () => {
		console.log(`music-api.nikgob listening on http://${HOST}:${PORT} (MongoDB)`);
	});
}
