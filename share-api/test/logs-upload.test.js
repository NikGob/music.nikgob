import assert from 'node:assert/strict';
import { createServer, request as httpRequest } from 'node:http';
import { describe, it } from 'node:test';
import { gzipSync } from 'node:zlib';
import {
	detectBinaryMagic,
	extractUpstreamSlug,
	gunzipWithLimit,
	MAX_LOG_LINES,
	MAX_LOG_UPLOAD_BYTES,
	readLogUploadConfig,
	scrubDiagnosticLog,
	validateDiagnosticLogPayload,
	verifyLogUploadKey
} from '../dist/logs-upload.js';
import {
	logUploadAuthFailLimiter,
	logUploadBurstLimiter,
	logUploadGlobalDailyLimiter,
	logUploadHourlyLimiter,
	SlidingWindowLimiter
} from '../dist/ratelimit.js';
import { createApiHandler } from '../dist/server.js';

const DEFAULT_TEST_KEY = 'nklog_test_primary_key_9f8e7d6c';
const DEFAULT_FS_TOKEN = 'fs_secret_upstream_bearer_token_abc123';

function makeValidLog(extraBody = '[2026-12-22T18:39:01Z INFO] Player initialized cleanly', overrides = {}) {
	const lines = [
		overrides.banner ?? '=== music.nikgob diagnostic log ===',
		`app_version: ${overrides.appVersion ?? '0.2.4'}`,
		`device_type: ${overrides.deviceType ?? 'desktop'}`,
		`platform: ${overrides.platform ?? 'windows (x86_64)'}`,
		...(overrides.includeDeviceName === false ? [] : ['device_name: Living Room PC']),
		`exported_at: ${overrides.exportedAt ?? '2026-12-22T18:39:10Z'}`,
		'',
		...(overrides.omitSectionMarker ? [] : [overrides.sectionMarker ?? '--- nikgob.log ---']),
		extraBody
	];
	return lines.join('\n') + '\n';
}

function createLogTestEnv(overrides = {}) {
	const upstreamCalls = [];
	const failDb = async () => {
		throw new Error('MongoDB must never be touched by log upload');
	};

	const baseConfig = {
		keys: overrides.keys ?? [DEFAULT_TEST_KEY],
		fsApiToken: overrides.fsApiToken === undefined ? DEFAULT_FS_TOKEN : overrides.fsApiToken,
		fsApiBase: overrides.fsApiBase ?? 'https://fs.nikgob.com',
		fsShareBase: overrides.fsShareBase ?? 'https://share.nikgob.com',
		fsLogCollection: overrides.fsLogCollection ?? 'music-nikgob-logs'
	};

	const fetchImpl =
		overrides.fetchImpl ??
		(async (input, init) => {
			const url = typeof input === 'string' ? input : input.toString();
			const headers = new Headers(init?.headers);
			const form = init?.body;
			const fields = {};
			let fileInfo = null;
			if (form instanceof FormData) {
				for (const [k, v] of form.entries()) {
					if (v instanceof Blob) {
						fileInfo = {
							field: k,
							name: typeof v.name === 'string' ? v.name : null,
							type: v.type,
							size: v.size,
							text: await v.text()
						};
					} else {
						fields[k] = String(v);
					}
				}
			}
			upstreamCalls.push({ url, method: init?.method, auth: headers.get('authorization'), fields, fileInfo });
			if (overrides.upstreamResponse) {
				return await overrides.upstreamResponse(upstreamCalls.length);
			}
			return new Response(JSON.stringify({ slug: 'ab12CD34' }), {
				status: 200,
				headers: { 'Content-Type': 'application/json' }
			});
		});

	const handler = createApiHandler({
		deps: {
			findCardById: failDb,
			findCardBySlug: failDb,
			findCardByDedupKey: failDb,
			slugExists: failDb,
			insertCard: failDb,
			enrichCardAtomic: failDb,
			linkChildTrackCard: failDb,
			recordView: () => {
				throw new Error('MongoDB must never be touched by log upload');
			},
			findPlaylistById: failDb,
			findPlaylistByDedupKey: failDb,
			deleteExpiredPlaylistByDedupKey: failDb,
			insertSharedPlaylist: failDb,
			recordPlaylistView: () => {
				throw new Error('MongoDB must never be touched by log upload');
			},
			resolveCardMetadata: failDb,
			extractSeedFromCoverUrl: failDb
		},
		pingDb: failDb,
		logUploadAuthFailLimiter: overrides.authFailLimiter ?? new SlidingWindowLimiter(20, 15 * 60_000),
		logUploadBurstLimiter: overrides.burstLimiter ?? new SlidingWindowLimiter(50, 10 * 60_000),
		logUploadHourlyLimiter: overrides.hourlyLimiter ?? new SlidingWindowLimiter(100, 60 * 60_000),
		logUploadGlobalDailyLimiter: overrides.globalDailyLimiter ?? new SlidingWindowLimiter(200, 24 * 60 * 60_000),
		logUploadDeps: {
			getConfig: overrides.getConfig ?? (() => baseConfig),
			fetchImpl,
			now: overrides.now ?? (() => new Date('2026-12-22T18:39:10Z')),
			uploadTimeoutMs: overrides.uploadTimeoutMs ?? 5_000
		}
	});

	return { handler, upstreamCalls };
}

async function withServer(handler, fn) {
	const server = createServer((req, res) => {
		handler(req, res).catch((err) => {
			res.writeHead(500);
			res.end(String(err));
		});
	});
	await new Promise((resolve) => server.listen(0, '127.0.0.1', resolve));
	const addr = server.address();
	const base = `http://127.0.0.1:${addr.port}`;
	try {
		await fn(base, addr.port);
	} finally {
		await new Promise((resolve) => server.close(resolve));
	}
}

function sendChunkedRequest(port, path, headers, chunks) {
	return new Promise((resolve, reject) => {
		const req = httpRequest(
			{
				hostname: '127.0.0.1',
				port,
				path,
				method: 'POST',
				headers
			},
			(res) => {
				const out = [];
				res.on('data', (c) => out.push(c));
				res.on('end', () => {
					const raw = Buffer.concat(out).toString('utf8');
					let json = null;
					try {
						json = JSON.parse(raw);
					} catch {
						// ignore
					}
					resolve({ status: res.statusCode, headers: res.headers, raw, json });
				});
			}
		);
		let gotResponse = false;
		req.on('response', () => {
			gotResponse = true;
		});
		req.on('error', (err) => {
			if (!gotResponse) reject(err);
		});
		(async () => {
			for (const chunk of chunks) {
				if (req.destroyed || gotResponse) break;
				const ok = req.write(chunk);
				if (!ok) {
					await new Promise((r) => {
						const done = () => {
							req.off('drain', done);
							req.off('close', done);
							req.off('response', done);
							r();
						};
						req.once('drain', done);
						req.once('close', done);
						req.once('response', done);
					});
				}
			}
			if (!req.destroyed && !gotResponse) req.end();
		})().catch(() => {});
	});
}

