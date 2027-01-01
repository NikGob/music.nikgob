import assert from 'node:assert/strict';
import { describe, it } from 'node:test';
import {
	hasVerifiedCatalogAnchor,
	isAllowedMusicCdnHost,
	isPrivateOrUnsafeHost,
	isPrivateOrUnsafeIp,
	isVerifiedCatalogUrl,
	sanitizeCoverUrl,
	sanitizeMusicCdnCoverUrl,
	sanitizeProviderUrl,
	validateCardId,
	validatePlaylistPayload,
	validateSharePayload
} from '../dist/validate.js';

describe('sanitizeProviderUrl', () => {
	it('keeps https links on the service host', () => {
		assert.equal(
			sanitizeProviderUrl('spotify', 'https://open.spotify.com/track/4uLU6hMCjMI75M1A2tKUQC'),
			'https://open.spotify.com/track/4uLU6hMCjMI75M1A2tKUQC'
		);
		assert.equal(
			sanitizeProviderUrl('yandex_music', 'https://music.yandex.ru/album/1/track/2'),
			'https://music.yandex.ru/album/1/track/2'
		);
		assert.equal(sanitizeProviderUrl('vk_music', 'https://vk.com/audio?q=daft'), 'https://vk.com/audio?q=daft');
	});

	it('upgrades http links to https', () => {
		assert.equal(
			sanitizeProviderUrl('spotify', 'http://open.spotify.com/track/abc'),
			'https://open.spotify.com/track/abc'
		);
	});

	it('normalizes the host case', () => {
		assert.equal(
			sanitizeProviderUrl('spotify', 'https://OPEN.SPOTIFY.COM/track/abc'),
			'https://open.spotify.com/track/abc'
		);
	});

	it('rejects hosts that do not belong to the service', () => {
		assert.equal(sanitizeProviderUrl('spotify', 'https://example.com/track/abc'), null);
		assert.equal(sanitizeProviderUrl('spotify', 'https://open.spotify.com.evil.test/track/abc'), null);
		assert.equal(sanitizeProviderUrl('deezer', 'https://open.spotify.com/track/abc'), null);
	});

	it('rejects non http protocols, malformed values and oversized input', () => {
		assert.equal(sanitizeProviderUrl('spotify', 'ftp://open.spotify.com/track/abc'), null);
		assert.equal(sanitizeProviderUrl('spotify', 'not a url'), null);
		assert.equal(sanitizeProviderUrl('spotify', ''), null);
		assert.equal(sanitizeProviderUrl('spotify', '   '), null);
		assert.equal(sanitizeProviderUrl('spotify', 42), null);
		assert.equal(sanitizeProviderUrl('spotify', null), null);
		assert.equal(sanitizeProviderUrl('spotify', `https://open.spotify.com/track/${'a'.repeat(500)}`), null);
	});
});

