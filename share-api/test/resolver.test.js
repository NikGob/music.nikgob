import assert from 'node:assert/strict';
import { afterEach, describe, it } from 'node:test';
import {
	classifyServiceUrl,
	normalizeText,
	parseMusicLinkHtml,
	parseSongLinkHtml,
	resolveCardMetadata
} from '../dist/resolver.js';

const realFetch = globalThis.fetch;

afterEach(() => {
	globalThis.fetch = realFetch;
});

function jsonResponse(body, status = 200) {
	return new Response(JSON.stringify(body), { status, headers: { 'content-type': 'application/json' } });
}

function offlineFetch() {
	const calls = [];
	const stub = async (url) => {
		calls.push(String(url));
		throw new Error('network access is disabled in tests');
	};
	stub.calls = calls;
	return stub;
}

function payload(overrides = {}) {
	return {
		kind: 'track',
		title: 'One More Time',
		artist: 'Daft Punk',
		album: null,
		duration_ms: 320_000,
		isrc: null,
		cover_url: null,
		links: {},
		tracks: [],
		...overrides
	};
}

describe('normalizeText', () => {
	it('normalizes case, punctuation and the cyrillic ё', () => {
		assert.equal(normalizeText('Привет, Мир!'), 'привет мир');
		assert.equal(normalizeText('Ёлка'), 'елка');
		assert.equal(normalizeText('  A   B  '), 'a b');
		assert.equal(normalizeText('Track #1'), 'track 1');
		assert.equal(normalizeText(''), '');
	});

	it('drops featured artist annotations', () => {
		assert.equal(normalizeText('Song (feat. Someone)'), 'song');
		assert.equal(normalizeText('Song [feat. Someone]'), 'song');
	});
});

describe('classifyServiceUrl', () => {
	it('classifies supported platform urls', () => {
		assert.deepEqual(classifyServiceUrl('https://open.spotify.com/track/abc'), [
			'spotify',
			'https://open.spotify.com/track/abc'
		]);
		assert.deepEqual(classifyServiceUrl('https://music.youtube.com/watch?v=dQw4w9WgXcQ'), [
			'youtube_music',
			'https://music.youtube.com/watch?v=dQw4w9WgXcQ'
		]);
		assert.deepEqual(classifyServiceUrl('https://music.apple.com/us/album/x/123?i=456'), [
			'apple_music',
			'https://music.apple.com/us/album/x/123?i=456'
		]);
		assert.deepEqual(classifyServiceUrl('https://soundcloud.com/artist/track'), [
			'soundcloud',
			'https://soundcloud.com/artist/track'
		]);
		assert.deepEqual(classifyServiceUrl('https://www.deezer.com/track/123'), [
			'deezer',
			'https://www.deezer.com/track/123'
		]);
		assert.deepEqual(classifyServiceUrl('https://music.yandex.ru/album/1/track/2'), [
			'yandex_music',
			'https://music.yandex.ru/album/1/track/2'
		]);
		assert.deepEqual(classifyServiceUrl('https://vk.com/audio?q=daft'), ['vk_music', 'https://vk.com/audio?q=daft']);
	});

	it('rejects plain youtube, unknown hosts and malformed urls', () => {
		assert.equal(classifyServiceUrl('https://www.youtube.com/watch?v=dQw4w9WgXcQ'), null);
		assert.equal(classifyServiceUrl('https://youtu.be/dQw4w9WgXcQ'), null);
		assert.equal(classifyServiceUrl('https://example.com/track/1'), null);
		assert.equal(classifyServiceUrl('not a url'), null);
	});
});

describe('parseMusicLinkHtml', () => {
	const ld = (value) => `<script type="application/ld+json">${JSON.stringify(value)}</script>`;

	it('reads json-ld metadata and cross platform links', () => {
		const html = ld({
			'@type': 'MusicRecording',
			name: 'One More Time',
			isrcCode: 'USRC17607839',
			byArtist: { name: 'Daft Punk' },
			inAlbum: { name: 'Discovery' },
			image: 'https://cdn.example.com/cover.jpg',
			sameAs: [
				'https://open.spotify.com/track/4uLU6hMCjMI75M1A2tKUQC',
				'https://music.apple.com/us/album/discovery/123?i=456',
				'https://musicbrainz.org/isrc/USRC17607839',
				'https://example.com/not-a-service'
			]
		});
		const parsed = parseMusicLinkHtml(html, 'track');
		assert.equal(parsed.title, 'One More Time');
		assert.equal(parsed.artist, 'Daft Punk');
		assert.equal(parsed.album, 'Discovery');
		assert.equal(parsed.isrc, 'USRC17607839');
		assert.equal(parsed.cover, 'https://cdn.example.com/cover.jpg');
		assert.deepEqual(parsed.links, {
			spotify: 'https://open.spotify.com/track/4uLU6hMCjMI75M1A2tKUQC',
			apple_music: 'https://music.apple.com/us/album/discovery/123?i=456'
		});
	});

	it('walks @graph containers', () => {
		const parsed = parseMusicLinkHtml(ld({ '@graph': [{ '@type': 'MusicAlbum', name: 'Discovery' }] }), 'album');
		assert.equal(parsed.title, 'Discovery');
		assert.deepEqual(parsed.links, {});
	});

	it('ignores malformed json-ld blocks', () => {
		const parsed = parseMusicLinkHtml('<script type="application/ld+json">{not json</script>', 'track');
		assert.equal(parsed.title, undefined);
		assert.deepEqual(parsed.links, {});
	});

	it('falls back to a youtube music link in the markup', () => {
		const parsed = parseMusicLinkHtml('<a href="https://music.youtube.com/watch?v=dQw4w9WgXcQ">listen</a>', 'track');
		assert.equal(parsed.links.youtube_music, 'https://music.youtube.com/watch?v=dQw4w9WgXcQ');
	});

	it('falls back to a youtube music playlist for albums', () => {
		const parsed = parseMusicLinkHtml(
			'<a href="https://music.youtube.com/playlist?list=OLAK5uy_abc">album</a>',
			'album'
		);
		assert.equal(parsed.links.youtube_music, 'https://music.youtube.com/playlist?list=OLAK5uy_abc');
	});

	it('does not adopt plain youtube videos', () => {
		const parsed = parseMusicLinkHtml('<a href="https://www.youtube.com/watch?v=dQw4w9WgXcQ">video</a>', 'track');
		assert.deepEqual(parsed.links, {});
	});
});