describe('Diagnostic log upload helpers & unit validation', () => {
	it('parses environment variables with trimming and defaults', () => {
		const cfg = readLogUploadConfig({
			LOG_UPLOAD_KEYS: '  key-one , , key-two  , ',
			FS_API_TOKEN: '  fs_tok_123  ',
			FS_API_BASE: 'https://fs.example.com///',
			FS_SHARE_BASE: 'https://share.example.com/',
			FS_LOG_COLLECTION: ' custom-logs '
		});
		assert.deepEqual(cfg, {
			keys: ['key-one', 'key-two'],
			fsApiToken: 'fs_tok_123',
			fsApiBase: 'https://fs.example.com',
			fsShareBase: 'https://share.example.com',
			fsLogCollection: 'custom-logs'
		});

		const defaults = readLogUploadConfig({});
		assert.deepEqual(defaults, {
			keys: [],
			fsApiToken: '',
			fsApiBase: 'https://fs.nikgob.com',
			fsShareBase: 'https://share.nikgob.com',
			fsLogCollection: 'music-nikgob-logs'
		});
	});

	it('exports shared rate limiters with non-mutating peek', () => {
		assert.ok(logUploadAuthFailLimiter instanceof SlidingWindowLimiter);
		assert.ok(logUploadBurstLimiter instanceof SlidingWindowLimiter);
		assert.ok(logUploadHourlyLimiter instanceof SlidingWindowLimiter);
		assert.ok(logUploadGlobalDailyLimiter instanceof SlidingWindowLimiter);

		const lim = new SlidingWindowLimiter(2, 60_000);
		assert.equal(lim.peek('198.51.100.1').allowed, true);
		assert.equal(lim.peek('198.51.100.1').remaining, 2);
		assert.equal(lim.size, 0);
		assert.equal(lim.check('198.51.100.1').remaining, 1);
		assert.equal(lim.peek('198.51.100.1').remaining, 1);
		assert.equal(lim.check('198.51.100.1').remaining, 0);
		assert.equal(lim.peek('198.51.100.1').allowed, false);
		assert.ok(lim.peek('198.51.100.1').retryAfterSec >= 1);
	});

	it('verifies upload keys with timingSafeEqual across different lengths and key positions', () => {
		const keys = ['short', 'medium_key_123', 'very_long_rotated_secret_key_abcdef0123456789'];
		assert.equal(verifyLogUploadKey('short', keys), 'short');
		assert.equal(verifyLogUploadKey('medium_key_123', keys), 'medium_key_123');
		assert.equal(
			verifyLogUploadKey('very_long_rotated_secret_key_abcdef0123456789', keys),
			'very_long_rotated_secret_key_abcdef0123456789'
		);
		assert.equal(verifyLogUploadKey('wrong', keys), null);
		assert.equal(verifyLogUploadKey('', keys), null);
		assert.equal(verifyLogUploadKey('short ', keys), null);
		assert.equal(verifyLogUploadKey('x'.repeat(600), keys), null);
	});

	it('extracts upstream slug defensively from direct fields and fallback URLs', () => {
		assert.equal(extractUpstreamSlug({ slug: 'xY12zA34' }), 'xY12zA34');
		assert.equal(extractUpstreamSlug({ file: { slug: 'fileSlug9' } }), 'fileSlug9');
		assert.equal(extractUpstreamSlug({ data: { slug: 'dataSlug9' } }), 'dataSlug9');
		assert.equal(extractUpstreamSlug({ url: 'https://share.nikgob.com/urlSlug8' }), 'urlSlug8');
		assert.equal(extractUpstreamSlug({ shareUrl: 'https://share.nikgob.com/files/shareSlug8/' }), 'shareSlug8');
		assert.equal(extractUpstreamSlug({ slug: '../evil' }), null);
		assert.equal(extractUpstreamSlug({ slug: '' }), null);
		assert.equal(extractUpstreamSlug(null), null);
	});

	it('detects all required binary/media/archive/executable magic headers', () => {
		const samples = [
			['JPEG', Buffer.from([0xff, 0xd8, 0xff, 0xe0, ...Buffer.from('JFIF')])],
			['PNG', Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a])],
			['GIF', Buffer.from('GIF89a......')],
			['RIFF/WebP', Buffer.from('RIFF\x24\x00\x00\x00WEBP')],
			['MP4/MOV', Buffer.from([0x00, 0x00, 0x00, 0x18, 0x66, 0x74, 0x79, 0x70, 0x6d, 0x70, 0x34, 0x32])],
			['WebM/MKV', Buffer.from([0x1a, 0x45, 0xdf, 0xa3, 0x9f])],
			['MP3/ID3', Buffer.from('ID3\x03\x00\x00\x00')],
			['MP3', Buffer.from([0xff, 0xfb, 0x90, 0x64])],
			['MP3', Buffer.from([0xff, 0xf3, 0x90, 0x64])],
			['MP3', Buffer.from([0xff, 0xf2, 0x90, 0x64])],
			['OGG', Buffer.from('OggS\x00\x02')],
			['FLAC', Buffer.from('fLaC\x00\x00')],
			['PDF', Buffer.from('%PDF-1.7\n')],
			['ZIP/APK', Buffer.from([0x50, 0x4b, 0x03, 0x04, 0x14, 0x00])],
			['RAR', Buffer.from('Rar!\x1a\x07\x00')],
			['7z', Buffer.from([0x37, 0x7a, 0xbc, 0xaf, 0x27, 0x1c, 0x00])],
			['GZIP', Buffer.from([0x1f, 0x8b, 0x08, 0x00])],
			['BZIP2', Buffer.from('BZh91AY&SY')],
			['XZ', Buffer.from([0xfd, 0x37, 0x7a, 0x58, 0x5a, 0x00])],
			['ELF', Buffer.from([0x7f, 0x45, 0x4c, 0x46, 0x02])],
			['PE', Buffer.from([0x4d, 0x5a, 0x90, 0x00])],
			['Mach-O', Buffer.from([0xcf, 0xfa, 0xed, 0xfe, 0x07])],
			['SQLite', Buffer.from('SQLite format 3\0extra')]
		];
		for (const [label, sample] of samples) {
			assert.ok(detectBinaryMagic(sample), `expected binary magic detection for ${label}`);
		}
		assert.equal(detectBinaryMagic(Buffer.from(makeValidLog(), 'utf8')), null);
	});

	it('scrubs headers, query/body secrets, upload keys, emails, IPs, and home paths while keeping app_version intact', () => {
		const raw = [
			'=== music.nikgob diagnostic log ===',
			'app_version: 0.2.4',
			'device_type: desktop',
			'platform: windows (x86_64)',
			'exported_at: 2026-12-22T18:39:10Z',
			'',
			'--- nikgob.log ---',
			'[2026-12-22T18:39:01Z INFO] Authorization: Bearer eyJ_super_secret_jwt_123',
			'[2026-12-22T18:39:02Z INFO] X-Log-Key: nklog_test_primary_key_9f8e7d6c',
			'[2026-12-22T18:39:03Z INFO] X-Share-Token: share_secret_xyz',
			'[2026-12-22T18:39:04Z INFO] Cookie: sid=abc123; prefs=dark',
			'[2026-12-22T18:39:05Z INFO] Set-Cookie: sid=def456; HttpOnly; Path=/',
			'[2026-12-22T18:39:06Z INFO] GET https://api.example.com/auth?token=tok1&access_token=at2&refresh_token=rt3&api_key=ak4&password=pw5&secret=sec6&keep=ok',
			'[2026-12-22T18:39:07Z INFO] Raw leaked key in message: nklog_test_primary_key_9f8e7d6c and upstream fs_secret_upstream_bearer_token_abc123',
			'[2026-12-22T18:39:08Z INFO] Contact nik.user+test@example.com from 192.168.1.42 and 203.0.113.9:47210',
			'[2026-12-22T18:39:09Z INFO] Paths: C:\\Users\\Nik\\Music\\track.flac "C:\\\\Users\\\\Nik\\\\AppData\\\\Local" /Users/alice/Music /home/bob/.config/nikgob'
		].join('\n');

		const scrubbed = scrubDiagnosticLog(raw, [DEFAULT_TEST_KEY, DEFAULT_FS_TOKEN]);
		assert.ok(scrubbed.includes('app_version: 0.2.4'));
		assert.ok(scrubbed.includes('&keep=ok'));
		for (const leaked of [
			'eyJ_super_secret_jwt_123',
			DEFAULT_TEST_KEY,
			DEFAULT_FS_TOKEN,
			'share_secret_xyz',
			'sid=abc123',
			'sid=def456',
			'tok1',
			'at2',
			'rt3',
			'ak4',
			'pw5',
			'sec6',
			'nik.user+test@example.com',
			'192.168.1.42',
			'203.0.113.9',
			'\\Users\\Nik',
			'/Users/alice',
			'/home/bob'
		]) {
			assert.ok(!scrubbed.includes(leaked), `secret/PII leaked: ${leaked}\n${scrubbed}`);
		}
		assert.ok(scrubbed.includes('<email>'));
		assert.ok(scrubbed.includes('<ip>'));
		assert.ok(scrubbed.includes('~\\Music\\track.flac'));
		assert.ok(scrubbed.includes('"~\\\\AppData\\\\Local"'));
		assert.ok(scrubbed.includes('~/Music'));
		assert.ok(scrubbed.includes('~/.config/nikgob'));
	});

	it('stops gzip bombs at 10 MiB decompressed cap with 413', async () => {
		// 11 MiB of highly compressible spaces compresses down to ~11 KB.
		const bomb = gzipSync(Buffer.alloc(MAX_LOG_UPLOAD_BYTES + 1024 * 1024, 0x20));
		assert.ok(bomb.byteLength < 64 * 1024, `expected compact gzip bomb, got ${bomb.byteLength}`);
		const res = await gunzipWithLimit(bomb, MAX_LOG_UPLOAD_BYTES);
		assert.equal(res.ok, false);
		assert.equal(res.status, 413);
	});

	it('accepts valid headers with UTF-8 BOM, CRLF, (no log entries), and logcat section', () => {
		const bomCrlf =
			'\uFEFF' +
			makeValidLog('(no log entries)', {
				deviceType: 'android',
				platform: 'android (aarch64)',
				sectionMarker: '--- logcat ---'
			}).replace(/\n/g, '\r\n');
		const res = validateDiagnosticLogPayload(Buffer.from(bomCrlf, 'utf8'));
		assert.equal(res.ok, true);
		assert.equal(res.header.deviceType, 'android');
		assert.equal(res.header.appVersion, '0.2.4');
	});

	it('counts blank lines and accepts exactly the line limit with a final newline', () => {
		const log = makeValidLog();
		const atLimit = log + '\n'.repeat(MAX_LOG_LINES - log.match(/\n/g).length);
		assert.equal(validateDiagnosticLogPayload(Buffer.from(atLimit)).ok, true);
		const extra = validateDiagnosticLogPayload(Buffer.from(atLimit + 'INFO last line'));
		assert.equal(extra.status, 400);
		assert.match(extra.error, /too many lines/i);
	});

	it('keeps the first body line without a blank separator or final newline', () => {
		const log = makeValidLog('INFO ready', { omitSectionMarker: true }).replace('\n\n', '\n').trimEnd();
		const res = validateDiagnosticLogPayload(Buffer.from(log));
		assert.equal(res.ok, true);
		assert.equal(res.header.bodyStartLine, 6);
	});

	it('redacts standalone Mesh tickets, join-me tickets and upload keys at their minimum lengths', () => {
		const ticket = 'NKM1' + 'aBc27'.repeat(4);
		const join = 'nKj1' + 'aBc27'.repeat(4);
		const key = 'nklg_' + 'Ab_3-xYz'.repeat(2);
		assert.equal(
			scrubDiagnosticLog(`#${ticket} #${join} (${key})`),
			'#nkm1<redacted> #nkj1<redacted> (nklg_<redacted>)'
		);
		assert.equal(scrubDiagnosticLog(`${key} ${key}extra`, [key]), 'nklg_<redacted> nklg_<redacted>');
		const short = [ticket, join, key].map((value) => value.slice(0, -1)).join(' ');
		assert.equal(scrubDiagnosticLog(short), short);
	});

	it('redacts bare nk_ tokens, plaintext pairing codes, percent-encoded secrets, and IPv6 addresses without corrupting timestamps or Rust paths', () => {
		const apiTok = 'nk_' + 'AbCdEf0123456789GhIjKlMnOpQrStUv';
		const minTok = 'nk_' + 'a1B2c3D4e5F6g7H8i9J0';
		const maxTok = 'nk_' + 'A1b2C3d4'.repeat(8);
		const shortTok = 'nk_' + 'a1B2c3D4e5F6g7H8i9J';
		const benignWord = 'link_AbCdEf9988776655GhIjKlMn';
		const ticket = 'nkm1' + 'abc27'.repeat(4);
		const join = 'nkj1' + 'abc27'.repeat(4);

		const raw = [
			`[2026-12-22T18:39:01.123Z INFO] nikgob::runtime::mesh a::b dead::beef mac=aa:bb:cc:dd:ee:ff file=src/main.rs:34:2`,
			`[2026-12-22 18:39:02 WARN] bare=${apiTok} min=${minTok} max=${maxTok} short=${shortTok} keep=${benignWord}`,
			`[2026-12-22 18:39:03 INFO] mesh: pairing code 042917 Pairing Code: 123456 PAIRING CODE=987654 pairing code 042 917 pairing_code=012345 {"pairing_code": "654321"} keep=pairing code 7778889`,
			`[2026-12-22 18:39:04 INFO] nikgob://open?url=https%3A%2F%2Fmusic.nikgob.com%2Fpair%23${ticket}%26x=1`,
			`[2026-12-22 18:39:05 INFO] url=https%3A%2F%2Fmusic.nikgob.com%2Fpair%2F${join} tok=%3D${apiTok} dbl=%2523${ticket} dbl2=%253D${apiTok}`,
			`[2026-12-22 18:39:06 INFO] peers [fe80::1%eth0]:47220 [2001:db8:aaaa:bbbb::1]:47220 fd7a:115c:a1e0::ab12 2001:0db8:85a3:0000:0000:8a2e:0370:7334 ::1 ::ffff:192.168.1.42 peer:2001:db8::9 connected to fe80::1.`
		].join('\n');

		const scrubbed = scrubDiagnosticLog(raw);
		for (const leaked of [
			apiTok,
			minTok,
			maxTok,
			'042917',
			'123456',
			'987654',
			'042 917',
			'012345',
			'654321',
			ticket,
			join,
			'fe80::1',
			'2001:db8:aaaa:bbbb::1',
			'fd7a:115c:a1e0::ab12',
			'2001:0db8:85a3:0000:0000:8a2e:0370:7334',
			'::ffff:192.168.1.42',
			'2001:db8::9'
		]) {
			assert.ok(!scrubbed.includes(leaked), `secret/IPv6 leaked: ${leaked}\n${scrubbed}`);
		}
		assert.ok(scrubbed.includes('2026-12-22T18:39:01.123Z'));
		assert.ok(scrubbed.includes('18:39:02'));
		assert.ok(scrubbed.includes('nikgob::runtime::mesh a::b dead::beef mac=aa:bb:cc:dd:ee:ff file=src/main.rs:34:2'));
		assert.ok(scrubbed.includes(`bare=nk_<redacted> min=nk_<redacted> max=nk_<redacted> short=${shortTok} keep=${benignWord}`));
		assert.ok(scrubbed.includes('mesh: pairing code <redacted> Pairing Code: <redacted> PAIRING CODE=<redacted> pairing code <redacted> pairing_code=<redacted> {"pairing_code": "<redacted>"} keep=pairing code 7778889'));
		assert.ok(scrubbed.includes('%23nkm1<redacted>%26x=1'));
		assert.ok(scrubbed.includes('%2Fnkj1<redacted>'));
		assert.ok(scrubbed.includes('%3Dnk_<redacted>'));
		assert.ok(scrubbed.includes('dbl=%2523nkm1<redacted> dbl2=%253Dnk_<redacted>'));
		assert.ok(scrubbed.includes('peers [<ip>]:47220 [<ip>]:47220 <ip> <ip> <ip> <ip> peer:<ip> connected to <ip>.'));
	});

	it('counts high-diversity tokens, including those without digits, and respects the body ratio', () => {
		const token = 'abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ'.repeat(2);
		const validate = (body) => validateDiagnosticLogPayload(Buffer.from(makeValidLog(body)));
		assert.equal(validate(`INFO ${token}\n`.repeat(5)).status, 400);
		assert.equal(validate(`INFO https://example.org/${token.repeat(6)}\n`.repeat(3)).status, 400);
		assert.equal(validate(`INFO ${token}\n` + 'INFO loading the local library\n'.repeat(20)).ok, true);
	});

	it('allows logs dominated by paths, symbols, URL parameters and hashes', () => {
		for (const line of [
			'INFO GET https://media.example.org/stream?signature=' + 'Abcd1234-efgh_56'.repeat(8),
			'INFO opening target/debug/build/AudioEngine2026/generated/MediaLibrary/TrackCatalog/CacheIndex',
			'INFO file=C:\\Music\\Collection\\' + 'Summer2026'.repeat(9) + '.flac',
			'    at nikgob::runtime::AudioOutputDeviceManagerWindows10DefaultPlaybackDeviceEnumerationHandler',
			'INFO sha256=' + 'fF1A'.repeat(16)
		]) {
			const log = makeValidLog((line + '\n').repeat(8));
			assert.equal(validateDiagnosticLogPayload(Buffer.from(log)).ok, true, line);
		}
	});
});

