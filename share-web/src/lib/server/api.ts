import { error, redirect } from '@sveltejs/kit';
import { env } from '$env/dynamic/private';
import { messagesFor, type Locale } from '$lib/i18n';
import type { CardPageData } from '$lib/types';
import { parseClientIp } from './client-ip';

const FORBIDDEN_SLUG_PREFIXES = new Set(['t', 'a', 'p', 's', 'api', '_app', 'static', 'assets']);

export function getApiOrigin(): string {
	return (env.SHARE_API_ORIGIN || 'https://music-api.nikgob.com').replace(/\/+$/, '');
}

export function validateCardId(id: string): boolean {
	return /^[a-zA-Z0-9_-]{6,20}$/.test(id);
}

export function validatePrettySlug(slug: string): boolean {
	if (!/^[a-z0-9][a-z0-9-]{0,63}\/[a-z0-9][a-z0-9-]{0,79}$/.test(slug)) return false;
	const first = slug.split('/')[0];
	return !FORBIDDEN_SLUG_PREFIXES.has(first);
}

function internalHeaders(clientIp?: string): Record<string, string> {
	const headers: Record<string, string> = { Accept: 'application/json' };
	const token = env.INTERNAL_WEB_TOKEN?.trim();
	if (token) {
		headers['X-Internal-Token'] = token;
		const parsedIp = parseClientIp(clientIp);
		if (parsedIp) headers['X-Client-IP'] = parsedIp;
	}
	return headers;
}

async function fetchCardFromPath(
	fetchFn: typeof fetch,
	path: string,
	params: URLSearchParams,
	clientIp?: string
): Promise<{ status: number; data: CardPageData | null }> {
	const qs = params.toString();
	const url = `${getApiOrigin()}${path}${qs ? `?${qs}` : ''}`;
	try {
		const res = await fetchFn(url, { headers: internalHeaders(clientIp) });
		if (!res.ok) {
			return { status: res.status, data: null };
		}
		const payload = (await res.json()) as CardPageData;
		return { status: 200, data: payload };
	} catch {
		return { status: 503, data: null };
	}
}

export function fetchCardPage(
	fetchFn: typeof fetch,
	id: string,
	opts?: { view?: boolean; from?: string | null; clientIp?: string }
): Promise<{ status: number; data: CardPageData | null }> {
	const params = new URLSearchParams();
	if (opts?.view) params.set('view', '1');
	if (opts?.from) params.set('from', opts.from);
	return fetchCardFromPath(fetchFn, `/api/card/${encodeURIComponent(id)}`, params, opts?.clientIp);
}

export function fetchPlaylistPage(
	fetchFn: typeof fetch,
	id: string,
	opts?: { view?: boolean; from?: string | null; clientIp?: string }
): Promise<{ status: number; data: CardPageData | null }> {
	const params = new URLSearchParams();
	if (opts?.view) params.set('view', '1');
	if (opts?.from) params.set('from', opts.from);
	return fetchCardFromPath(fetchFn, `/api/playlist/${encodeURIComponent(id)}`, params, opts?.clientIp);
}

export function fetchCardBySlug(
	fetchFn: typeof fetch,
	slug: string,
	opts?: { view?: boolean; from?: string | null; clientIp?: string }
): Promise<{ status: number; data: CardPageData | null }> {
	const params = new URLSearchParams();
	params.set('slug', slug.toLowerCase());
	if (opts?.view) params.set('view', '1');
	if (opts?.from) params.set('from', opts.from);
	return fetchCardFromPath(fetchFn, '/api/card-by-slug', params, opts?.clientIp);
}

export function throwForApiStatus(status: number, notFoundMessage: string, locale: Locale = 'ru'): never {
	if (status >= 500) {
		error(503, messagesFor(locale).errorServiceUnavailable);
	}
	error(404, notFoundMessage);
}

export async function loadShortCardRedirect(
	id: string,
	from: string | null,
	fetchFn: typeof fetch,
	locale: Locale = 'ru'
): Promise<never> {
	const t = messagesFor(locale);
	if (!validateCardId(id)) {
		error(404, t.errorNotFound);
	}
	const res = await fetchCardPage(fetchFn, id, { view: false, from });
	if (!res.data) {
		throwForApiStatus(res.status, t.errorNotFound, locale);
	}
	const qs = from ? `?from=${encodeURIComponent(from)}` : '';
	const target =
		res.data.card.ephemeral || res.data.card.slug.startsWith('p/')
			? `/p/${res.data.card.id}${qs}`
			: `/${res.data.card.slug}${qs}`;
	redirect(302, target);
}

export async function resolveParentTrack(
	fetchFn: typeof fetch,
	parentId: string,
	trackIndex: number,
	clientIp: string
): Promise<{
	status: number;
	redirectPath: string | null;
	externalUrl: string | null;
	parentKind: string | null;
}> {
	const url = `${getApiOrigin()}/api/card/${encodeURIComponent(parentId)}/track/${trackIndex}`;
	try {
		const res = await fetchFn(url, {
			method: 'POST',
			headers: internalHeaders(clientIp)
		});
		if (!res.ok) {
			return { status: res.status, redirectPath: null, externalUrl: null, parentKind: null };
		}
		const payload = (await res.json()) as {
			redirectPath?: string;
			externalUrl?: string;
			parentKind?: string;
		};
		return {
			status: 200,
			redirectPath: payload.redirectPath ?? null,
			externalUrl: payload.externalUrl ?? null,
			parentKind: payload.parentKind ?? null
		};
	} catch {
		return { status: 503, redirectPath: null, externalUrl: null, parentKind: null };
	}
}

export async function handleChildTrackRedirect(
	parentId: string,
	indexRaw: string,
	clientIp: string,
	fetchFn: typeof fetch,
	expectedKind: 'album' | 'playlist',
	locale: Locale = 'ru'
): Promise<never> {
	const t = messagesFor(locale);
	const missingParent = expectedKind === 'album' ? t.errorAlbumNotFound : t.errorPlaylistNotFound;
	const missingTrack = expectedKind === 'album' ? t.errorTrackNotInAlbum : t.errorTrackNotInPlaylist;

	if (!validateCardId(parentId)) {
		error(404, missingParent);
	}
	const trackIndex = Number.parseInt(indexRaw, 10);
	if (!Number.isFinite(trackIndex) || trackIndex < 1 || trackIndex > 200) {
		error(404, t.errorTrackNotFound);
	}
	const res = await resolveParentTrack(fetchFn, parentId, trackIndex, clientIp);
	if (res.status === 429) {
		error(429, t.errorTooManyRequestsDetail);
	}
	if (res.status >= 500) {
		error(503, t.errorServiceUnavailable);
	}
	if (res.parentKind !== expectedKind) {
		error(404, missingTrack);
	}
	if (res.externalUrl && (res.externalUrl.startsWith('https://') || res.externalUrl.startsWith('http://'))) {
		redirect(302, res.externalUrl);
	}
	if (!res.redirectPath) {
		error(404, missingTrack);
	}
	redirect(302, res.redirectPath);
}
