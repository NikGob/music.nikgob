import { pickRandomTheme } from '$lib/server/random-themes';
import type { PageServerLoad } from './$types';

export const load: PageServerLoad = async ({ setHeaders }) => {
	setHeaders({ 'Cache-Control': 'no-store' });
	return {
		theme: pickRandomTheme()
	};
};
