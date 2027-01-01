import assert from 'node:assert/strict';
import { createServer } from 'node:http';
import { describe, it } from 'node:test';
import sharp from 'sharp';
import {
	BASELINE_SEED_ARGB,
	buildM3Theme,
	extractSeedFromBuffer,
	extractSeedFromCoverUrl,
	fetchCoverOncePinned,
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

	it('rejects images exceeding the input pixel limit', async () => {
		// Minimal valid PNG header claiming 10000x10000 (100M pixels > 25M limit).
		const png = await solidPng(220, 20, 60);
		const bomb = Buffer.from(png);
		bomb.writeUInt32BE(10_000, 16);
		bomb.writeUInt32BE(10_000, 20);
		assert.equal(await extractSeedFromBuffer(bomb), BASELINE_SEED_ARGB);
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

	it('refuses non-music-CDN hosts when requireAllowedCdn is enabled', async () => {
		assert.equal(
			await extractSeedFromCoverUrl('https://evil.example.com/cover.jpg', { requireAllowedCdn: true }),
			BASELINE_SEED_ARGB
		);
		assert.equal(
			await extractSeedFromCoverUrl('https://i.scdn.co.evil.com/cover.jpg', { requireAllowedCdn: true }),
			BASELINE_SEED_ARGB
		);
	});

	it('destroys rejected responses immediately instead of draining unbounded bodies', async () => {
		let closedEarly = 0;
		const server = createServer((req, res) => {
			req.on('close', () => {
				if (!res.writableEnded) closedEarly++;
			});
			if (req.url === '/bad-mime') {
				res.writeHead(200, { 'Content-Type': 'text/plain' });
				res.write('x'.repeat(1024));
				// Keep response open forever unless client destroys it.
				return;
			}
			if (req.url === '/missing-mime') {
				res.writeHead(200, {});
				res.write('<svg xmlns="http://www.w3.org/2000/svg"></svg>');
				return;
			}
			if (req.url === '/svg-mime') {
				res.writeHead(200, { 'Content-Type': 'image/svg+xml' });
				res.write('<svg xmlns="http://www.w3.org/2000/svg"></svg>');
				return;
			}
			if (req.url === '/huge-cl') {
				res.writeHead(200, { 'Content-Type': 'image/jpeg', 'Content-Length': String(50 * 1024 * 1024) });
				res.write('a'.repeat(1024));
				return;
			}
			if (req.url === '/redirect-huge') {
				res.writeHead(302, { Location: 'https://i.scdn.co/image/ok.jpg' });
				res.write('b'.repeat(1024));
				return;
			}
			res.writeHead(404);
			res.end();
		});
		await new Promise((resolve) => server.listen(0, '127.0.0.1', resolve));
		const { port } = server.address();
		const pinned = { address: '127.0.0.1', family: 4 };
		try {
			const r1 = await fetchCoverOncePinned(new URL(`http://127.0.0.1:${port}/bad-mime`), pinned, 1000);
			assert.deepEqual(r1, { kind: 'fail' });
			const rMissing = await fetchCoverOncePinned(new URL(`http://127.0.0.1:${port}/missing-mime`), pinned, 1000);
			assert.deepEqual(rMissing, { kind: 'fail' });
			const rSvg = await fetchCoverOncePinned(new URL(`http://127.0.0.1:${port}/svg-mime`), pinned, 1000);
			assert.deepEqual(rSvg, { kind: 'fail' });
			const r2 = await fetchCoverOncePinned(new URL(`http://127.0.0.1:${port}/huge-cl`), pinned, 1000);
			assert.deepEqual(r2, { kind: 'fail' });
			const r3 = await fetchCoverOncePinned(new URL(`http://127.0.0.1:${port}/redirect-huge`), pinned, 1000);
			assert.deepEqual(r3, { kind: 'redirect', location: 'https://i.scdn.co/image/ok.jpg' });
			await new Promise((resolve) => setTimeout(resolve, 40));
			assert.ok(closedEarly >= 5, `expected all 5 rejected responses to be destroyed early, got ${closedEarly}`);
		} finally {
			server.closeAllConnections?.();
			await new Promise((resolve) => server.close(resolve));
		}
	});
});
