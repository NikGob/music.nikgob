import assert from 'node:assert/strict';
import { describe, it } from 'node:test';
import { formatDuration, kindRoutePrefix, SERVICES } from '../src/lib/services.ts';

describe('SERVICES', () => {
	it('lists the supported platforms in display order', () => {
		assert.deepEqual(
			SERVICES.map((service) => service.key),
			['spotify', 'youtube_music', 'apple_music', 'soundcloud', 'deezer', 'yandex_music', 'vk_music']
		);
	});

	it('gives every platform a brand colour and a tier', () => {
		for (const service of SERVICES) {
			assert.match(service.brandColor, /^#[0-9A-F]{6}$/i, service.key);
			assert.ok(service.tier === 'primary' || service.tier === 'bottom', service.key);
			assert.ok(service.name.length > 0, service.key);
			assert.ok(service.shortName.length > 0, service.key);
		}
	});

	it('keeps the primary tier ahead of the bottom tier', () => {
		assert.deepEqual(
			SERVICES.map((service) => service.tier),
			['primary', 'primary', 'primary', 'primary', 'primary', 'bottom', 'bottom']
		);
	});
});

describe('kindRoutePrefix', () => {
	it('maps each card kind to its short route', () => {
		assert.equal(kindRoutePrefix('track'), 't');
		assert.equal(kindRoutePrefix('album'), 'a');
		assert.equal(kindRoutePrefix('playlist'), 'p');
	});
});

describe('formatDuration', () => {
	it('formats minutes and seconds', () => {
		assert.equal(formatDuration(1000), '0:01');
		assert.equal(formatDuration(59_000), '0:59');
		assert.equal(formatDuration(60_000), '1:00');
		assert.equal(formatDuration(320_000), '5:20');
	});

	it('adds the hour segment for long tracks', () => {
		assert.equal(formatDuration(3_600_000), '1:00:00');
		assert.equal(formatDuration(3_725_000), '1:02:05');
	});

	it('returns an empty label for missing or invalid durations', () => {
		assert.equal(formatDuration(0), '');
		assert.equal(formatDuration(null), '');
		assert.equal(formatDuration(undefined), '');
		assert.equal(formatDuration(-1), '');
		assert.equal(formatDuration(Number.NaN), '');
		assert.equal(formatDuration(Number.POSITIVE_INFINITY), '');
	});
});
