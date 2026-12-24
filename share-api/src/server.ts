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
import { defaultPowReplayGuard, getPowBits, verifyPowHeader, type PowReplayGuard } from './pow.js';
import {
	logUploadAuthFailLimiter,
	logUploadBurstLimiter,
	logUploadGlobalDailyLimiter,
	logUploadHourlyLimiter,
	parseNormalizedIp,
	playlistBurstLimiter,
	playlistGlobalDailyLimiter,
	playlistHourlyLimiter,
	shareBurstLimiter,
	shareCreateLimiter,
	SlidingWindowLimiter,
	trackResolveLimiter,
	tvPairApproveLimiter,
	tvPairInfoLimiter,
	tvPairPollLimiter,
	tvPairStartLimiter,
	viewCountLimiter
} from './ratelimit.js';
import { validatePrettySlug } from './slug.js';
import { defaultTvPairStore, MAX_TV_PAIR_BODY_BYTES, TvPairStore } from './tv-pair.js';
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
	logUploadAuthFailLimiter?: SlidingWindowLimiter;
	logUploadBurstLimiter?: SlidingWindowLimiter;
	logUploadHourlyLimiter?: SlidingWindowLimiter;
	logUploadGlobalDailyLimiter?: SlidingWindowLimiter;
	logUploadDeps?: LogUploadDeps;
	powReplayGuard?: PowReplayGuard | null;
	powBits?: number;
}

