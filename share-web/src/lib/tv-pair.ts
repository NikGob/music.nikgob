export const TV_PAIR_SCHEME = 'nikgob://tv-pair';

/**
 * Strips whitespace and dashes and returns a 6-digit pairing code, or `null`
 * when the input is missing or malformed.
 */
export function normalizeTvCode(raw: string | null | undefined): string | null {
	if (typeof raw !== 'string') return null;
	const cleaned = raw.replace(/[\s-]+/g, '');
	return /^\d{6}$/.test(cleaned) ? cleaned : null;
}

/**
 * Formats a normalized 6-digit code as `482 917` for clear visual scanning.
 */
export function formatTvCode(code: string): string {
	const normalized = normalizeTvCode(code);
	if (!normalized) return '';
	return `${normalized.slice(0, 3)} ${normalized.slice(3)}`;
}

/**
 * Builds the `nikgob://tv-pair` deep link for desktop and mobile apps.
 */
export function buildTvPairDeepLink(code: string | null | undefined): string {
	const normalized = normalizeTvCode(code);
	return normalized ? `${TV_PAIR_SCHEME}?code=${normalized}` : TV_PAIR_SCHEME;
}

export function resolveTvPair(searchParams: URLSearchParams, hash = '') {
	const rawCode = searchParams.get('code') ?? (hash ? hash.replace(/^#(?:code=)?/, '') : null);
	const code = normalizeTvCode(rawCode);
	return {
		code,
		formattedCode: code ? formatTvCode(code) : null,
		deepLink: buildTvPairDeepLink(code),
		hasRawCode: rawCode !== null
	};
}

export function shouldScrubTvUrl(url: URL): boolean {
	return url.searchParams.has('code') || url.href.includes('#');
}
