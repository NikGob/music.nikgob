import { resolveTvPair } from '$lib/tv-pair';
import type { PageLoad } from './$types';

export const load: PageLoad = ({ url }) => resolveTvPair(url.searchParams);