describe('isPrivateOrUnsafeIp', () => {
	it('flags loopback, private and link local ranges', () => {
		for (const ip of [
			'0.0.0.0',
			'10.0.0.1',
			'127.0.0.1',
			'169.254.1.1',
			'172.16.0.1',
			'172.31.255.255',
			'192.168.1.1',
			'100.64.0.1',
			'198.18.0.1',
			'224.0.0.1',
			'255.255.255.255'
		]) {
			assert.equal(isPrivateOrUnsafeIp(ip), true, ip);
		}
	});

	it('allows public ipv4 addresses', () => {
		for (const ip of ['8.8.8.8', '1.1.1.1', '172.32.0.1', '100.128.0.1', '203.0.113.10']) {
			assert.equal(isPrivateOrUnsafeIp(ip), false, ip);
		}
	});

	it('flags malformed ipv4 octets', () => {
		assert.equal(isPrivateOrUnsafeIp('256.1.1.1'), true);
		assert.equal(isPrivateOrUnsafeIp('1.2.3.999'), true);
	});

	it('flags loopback, unique local and multicast ipv6 ranges', () => {
		for (const ip of ['::', '::1', '0:0:0:0:0:0:0:0', '0:0:0:0:0:0:0:1', 'fc00::1', 'fd12::1', 'fe80::1', 'febf::1', 'fec0::1', 'feff::1', 'ff00::1', 'ff02::1']) {
			assert.equal(isPrivateOrUnsafeIp(ip), true, ip);
		}
	});

	it('flags ipv6 special-purpose, transition, and uncollapsed v4-mapped bypass vectors', () => {
		for (const ip of [
			// Uncollapsed & hex IPv4-mapped private addresses
			'::ffff:7f00:1',
			'::ffff:a9fe:a9fe',
			'0:0:0:0:0:ffff:127.0.0.1',
			'0:0:0:0:0:ffff:7f00:1',
			'0:0:0:0:0:ffff:0a00:0001',
			// IPv4-compatible (::/96)
			'::7f00:1',
			'::127.0.0.1',
			'::8.8.8.8',
			'0:0:0:0:0:0:7f00:1',
			// IPv4-translated (::ffff:0:0:0/96)
			'::ffff:0:127.0.0.1',
			// Discard-Only (100::/64)
			'100::1',
			'0100:0:0:0:ffff::1',
			// NAT64 (64:ff9b::/96 and 64:ff9b:1::/48)
			'64:ff9b::127.0.0.1',
			'64:ff9b::7f00:1',
			'64:ff9b::8.8.8.8',
			'64:ff9b:1::1',
			// 6to4 (2002::/16)
			'2002:7f00:0001::1',
			'2002:c0a8:0101::1',
			'2002:0808:0808::1',
			// Teredo (2001:0::/32)
			'2001:0000:4136:e378:8000:63bf:3fff:fdd2',
			'2001::1',
			// Zone identifiers
			'fe80::1%eth0',
			'2001:4860:4860::8888%eth0'
		]) {
			assert.equal(isPrivateOrUnsafeIp(ip), true, ip);
		}
	});

	it('allows public ipv6 addresses', () => {
		for (const ip of ['2001:4860:4860::8888', '2606:4700:4700::1111', '100:1::1']) {
			assert.equal(isPrivateOrUnsafeIp(ip), false, ip);
		}
	});

	it('unwraps ipv4 mapped ipv6 addresses', () => {
		assert.equal(isPrivateOrUnsafeIp('::ffff:127.0.0.1'), true);
		assert.equal(isPrivateOrUnsafeIp('::ffff:8.8.8.8'), false);
		assert.equal(isPrivateOrUnsafeIp('0:0:0:0:0:ffff:0808:0808'), false);
		assert.equal(isPrivateOrUnsafeIp('::ffff:0a00:0001'), true);
	});

	it('strips brackets and treats unknown values as unsafe', () => {
		assert.equal(isPrivateOrUnsafeIp('[::1]'), true);
		assert.equal(isPrivateOrUnsafeIp('not-an-ip'), true);
	});
});

describe('isPrivateOrUnsafeHost', () => {
	it('flags local hostnames including trailing-dot FQDNs', () => {
		for (const host of [
			'',
			'localhost',
			'localhost.',
			'localhost..',
			'foo.local',
			'foo.local.',
			'x.internal',
			'metadata.google.internal.',
			'a.localhost',
			'a.localhost.',
			'127.0.0.1.'
		]) {
			assert.equal(isPrivateOrUnsafeHost(host), true, host);
		}
	});

	it('delegates literal addresses to the ip check', () => {
		assert.equal(isPrivateOrUnsafeHost('127.0.0.1'), true);
		assert.equal(isPrivateOrUnsafeHost('192.168.0.1'), true);
		assert.equal(isPrivateOrUnsafeHost('8.8.8.8'), false);
		assert.equal(isPrivateOrUnsafeHost('::1'), true);
	});

	it('allows public hostnames', () => {
		assert.equal(isPrivateOrUnsafeHost('example.com'), false);
		assert.equal(isPrivateOrUnsafeHost('cdn.example.com'), false);
	});
});

