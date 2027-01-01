import assert from 'node:assert/strict';
import { afterEach, describe, it } from 'node:test';
import {
	detectClientLocale,
	detectServerLocale,
	formatCardDescription,
	formatParentLabel,
	formatTotalDuration,
	formatTrackCount,
	kindLabel,
	LOCALE_COOKIE,
	LOCALE_STORAGE_KEY,
	LOCALES,
	MESSAGES,
	normalizeLocale,
	parseAcceptLanguage,
	persistLocale,
	serviceDisplayName,
	serviceShortDisplayName
} from '../src/lib/i18n.ts';
import { SERVICES } from '../src/lib/services.ts';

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

describe('normalizeLocale', () => {
	it('normalizes Russian and English tags', () => {
		assert.equal(normalizeLocale('ru'), 'ru');
		assert.equal(normalizeLocale('RU-ru'), 'ru');
		assert.equal(normalizeLocale('ru_BY'), 'ru');
		assert.equal(normalizeLocale('en'), 'en');
		assert.equal(normalizeLocale('en-US'), 'en');
		assert.equal(normalizeLocale('en_GB'), 'en');
		assert.equal(normalizeLocale('de-DE'), null);
		assert.equal(normalizeLocale(''), null);
		assert.equal(normalizeLocale(null), null);
	});
});

describe('parseAcceptLanguage', () => {
	it('picks Russian when Russian outranks English', () => {
		assert.equal(parseAcceptLanguage('ru-RU,ru;q=0.9,en-US;q=0.8,en;q=0.7'), 'ru');
		assert.equal(parseAcceptLanguage('uk-UA,ru;q=0.8,en;q=0.7'), 'ru');
		assert.equal(parseAcceptLanguage('ru;q=0.9,en;q=0.9'), 'ru');
	});

	it('picks English when English outranks Russian or neither is listed', () => {
		assert.equal(parseAcceptLanguage('en-US,en;q=0.9,ru;q=0.8'), 'en');
		assert.equal(parseAcceptLanguage('en;q=0.9,ru;q=0.9'), 'en');
		assert.equal(parseAcceptLanguage('de-DE,de;q=0.9,fr;q=0.8'), 'en');
		assert.equal(parseAcceptLanguage('*'), 'en');
		assert.equal(parseAcceptLanguage(''), 'en');
		assert.equal(parseAcceptLanguage(null), 'en');
	});

	it('respects q=0 rejections and malformed weights', () => {
		assert.equal(parseAcceptLanguage('ru;q=0, en;q=0.5'), 'en');
		assert.equal(parseAcceptLanguage('en;q=0, ru;q=0.5'), 'ru');
		assert.equal(parseAcceptLanguage('ru;q=invalid, en;q=0.4'), 'en');
	});
});

describe('detectServerLocale', () => {
	it('prioritizes query param over cookie over Accept-Language', () => {
		assert.equal(
			detectServerLocale({ queryLang: 'en', cookieLang: 'ru', acceptLanguage: 'ru-RU' }),
			'en'
		);
		assert.equal(
			detectServerLocale({ queryLang: 'fr', cookieLang: 'ru', acceptLanguage: 'en-US' }),
			'ru'
		);
		assert.equal(
			detectServerLocale({ queryLang: null, cookieLang: null, acceptLanguage: 'ru-RU,en;q=0.5' }),
			'ru'
		);
		assert.equal(
			detectServerLocale({ queryLang: null, cookieLang: null, acceptLanguage: 'ja-JP' }),
			'en'
		);
	});
});

describe('client persistence', () => {
	it('persists locale to document.documentElement.lang, cookie, and localStorage', () => {
		const doc = { documentElement: { lang: 'ru' }, cookie: '' };
		const store = new Map();
		setGlobal('document', doc);
		setGlobal('localStorage', {
			getItem: (k) => store.get(k) ?? null,
			setItem: (k, v) => store.set(k, v)
		});

		persistLocale('en');
		assert.equal(doc.documentElement.lang, 'en');
		assert.ok(doc.cookie.includes(`${LOCALE_COOKIE}=en`));
		assert.equal(store.get(LOCALE_STORAGE_KEY), 'en');
		assert.equal(detectClientLocale('ru'), 'en');
	});

	it('falls back cleanly when storage throws', () => {
		setGlobal('localStorage', {
			getItem: () => {
				throw new Error('blocked');
			},
			setItem: () => {
				throw new Error('blocked');
			}
		});
		const doc = { documentElement: { lang: 'ru' }, cookie: '' };
		setGlobal('document', doc);

		assert.equal(detectClientLocale('en'), 'en');
		persistLocale('en');
		assert.equal(doc.documentElement.lang, 'en');
	});
});

