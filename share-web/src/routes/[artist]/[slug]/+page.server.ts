import { error } from '@sveltejs/kit';
import type { PageServerLoad } from './$types';
import { messagesFor } from '$lib/i18n';
import { fetchCardBySlug, throwForApiStatus, validatePrettySlug } from '$lib/server/api';

export const load: PageServerLoad = async ({ params, url, fetch, locals }) => {
	const t = messagesFor(locals.locale);
	const slug = `${params.artist}/${params.slug}`.toLowerCase();
	if (!validatePrettySlug(slug)) {
		error(404, t.errorNotFound);
	}
	const from = url.searchParams.get('from');
	const res = await fetchCardBySlug(fetch, slug, { view: true, from, clientIp: locals.clientIp });
	if (!res.data) {
		throwForApiStatus(res.status, t.errorNotFound, locals.locale);
	}
	return res.data;
};