describe('sanitizeCoverUrl', () => {
	it('keeps public http and https urls', () => {
		assert.equal(sanitizeCoverUrl('https://cdn.example.com/a.jpg'), 'https://cdn.example.com/a.jpg');
		assert.equal(sanitizeCoverUrl('http://cdn.example.com/a.jpg'), 'http://cdn.example.com/a.jpg');
	});

	it('rejects credentials, private hosts and non http protocols', () => {
		assert.equal(sanitizeCoverUrl('https://user:secret@cdn.example.com/a.jpg'), null);
		assert.equal(sanitizeCoverUrl('https://localhost/a.jpg'), null);
		assert.equal(sanitizeCoverUrl('https://127.0.0.1/a.jpg'), null);
		assert.equal(sanitizeCoverUrl('ftp://cdn.example.com/a.jpg'), null);
	});

	it('rejects malformed and oversized values', () => {
		assert.equal(sanitizeCoverUrl('not a url'), null);
		assert.equal(sanitizeCoverUrl(''), null);
		assert.equal(sanitizeCoverUrl(null), null);
		assert.equal(sanitizeCoverUrl(12), null);
		assert.equal(sanitizeCoverUrl(`https://cdn.example.com/${'a'.repeat(800)}.jpg`), null);
	});
});

describe('validateSharePayload', () => {
	it('rejects values that are not objects', () => {
		for (const body of [null, undefined, 'text', 42, true]) {
			const result = validateSharePayload(body);
			assert.equal(result.ok, false);
			assert.equal(result.error, 'Expected JSON object');
		}
	});

	it('rejects unknown kinds and rejects playlists on Tier 1 validateSharePayload', () => {
		const result = validateSharePayload({ kind: 'video', title: 'Song' });
		assert.equal(result.ok, false);
		assert.equal(result.error, 'Invalid kind (expected track or album)');

		const pl = validateSharePayload({ kind: 'playlist', title: 'Mix', tracks: [{ title: 'A' }] });
		assert.equal(pl.ok, false);
		assert.match(pl.error, /playlist-share/i);
	});

	it('defaults to a track and normalizes the kind casing', () => {
		const plain = validateSharePayload({ title: 'Song' });
		assert.equal(plain.ok, true);
		assert.equal(plain.data.kind, 'track');

		const album = validateSharePayload({ kind: ' ALBUM ', title: 'Discovery' });
		assert.equal(album.ok, true);
		assert.equal(album.data.kind, 'album');
	});

	it('requires a title or at least one valid link', () => {
		const empty = validateSharePayload({});
		assert.equal(empty.ok, false);
		assert.equal(empty.error, 'Provide either a title or at least one valid service link');

		const blank = validateSharePayload({ title: '   ' });
		assert.equal(blank.ok, false);

		const linked = validateSharePayload({ links: { spotify: 'https://open.spotify.com/track/abc' } });
		assert.equal(linked.ok, true);
		assert.equal(linked.data.title, '');
		assert.deepEqual(linked.data.links, { spotify: 'https://open.spotify.com/track/abc' });
	});

	it('strips control characters and clamps text fields', () => {
		const result = validateSharePayload({ title: 'A\u0000B\nC', artist: 'x'.repeat(250), album: '   ' });
		assert.equal(result.ok, true);
		assert.equal(result.data.title, 'A B C');
		assert.equal(result.data.artist.length, 200);
		assert.equal(result.data.album, null);
	});

	it('bounds the duration', () => {
		const duration = (value) => validateSharePayload({ title: 'Song', duration_ms: value }).data.duration_ms;
		assert.equal(duration(1000), 1000);
		assert.equal(duration(1500.4), 1500);
		assert.equal(duration(0), null);
		assert.equal(duration(-1), null);
		assert.equal(duration(43_200_000), null);
		assert.equal(duration(43_199_999), 43_199_999);
		assert.equal(duration('1000'), null);
		assert.equal(duration(Number.NaN), null);
		assert.equal(duration(Number.POSITIVE_INFINITY), null);
	});

	it('accepts only twelve character isrc codes', () => {
		const isrc = (value) => validateSharePayload({ title: 'Song', isrc: value }).data.isrc;
		assert.equal(isrc('USRC17607839'), 'USRC17607839');
		assert.equal(isrc('us-rc1-76-07839'), 'USRC17607839');
		assert.equal(isrc('ABC'), null);
		assert.equal(isrc('USRC176078390'), null);
		assert.equal(isrc(12345), null);
	});

	it('drops links that point outside the platform host list', () => {
		const result = validateSharePayload({
			title: 'Song',
			links: {
				spotify: 'https://open.spotify.com/track/abc',
				deezer: 'https://evil.test/track/abc',
				youtube_music: 'https://www.youtube.com/watch?v=dQw4w9WgXcQ'
			}
		});
		assert.equal(result.ok, true);
		assert.deepEqual(result.data.links, {
			spotify: 'https://open.spotify.com/track/abc',
			youtube_music: 'https://www.youtube.com/watch?v=dQw4w9WgXcQ'
		});
	});

	it('ignores a links value that is not an object', () => {
		const result = validateSharePayload({ title: 'Song', links: 'nope' });
		assert.equal(result.ok, true);
		assert.deepEqual(result.data.links, {});
	});

	it('ignores tracks on single track payloads', () => {
		const result = validateSharePayload({ kind: 'track', title: 'Song', tracks: [{ title: 'Other' }] });
		assert.equal(result.ok, true);
		assert.deepEqual(result.data.tracks, []);
	});

	it('normalizes album tracks and renumbers them', () => {
		const result = validateSharePayload({
			kind: 'album',
			title: 'Discovery',
			artist: 'Daft Punk',
			tracks: [
				{
					title: 'One More Time',
					duration_ms: 320_000,
					isrc: 'USRC17607839',
					links: { spotify: 'https://open.spotify.com/track/abc' }
				},
				{ title: '' },
				null,
				{ title: 'Aerodynamic', artist: 'Daft Punk' }
			]
		});
		assert.equal(result.ok, true);
		assert.equal(result.data.tracks.length, 2);
		assert.deepEqual(result.data.tracks[0], {
			index: 1,
			title: 'One More Time',
			artist: 'Daft Punk',
			duration_ms: 320_000,
			isrc: 'USRC17607839',
			links: { spotify: 'https://open.spotify.com/track/abc' },
			card_id: null
		});
		assert.deepEqual(result.data.tracks[1], {
			index: 2,
			title: 'Aerodynamic',
			artist: 'Daft Punk',
			duration_ms: null,
			isrc: null,
			links: undefined,
			card_id: null
		});
	});

	it('caps the album tracklist at two hundred entries', () => {
		const tracks = Array.from({ length: 250 }, (_, i) => ({ title: `Track ${i + 1}` }));
		const result = validateSharePayload({ kind: 'album', title: 'Double LP', tracks });
		assert.equal(result.ok, true);
		assert.equal(result.data.tracks.length, 200);
		assert.equal(result.data.tracks[199].index, 200);
	});
});

