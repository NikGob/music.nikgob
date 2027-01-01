export const TV_PAIR_SCHEME = 'nikgob://tv-pair';
export const ANDROID_TV_PAIR_PACKAGE = 'dev.nikgob.music';
export const ANDROID_TV_PAIR_FALLBACK_URL = 'https://github.com/NikGob/music.nikgob/releases/latest';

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

/**
 * Builds a package-pinned Android `intent://` URI for `nikgob://tv-pair` with a
 * code-free fallback URL when the app is not installed.
 */
export function buildAndroidTvPairIntent(
	code: string | null | undefined,
	fallbackUrl: string = ANDROID_TV_PAIR_FALLBACK_URL
): string {
	const deepLink = buildTvPairDeepLink(code);
	const target = deepLink.slice('nikgob://'.length);
	const safeFallback =
		typeof fallbackUrl === 'string' && /^https?:\/\//i.test(fallbackUrl.trim())
			? fallbackUrl.trim()
			: ANDROID_TV_PAIR_FALLBACK_URL;
	const fallback = encodeURIComponent(safeFallback);
	return `intent://${target}#Intent;scheme=nikgob;package=${ANDROID_TV_PAIR_PACKAGE};S.browser_fallback_url=${fallback};end`;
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
