import assert from 'node:assert/strict';
import { existsSync, readFileSync } from 'node:fs';
import { dirname, resolve } from 'node:path';
import { describe, it } from 'node:test';
import { fileURLToPath } from 'node:url';
import { deflateRawSync, inflateRawSync } from 'node:zlib';
import { formatCardDescription } from '../src/lib/i18n.ts';
import { RANDOM_M3_THEMES } from '../src/lib/server/random-themes.ts';
import { SERVICES } from '../src/lib/services.ts';
import {
	base64UrlToBytes,
	buildStatelessCardPageData,
	bytesToBase64Url,
	decodeStatelessTokenBrowser,
	isAllowedMusicCdnHost,
	MAX_STATELESS_DECOMPRESSED_BYTES,
	parseStatelessPlaylistObject,
	pickDeterministicTheme,
	sanitizeMusicCdnCoverUrl
} from '../src/lib/stateless-playlist.ts';

const __dirname = dirname(fileURLToPath(import.meta.url));

function encodeToken(obj) {
	const deflated = deflateRawSync(Buffer.from(JSON.stringify(obj), 'utf8'), { level: 9 });
	return bytesToBase64Url(deflated);
}

function decodeTokenNode(token) {
	const bytes = base64UrlToBytes(token);
	if (!bytes) return null;
	try {
		const inflated = inflateRawSync(bytes, { maxOutputLength: MAX_STATELESS_DECOMPRESSED_BYTES });
		return parseStatelessPlaylistObject(JSON.parse(inflated.toString('utf8')));
	} catch {
		return null;
	}
}

describe('stateless playlist codec (/pl?d=... and /pl#...)', () => {
	it('round-trips compact playlists with tracks, compact refs, and CDN cover', async () => {
		const token = encodeToken({
			v: 1,
			n: 'שירים ללילה · Night Mix',
			a: 'Nik',
			c: 'https://i.scdn.co/image/ab67616d0000b273',
			l: { sp: 'https://open.spotify.com/playlist/37i9dQZF1DXcBWIGoYBM5M' },
			t: [
				['Кино', 'Группа крови', 280, 'sp:4cOdK2wGLETKBW3PvgPWqT'],
				['Daft Punk', 'Veridis Quo', 345, 'yt:dQw4w9WgXcQ'],
				['עידן רייכל', 'ממעמקים', 240, 'dz:3135556'],
				['Local Artist', 'Track With ISRC', 200, 'isrc:USRC17607839']
			]
		});

		const card = decodeTokenNode(token);
		assert.ok(card);
		assert.equal(card.kind, 'playlist');
		assert.equal(card.stateless, true);
		assert.equal(card.ephemeral, true);
		assert.equal(card.title, 'שירים ללילה · Night Mix');
		assert.equal(card.artist, 'Nik');
		assert.equal(card.cover_url, 'https://i.scdn.co/image/ab67616d0000b273');
		assert.equal(card.links.spotify, 'https://open.spotify.com/playlist/37i9dQZF1DXcBWIGoYBM5M');
		assert.equal(card.tracks.length, 4);
		assert.equal(card.tracks[0].links?.spotify, 'https://open.spotify.com/track/4cOdK2wGLETKBW3PvgPWqT');
		assert.equal(card.tracks[0].duration_ms, 280_000);
		assert.equal(card.tracks[1].links?.youtube_music, 'https://music.youtube.com/watch?v=dQw4w9WgXcQ');
		assert.equal(card.tracks[2].links?.deezer, 'https://www.deezer.com/track/3135556');
		assert.equal(card.tracks[3].isrc, 'USRC17607839');

		// Browser DecompressionStream path produces identical result
		const browserCard = await decodeStatelessTokenBrowser(token);
		assert.deepEqual(browserCard, card);

		// Deterministic theme + nikgob:// openAppUrl
		const theme = pickDeterministicTheme(card, RANDOM_M3_THEMES);
		assert.equal(theme, pickDeterministicTheme(card, RANDOM_M3_THEMES));
		const canonicalUrl = `https://music.nikgob.com/pl?d=${token}`;
		const pageData = buildStatelessCardPageData(
			card,
			canonicalUrl,
			theme,
			formatCardDescription(card, SERVICES, 'ru')
		);
		assert.equal(pageData.canonicalUrl, canonicalUrl);
		assert.equal(pageData.openAppUrl, `nikgob://open?url=${encodeURIComponent(canonicalUrl)}`);
	});

	it('strips non-CDN cover URLs and non-allowlisted provider links', () => {
		const card = parseStatelessPlaylistObject({
			v: 1,
			n: 'Mixed',
			c: 'https://evil.example.com/tracker.png',
			l: {
				sp: 'https://evil.example.com/phish',
				yt: 'https://music.youtube.com/playlist?list=PL1234567890'
			},
			t: [['Artist', 'Title', 120, 'https://evil.example.com/malware']]
		});
		assert.ok(card);
		assert.equal(card.cover_url, null);
		assert.deepEqual(card.links, { youtube_music: 'https://music.youtube.com/playlist?list=PL1234567890' });
		assert.equal(card.tracks[0].links, undefined);
		assert.equal(isAllowedMusicCdnHost('i.scdn.co'), true);
		assert.equal(isAllowedMusicCdnHost('i.scdn.co.evil.com'), false);
		assert.equal(sanitizeMusicCdnCoverUrl('https://evil.example.com/a.jpg'), null);
	});

	it('rejects deflate zip-bombs exceeding the 32 KB output cap', async () => {
		// 100 KB of repeated spaces compresses to < 150 bytes — classic zip bomb!
		const bombRaw = Buffer.from(`{"v":1,"n":"${' '.repeat(100 * 1024)}"}`, 'utf8');
		const bombCompressed = deflateRawSync(bombRaw, { level: 9 });
		assert.ok(bombCompressed.byteLength < 500, 'bomb should be tiny when compressed');
		const token = bytesToBase64Url(bombCompressed);

		assert.equal(decodeTokenNode(token), null);
		assert.equal(await decodeStatelessTokenBrowser(token), null);
	});

	it('rejects malformed tokens, wrong versions, empty playlists, and oversized tokens', () => {
		assert.equal(decodeTokenNode(''), null);
		assert.equal(decodeTokenNode('!!!invalid!!!'), null);
		assert.equal(decodeTokenNode('a'.repeat(3000)), null);
		assert.equal(decodeTokenNode(encodeToken({ v: 2, n: 'Wrong Version', t: [['A', 'B']] })), null);
		assert.equal(decodeTokenNode(encodeToken({ v: 1, n: '', t: [['A', 'B']] })), null);
		assert.equal(decodeTokenNode(encodeToken({ v: 1, n: 'No Tracks' })), null);
	});

	it('validates canonicalUrl before emitting openAppUrl and keeps /pl/<slug> routes readable', () => {
		const card = parseStatelessPlaylistObject({ v: 1, n: 'Mix', t: [['A', 'B']] });
		assert.ok(card);
		const theme = pickDeterministicTheme(card, RANDOM_M3_THEMES);
		const desc = formatCardDescription(card, SERVICES, 'ru');

		const validHashUrl = 'https://music.nikgob.com/pl#abcDEF123_-';
		assert.equal(
			buildStatelessCardPageData(card, validHashUrl, theme, desc).openAppUrl,
			`nikgob://open?url=${encodeURIComponent(validHashUrl)}`
		);
		assert.equal(buildStatelessCardPageData(card, 'https://music.nikgob.com/pl', theme, desc).openAppUrl, null);
		assert.equal(buildStatelessCardPageData(card, 'javascript:alert(1)', theme, desc).openAppUrl, null);

		// Existing two-segment /pl/<slug> pretty slugs remain allowed in share-web validator.
		const apiSrc = readFileSync(resolve(__dirname, '../src/lib/server/api.ts'), 'utf8');
		const m = /FORBIDDEN_SLUG_PREFIXES\s*=\s*new Set\(\[([^\]]+)\]\)/.exec(apiSrc);
		assert.ok(m, 'FORBIDDEN_SLUG_PREFIXES must exist in api.ts');
		assert.doesNotMatch(m[1], /'pl'/, 'pl must not block existing two-segment /pl/<slug> cards');

		// Hash decoder in /pl/+page.svelte guards stale async runs with a generation counter and captured URL.
		const plPage = readFileSync(resolve(__dirname, '../src/routes/pl/+page.svelte'), 'utf8');
		assert.match(plPage, /requestGen/);
		assert.match(plPage, /capturedUrl\s*=\s*window\.location\.href/);
	});
});

