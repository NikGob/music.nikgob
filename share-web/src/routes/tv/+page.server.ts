import { PAIR_SECURITY_HEADERS } from '$lib/mesh-pair';
import type { PageServerLoad } from './$types';

export const load: PageServerLoad = ({ setHeaders }) => {
	setHeaders(PAIR_SECURITY_HEADERS);
	return {};
};
