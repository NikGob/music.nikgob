import { error } from '@sveltejs/kit';
import type { PageServerLoad } from './$types';
import { formatCardDescription, messagesFor } from '$lib/i18n';
import { SERVICES } from '$lib/services';
import { pickRandomTheme, RANDOM_M3_THEMES } from '$lib/server/random-themes';
import { decodeStatelessPlaylistToken } from '$lib/server/stateless-playlist';
import { buildStatelessCardPageData, pickDeterministicTheme } from '$lib/stateless-playlist';

export const load: PageServerLoad = ({ url, locals }) => {
	const d = url.searchParams.get('d');
	if (!d) {
		return {
			mode: 'hash' as const,
			theme: pickRandomTheme()
		};
	}

	const card = decodeStatelessPlaylistToken(d);
	if (!card) {
		error(404, messagesFor(locals.locale).errorPlaylistNotFound);
	}

	const theme = pickDeterministicTheme(card, RANDOM_M3_THEMES);
	const ogDescription = formatCardDescription(card, SERVICES, locals.locale);
	const pageData = buildStatelessCardPageData(card, url.href, theme, ogDescription);
	return {
		mode: 'ssr' as const,
		pageData
	};
};
