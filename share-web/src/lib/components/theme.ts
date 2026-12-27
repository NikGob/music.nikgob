import type { CardKind, M3Palette, M3ThemeTokens, TrackItem } from '$lib/types';

export const THEME_STORAGE_KEY = 'nikgob-theme';
export const GITHUB_URL = 'https://github.com/NikGob/music.nikgob';
export const RELEASES_URL = 'https://github.com/NikGob/music.nikgob/releases';

const HEX = /^#[0-9a-f]{6}$/i;

function kebab(role: string): string {
	return role.replace(/[A-Z]/g, (c) => `-${c.toLowerCase()}`);
}

function declarations(palette: M3Palette): string {
	return (Object.entries(palette) as Array<[string, string]>)
		.filter(([role, value]) => /^[a-zA-Z0-9-]+$/.test(role) && HEX.test(value))
		.map(([role, value]) => `--md-${kebab(role)}:${value}`)
		.join(';');
}

/**
 * Scheme roles as CSS custom properties. `html:root` outranks the baseline
 * `:root` palette in app.css regardless of stylesheet order.
 */
export function themeCss(theme: M3ThemeTokens): string {
	const light = declarations(theme.light);
	const dark = declarations(theme.dark);
	return (
		`html:root{color-scheme:light;${light}}` +
		`html:root[data-theme=dark]{color-scheme:dark;${dark}}` +
		`@media (prefers-color-scheme:dark){html:root:not([data-theme=light]){color-scheme:dark;${dark}}}`
	);
}

/** VK Music links without a direct id point at the search page. */
export function isSearchLink(href: string): boolean {
	try {
		const url = new URL(href);
		return url.pathname.replace(/\/+$/, '') === '/audio' && url.searchParams.has('q');
	} catch {
		return false;
	}
}

export function pluralRu(n: number, one: string, few: string, many: string): string {
	const mod10 = n % 10;
	const mod100 = n % 100;
	if (mod10 === 1 && mod100 !== 11) return one;
	if (mod10 >= 2 && mod10 <= 4 && (mod100 < 12 || mod100 > 14)) return few;
	return many;
}

export function trackCountLabel(n: number): string {
	return `${n} ${pluralRu(n, 'трек', 'трека', 'треков')}`;
}

export function totalDurationLabel(tracks: readonly TrackItem[]): string {
	let total = 0;
	for (const t of tracks) {
		if (t.duration_ms && Number.isFinite(t.duration_ms) && t.duration_ms > 0) total += t.duration_ms;
	}
	if (total <= 0) return '';
	const minutes = Math.round(total / 60000);
	if (minutes < 60) return `${Math.max(1, minutes)} мин`;
	const h = Math.floor(minutes / 60);
	const m = minutes % 60;
	return m > 0 ? `${h} ч ${m} мин` : `${h} ч`;
}

export const KIND_LABEL: Record<CardKind, string> = {
	track: 'Трек',
	album: 'Альбом',
	playlist: 'Плейлист'
};

export const OG_TYPE: Record<CardKind, string> = {
	track: 'music.song',
	album: 'music.album',
	playlist: 'music.playlist'
};

export function sameName(a: string, b: string): boolean {
	return a.trim().toLocaleLowerCase('ru') === b.trim().toLocaleLowerCase('ru');
}

/** Flips the page between light and dark and remembers the choice. */
export function toggleTheme(): 'light' | 'dark' {
	const root = document.documentElement;
	const current = getComputedStyle(root).colorScheme.includes('dark') ? 'dark' : 'light';
	const next = current === 'dark' ? 'light' : 'dark';
	root.dataset.theme = next;
	try {
		localStorage.setItem(THEME_STORAGE_KEY, next);
	} catch {
		/* storage may be unavailable (private mode, blocked cookies) */
	}
	return next;
}
