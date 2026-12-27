import { error, redirect } from '@sveltejs/kit';
import type { PageServerLoad } from './$types';
import { messagesFor } from '$lib/i18n';
import { fetchCardPage, fetchPlaylistPage, throwForApiStatus, validateCardId } from '$lib/server/api';

export const load: PageServerLoad = async ({ params, url, fetch, locals }) => {
	const t = messagesFor(locals.locale);
	if (!validateCardId(params.id)) {
		error(404, t.errorPlaylistNotFound);
	}
	const from = url.searchParams.get('from');

	// First check isolated ephemeral `shared_playlists` collection (renders directly at /p/<id>,
	// never claiming global `/playlist/<slug>` namespace).
	const plRes = await fetchPlaylistPage(fetch, params.id, { view: true, from, clientIp: locals.clientIp });
	if (plRes.data) {
		return plRes.data;
	}
	if (plRes.status >= 500) {
		throwForApiStatus(plRes.status, t.errorPlaylistNotFound, locals.locale);
	}

	// Fallback for legacy cards stored in `cards`.
	const cardRes = await fetchCardPage(fetch, params.id, { view: true, from, clientIp: locals.clientIp });
	if (!cardRes.data) {
		throwForApiStatus(cardRes.status, t.errorPlaylistNotFound, locals.locale);
	}
	if (cardRes.data.card.ephemeral || cardRes.data.card.slug === `p/${cardRes.data.card.id}`) {
		return cardRes.data;
	}
	const qs = from ? `?from=${encodeURIComponent(from)}` : '';
	redirect(302, `/${cardRes.data.card.slug}${qs}`);
};
