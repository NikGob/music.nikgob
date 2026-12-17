import type { RequestHandler } from './$types';
import { handleChildTrackRedirect } from '$lib/server/api';

export const GET: RequestHandler = ({ params, locals, fetch }) =>
	handleChildTrackRedirect(params.id, params.index, locals.clientIp, fetch, 'playlist', locals.locale);