describe('music CDN cover allowlist', () => {
	it('allows official music platform image CDNs', () => {
		for (const host of [
			'i.scdn.co',
			'mosaic.scdn.co',
			'image-cdn-ak.spotifycdn.com',
			'e-cdns-images.dzcdn.net',
			'is1-ssl.mzstatic.com',
			'lh3.googleusercontent.com',
			'i.ytimg.com',
			'i1.sndcdn.com',
			'avatars.yandex.net',
			'coverartarchive.org',
			'lastfm.freetls.fastly.net',
			'resources.tidal.com',
			'static.qobuz.com'
		]) {
			assert.equal(isAllowedMusicCdnHost(host), true, host);
		}
		assert.equal(
			sanitizeMusicCdnCoverUrl('http://i.scdn.co/image/ab67616d0000b273'),
			'https://i.scdn.co/image/ab67616d0000b273'
		);
	});

	it('rejects arbitrary, spoofed, and private hosts', () => {
		for (const host of [
			'evil.example.com',
			'i.scdn.co.evil.com',
			'127.0.0.1',
			'localhost',
			'evil.fastly.net',
			'phish.tidal.com'
		]) {
			assert.equal(isAllowedMusicCdnHost(host), false, host);
		}
		assert.equal(sanitizeMusicCdnCoverUrl('https://evil.example.com/a.jpg'), null);
		assert.equal(sanitizeMusicCdnCoverUrl('https://user:pass@i.scdn.co/a.jpg'), null);
	});
});

