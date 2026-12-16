import assert from 'node:assert/strict';
import { afterEach, describe, it } from 'node:test';
import {
	GITHUB_URL,
	isSearchLink,
	KIND_LABEL,
	OG_TYPE,
	pluralRu,
	RELEASES_URL,
	sameName,
	THEME_STORAGE_KEY,
	themeCss,
	toggleTheme,
	totalDurationLabel,
	trackCountLabel
} from '../src/lib/components/theme.ts';

const ROLES = [
	'surface',
	'surfaceDim',
	'surfaceContainerLowest',
	'surfaceContainerLow',
	'surfaceContainer',
	'surfaceContainerHigh',
	'surfaceContainerHighest',
	'onSurface',
	'onSurfaceVariant',
	'primary',
	'onPrimary',
	'primaryContainer',
	'onPrimaryContainer',
	'secondary',
	'onSecondary',
	'secondaryContainer',
	'onSecondaryContainer',
	'tertiary',
	'onTertiary',
	'tertiaryContainer',
	'onTertiaryContainer',
	'outline',
	'outlineVariant',
	'inverseSurface',
	'inverseOnSurface',
	'inversePrimary'
];

function palette(value) {
	return Object.fromEntries(ROLES.map((role) => [role, value]));
}

const savedGlobals = new Map();

function setGlobal(name, value) {
	if (!savedGlobals.has(name)) savedGlobals.set(name, Object.getOwnPropertyDescriptor(globalThis, name));
	Object.defineProperty(globalThis, name, { value, configurable: true, writable: true });
}

afterEach(() => {
	for (const [name, descriptor] of savedGlobals) {
		if (descriptor) Object.defineProperty(globalThis, name, descriptor);
		else delete globalThis[name];
	}
	savedGlobals.clear();
});

describe('themeCss', () => {
	it('emits light and dark custom properties', () => {
		const css = themeCss({ seedHex: '#6750a4', light: palette('#ffffff'), dark: palette('#000000') });
		assert.ok(css.startsWith('html:root{color-scheme:light;'));
		assert.ok(css.includes('html:root[data-theme=dark]{color-scheme:dark;'));
		assert.ok(css.includes('@media (prefers-color-scheme:dark){html:root:not([data-theme=light]){color-scheme:dark;'));
		assert.ok(css.includes('--md-surface:#ffffff'));
		assert.ok(css.includes('--md-surface-container-highest:#ffffff'));
		assert.ok(css.includes('--md-inverse-on-surface:#ffffff'));
		assert.ok(css.includes('--md-surface:#000000'));
	});

	it('skips roles that are not plain hex colours', () => {
		const light = { ...palette('#ffffff'), primary: 'rgb(1, 2, 3)' };
		const css = themeCss({ seedHex: '#6750a4', light, dark: palette('#000000') });
		assert.ok(!css.includes('--md-primary:rgb'));
		assert.ok(css.includes('--md-surface:#ffffff'));
	});
});

describe('isSearchLink', () => {
	it('detects vk search urls', () => {
		assert.equal(isSearchLink('https://vk.com/audio?q=Daft%20Punk'), true);
		assert.equal(isSearchLink('https://vk.com/audio/?q=x'), true);
	});

	it('rejects direct links and malformed values', () => {
		assert.equal(isSearchLink('https://vk.com/audio'), false);
		assert.equal(isSearchLink('https://open.spotify.com/track/abc'), false);
		assert.equal(isSearchLink('not a url'), false);
	});
});

describe('pluralRu', () => {
	it('picks the russian plural form', () => {
		assert.equal(pluralRu(1, 'трек', 'трека', 'треков'), 'трек');
		assert.equal(pluralRu(2, 'трек', 'трека', 'треков'), 'трека');
		assert.equal(pluralRu(4, 'трек', 'трека', 'треков'), 'трека');
		assert.equal(pluralRu(5, 'трек', 'трека', 'треков'), 'треков');
		assert.equal(pluralRu(11, 'трек', 'трека', 'треков'), 'треков');
		assert.equal(pluralRu(21, 'трек', 'трека', 'треков'), 'трек');
		assert.equal(pluralRu(22, 'трек', 'трека', 'треков'), 'трека');
		assert.equal(pluralRu(111, 'трек', 'трека', 'треков'), 'треков');
		assert.equal(pluralRu(0, 'трек', 'трека', 'треков'), 'треков');
	});
});

