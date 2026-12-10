import { timingSafeEqual } from 'node:crypto';
import { createServer, type IncomingMessage, type ServerResponse } from 'node:http';
import {
	awaitPendingEnrichment,
	buildCardPageData,
	cardCanonicalUrl,
	cardShortUrl,
	createOrGetShareCard,
	repairCardSeedIfNeeded,
	resolveChildTrackCard
} from './cards.js';
import { findCardById, findCardBySlug, initDb, pingDb } from './db.js';
import { shareBurstLimiter, shareCreateLimiter, trackResolveLimiter } from './ratelimit.js';
import { validatePrettySlug } from './slug.js';
import { validateCardId, validateSharePayload } from './validate.js';

const PORT = Number(process.env.PORT || 3000);
const HOST = process.env.HOST || '0.0.0.0';
const MAX_BODY_BYTES = 128 * 1024;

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

function clientIp(req: IncomingMessage): string {
	// Only trust forwarded visitor IP from our authenticated Vercel SSR frontend;
	// public clients strictly use Cloudflare's CF-Connecting-IP or socket peer address.
	if (isTrustedInternalWeb(req)) {
		const forwardedVisitor = typeof req.headers['x-client-ip'] === 'string' ? req.headers['x-client-ip'].trim() : '';
		if (forwardedVisitor && forwardedVisitor.length <= 64 && forwardedVisitor !== 'unknown') {
			return forwardedVisitor;
		}
	}
	const cf = req.headers['cf-connecting-ip'];
	if (typeof cf === 'string' && cf.trim()) return cf.trim();
	const xff = req.headers['x-forwarded-for'];
	if (typeof xff === 'string' && xff.trim()) return xff.split(',')[0].trim();
	return req.socket.remoteAddress || 'unknown';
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

async function readBody(req: IncomingMessage): Promise<{ ok: true; text: string } | { ok: false; status: number; error: string }> {
	const cl = Number(req.headers['content-length'] || '0');
	if (cl > MAX_BODY_BYTES) return { ok: false, status: 413, error: 'Payload too large' };

	return await new Promise((resolve) => {
		const chunks: Buffer[] = [];
		let total = 0;
		let done = false;
		req.on('data', (chunk: Buffer) => {
			if (done) return;
			total += chunk.byteLength;
			if (total > MAX_BODY_BYTES) {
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
	initialCard: Awaited<ReturnType<typeof findCardById>>,
	fromParam: string | null,
	countView: boolean,
	fast: boolean
): Promise<void> {
	if (!initialCard) {
		sendJson(res, 404, { error: 'Not found' });
		return;
	}
	let card = initialCard;
	// Lightweight player lookup (`?fast=1`): return immediately if the card already
	// has usable links/tracks and skip web-only M3E palette generation.
	const hasPlayerPayload = Object.keys(card.links).length > 0 || card.tracks.length > 0;
	if (!fast || !hasPlayerPayload) {
		if (await awaitPendingEnrichment(card.id)) {
			card = (await findCardById(card.id)) ?? card;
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
				tracks: card.tracks
			},
			{ 'Cache-Control': 'no-store' }
		);
		return;
	}

	card = await repairCardSeedIfNeeded(card);
	const pageData = await buildCardPageData(card, fromParam, countView);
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
			tracks: card.tracks
		},
		{
			'Cache-Control': countView ? 'no-store' : 'public, max-age=300'
		}
	);
}

async function handleRequest(req: IncomingMessage, res: ServerResponse): Promise<void> {
	const method = (req.method || 'GET').toUpperCase();
	const url = new URL(req.url || '/', `http://${req.headers.host || 'localhost'}`);
	const path = url.pathname;

	// Health check
	if ((path === '/api/health' || path === '/health') && method === 'GET') {
		await pingDb();
		sendJson(res, 200, { ok: true, service: 'music-api.nikgob', db: 'mongodb' });
		return;
	}

	// Create or fetch deduplicated share card
	if (path === '/api/share' && method === 'POST') {
		const requiredKey = process.env.SHARE_API_KEY?.trim();
		const auth = (req.headers.authorization || '').replace(/^Bearer\s+/i, '').trim();
		const tok = typeof req.headers['x-share-token'] === 'string' ? req.headers['x-share-token'].trim() : '';
		const trusted = Boolean(
			requiredKey && ((auth && constantTimeEquals(auth, requiredKey)) || (tok && constantTimeEquals(tok, requiredKey)))
		);
		if (requiredKey && !trusted) {
			sendJson(res, 401, { error: 'Unauthorized' });
			return;
		}

		const ip = clientIp(req);
		const burst = shareBurstLimiter.check(ip);
		if (!burst.allowed) {
			sendJson(res, 429, { error: 'Too many requests' }, { 'Retry-After': String(burst.retryAfterSec) });
			return;
		}
		const sustained = shareCreateLimiter.check(ip);
		if (!sustained.allowed) {
			sendJson(res, 429, { error: 'Rate limit exceeded' }, { 'Retry-After': String(sustained.retryAfterSec) });
			return;
		}

		const body = await readBody(req);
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

		const { card, cached } = await createOrGetShareCard(validated.data, { trusted });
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
		const lim = trackResolveLimiter.check(ip);
		if (!lim.allowed) {
			sendJson(res, 429, { error: 'Too many requests' }, { 'Retry-After': String(lim.retryAfterSec) });
			return;
		}
		const resolved = await resolveChildTrackCard(parentId, trackIndex);
		if (!resolved) {
			sendJson(res, 404, { error: 'Track not found in parent card' });
			return;
		}
		sendJson(res, 200, {
			id: resolved.child.id,
			slug: resolved.child.slug,
			parentKind: resolved.parent.kind,
			redirectPath: `/${resolved.child.slug}?from=${encodeURIComponent(resolved.parent.slug)}`,
			url: cardCanonicalUrl(resolved.child)
		});
		return;
	}

	// Fetch card by pretty slug: GET /api/card-by-slug?slug=artist/title&view=1&from=...
	if (path === '/api/card-by-slug' && method === 'GET') {
		const slug = (url.searchParams.get('slug') || '').trim().toLowerCase();
		if (!validatePrettySlug(slug)) {
			sendJson(res, 400, { error: 'Invalid slug' });
			return;
		}
		const card = await findCardBySlug(slug);
		const countView = url.searchParams.get('view') === '1';
		const fromParam = url.searchParams.get('from');
		const fast = url.searchParams.get('fast') === '1';
		await respondWithCard(res, card, fromParam, countView, fast);
		return;
	}

	// Fetch card strictly by short id: GET /api/card/:id
	const cardMatch = /^\/api\/card\/([a-zA-Z0-9_-]{6,20})$/.exec(path);
	if (cardMatch && method === 'GET') {
		const id = cardMatch[1];
		if (!validateCardId(id)) {
			sendJson(res, 400, { error: 'Invalid id' });
			return;
		}
		const card = await findCardById(id);
		const countView = url.searchParams.get('view') === '1';
		const fromParam = url.searchParams.get('from');
		const fast = url.searchParams.get('fast') === '1';
		await respondWithCard(res, card, fromParam, countView, fast);
		return;
	}

	sendJson(res, 404, { error: 'Not found' });
}

await initDb();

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