describe('parseSongLinkHtml', () => {
	it('reads song.link next data sections', () => {
		const html = `<script id="__NEXT_DATA__" type="application/json">${JSON.stringify({
			props: {
				pageProps: {
					pageData: {
						sections: [
							{
								links: [
									{ platform: 'spotify', url: 'https://open.spotify.com/track/4uLU6hMCjMI75M1A2tKUQC' },
									{ platform: 'youtubeMusic', url: 'https://music.youtube.com/watch?v=dQw4w9WgXcQ' },
									{ platform: 'unknownPlatform', url: 'https://example.com/x' },
									{ platform: 'deezer', url: 'https://example.com/not-deezer' }
								]
							}
						]
					}
				}
			}
		})}</script>`;
		assert.deepEqual(parseSongLinkHtml(html), {
			spotify: 'https://open.spotify.com/track/4uLU6hMCjMI75M1A2tKUQC',
			youtube_music: 'https://music.youtube.com/watch?v=dQw4w9WgXcQ'
		});
	});

	it('returns no links without a usable next data block', () => {
		assert.deepEqual(parseSongLinkHtml('<html></html>'), {});
		assert.deepEqual(parseSongLinkHtml('<script id="__NEXT_DATA__">{oops</script>'), {});
	});
});

describe('resolveCardMetadata', () => {
	it('returns playlists without touching the network', async () => {
		const stub = offlineFetch();
		globalThis.fetch = stub;
		const result = await resolveCardMetadata(
			payload({ kind: 'playlist', title: '', album: 'Discovery', isrc: 'USRC17607839', duration_ms: 1000 })
		);
		assert.equal(result.title, 'Плейлист');
		assert.equal(result.album, null);
		assert.equal(result.isrc, null);
		assert.equal(result.duration_ms, 1000);
		assert.equal(stub.calls.length, 0);
	});

	it('keeps caller metadata when every upstream call fails', async () => {
		const stub = offlineFetch();
		globalThis.fetch = stub;
		const links = { spotify: 'https://open.spotify.com/track/4uLU6hMCjMI75M1A2tKUQC' };
		const result = await resolveCardMetadata(payload({ album: 'Discovery', links }));

		assert.equal(result.title, 'One More Time');
		assert.equal(result.artist, 'Daft Punk');
		assert.equal(result.album, 'Discovery');
		assert.equal(result.cover_url, null);
		assert.deepEqual(result.tracks, []);
		assert.deepEqual(Object.keys(result.links).sort(), ['spotify', 'vk_music']);
		assert.equal(result.links.spotify, links.spotify);
		assert.equal(
			result.links.vk_music,
			`https://vk.com/audio?q=${encodeURIComponent('Daft Punk — One More Time')}`
		);
		assert.deepEqual(links, { spotify: 'https://open.spotify.com/track/4uLU6hMCjMI75M1A2tKUQC' });
		assert.ok(stub.calls.length > 0);
	});

	it('survives upstream error responses', async () => {
		globalThis.fetch = async () => new Response('boom', { status: 500 });
		const result = await resolveCardMetadata(payload());
		assert.equal(result.title, 'One More Time');
		assert.equal(result.cover_url, null);
		assert.equal(result.links.spotify, undefined);
	});

	it('falls back to a generic title when none is supplied', async () => {
		globalThis.fetch = offlineFetch();
		const track = await resolveCardMetadata(payload({ title: '', artist: '' }));
		assert.equal(track.title, 'Трек');
		const album = await resolveCardMetadata(payload({ kind: 'album', title: '', artist: '' }));
		assert.equal(album.title, 'Альбом');
	});

	it('adopts an apple music match from the itunes search', async () => {
		globalThis.fetch = async (url) => {
			const href = String(url);
			if (href.startsWith('https://itunes.apple.com/search')) {
				return jsonResponse({
					results: [
						{
							trackName: 'One More Time',
							artistName: 'Daft Punk',
							trackViewUrl: 'https://itunes.apple.com/us/album/one-more-time/123?i=456',
							artworkUrl100: 'https://is1.mzstatic.com/image/thumb/Music/x/100x100bb.jpg',
							trackTimeMillis: 320_000
						}
					]
				});
			}
			return new Response('', { status: 404 });
		};
		const result = await resolveCardMetadata(payload());
		assert.equal(result.links.apple_music, 'https://music.apple.com/us/album/one-more-time/123?i=456');
		assert.equal(result.cover_url, 'https://is1.mzstatic.com/image/thumb/Music/x/1000x1000bb.jpg');
	});

	it('keeps supplied album tracks', async () => {
		globalThis.fetch = offlineFetch();
		const tracks = [{ index: 1, title: 'One More Time', artist: 'Daft Punk', duration_ms: 320_000, isrc: null, card_id: null }];
		const result = await resolveCardMetadata(payload({ kind: 'album', title: 'Discovery', tracks }));
		assert.equal(result.tracks.length, 1);
		assert.equal(result.tracks[0].title, 'One More Time');
	});
});