describe('MESSAGES dictionary parity', () => {
	it('points both TV pairing hints to Mesh and names the code on copy failure', () => {
		for (const [locale, path, failure] of [
			['ru', 'music.nikgob → Mesh → Добавить устройство → Телевизор', 'Не удалось скопировать код'],
			['en', 'music.nikgob → Mesh → Add device → TV', 'Could not copy code']
		]) {
			const messages = MESSAGES[locale];
			assert.ok(messages.tvManualHintPrefix.includes(path));
			assert.ok(messages.tvNoCodeHint.includes(path));
			assert.equal(messages.tvCopyCodeFailed, failure);
		}
	});

	it('has identical non-empty keys across ru and en', () => {
		assert.deepEqual([...LOCALES], ['ru', 'en']);
		const ruKeys = Object.keys(MESSAGES.ru).sort();
		const enKeys = Object.keys(MESSAGES.en).sort();
		assert.deepEqual(enKeys, ruKeys);
		for (const loc of LOCALES) {
			for (const key of ruKeys) {
				const value = MESSAGES[loc][key];
				assert.equal(typeof value, 'string', `${loc}.${key}`);
				assert.ok(value.trim().length > 0, `${loc}.${key} must be non-empty`);
			}
		}
	});
});

describe('localized formatting', () => {
	it('pluralizes track counts in RU and EN', () => {
		assert.equal(formatTrackCount(1, 'ru'), '1 трек');
		assert.equal(formatTrackCount(2, 'ru'), '2 трека');
		assert.equal(formatTrackCount(5, 'ru'), '5 треков');
		assert.equal(formatTrackCount(11, 'ru'), '11 треков');
		assert.equal(formatTrackCount(21, 'ru'), '21 трек');
		assert.equal(formatTrackCount(22, 'ru'), '22 трека');

		assert.equal(formatTrackCount(0, 'en'), '0 tracks');
		assert.equal(formatTrackCount(1, 'en'), '1 track');
		assert.equal(formatTrackCount(7, 'en'), '7 tracks');
	});

	it('formats total durations in RU and EN', () => {
		const short = [{ index: 1, title: 'a', artist: 'b', duration_ms: 13 * 60_000 }];
		const hour = [{ index: 1, title: 'a', artist: 'b', duration_ms: 60 * 60_000 }];
		const hourHalf = [{ index: 1, title: 'a', artist: 'b', duration_ms: 90 * 60_000 }];

		assert.equal(formatTotalDuration(short, 'ru'), '13 мин');
		assert.equal(formatTotalDuration(hour, 'ru'), '1 ч');
		assert.equal(formatTotalDuration(hourHalf, 'ru'), '1 ч 30 мин');

		assert.equal(formatTotalDuration(short, 'en'), '13 min');
		assert.equal(formatTotalDuration(hour, 'en'), '1 hr');
		assert.equal(formatTotalDuration(hourHalf, 'en'), '1 hr 30 min');
		assert.equal(formatTotalDuration([], 'en'), '');
	});

	it('localizes service names, kind labels, parent breadcrumbs, and OG descriptions', () => {
		const yandex = SERVICES.find((s) => s.key === 'yandex_music');
		const vk = SERVICES.find((s) => s.key === 'vk_music');
		const spotify = SERVICES.find((s) => s.key === 'spotify');

		assert.equal(serviceDisplayName(yandex, 'ru'), 'Яндекс Музыка');
		assert.equal(serviceDisplayName(yandex, 'en'), 'Yandex Music');
		assert.equal(serviceShortDisplayName(yandex, 'en'), 'Yandex');
		assert.equal(serviceDisplayName(vk, 'ru'), 'VK Музыка');
		assert.equal(serviceDisplayName(vk, 'en'), 'VK Music');
		assert.equal(serviceDisplayName(spotify, 'en'), 'Spotify');

		assert.equal(kindLabel('track', 'ru'), 'Трек');
		assert.equal(kindLabel('track', 'en'), 'Track');
		assert.equal(kindLabel('album', 'en'), 'Album');
		assert.equal(kindLabel('playlist', 'en'), 'Playlist');

		assert.equal(formatParentLabel('album', 'Discovery', 'ru'), 'Из альбома «Discovery»');
		assert.equal(formatParentLabel('album', 'Discovery', 'en'), 'From album “Discovery”');
		assert.equal(formatParentLabel('playlist', 'Night', 'en'), 'From playlist “Night”');

		const card = {
			id: 'abc123',
			slug: 'daft-punk/discovery',
			kind: 'album',
			title: 'Discovery',
			artist: 'Daft Punk',
			album: null,
			duration_ms: null,
			isrc: null,
			cover_url: null,
			seed_argb: 0,
			links: { spotify: 'https://open.spotify.com/album/1', yandex_music: 'https://music.yandex.ru/album/1' },
			tracks: [
				{ index: 1, title: 'One More Time', artist: 'Daft Punk', duration_ms: 320_000 },
				{ index: 2, title: 'Aerodynamic', artist: 'Daft Punk', duration_ms: 212_000 }
			],
			created_at: 0
		};

		assert.equal(
			formatCardDescription(card, SERVICES, 'ru'),
			'Альбом · 2 трека — слушай в Spotify, Яндекс'
		);
		assert.equal(
			formatCardDescription(card, SERVICES, 'en'),
			'Album · 2 tracks — listen on Spotify, Yandex'
		);
		assert.equal(
			formatCardDescription({ ...card, links: {} }, SERVICES, 'en'),
			'Album · 2 tracks — listen in music.nikgob'
		);
	});
});
