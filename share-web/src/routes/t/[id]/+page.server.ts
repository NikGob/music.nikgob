import type { PageServerLoad } from './$types';
import { loadShortCardRedirect } from '$lib/server/api';

export const load: PageServerLoad = ({ params, url, fetch }) =>
	loadShortCardRedirect(params.id, url.searchParams.get('from'), fetch);