describe('catalog verification anchors', () => {
	it('accepts concrete catalog URLs across major music platforms', () => {
		assert.equal(isVerifiedCatalogUrl('spotify', 'https://open.spotify.com/track/4cOdK2wGLETKBW3PvgPWqT'), true);
		assert.equal(isVerifiedCatalogUrl('spotify', 'https://open.spotify.com/album/2noRn2Aes5aoNVsU6iWThc'), true);
		assert.equal(isVerifiedCatalogUrl('deezer', 'https://www.deezer.com/album/302127'), true);
		assert.equal(isVerifiedCatalogUrl('apple_music', 'https://music.apple.com/us/album/discovery/697194953'), true);
		assert.equal(isVerifiedCatalogUrl('youtube_music', 'https://music.youtube.com/watch?v=dQw4w9WgXcQ'), true);
		assert.equal(isVerifiedCatalogUrl('soundcloud', 'https://soundcloud.com/daftpunk/one-more-time'), true);
		assert.equal(isVerifiedCatalogUrl('yandex_music', 'https://music.yandex.ru/album/10030/track/109033'), true);
	});

	it('rejects bare homepages, vk search links, and invalid anchors', () => {
		assert.equal(isVerifiedCatalogUrl('spotify', 'https://open.spotify.com/'), false);
		assert.equal(isVerifiedCatalogUrl('spotify', 'https://open.spotify.com/playlist/37i9dQZF1DXcBWIGoYBM5M'), false);
		assert.equal(isVerifiedCatalogUrl('youtube_music', 'https://music.youtube.com/'), false);
		assert.equal(isVerifiedCatalogUrl('vk_music', 'https://vk.com/audio?q=test'), false);
		assert.equal(hasVerifiedCatalogAnchor({ vk_music: 'https://vk.com/audio?q=test' }, null, 'track'), false);
		assert.equal(hasVerifiedCatalogAnchor({}, 'USRC17607839', 'track'), true);
		assert.equal(hasVerifiedCatalogAnchor({}, 'USRC17607839', 'album'), false);

		// Enforce kind matching so tracks cannot anchor albums and YouTube user playlists cannot anchor albums.
		assert.equal(
			hasVerifiedCatalogAnchor({ spotify: 'https://open.spotify.com/track/4cOdK2wGLETKBW3PvgPWqT' }, null, 'album'),
			false
		);
		assert.equal(
			hasVerifiedCatalogAnchor({ spotify: 'https://open.spotify.com/album/2noRn2Aes5aoNVsU6iWThc' }, null, 'track'),
			false
		);
		assert.equal(
			hasVerifiedCatalogAnchor({ youtube_music: 'https://music.youtube.com/playlist?list=PL1234567890abcdef' }, null, 'album'),
			false
		);
		assert.equal(
			hasVerifiedCatalogAnchor({ youtube_music: 'https://music.youtube.com/playlist?list=OLAK5uy_1234567890' }, null, 'album'),
			true
		);
	});
});

describe('validatePlaylistPayload', () => {
	it('validates custom playlists and enforces CDN cover allowlist', () => {
		const ok = validatePlaylistPayload({
			kind: 'playlist',
			title: 'Night Mix',
			cover_url: 'https://evil.example.com/x.jpg',
			tracks: [{ title: 'Song 1', artist: 'Artist 1' }]
		});
		assert.equal(ok.ok, true);
		assert.equal(ok.data.cover_url, null);
		assert.equal(ok.data.tracks.length, 1);

		const withCdn = validatePlaylistPayload({
			title: 'Night Mix',
			cover_url: 'https://i.scdn.co/image/ab67616d0000b273',
			tracks: [{ title: 'Song 1', artist: 'Artist 1' }]
		});
		assert.equal(withCdn.ok, true);
		assert.equal(withCdn.data.cover_url, 'https://i.scdn.co/image/ab67616d0000b273');

		assert.equal(validatePlaylistPayload({ title: '', tracks: [{ title: 'A' }] }).ok, false);
		assert.equal(validatePlaylistPayload({ title: 'Empty' }).ok, false);
		assert.equal(validatePlaylistPayload({ kind: 'track', title: 'Wrong', tracks: [{ title: 'A' }] }).ok, false);
	});
});

describe('validateCardId', () => {
	it('accepts six to twenty url safe characters', () => {
		assert.equal(validateCardId('abc123'), true);
		assert.equal(validateCardId('AbC-123_xy'), true);
		assert.equal(validateCardId('a'.repeat(20)), true);
	});

	it('rejects short, long and unsafe ids', () => {
		assert.equal(validateCardId('abc12'), false);
		assert.equal(validateCardId('a'.repeat(21)), false);
		assert.equal(validateCardId('abc 123'), false);
		assert.equal(validateCardId('abc/123'), false);
		assert.equal(validateCardId(''), false);
	});
});