const TV_PAIR_CORS_HEADERS: Record<string, string> = {
	'Access-Control-Allow-Origin': '*',
	'Access-Control-Allow-Methods': 'GET, POST, OPTIONS',
	'Access-Control-Allow-Headers': 'Content-Type',
	'Access-Control-Max-Age': '600',
	'Cache-Control': 'no-store'
};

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
	const normalizedPeer = parseNormalizedIp(rawRemoteAddress);
	const extraList = process.env.TRUSTED_PROXY_IPS?.trim();
	if (extraList && normalizedPeer) {
		for (const entry of extraList.split(',')) {
			const parsed = parseNormalizedIp(entry);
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

	// Only trust reverse-proxy headers when the direct TCP peer is loopback / configured trusted proxy
	// (or `TRUST_PROXY=1`). Invalid forwarded strings fall back strictly to the normalized socket IP.
	if (isTrustedProxyPeer(socketRaw)) {
		const cf = req.headers['cf-connecting-ip'];
		if (typeof cf === 'string') {
			const parsedCf = parseNormalizedIp(cf);
			if (parsedCf) return parsedCf;
		}
		const xff = req.headers['x-forwarded-for'];
		if (typeof xff === 'string') {
			const first = xff.split(',')[0] ?? '';
			const parsedXff = parseNormalizedIp(first);
			if (parsedXff) return parsedXff;
		}
	}

	return socketIp;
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

async function readBody(
	req: IncomingMessage,
	maxBytes: number
): Promise<{ ok: true; text: string } | { ok: false; status: number; error: string }> {
	const cl = Number(req.headers['content-length'] || '0');
	if (cl > maxBytes) return { ok: false, status: 413, error: 'Payload too large' };

	return await new Promise((resolve) => {
		const chunks: Buffer[] = [];
		let total = 0;
		let done = false;
		req.on('data', (chunk: Buffer) => {
			if (done) return;
			total += chunk.byteLength;
			if (total > maxBytes) {
				done = true;
				resolve({ ok: false, status: 413, error: 'Payload too large' });
				req.destroy();
				return;
			}
			chunks.push(chunk);
		});
		req.on('end', () => {
			if (done) return;
			done = true;
			resolve({ ok: true, text: Buffer.concat(chunks, total).toString('utf8') });
		});
		req.on('error', () => {
			if (done) return;
			done = true;
			resolve({ ok: false, status: 400, error: 'Failed to read body' });
		});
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
	const tvStartLim = config?.tvPairStartLimiter ?? tvPairStartLimiter;
	const tvInfoLim = config?.tvPairInfoLimiter ?? tvPairInfoLimiter;
	const tvApproveLim = config?.tvPairApproveLimiter ?? tvPairApproveLimiter;
	const tvPollLim = config?.tvPairPollLimiter ?? tvPairPollLimiter;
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
			sendJson(res, result.status, result.body, {
				'Cache-Control': 'no-store',
				...result.headers
			});
			return;
		}

		// Ephemeral in-memory TV Quick Connect pairing relay (ZERO MongoDB writes)
		if (path.startsWith('/api/tv-pair/')) {
			if (method === 'OPTIONS') {
				res.writeHead(204, TV_PAIR_CORS_HEADERS);
				res.end();
				return;
			}

			const ip = clientIp(req);

			if (path === '/api/tv-pair/start' && method === 'POST') {
				const lim = tvStartLim.check(ip);
				if (!lim.allowed) {
					sendJson(
						res,
						429,
						{ error: 'Too many requests' },
						{ ...TV_PAIR_CORS_HEADERS, 'Retry-After': String(lim.retryAfterSec) }
					);
					return;
				}
				const body = await readBody(req, MAX_TV_PAIR_BODY_BYTES);
				if (!body.ok) {
					sendJson(res, body.status, { error: body.error }, TV_PAIR_CORS_HEADERS);
					return;
				}
				let parsed: unknown = undefined;
				if (body.text.trim().length > 0) {
					try {
						parsed = JSON.parse(body.text);
					} catch {
						sendJson(res, 400, { error: 'Invalid JSON' }, TV_PAIR_CORS_HEADERS);
						return;
					}
				}
				const result = tvPair.start(parsed);
				if (!result.ok) {
					sendJson(res, result.status, { error: result.error }, TV_PAIR_CORS_HEADERS);
					return;
				}
				sendJson(
					res,
					201,
					{
						code: result.code,
						pair_id: result.pair_id,
						poll_secret: result.poll_secret,
						expires_in: result.expires_in
					},
					TV_PAIR_CORS_HEADERS
				);
				return;
			}

			if (path === '/api/tv-pair/info' && method === 'GET') {
				const lim = tvInfoLim.check(ip);
				if (!lim.allowed) {
					sendJson(
						res,
						429,
						{ error: 'Too many requests' },
						{ ...TV_PAIR_CORS_HEADERS, 'Retry-After': String(lim.retryAfterSec) }
					);
					return;
				}
				const result = tvPair.info(url.searchParams.get('code'));
				if (!result.ok) {
					sendJson(res, result.status, { error: result.error }, TV_PAIR_CORS_HEADERS);
					return;
				}
				sendJson(
					res,
					200,
					{ valid: result.valid, device: result.device, expires_in: result.expires_in },
					TV_PAIR_CORS_HEADERS
				);
				return;
			}

			if (path === '/api/tv-pair/approve' && method === 'POST') {
				const lim = tvApproveLim.check(ip);
				if (!lim.allowed) {
					sendJson(
						res,
						429,
						{ error: 'Too many requests' },
						{ ...TV_PAIR_CORS_HEADERS, 'Retry-After': String(lim.retryAfterSec) }
					);
					return;
				}
				const body = await readBody(req, MAX_TV_PAIR_BODY_BYTES);
				if (!body.ok) {
					sendJson(res, body.status, { error: body.error }, TV_PAIR_CORS_HEADERS);
					return;
				}
				let parsed: unknown;
				try {
					parsed = JSON.parse(body.text);
				} catch {
					sendJson(res, 400, { error: 'Invalid JSON' }, TV_PAIR_CORS_HEADERS);
					return;
				}
				const result = tvPair.approve(parsed);
				if (!result.ok) {
					sendJson(res, result.status, { error: result.error }, TV_PAIR_CORS_HEADERS);
					return;
				}
				sendJson(res, 200, { ok: true }, TV_PAIR_CORS_HEADERS);
				return;
			}

			if (path === '/api/tv-pair/poll' && method === 'GET') {
				const lim = tvPollLim.check(ip);
				if (!lim.allowed) {
					sendJson(
						res,
						429,
						{ error: 'Too many requests' },
						{ ...TV_PAIR_CORS_HEADERS, 'Retry-After': String(lim.retryAfterSec) }
					);
					return;
				}
				const result = tvPair.poll(url.searchParams.get('id'), url.searchParams.get('secret'));
				if (!result.ok) {
					if (result.status === 404) {
						sendJson(res, 404, result.body, TV_PAIR_CORS_HEADERS);
					} else {
						sendJson(res, result.status, { error: result.error }, TV_PAIR_CORS_HEADERS);
					}
					return;
				}
				if (result.status === 'pending') {
					sendJson(res, 200, { status: 'pending', expires_in: result.expires_in }, TV_PAIR_CORS_HEADERS);
					return;
				}
				sendJson(
					res,
					200,
					{
						status: 'approved',
						host: result.host,
						...(result.hosts ? { hosts: result.hosts } : {}),
						token: result.token,
						label: result.label,
						slot: result.slot,
						remote: result.remote
					},
					TV_PAIR_CORS_HEADERS
				);
				return;
			}

			sendJson(res, 404, { error: 'Not found' }, TV_PAIR_CORS_HEADERS);
			return;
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
				sendJson(res, body.status, { error: body.error });
				return;
			}

			// Verify Hashcash PoW header (`X-Share-PoW`) for public callers.
			if (!trusted) {
				const powBits = config?.powBits ?? getPowBits();
				const powHeader = req.headers['x-share-pow'];
				const powResult = verifyPowHeader(powHeader, body.text, {
					requiredBits: powBits,
					replayGuard
				});
				if (!powResult.ok) {
					if (powResult.reason === 'capacity') {
						sendJson(
							res,
							503,
							{
								error: 'PoW replay protection capacity temporarily full, retry shortly',
								reason: powResult.reason
							},
							{ 'Retry-After': '60' }
						);
						return;
					}
					sendJson(res, 403, {
						error: 'Invalid or missing X-Share-PoW proof-of-work',
						reason: powResult.reason,
						pow_bits: powBits
					});
					return;
				}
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

			// Enforce global daily cap across all IPs only on valid, PoW-verified requests.
			const daily = plDailyLim.check('global');
			if (!daily.allowed) {
				sendJson(
					res,
					429,
					{ error: 'Daily playlist share capacity reached, use stateless /pl link instead' },
					{ 'Retry-After': String(daily.retryAfterSec) }
				);
				return;
			}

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
