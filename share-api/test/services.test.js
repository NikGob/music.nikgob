import assert from 'node:assert/strict';
import { describe, it } from 'node:test';
import { pickAppOpenUrl, SERVICE_MAP, SERVICES } from '../dist/services.js';

describe('SERVICES', () => {
	it('lists every supported platform once', () => {
		assert.equal(SERVICES.length, 7);
		assert.deepEqual(
			SERVICES.map((service) => service.key),
			['spotify', 'youtube_music', 'apple_music', 'soundcloud', 'deezer', 'yandex_music', 'vk_music']
		);
		assert.equal(new Set(SERVICES.map((service) => service.key)).size, SERVICES.length);
	});

	it('gives every platform a brand colour, a tier and at least one host', () => {
		for (const service of SERVICES) {
			assert.match(service.brandColor, /^#[0-9A-F]{6}$/i, service.key);
			assert.ok(service.tier === 'primary' || service.tier === 'bottom', service.key);
			assert.ok(service.hosts.length > 0, service.key);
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

	it('indexes the same objects by key', () => {
		for (const service of SERVICES) {
			assert.equal(SERVICE_MAP[service.key], service);
		}
	});
});

describe('pickAppOpenUrl', () => {
	it('wraps the card url in the app scheme', () => {
		assert.equal(
			pickAppOpenUrl('https://music.nikgob.com/daft-punk/one-more-time'),
			'nikgob://open?url=https%3A%2F%2Fmusic.nikgob.com%2Fdaft-punk%2Fone-more-time'
		);
	});

	it('returns null without a card url', () => {
		assert.equal(pickAppOpenUrl(), null);
		assert.equal(pickAppOpenUrl(''), null);
	});
});
