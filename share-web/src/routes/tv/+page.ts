import { buildTvPairDeepLink, formatTvCode, normalizeTvCode } from '$lib/tv-pair';
import type { PageLoad } from './$types';

export const load: PageLoad = ({ url }) => {
	const rawCode = url.searchParams.get('code');
	const code = normalizeTvCode(rawCode);
	return {
		code,
		formattedCode: code ? formatTvCode(code) : null,
		deepLink: buildTvPairDeepLink(code),
		hasRawCode: Boolean(rawCode && rawCode.trim())
	};
};
