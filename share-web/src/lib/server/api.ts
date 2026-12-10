import { error, redirect } from '@sveltejs/kit';
import { env } from '$env/dynamic/private';
import type { CardPageData } from '$lib/types';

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
		if (clientIp && clientIp !== 'unknown') {
			headers['X-Client-IP'] = clientIp;
		}
	}
	return headers;
}

async function fetchCardFromPath(
	fetchFn: typeof fetch,
	path: string,
	params: URLSearchParams
): Promise<{ status: number; data: CardPageData | null }> {
	const qs = params.toString();
	const url = `${getApiOrigin()}${path}${qs ? `?${qs}` : ''}`;
	try {
		const res = await fetchFn(url, { headers: internalHeaders() });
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
	opts?: { view?: boolean; from?: string | null }
): Promise<{ status: number; data: CardPageData | null }> {
	const params = new URLSearchParams();
	if (opts?.view) params.set('view', '1');
	if (opts?.from) params.set('from', opts.from);
	return fetchCardFromPath(fetchFn, `/api/card/${encodeURIComponent(id)}`, params);
}

export function fetchCardBySlug(
	fetchFn: typeof fetch,
	slug: string,
	opts?: { view?: boolean; from?: string | null }
): Promise<{ status: number; data: CardPageData | null }> {
	const params = new URLSearchParams();
	params.set('slug', slug.toLowerCase());
	if (opts?.view) params.set('view', '1');
	if (opts?.from) params.set('from', opts.from);
	return fetchCardFromPath(fetchFn, '/api/card-by-slug', params);
}

export function throwForApiStatus(status: number, notFoundMessage: string): never {
	if (status >= 500) {
		error(503, 'Сервис временно недоступен, попробуй чуть позже');
	}
	error(404, notFoundMessage);
}

export async function loadShortCardRedirect(
	id: string,
	from: string | null,
	fetchFn: typeof fetch
): Promise<never> {
	if (!validateCardId(id)) {
		error(404, 'Карточка не найдена');
	}
	const res = await fetchCardPage(fetchFn, id, { view: false, from });
	if (!res.data) {
		throwForApiStatus(res.status, 'Карточка не найдена');
	}
	const qs = from ? `?from=${encodeURIComponent(from)}` : '';
	redirect(302, `/${res.data.card.slug}${qs}`);
}

export async function resolveParentTrack(
	fetchFn: typeof fetch,
	parentId: string,
	trackIndex: number,
	clientIp: string
): Promise<{ status: number; redirectPath: string | null; parentKind: string | null }> {
	const url = `${getApiOrigin()}/api/card/${encodeURIComponent(parentId)}/track/${trackIndex}`;
	try {
		const res = await fetchFn(url, {
			method: 'POST',
			headers: internalHeaders(clientIp)
		});
		if (!res.ok) {
			return { status: res.status, redirectPath: null, parentKind: null };
		}
		const payload = (await res.json()) as { redirectPath?: string; parentKind?: string };
		return {
			status: 200,
			redirectPath: payload.redirectPath ?? null,
			parentKind: payload.parentKind ?? null
		};
	} catch {
		return { status: 503, redirectPath: null, parentKind: null };
	}
}

export async function handleChildTrackRedirect(
	parentId: string,
	indexRaw: string,
	clientIp: string,
	fetchFn: typeof fetch,
	expectedKind: 'album' | 'playlist'
): Promise<never> {
	const missingParent = expectedKind === 'album' ? 'Альбом не найден' : 'Плейлист не найден';
	const missingTrack = expectedKind === 'album' ? 'Трек не найден в альбоме' : 'Трек не найден в плейлисте';

	if (!validateCardId(parentId)) {
		error(404, missingParent);
	}
	const trackIndex = Number.parseInt(indexRaw, 10);
	if (!Number.isFinite(trackIndex) || trackIndex < 1 || trackIndex > 200) {
		error(404, 'Трек не найден');
	}
	const res = await resolveParentTrack(fetchFn, parentId, trackIndex, clientIp);
	if (res.status === 429) {
		error(429, 'Слишком много запросов, попробуй чуть позже');
	}
	if (res.status >= 500) {
		error(503, 'Сервис временно недоступен, попробуй чуть позже');
	}
	if (!res.redirectPath || res.parentKind !== expectedKind) {
		error(404, missingTrack);
	}
	redirect(302, res.redirectPath);
}