describe('POST /api/logs/upload HTTP integration', () => {
	it('fails closed with 503 when LOG_UPLOAD_KEYS or FS_API_TOKEN is missing', async () => {
		for (const cfg of [
			{ keys: [], fsApiToken: DEFAULT_FS_TOKEN },
			{ keys: [DEFAULT_TEST_KEY], fsApiToken: '' }
		]) {
			const env = createLogTestEnv(cfg);
			await withServer(env.handler, async (base) => {
				const res = await fetch(`${base}/api/logs/upload`, {
					method: 'POST',
					headers: { 'X-Log-Key': DEFAULT_TEST_KEY, 'Content-Type': 'text/plain' },
					body: makeValidLog()
				});
				assert.equal(res.status, 503);
				assert.equal(res.headers.get('cache-control'), 'no-store');
				assert.deepEqual(await res.json(), { error: 'Log upload is not configured' });
				assert.equal(env.upstreamCalls.length, 0);
			});
		}
	});

	it('rejects missing or wrong key with 401 and supports multi-key rotation via X-Log-Key and Bearer', async () => {
		const env = createLogTestEnv({ keys: ['k1_secret_alpha', 'k2_secret_beta'] });
		await withServer(env.handler, async (base) => {
			// Missing key -> 401
			const missing = await fetch(`${base}/api/logs/upload`, {
				method: 'POST',
				headers: { 'Content-Type': 'text/plain' },
				body: makeValidLog()
			});
			assert.equal(missing.status, 401);
			assert.deepEqual(await missing.json(), { error: 'Invalid or missing log upload key' });

			// Wrong key -> 401
			const wrong = await fetch(`${base}/api/logs/upload`, {
				method: 'POST',
				headers: { 'X-Log-Key': 'wrong_key', 'Content-Type': 'text/plain' },
				body: makeValidLog()
			});
			assert.equal(wrong.status, 401);

			// Key 1 via X-Log-Key -> 201
			const ok1 = await fetch(`${base}/api/logs/upload`, {
				method: 'POST',
				headers: { 'X-Log-Key': 'k1_secret_alpha', 'Content-Type': 'text/plain; charset=utf-8' },
				body: makeValidLog()
			});
			assert.equal(ok1.status, 201);

			// Key 2 via Authorization: Bearer -> 201
			const ok2 = await fetch(`${base}/api/logs/upload`, {
				method: 'POST',
				headers: { Authorization: 'Bearer k2_secret_beta', 'Content-Type': 'text/plain' },
				body: makeValidLog()
			});
			assert.equal(ok2.status, 201);
			assert.equal(env.upstreamCalls.length, 2);
		});
	});

	it('enforces auth-fail, per-IP burst (with IPv6 /64), hourly, and global daily 429 rate limits', async () => {
		const env = createLogTestEnv({
			authFailLimiter: new SlidingWindowLimiter(2, 60_000),
			burstLimiter: new SlidingWindowLimiter(2, 60_000),
			hourlyLimiter: new SlidingWindowLimiter(10, 60_000),
			globalDailyLimiter: new SlidingWindowLimiter(4, 60_000)
		});
		await withServer(env.handler, async (base) => {
			// 2 failed auth attempts from IP A -> 401, 3rd attempt (even with valid key!) -> 429 with Retry-After
			for (let i = 0; i < 2; i++) {
				const bad = await fetch(`${base}/api/logs/upload`, {
					method: 'POST',
					headers: { 'CF-Connecting-IP': '198.51.100.10', 'X-Log-Key': 'bad' },
					body: makeValidLog()
				});
				assert.equal(bad.status, 401);
			}
			const locked = await fetch(`${base}/api/logs/upload`, {
				method: 'POST',
				headers: { 'CF-Connecting-IP': '198.51.100.10', 'X-Log-Key': DEFAULT_TEST_KEY },
				body: makeValidLog()
			});
			assert.equal(locked.status, 429);
			assert.ok(Number(locked.headers.get('retry-after')) >= 1);

			// Burst limit (2) across rotating IPv6 /64 addresses
			assert.equal(
				(
					await fetch(`${base}/api/logs/upload`, {
						method: 'POST',
						headers: { 'CF-Connecting-IP': '2001:db8:aaaa:bbbb::1', 'X-Log-Key': DEFAULT_TEST_KEY },
						body: makeValidLog()
					})
				).status,
				201
			);
			assert.equal(
				(
					await fetch(`${base}/api/logs/upload`, {
						method: 'POST',
						headers: { 'CF-Connecting-IP': '2001:db8:aaaa:bbbb::9999', 'X-Log-Key': DEFAULT_TEST_KEY },
						body: makeValidLog()
					})
				).status,
				201
			);
			const burstBlocked = await fetch(`${base}/api/logs/upload`, {
				method: 'POST',
				headers: { 'CF-Connecting-IP': '2001:db8:aaaa:bbbb:1234::5678', 'X-Log-Key': DEFAULT_TEST_KEY },
				body: makeValidLog()
			});
			assert.equal(burstBlocked.status, 429);
			assert.ok(Number(burstBlocked.headers.get('retry-after')) >= 1);

			// Two more distinct IPs hit global daily cap (4 total)
			assert.equal(
				(
					await fetch(`${base}/api/logs/upload`, {
						method: 'POST',
						headers: { 'CF-Connecting-IP': '198.51.100.20', 'X-Log-Key': DEFAULT_TEST_KEY },
						body: makeValidLog()
					})
				).status,
				201
			);
			assert.equal(
				(
					await fetch(`${base}/api/logs/upload`, {
						method: 'POST',
						headers: { 'CF-Connecting-IP': '198.51.100.21', 'X-Log-Key': DEFAULT_TEST_KEY },
						body: makeValidLog()
					})
				).status,
				201
			);
			const dailyBlocked = await fetch(`${base}/api/logs/upload`, {
				method: 'POST',
				headers: { 'CF-Connecting-IP': '198.51.100.22', 'X-Log-Key': DEFAULT_TEST_KEY },
				body: makeValidLog()
			});
			assert.equal(dailyBlocked.status, 429);
			assert.ok(Number(dailyBlocked.headers.get('retry-after')) >= 1);
		});

		// Dedicated per-IP hourly limiter check (when burst cap is higher than hourly cap)
		const hourlyEnv = createLogTestEnv({
			burstLimiter: new SlidingWindowLimiter(10, 60_000),
			hourlyLimiter: new SlidingWindowLimiter(2, 60_000)
		});
		await withServer(hourlyEnv.handler, async (base) => {
			assert.equal(
				(
					await fetch(`${base}/api/logs/upload`, {
						method: 'POST',
						headers: { 'CF-Connecting-IP': '198.51.100.30', 'X-Log-Key': DEFAULT_TEST_KEY },
						body: makeValidLog()
					})
				).status,
				201
			);
			assert.equal(
				(
					await fetch(`${base}/api/logs/upload`, {
						method: 'POST',
						headers: { 'CF-Connecting-IP': '198.51.100.30', 'X-Log-Key': DEFAULT_TEST_KEY },
						body: makeValidLog()
					})
				).status,
				201
			);
			const hourlyBlocked = await fetch(`${base}/api/logs/upload`, {
				method: 'POST',
				headers: { 'CF-Connecting-IP': '198.51.100.30', 'X-Log-Key': DEFAULT_TEST_KEY },
				body: makeValidLog()
			});
			assert.equal(hourlyBlocked.status, 429);
			assert.ok(Number(hourlyBlocked.headers.get('retry-after')) >= 1);
		});
	});

	it('checks daily capacity before decoding gzip and leaves capacity for valid uploads', async () => {
		const globalDailyLimiter = new SlidingWindowLimiter(1, 60_000);
		const env = createLogTestEnv({ globalDailyLimiter });
		await withServer(env.handler, async (base) => {
			const upload = (body) => fetch(`${base}/api/logs/upload`, {
				method: 'POST',
				headers: { 'X-Log-Key': DEFAULT_TEST_KEY, 'Content-Encoding': 'gzip' },
				body
			});
			assert.equal((await upload('invalid gzip')).status, 400);
			assert.equal(globalDailyLimiter.peek('global').remaining, 1);
			assert.equal((await upload(gzipSync(makeValidLog()))).status, 201);
			const blocked = await upload('invalid gzip');
			assert.equal(blocked.status, 429);
			assert.ok(Number(blocked.headers.get('retry-after')) >= 1);
			assert.equal(env.upstreamCalls.length, 1);
		});
	});

	it('stops before decompression if another upload takes the last slot during the body read', async () => {
		const globalDailyLimiter = new SlidingWindowLimiter(1, 60_000);
		const env = createLogTestEnv({ globalDailyLimiter });
		await withServer((req, res) => {
			req.once('end', () => globalDailyLimiter.check('global'));
			return env.handler(req, res);
		}, async (base) => {
			const blocked = await fetch(`${base}/api/logs/upload`, {
				method: 'POST',
				headers: { 'X-Log-Key': DEFAULT_TEST_KEY, 'Content-Encoding': 'gzip' },
				body: 'invalid gzip'
			});
			assert.equal(blocked.status, 429);
			assert.equal(env.upstreamCalls.length, 0);
		});
	});

	it('rejects unsupported Content-Type and Content-Encoding with 415', async () => {
		const env = createLogTestEnv();
		await withServer(env.handler, async (base) => {
			for (const ct of [
				'image/png',
				'image/jpeg',
				'video/mp4',
				'audio/mpeg',
				'multipart/form-data; boundary=---abc',
				'text/html; charset=utf-8',
				'application/pdf',
				'application/json'
			]) {
				const res = await fetch(`${base}/api/logs/upload`, {
					method: 'POST',
					headers: { 'X-Log-Key': DEFAULT_TEST_KEY, 'Content-Type': ct },
					body: makeValidLog()
				});
				assert.equal(res.status, 415, `expected 415 for Content-Type ${ct}`);
			}

			for (const enc of ['br', 'deflate', 'zstd', 'gzip, br']) {
				const res = await fetch(`${base}/api/logs/upload`, {
					method: 'POST',
					headers: {
						'X-Log-Key': DEFAULT_TEST_KEY,
						'Content-Type': 'text/plain',
						'Content-Encoding': enc
					},
					body: makeValidLog()
				});
				assert.equal(res.status, 415, `expected 415 for Content-Encoding ${enc}`);
			}
			assert.equal(env.upstreamCalls.length, 0);
		});
	});

	it('rejects oversized raw payloads (Content-Length and chunked stream) and gzip bombs with 413, and invalid gzip with 400', async () => {
		const env = createLogTestEnv();
		await withServer(env.handler, async (base, port) => {
			// Upfront Content-Length > 10 MiB via fetch -> 413
			const bigRaw = Buffer.alloc(MAX_LOG_UPLOAD_BYTES + 1024, 0x41);
			const fetchBigRes = await fetch(`${base}/api/logs/upload`, {
				method: 'POST',
				headers: {
					'X-Log-Key': DEFAULT_TEST_KEY,
					'Content-Type': 'text/plain'
				},
				body: bigRaw
			});
			assert.equal(fetchBigRes.status, 413);

			// Streaming chunked body > 10 MiB without Content-Length -> 413
			const oneMb = Buffer.alloc(1024 * 1024, 0x41);
			const chunks = Array.from({ length: 11 }, () => oneMb);
			const streamRes = await sendChunkedRequest(
				port,
				'/api/logs/upload',
				{
					'X-Log-Key': DEFAULT_TEST_KEY,
					'Content-Type': 'application/octet-stream',
					'Transfer-Encoding': 'chunked'
				},
				chunks
			);
			assert.equal(streamRes.status, 413);

			// Gzip bomb (> 10 MiB decompressed) -> 413
			const bomb = gzipSync(Buffer.alloc(MAX_LOG_UPLOAD_BYTES + 256 * 1024, 0x41));
			const bombRes = await fetch(`${base}/api/logs/upload`, {
				method: 'POST',
				headers: {
					'X-Log-Key': DEFAULT_TEST_KEY,
					'Content-Type': 'text/plain',
					'Content-Encoding': 'gzip'
				},
				body: bomb
			});
			assert.equal(bombRes.status, 413);

			// Invalid gzip bytes -> 400
			const badGzip = await fetch(`${base}/api/logs/upload`, {
				method: 'POST',
				headers: {
					'X-Log-Key': DEFAULT_TEST_KEY,
					'Content-Type': 'text/plain',
					'Content-Encoding': 'gzip'
				},
				body: Buffer.from('not-valid-gzip-data-at-all-1234567890-padding')
			});
			assert.equal(badGzip.status, 400);
			assert.equal(env.upstreamCalls.length, 0);
		});
	});

	it('rejects binary files, HTML/SVG/data-URIs, NUL bytes, control chars, invalid UTF-8, bad headers, and base64 smuggling with 400', async () => {
		const env = createLogTestEnv();
		await withServer(env.handler, async (base) => {
			const pad = Buffer.alloc(48, 0x41);
			const longBase64Lines = Array.from({ length: 80 }, () => 'QUFB'.repeat(35)).join('\n'); // > 11 KB of 140-char pure base64 lines

			const badBodies = [
				['too short', Buffer.from('short log')],
				['JPEG', Buffer.concat([Buffer.from([0xff, 0xd8, 0xff, 0xe0]), pad])],
				['PNG', Buffer.concat([Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]), pad])],
				['MP4', Buffer.concat([Buffer.from([0x00, 0x00, 0x00, 0x18, 0x66, 0x74, 0x79, 0x70]), pad])],
				['ZIP', Buffer.concat([Buffer.from([0x50, 0x4b, 0x03, 0x04]), pad])],
				['PDF', Buffer.concat([Buffer.from('%PDF-1.7\n'), pad])],
				['HTML doctype', Buffer.from(makeValidLog('<!DOCTYPE html><html><body>hi</body></html>'))],
				['HTML script', Buffer.from(makeValidLog('[2026-12-22 INFO] <script>alert(1)</script>'))],
				['SVG tag', Buffer.from(makeValidLog('[2026-12-22 INFO] <svg onload=alert(1)>'))],
				['data:image URI', Buffer.from(makeValidLog('[2026-12-22 INFO] data:image/png;base64,iVBORw0KGgo='))],
				['data:video URI', Buffer.from(makeValidLog('[2026-12-22 INFO] data:video/mp4;base64,AAAA'))],
				['NUL byte', Buffer.concat([Buffer.from(makeValidLog()), Buffer.from([0x00])])],
				['control char ESC', Buffer.from(makeValidLog('[2026-12-22 INFO] \x1b[31mred\x1b[0m'))],
				['control char DEL', Buffer.from(makeValidLog('[2026-12-22 INFO] bad\x7fchar'))],
				['invalid UTF-8', Buffer.concat([Buffer.from(makeValidLog()), Buffer.from([0xff, 0xfe, 0xfd])])],
				['missing header', Buffer.from('[2026-12-22T18:39:01Z INFO] Just some random text without header\n')],
				['bad app_version', Buffer.from(makeValidLog(undefined, { appVersion: 'not-a-semver' }))],
				['bad device_type', Buffer.from(makeValidLog(undefined, { deviceType: 'DESKTOP' }))],
				['empty platform', Buffer.from(makeValidLog(undefined, { platform: '' }))],
				['bad exported_at', Buffer.from(makeValidLog(undefined, { exportedAt: 'yesterday' }))],
				[
					'missing log body',
					Buffer.from(makeValidLog('just some random prose with no markers', { omitSectionMarker: true }))
				],
				['oversized token > 8192', Buffer.from(makeValidLog('[2026-12-22 INFO] ' + 'a'.repeat(8193)))],
				['base64 smuggling > 25%', Buffer.from(makeValidLog(longBase64Lines))],
				[
					'small base64 PNG header under 8KB',
					Buffer.from(makeValidLog('iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg=='))
				],
				[
					'arbitrary prose stuffed after section marker',
					Buffer.from(
						makeValidLog(
							Array.from({ length: 12 }, (_, i) => `This is arbitrary non-log prose paragraph line ${i}`).join('\n')
						)
					)
				]
			];

			for (const [label, body] of badBodies) {
				const res = await fetch(`${base}/api/logs/upload`, {
					method: 'POST',
					headers: { 'X-Log-Key': DEFAULT_TEST_KEY, 'Content-Type': 'text/plain; charset=utf-8' },
					body
				});
				assert.equal(res.status, 400, `expected 400 for ${label}, got ${res.status}`);
			}
			assert.equal(env.upstreamCalls.length, 0);
		});
	});

	it('rejects newline floods and base64 spread over short INFO lines before upload', async () => {
		const env = createLogTestEnv();
		const token = Buffer.from(Array.from({ length: 60 }, (_, i) => i * 37 + 13)).toString('base64');
		assert.equal(token.length, 80);
		await withServer(env.handler, async (base) => {
			for (const [body, reason] of [
				['INFO ready\n' + '\n'.repeat(MAX_LOG_LINES), /too many lines/i],
				[`INFO ${token}\n`.repeat(10), /base64/i],
				[`INFO "${token.slice(0, 64)}"\n`.repeat(10), /base64/i],
				[`INFO data=${token.replaceAll('/', '_').replaceAll('+', '-')}\n`.repeat(10), /base64/i],
				[('INFO ' + 'QUFB'.repeat(20) + '\n').repeat(10), /base64/i]
			]) {
				const res = await fetch(`${base}/api/logs/upload`, {
					method: 'POST',
					headers: { 'X-Log-Key': DEFAULT_TEST_KEY },
					body: makeValidLog(body)
				});
				assert.equal(res.status, 400);
				assert.match((await res.json()).error, reason);
			}
			assert.equal(env.upstreamCalls.length, 0);
		});
	});

	it('accepts diagnostic URLs, IDs and stack traces and scrubs invitations and unknown keys upstream', async () => {
		const env = createLogTestEnv();
		const id = '550e8400-e29b-41d4-a716-446655440000';
		const segment = 'MediaLibraryItem123'.repeat(5);
		const url = `https://cdn.example.org/${segment}?id=${id}`;
		const path = `/opt/music/target/debug/${segment}/src/main.rs:34:2`;
		const ticket = 'NkM1' + 'AbCdE23456'.repeat(12);
		const join = 'NkJ1' + 'AbCdE23456'.repeat(40);
		const key = 'nklg_' + 'Ab89_-cd'.repeat(10);
		const body = [
			`[2026-12-22T18:39:01.123Z INFO] GET ${url}`,
			`[2026-12-22T18:39:02Z INFO] device=${id} commit=9b5d63fe`,
			`[2026-12-22T18:39:03Z WARN] invitation=${ticket} join=${join} previous=${key}`,
			'stack backtrace:',
			`    at ${path}`
		].join('\n');
		await withServer(env.handler, async (base) => {
			const res = await fetch(`${base}/api/logs/upload`, {
				method: 'POST',
				headers: { 'X-Log-Key': DEFAULT_TEST_KEY },
				body: makeValidLog(body)
			});
			assert.equal(res.status, 201);
			const uploaded = env.upstreamCalls[0].fileInfo.text;
			const expected = body
				.replace(ticket, 'nkm1<redacted>')
				.replace(join, 'nkj1<redacted>')
				.replace(key, 'nklg_<redacted>');
			assert.equal(uploaded, makeValidLog(expected));
		});
	});

	it('uploads valid plain text log, scrubs secrets, sends expected multipart fields, and returns 201 short link', async () => {
		const env = createLogTestEnv();
		await withServer(env.handler, async (base) => {
			const dirtyBody = [
				'[2026-12-22T18:39:01Z INFO] Starting audio engine for user@example.com from 10.20.30.40',
				`[2026-12-22T18:39:02Z WARN] Authorization: Bearer secret_bearer_999 X-Log-Key: ${DEFAULT_TEST_KEY}`,
				'[2026-12-22T18:39:03Z WARN] Cookie: session=super_cookie_secret',
				'[2026-12-22T18:39:04Z INFO] Opening C:\\Users\\Nik\\Music\\song.flac?access_token=tok_abc&password=pw_xyz log_upload_key=leaked_cfg_key_77'
			].join('\n');
			const payload = makeValidLog(dirtyBody);

			const res = await fetch(`${base}/api/logs/upload`, {
				method: 'POST',
				headers: {
					'X-Log-Key': DEFAULT_TEST_KEY,
					'Content-Type': 'text/plain; charset=utf-8'
				},
				body: payload
			});

			assert.equal(res.status, 201);
			assert.equal(res.headers.get('cache-control'), 'no-store');
			const json = await res.json();
			assert.equal(json.ok, true);
			assert.equal(json.slug, 'ab12CD34');
			assert.equal(json.url, 'https://share.nikgob.com/ab12CD34');
			assert.equal(env.upstreamCalls.length, 1);

			const up = env.upstreamCalls[0];
			assert.equal(up.url, 'https://fs.nikgob.com/api/v1/files/upload');
			assert.equal(up.method, 'POST');
			assert.equal(up.auth, `Bearer ${DEFAULT_FS_TOKEN}`);
			assert.equal(up.fields.Collection, 'music-nikgob-logs');
			assert.equal(up.fields.Title, 'music.nikgob v0.2.4 (desktop) diagnostic log');
			assert.equal(up.fields.CustomFileName, 'music-nikgob-0.2.4-desktop-20261222T183910Z.log');
			assert.equal(up.fields.RenameFile, 'true');
			assert.equal(up.fields.Crawlable, 'false');
			assert.equal(up.fields.SkipImageServing, 'true');
			assert.equal(up.fields.SlugLength, '8');

			assert.ok(up.fileInfo);
			assert.equal(up.fileInfo.field, 'File');
			assert.equal(up.fileInfo.name, 'music-nikgob-0.2.4-desktop-20261222T183910Z.log');
			assert.match(up.fileInfo.type, /^text\/plain/i);
			assert.equal(json.bytes, Buffer.byteLength(up.fileInfo.text, 'utf8'));

			// Verify scrubbing occurred before upstream upload.
			assert.ok(!up.fileInfo.text.includes(DEFAULT_TEST_KEY));
			assert.ok(!up.fileInfo.text.includes('secret_bearer_999'));
			assert.ok(!up.fileInfo.text.includes('super_cookie_secret'));
			assert.ok(!up.fileInfo.text.includes('tok_abc'));
			assert.ok(!up.fileInfo.text.includes('pw_xyz'));
			assert.ok(!up.fileInfo.text.includes('leaked_cfg_key_77'));
			assert.ok(!up.fileInfo.text.includes('user@example.com'));
			assert.ok(!up.fileInfo.text.includes('10.20.30.40'));
			assert.ok(!up.fileInfo.text.includes('C:\\Users\\Nik'));
			assert.ok(up.fileInfo.text.includes('<email>'));
			assert.ok(up.fileInfo.text.includes('<ip>'));
			assert.ok(up.fileInfo.text.includes('~\\Music\\song.flac'));
		});
	});

	it('accepts valid gzip-compressed log upload and returns 201', async () => {
		const env = createLogTestEnv({
			upstreamResponse: async () =>
				new Response(JSON.stringify({ data: { slug: 'gzLog999' } }), {
					status: 201,
					headers: { 'Content-Type': 'application/json' }
				})
		});
		await withServer(env.handler, async (base) => {
			const plain = makeValidLog('[2026-12-22T18:39:01Z INFO] Gzipped mobile log', {
				deviceType: 'mobile',
				platform: 'android (aarch64)'
			});
			const gz = gzipSync(Buffer.from(plain, 'utf8'));

			const res = await fetch(`${base}/api/logs/upload`, {
				method: 'POST',
				headers: {
					'X-Log-Key': DEFAULT_TEST_KEY,
					'Content-Type': 'text/plain; charset=utf-8',
					'Content-Encoding': 'GZIP'
				},
				body: gz
			});

			assert.equal(res.status, 201);
			const json = await res.json();
			assert.deepEqual(json, {
				ok: true,
				slug: 'gzLog999',
				url: 'https://share.nikgob.com/gzLog999',
				bytes: Buffer.byteLength(plain, 'utf8')
			});
			assert.equal(env.upstreamCalls.length, 1);
			assert.equal(env.upstreamCalls[0].fields.Title, 'music.nikgob v0.2.4 (mobile) diagnostic log');
			assert.ok(env.upstreamCalls[0].fileInfo.text.includes('Gzipped mobile log'));
		});
	});

	it('returns 502 on upstream non-2xx, malformed JSON, missing slug, or network failure without leaking secrets', async () => {
		const failureModes = [
			{
				label: 'upstream 500 with sensitive echo',
				upstreamResponse: async () =>
					new Response(`Upstream failure token=${DEFAULT_FS_TOKEN}`, {
						status: 500,
						headers: { 'X-Upstream-Secret': DEFAULT_FS_TOKEN }
					})
			},
			{
				label: 'upstream non-JSON',
				upstreamResponse: async () => new Response('<html>bad gateway</html>', { status: 200 })
			},
			{
				label: 'upstream missing slug',
				upstreamResponse: async () =>
					new Response(JSON.stringify({ ok: true }), {
						status: 200,
						headers: { 'Content-Type': 'application/json' }
					})
			},
			{
				label: 'network error',
				fetchImpl: async () => {
					throw new Error(`ECONNREFUSED with ${DEFAULT_FS_TOKEN}`);
				}
			}
		];

		for (const mode of failureModes) {
			const env = createLogTestEnv(mode);
			await withServer(env.handler, async (base) => {
				const res = await fetch(`${base}/api/logs/upload`, {
					method: 'POST',
					headers: { 'X-Log-Key': DEFAULT_TEST_KEY, 'Content-Type': 'text/plain' },
					body: makeValidLog()
				});
				assert.equal(res.status, 502, `expected 502 for ${mode.label}`);
				assert.equal(res.headers.get('cache-control'), 'no-store');
				const rawText = await res.text();
				assert.ok(!rawText.includes(DEFAULT_FS_TOKEN), `leaked FS_API_TOKEN in ${mode.label}`);
				assert.ok(!rawText.includes(DEFAULT_TEST_KEY), `leaked upload key in ${mode.label}`);
				assert.deepEqual(JSON.parse(rawText), { error: 'Upstream storage upload failed' });
			});
		}
	});

	it('reads LOG_UPLOAD_KEYS and FS_* from process.env by default, accepts omitted Content-Type, and safely scrubs short rotated keys', async () => {
		const prev = {
			LOG_UPLOAD_KEYS: process.env.LOG_UPLOAD_KEYS,
			FS_API_TOKEN: process.env.FS_API_TOKEN,
			FS_API_BASE: process.env.FS_API_BASE,
			FS_SHARE_BASE: process.env.FS_SHARE_BASE,
			FS_LOG_COLLECTION: process.env.FS_LOG_COLLECTION
		};
		const captured = [];
		const handler = createApiHandler({
			logUploadAuthFailLimiter: new SlidingWindowLimiter(20, 60_000),
			logUploadBurstLimiter: new SlidingWindowLimiter(20, 60_000),
			logUploadHourlyLimiter: new SlidingWindowLimiter(20, 60_000),
			logUploadGlobalDailyLimiter: new SlidingWindowLimiter(20, 60_000),
			logUploadDeps: {
				fetchImpl: async (url, init) => {
					const form = init?.body;
					const file = form instanceof FormData ? form.get('File') : null;
					captured.push({
						url: String(url),
						collection: form instanceof FormData ? String(form.get('Collection')) : null,
						text: file instanceof Blob ? await file.text() : ''
					});
					return new Response(JSON.stringify({ file: { slug: 'envSlug1' } }), {
						status: 200,
						headers: { 'Content-Type': 'application/json' }
					});
				}
			}
		});

		try {
			delete process.env.LOG_UPLOAD_KEYS;
			delete process.env.FS_API_TOKEN;
			await withServer(handler, async (base) => {
				const uncfg = await fetch(`${base}/api/logs/upload`, {
					method: 'POST',
					headers: { 'X-Log-Key': 'k1' },
					body: Buffer.from(makeValidLog(), 'utf8')
				});
				assert.equal(uncfg.status, 503);

				process.env.LOG_UPLOAD_KEYS = 'k1, k2';
				process.env.FS_API_TOKEN = 'env_fs_token_secret';
				process.env.FS_API_BASE = 'https://fs.custom.test/';
				process.env.FS_SHARE_BASE = 'https://share.custom.test/';
				process.env.FS_LOG_COLLECTION = 'custom-diag';

				// Buffer body omits Content-Type header; verify omitted Content-Type is accepted and short key k1 scrubs cleanly without corrupting track1.
				const res = await fetch(`${base}/api/logs/upload`, {
					method: 'POST',
					headers: { 'X-Log-Key': 'k1' },
					body: Buffer.from(makeValidLog('[2026-12-22T18:39:01Z INFO] playing track1 with key k1'), 'utf8')
				});
				assert.equal(res.status, 201);
				const json = await res.json();
				assert.equal(json.url, 'https://share.custom.test/envSlug1');
				assert.equal(captured.length, 1);
				assert.equal(captured[0].url, 'https://fs.custom.test/api/v1/files/upload');
				assert.equal(captured[0].collection, 'custom-diag');
				assert.ok(captured[0].text.includes('playing track1 with key <redacted>'));
			});
		} finally {
			for (const [k, v] of Object.entries(prev)) {
				if (v === undefined) delete process.env[k];
				else process.env[k] = v;
			}
		}
	});
});
