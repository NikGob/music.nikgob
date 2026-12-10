import { error } from '@sveltejs/kit';
import type { PageServerLoad } from './$types';
import { fetchCardBySlug, throwForApiStatus, validatePrettySlug } from '$lib/server/api';

export const load: PageServerLoad = async ({ params, url, fetch }) => {
	const slug = `${params.artist}/${params.slug}`.toLowerCase();
	if (!validatePrettySlug(slug)) {
		error(404, 'Карточка не найдена');
	}
	const from = url.searchParams.get('from');
	const res = await fetchCardBySlug(fetch, slug, { view: true, from });
	if (!res.data) {
		throwForApiStatus(res.status, 'Карточка не найдена');
	}
	return res.data;
};
