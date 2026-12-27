import type { Handle } from '@sveltejs/kit';
import { detectServerLocale, LOCALE_COOKIE } from '$lib/i18n';
import { buildPairCsp } from '$lib/mesh-pair';
import { extractClientIp } from '$lib/server/client-ip';

const isDev = Boolean((import.meta as { env?: { DEV?: boolean } }).env?.DEV);

export const handle: Handle = async ({ event, resolve }) => {
	event.locals.clientIp = extractClientIp(event);

	const locale = detectServerLocale({
		queryLang: event.url.searchParams.get('lang'),
		cookieLang: event.cookies.get(LOCALE_COOKIE),
		acceptLanguage: event.request.headers.get('accept-language')
	});
	event.locals.locale = locale;

	const response = await resolve(event, {
		transformPageChunk: ({ html }) => html.replace('%lang%', locale)
	});
	if (/^\/pair\/?$/.test(event.url.pathname)) {
		response.headers.set(
			'Content-Security-Policy',
			buildPairCsp(response.headers.get('Content-Security-Policy'), isDev)
		);
	}
	if (!response.headers.has('X-Content-Type-Options')) {
		response.headers.set('X-Content-Type-Options', 'nosniff');
	}
	if (!response.headers.has('Referrer-Policy')) {
		response.headers.set('Referrer-Policy', 'strict-origin-when-cross-origin');
	}
	if (!response.headers.has('X-Frame-Options')) {
		response.headers.set('X-Frame-Options', 'DENY');
	}
	if (!response.headers.has('Permissions-Policy')) {
		response.headers.set('Permissions-Policy', 'camera=(), microphone=(), geolocation=()');
	}
	response.headers.append('Vary', 'Accept-Language');
	return response;
};
