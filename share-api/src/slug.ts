import type { CardKind } from './types.js';

const CYRILLIC_MAP: Record<string, string> = {
	а: 'a',
	б: 'b',
	в: 'v',
	г: 'g',
	д: 'd',
	е: 'e',
	ё: 'e',
	ж: 'zh',
	з: 'z',
	и: 'i',
	й: 'y',
	к: 'k',
	л: 'l',
	м: 'm',
	н: 'n',
	о: 'o',
	п: 'p',
	р: 'r',
	с: 's',
	т: 't',
	у: 'u',
	ф: 'f',
	х: 'kh',
	ц: 'ts',
	ч: 'ch',
	ш: 'sh',
	щ: 'shch',
	ъ: '',
	ы: 'y',
	ь: '',
	э: 'e',
	ю: 'yu',
	я: 'ya'
};

const RESERVED_PREFIXES = new Set([
	't',
	'a',
	'p',
	'pl',
	's',
	'track',
	'album',
	'playlist',
	'api',
	'_app',
	'static',
	'assets',
	'favicon',
	'robots',
	'sitemap'
]);

const FORBIDDEN_SLUG_PREFIXES = new Set(['t', 'a', 'p', 's', 'api', '_app', 'static', 'assets']);

export function slugifySegment(raw: string, maxLen = 64): string {
	const lowered = raw.normalize('NFKD').replace(/[\u0300-\u036f]/g, '').toLowerCase();
	let transliterated = '';
	for (const ch of lowered) {
		transliterated += CYRILLIC_MAP[ch] ?? ch;
	}
	const clean = transliterated
		.replace(/[^a-z0-9]+/g, '-')
		.replace(/^-+|-+$/g, '')
		.slice(0, maxLen)
		.replace(/-+$/g, '');
	return clean;
}

export function buildBaseSlug(kind: CardKind, artist: string, title: string, fallbackId: string): string {
	const titleSeg = slugifySegment(title) || fallbackId.toLowerCase();
	if (kind === 'playlist') {
		return `playlist/${titleSeg}`;
	}
	let artistSeg = slugifySegment(artist);
	if (!artistSeg) {
		return `${kind === 'album' ? 'album' : 'track'}/${titleSeg}`;
	}
	if (RESERVED_PREFIXES.has(artistSeg)) {
		artistSeg = `${artistSeg}-music`;
	}
	return `${artistSeg}/${titleSeg}`;
}

export function validatePrettySlug(raw: string): boolean {
	if (!/^[a-z0-9][a-z0-9-]{0,63}\/[a-z0-9][a-z0-9-]{0,79}$/.test(raw)) return false;
	const first = raw.split('/')[0];
	return !FORBIDDEN_SLUG_PREFIXES.has(first);
}
