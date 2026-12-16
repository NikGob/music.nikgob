import assert from 'node:assert/strict';
import { describe, it } from 'node:test';
import sharp from 'sharp';
import {
	BASELINE_SEED_ARGB,
	buildM3Theme,
	extractSeedFromBuffer,
	extractSeedFromCoverUrl,
	MONOCHROME_SEED_ARGB
} from '../dist/theme.js';

const HEX = /^#[0-9a-f]{6}$/;

async function solidPng(r, g, b) {
	return await sharp({ create: { width: 8, height: 8, channels: 3, background: { r, g, b } } })
		.png()
		.toBuffer();
}

describe('buildM3Theme', () => {
	it('derives both schemes from the seed', () => {
		const theme = buildM3Theme(BASELINE_SEED_ARGB);
		assert.equal(theme.seedHex, '#6750a4');
		for (const palette of [theme.dark, theme.light]) {
			for (const [role, value] of Object.entries(palette)) {
				assert.match(value, HEX, role);
			}
		}
	});

	it('falls back to the baseline seed for a zero seed', () => {
		assert.deepEqual(buildM3Theme(0), buildM3Theme(BASELINE_SEED_ARGB));
	});

	it('produces different surfaces for dark and light', () => {
		const theme = buildM3Theme(0xff1db954);
		assert.equal(theme.seedHex, '#1db954');
		assert.notEqual(theme.dark.surface, theme.light.surface);
	});

	it('keeps monochrome seeds neutral', () => {
		const theme = buildM3Theme(MONOCHROME_SEED_ARGB);
		assert.equal(theme.seedHex, '#777777');
		for (const palette of [theme.dark, theme.light]) {
			const channels = [1, 3, 5].map((offset) => Number.parseInt(palette.primary.slice(offset, offset + 2), 16));
			const spread = Math.max(...channels) - Math.min(...channels);
			assert.ok(spread <= 1, `${palette.primary} is not neutral`);
		}
	});
});

describe('extractSeedFromBuffer', () => {
	it('returns the baseline seed for data that is not an image', async () => {
		assert.equal(await extractSeedFromBuffer(Buffer.from('not an image')), BASELINE_SEED_ARGB);
	});

	it('returns the monochrome seed for a flat grey image', async () => {
		assert.equal(await extractSeedFromBuffer(await solidPng(128, 128, 128)), MONOCHROME_SEED_ARGB);
	});

	it('returns a colour seed for a saturated image', async () => {
		const seed = await extractSeedFromBuffer(await solidPng(220, 20, 60));
		assert.equal(typeof seed, 'number');
		assert.notEqual(seed, BASELINE_SEED_ARGB);
	});
});

describe('extractSeedFromCoverUrl', () => {
	it('returns the baseline seed without a url', async () => {
		assert.equal(await extractSeedFromCoverUrl(null), BASELINE_SEED_ARGB);
		assert.equal(await extractSeedFromCoverUrl(''), BASELINE_SEED_ARGB);
	});

	it('refuses malformed and non http urls', async () => {
		assert.equal(await extractSeedFromCoverUrl('not a url'), BASELINE_SEED_ARGB);
		assert.equal(await extractSeedFromCoverUrl('ftp://example.com/cover.jpg'), BASELINE_SEED_ARGB);
		assert.equal(await extractSeedFromCoverUrl('https://user:secret@example.com/cover.jpg'), BASELINE_SEED_ARGB);
	});

	it('refuses loopback and private hosts without resolving them', async () => {
		assert.equal(await extractSeedFromCoverUrl('http://localhost/cover.jpg'), BASELINE_SEED_ARGB);
		assert.equal(await extractSeedFromCoverUrl('http://127.0.0.1/cover.jpg'), BASELINE_SEED_ARGB);
		assert.equal(await extractSeedFromCoverUrl('http://10.1.2.3/cover.jpg'), BASELINE_SEED_ARGB);
		assert.equal(await extractSeedFromCoverUrl('http://192.168.0.10/cover.jpg'), BASELINE_SEED_ARGB);
	});
});
