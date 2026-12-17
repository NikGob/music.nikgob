import type { RequestHandler } from './$types';
import { loadShortCardRedirect } from '$lib/server/api';

export const GET: RequestHandler = ({ params, url, fetch, locals }) =>
	loadShortCardRedirect(params.id, url.searchParams.get('from'), fetch, locals.locale);