describe('trackCountLabel', () => {
	it('appends the matching plural form', () => {
		assert.equal(trackCountLabel(1), '1 трек');
		assert.equal(trackCountLabel(3), '3 трека');
		assert.equal(trackCountLabel(12), '12 треков');
	});
});

describe('totalDurationLabel', () => {
	it('sums the track durations', () => {
		assert.equal(
			totalDurationLabel([
				{ index: 1, title: 'One More Time', artist: 'Daft Punk', duration_ms: 60_000 },
				{ index: 2, title: 'Aerodynamic', artist: 'Daft Punk', duration_ms: 120_000 }
			]),
			'3 мин'
		);
	});

	it('switches to hours for long tracklists', () => {
		assert.equal(totalDurationLabel([{ index: 1, title: 'a', artist: 'b', duration_ms: 3_600_000 }]), '1 ч');
		assert.equal(totalDurationLabel([{ index: 1, title: 'a', artist: 'b', duration_ms: 5_400_000 }]), '1 ч 30 мин');
	});

	it('returns an empty label without usable durations', () => {
		assert.equal(totalDurationLabel([]), '');
		assert.equal(totalDurationLabel([{ index: 1, title: 'a', artist: 'b', duration_ms: null }]), '');
		assert.equal(totalDurationLabel([{ index: 1, title: 'a', artist: 'b', duration_ms: 0 }]), '');
	});
});

describe('sameName', () => {
	it('compares names case and space insensitively', () => {
		assert.equal(sameName(' Daft Punk ', 'daft punk'), true);
		assert.equal(sameName('Daft Punk', 'Daft Punks'), false);
	});
});

describe('card labels', () => {
	it('maps kinds to russian labels and open graph types', () => {
		assert.deepEqual(KIND_LABEL, { track: 'Трек', album: 'Альбом', playlist: 'Плейлист' });
		assert.deepEqual(OG_TYPE, { track: 'music.song', album: 'music.album', playlist: 'music.playlist' });
	});

	it('exposes the project links and storage key', () => {
		assert.equal(GITHUB_URL, 'https://github.com/NikGob/music.nikgob');
		assert.equal(RELEASES_URL, 'https://github.com/NikGob/music.nikgob/releases');
		assert.equal(THEME_STORAGE_KEY, 'nikgob-theme');
	});
});

describe('toggleTheme', () => {
	function install(colorScheme) {
		const root = { dataset: {} };
		const store = new Map();
		setGlobal('document', { documentElement: root });
		setGlobal('getComputedStyle', () => ({ colorScheme }));
		setGlobal('localStorage', { setItem: (key, value) => store.set(key, value) });
		return { root, store };
	}

	it('flips the scheme and remembers the choice', () => {
		const { root, store } = install('light');
		assert.equal(toggleTheme(), 'dark');
		assert.equal(root.dataset.theme, 'dark');
		assert.equal(store.get(THEME_STORAGE_KEY), 'dark');
	});

	it('flips back from dark', () => {
		const { root, store } = install('dark');
		assert.equal(toggleTheme(), 'light');
		assert.equal(root.dataset.theme, 'light');
		assert.equal(store.get(THEME_STORAGE_KEY), 'light');
	});

	it('still flips when storage is unavailable', () => {
		const { root } = install('light');
		setGlobal('localStorage', {
			setItem: () => {
				throw new Error('storage blocked');
			}
		});
		assert.equal(toggleTheme(), 'dark');
		assert.equal(root.dataset.theme, 'dark');
	});
});
