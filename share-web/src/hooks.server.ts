import type { Handle } from '@sveltejs/kit';

export const handle: Handle = async ({ event, resolve }) => {
	const cfIp = event.request.headers.get('cf-connecting-ip')?.trim();
	const fwd = event.request.headers.get('x-forwarded-for')?.split(',')[0]?.trim();
	let ip = cfIp || fwd || '';
	if (!ip) {
		try {
			ip = event.getClientAddress();
		} catch {
			ip = 'unknown';
		}
	}
	event.locals.clientIp = ip;

	const response = await resolve(event);
	response.headers.set('X-Content-Type-Options', 'nosniff');
	response.headers.set('Referrer-Policy', 'strict-origin-when-cross-origin');
	response.headers.set('X-Frame-Options', 'DENY');
	response.headers.set('Permissions-Policy', 'camera=(), microphone=(), geolocation=()');
	return response;
};
