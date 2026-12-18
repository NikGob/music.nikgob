import assert from 'node:assert/strict';
import { describe, it } from 'node:test';
import { buildBaseSlug, slugifySegment, validatePrettySlug } from '../dist/slug.js';

describe('slugifySegment', () => {
	it('lowercases and hyphenates latin text', () => {
		assert.equal(slugifySegment('One More Time'), 'one-more-time');
		assert.equal(slugifySegment('Daft Punk'), 'daft-punk');
	});

	it('collapses punctuation and repeated separators', () => {
		assert.equal(slugifySegment('Track #1 (Remastered)'), 'track-1-remastered');
		assert.equal(slugifySegment('  Hello   World  '), 'hello-world');
		assert.equal(slugifySegment('a---b'), 'a-b');
	});

	it('strips diacritics through NFKD normalization', () => {
		assert.equal(slugifySegment('Björk'), 'bjork');
		assert.equal(slugifySegment('Café'), 'cafe');
		assert.equal(slugifySegment('Ünïcödé'), 'unicode');
	});

	it('transliterates cyrillic', () => {
		assert.equal(slugifySegment('Привет Мир'), 'privet-mir');
		assert.equal(slugifySegment('Ёлка'), 'elka');
		assert.equal(slugifySegment('Щука'), 'shchuka');
		assert.equal(slugifySegment('Объект'), 'obekt');
		assert.equal(slugifySegment('Яндекс Музыка'), 'yandeks-muzyka');
	});

	it('returns an empty segment for scripts without a latin mapping', () => {
		assert.equal(slugifySegment('東京'), '');
		assert.equal(slugifySegment('!!!'), '');
		assert.equal(slugifySegment(''), '');
	});

	it('caps the segment length and never ends with a separator', () => {
		assert.equal(slugifySegment('a'.repeat(100)).length, 64);
		assert.equal(slugifySegment(`${'a'.repeat(63)} b`), 'a'.repeat(63));
		assert.equal(slugifySegment('abcdef', 3), 'abc');
		assert.equal(slugifySegment('ab-cd', 3), 'ab');
	});
});

describe('buildBaseSlug', () => {
	it('builds artist and title segments for tracks', () => {
		assert.equal(buildBaseSlug('track', 'Daft Punk', 'One More Time', 'AbC123'), 'daft-punk/one-more-time');
	});

	it('drops the artist segment when it has no latin mapping', () => {
		assert.equal(buildBaseSlug('album', '東京', 'Discovery', 'AbC123'), 'album/discovery');
		assert.equal(buildBaseSlug('track', '東京', 'Discovery', 'AbC123'), 'track/discovery');
	});

	it('falls back to the card id when the title has no latin mapping', () => {
		assert.equal(buildBaseSlug('track', 'Daft Punk', '東京', 'AbC123'), 'daft-punk/abc123');
		assert.equal(buildBaseSlug('playlist', 'Daft Punk', '', 'AbC123'), 'playlist/abc123');
	});

	it('keeps playlists flat', () => {
		assert.equal(buildBaseSlug('playlist', 'Daft Punk', 'My Mix', 'AbC123'), 'playlist/my-mix');
	});

	it('suffixes artist names that collide with reserved route prefixes', () => {
		assert.equal(buildBaseSlug('track', 'Track', 'Song', 'AbC123'), 'track-music/song');
		assert.equal(buildBaseSlug('track', 'API', 'Song', 'AbC123'), 'api-music/song');
		assert.equal(buildBaseSlug('album', 'Static', 'Song', 'AbC123'), 'static-music/song');
		assert.equal(buildBaseSlug('track', 'Robots', 'Song', 'AbC123'), 'robots-music/song');
		assert.equal(buildBaseSlug('track', 'PL', 'Song', 'AbC123'), 'pl-music/song');
	});
});

describe('validatePrettySlug', () => {
	it('accepts lowercase two segment slugs including existing /pl/<slug> cards', () => {
		assert.equal(validatePrettySlug('daft-punk/one-more-time'), true);
		assert.equal(validatePrettySlug('ab/b'), true);
		assert.equal(validatePrettySlug('playlist/my-mix'), true);
		assert.equal(validatePrettySlug('track/song'), true);
		assert.equal(validatePrettySlug('pl/legacy-song'), true);
	});

	it('rejects reserved route prefixes', () => {
		for (const prefix of ['t', 'a', 'p', 's', 'api', 'static', 'assets']) {
			assert.equal(validatePrettySlug(`${prefix}/song`), false, prefix);
		}
	});

	it('rejects uppercase, spaces and extra segments', () => {
		assert.equal(validatePrettySlug('Daft-Punk/Song'), false);
		assert.equal(validatePrettySlug('daft punk/song'), false);
		assert.equal(validatePrettySlug('a/b/c'), false);
		assert.equal(validatePrettySlug('a/'), false);
		assert.equal(validatePrettySlug('/b'), false);
		assert.equal(validatePrettySlug(''), false);
		assert.equal(validatePrettySlug('-a/b'), false);
	});

	it('enforces the per segment length bounds', () => {
		assert.equal(validatePrettySlug(`${'a'.repeat(64)}/b`), true);
		assert.equal(validatePrettySlug(`${'a'.repeat(65)}/b`), false);
		assert.equal(validatePrettySlug(`ab/${'b'.repeat(80)}`), true);
		assert.equal(validatePrettySlug(`ab/${'b'.repeat(81)}`), false);
	});
});