describe('Hebrew cleanroom font & RTL in share-web', () => {
	it('bundles CarmelUIHebrew-Regular.woff2 and registers @font-face + --font-brand + dir="auto"', () => {
		const fontPath = resolve(__dirname, '../static/fonts/CarmelUIHebrew-Regular.woff2');
		assert.equal(existsSync(fontPath), true, 'CarmelUIHebrew-Regular.woff2 must exist in static/fonts');
		assert.ok(readFileSync(fontPath).byteLength > 1000);

		const css = readFileSync(resolve(__dirname, '../src/app.css'), 'utf8');
		assert.match(css, /@font-face\s*\{[\s\S]*font-family:\s*'Carmel UI Hebrew'/);
		assert.match(css, /url\('\/fonts\/CarmelUIHebrew-Regular\.woff2'\)/);
		assert.match(css, /unicode-range:\s*U\+0590-05FF/i);
		assert.match(css, /font-display:\s*swap/);
		assert.match(css, /--font-brand:[^;]*'Carmel UI Hebrew'/);

		const shareCard = readFileSync(resolve(__dirname, '../src/lib/components/ShareCardPage.svelte'), 'utf8');
		assert.match(shareCard, /<h1 class="title" dir="auto">/);
		assert.match(shareCard, /<p class="artist" dir="auto">/);

		const trackList = readFileSync(resolve(__dirname, '../src/lib/components/TrackList.svelte'), 'utf8');
		assert.match(trackList, /<span class="title" dir="auto">/);
		assert.match(trackList, /<span class="artist" dir="auto">/);
	});
});
