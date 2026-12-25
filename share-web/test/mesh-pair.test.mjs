import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { registerHooks } from 'node:module';
import { describe, it } from 'node:test';
import { runInNewContext } from 'node:vm';
import ts from 'typescript';
import { MESSAGES } from '../src/lib/i18n.ts';
import {
	ANDROID_PAIR_FALLBACK_URL,
	ANDROID_PAIR_PACKAGE,
	buildAndroidPairIntent,
	buildMeshPairDeepLink,
	buildPairCsp,
	isAndroidUserAgent,
	MESH_PAIR_SCHEME,
	normalizeMeshTicket,
	PAIR_SECURITY_HEADERS,
	parseMeshTicket
} from '../src/lib/mesh-pair.ts';
import svelteConfig from '../svelte.config.js';

// Resolve SvelteKit's $lib alias while loading the actual route and server hook in Node.
const aliases = registerHooks({
	resolve(specifier, context, nextResolve) {
		if (specifier.startsWith('$lib/')) {
			return nextResolve(new URL('../src/lib/' + specifier.slice(5) + '.ts', import.meta.url).href, context);
		}
		return nextResolve(specifier, context);
	}
});
const { load } = await import('../src/routes/pair/+page.server.ts');
const { handle } = await import('../src/hooks.server.ts');
aliases.deregister();

function encodeTicket(bytes, prefix = 'nkm1') {
	const alphabet = 'abcdefghijklmnopqrstuvwxyz234567';
	const bits = bytes.map((byte) => byte.toString(2).padStart(8, '0')).join('');
	let result = prefix;
	for (let i = 0; i < bits.length; i += 5) {
		result += alphabet[Number.parseInt(bits.slice(i, i + 5).padEnd(5, '0'), 2)];
	}
	return result;
}

function header(count, version = 1) {
	return [version, ...Array(31).fill(0), 1, ...Array(32).fill(0), count];
}

function joinBytes(name = [], ...addresses) {
	const node = [...Array(31).fill(0), 1];
	const code = Buffer.from('012349');
	const expires = [0, 0, 1, 0xa2, 0xf0, 0x11, 0x22, 0x33];
	return [1, ...node, ...code, ...expires, addresses.length, ...addresses.flat(), name.length, ...name];
}

function encodeJoin(bytes) {
	return encodeTicket(bytes, 'nkj1');
}

const ipv4 = [4, 192, 168, 0, 10, 0xb8, 0x74];
const ipv6 = [6, 0xfe, 0x80, ...Array(13).fill(0), 1, 0xb8, 0x74];
const ipv4ZeroPort = [4, 192, 168, 0, 10, 0, 0];
const ipv6ZeroPort = [6, 0xfe, 0x80, ...Array(13).fill(0), 1, 0, 0];
const ticket = encodeTicket(header(0));
const mixed = encodeTicket([...header(2), ...ipv4, ...ipv6]);
const join = encodeJoin(joinBytes(Buffer.from('Untrusted <b>name</b>'), ipv4, ipv6));
const expectedHeaders = {
	'Cache-Control': 'no-store',
	'Referrer-Policy': 'no-referrer',
	'X-Robots-Tag': 'noindex, nofollow',
	'X-Frame-Options': 'DENY',
	'X-Content-Type-Options': 'nosniff'
};

describe('Mesh pairing tickets', () => {
	it('normalizes case, outer whitespace and optional # / #t= / #ticket= fragment markers', () => {
		assert.equal(normalizeMeshTicket(ticket), ticket);
		assert.equal(normalizeMeshTicket(ticket.toUpperCase()), ticket);
		assert.equal(normalizeMeshTicket('  #NkM1' + mixed.slice(4).toUpperCase() + '\t'), mixed);
		assert.equal(normalizeMeshTicket('#' + ticket), ticket);
		assert.equal(normalizeMeshTicket('#t=' + ticket), ticket);
		assert.equal(normalizeMeshTicket('#T=' + mixed.toUpperCase()), mixed);
		assert.equal(normalizeMeshTicket('#ticket=' + join), join);
		assert.equal(normalizeMeshTicket('#TICKET=' + join.toUpperCase()), join);
		assert.equal(normalizeMeshTicket(' \n' + ticket + '  '), ticket);
		assert.equal(normalizeMeshTicket('#t=t=' + ticket), null);
		assert.equal(normalizeMeshTicket('#t='), null);
		assert.equal(normalizeMeshTicket('#ticket='), null);
	});

	it('accepts zero, mixed and up to eight addresses', () => {
		for (const addresses of [[], [ipv4], [ipv6], [ipv4, ipv6], [ipv6, ipv4], Array(8).fill(ipv6)]) {
			const raw = encodeTicket([...header(addresses.length), ...addresses.flat()]);
			assert.deepEqual(parseMeshTicket(raw), { kind: 'invite', ticket: raw });
			assert.equal(normalizeMeshTicket(raw), raw);
		}
	});

	it('rejects unsupported versions, zero keys, zero ports, excessive counts and unknown address families', () => {
		for (const bytes of [
			header(0, 0), header(0, 2),
			[1, ...Array(64).fill(0), 0],
			[...header(1), ...ipv4ZeroPort],
			[...header(1), ...ipv6ZeroPort],
			[...header(2), ...ipv4, ...ipv6ZeroPort],
			[...header(9), ...Array(9).fill(ipv4).flat()],
			[...header(1), 5, ...ipv4.slice(1)]
		]) {
			assert.equal(normalizeMeshTicket(encodeTicket(bytes)), null);
		}
	});

	it('rejects truncated headers, addresses, ports and trailing bytes', () => {
		for (const bytes of [
			header(0).slice(0, -1), header(1),
			[...header(1), ...ipv4.slice(0, -1)],
			[...header(2), ...ipv4, ...ipv6.slice(0, -3)],
			[...header(1), ...ipv6.slice(0, -1)],
			[...header(0), 0],
			[...header(1), ...ipv6, ...ipv4]
		]) {
			assert.equal(normalizeMeshTicket(encodeTicket(bytes)), null);
		}
	});

	it('accepts join-me names from zero to 63 bytes and returns only the kind and normalized ticket', () => {
		for (const bytes of [
			joinBytes(),
			joinBytes(Buffer.from('Laptop'), ipv4),
			joinBytes(Buffer.from('Плеер 音楽 🎵'), ipv4, ipv6),
			joinBytes(Buffer.from('音'.repeat(21)), ...Array(8).fill(ipv6)),
			joinBytes(Buffer.from('\u00a0\u07ff\u0800\ud7ff\ue000\uffff\u{10000}\u{10ffff}'))
		]) {
			const raw = encodeJoin(bytes);
			const input = '  #' + raw.toUpperCase() + '\t';
			assert.deepEqual(parseMeshTicket(input), { kind: 'join', ticket: raw });
			assert.equal(normalizeMeshTicket(input), raw);
			assert.equal(buildMeshPairDeepLink(input), 'nikgob://pair?t=' + raw);
		}
		assert.equal(encodeJoin(joinBytes()).length, 83);
		assert.equal(encodeJoin(joinBytes(Array(63).fill(0x61), ...Array(8).fill(ipv6))).length, 427);
	});

	it('rejects malformed join-me headers, addresses, zero ports, name lengths and extra data', () => {
		const empty = joinBytes();
		for (const bytes of [
			empty.with(0, 0), empty.with(0, 2), empty.with(32, 0),
			empty.with(33, 0x2f), empty.with(36, 0), empty.with(38, 0x3a),
			joinBytes([], ipv4ZeroPort), joinBytes([], ipv6ZeroPort),
			joinBytes([], ...Array(9).fill(ipv4)), joinBytes([], ipv4).with(48, 5),
			empty.slice(0, 47), empty.slice(0, 48), joinBytes([], ipv4).slice(0, -1),
			joinBytes([], ipv4).slice(0, -2), joinBytes([], ipv4, ipv6).slice(0, -4),
			joinBytes(Array(64).fill(0x61)), joinBytes([0x61]).slice(0, -1), [...empty, 0]
		]) {
			assert.equal(parseMeshTicket(encodeJoin(bytes)), null, bytes.join(','));
		}
	});

	it('rejects ASCII/C1 controls and malformed UTF-8 anywhere in a device name', () => {
		for (const name of [
			[0], [0x61, 0x1f], [0x7f], [0x80], [0xbf], [0xff],
			[0xc2, 0x80], [0xc2, 0x85], [0xc2, 0x9f], [0x61, 0xc2, 0x90],
			[0xc0, 0x80], [0xc1, 0xbf], [0xe0, 0x9f, 0xbf], [0xf0, 0x8f, 0xbf, 0xbf],
			[0xed, 0xa0, 0x80], [0xed, 0xbf, 0xbf], [0xf4, 0x90, 0x80, 0x80], [0xf5, 0x80, 0x80, 0x80],
			[0xc2], [0xe2, 0x82], [0xf0, 0x9f, 0x8e], [0xc2, 0x61], [0xe2, 0x82, 0x61], [0xf0, 0x90, 0x80, 0x61]
		]) {
			assert.equal(parseMeshTicket(encodeJoin(joinBytes(name, ipv6))), null, name.join(','));
		}
	});

	it('rejects padding, redundant base32 symbols and nonzero unused bits in both kinds', () => {
		// With 50 bytes, an extra zero symbol leaves five unused bits and no extra byte.
		assert.equal(parseMeshTicket(encodeJoin(joinBytes([0x61])) + 'a'), null);
		// Both minimal tickets end with a partially used zero symbol.
		for (const value of [ticket, encodeJoin(joinBytes())]) {
			for (const invalid of [value + '=', value + 'a', value.slice(0, -1) + 'b', value + '&x=1']) {
				assert.equal(parseMeshTicket(invalid), null);
				assert.equal(buildMeshPairDeepLink(invalid), null);
			}
		}
	});

	it('rejects malformed, missing and non-string tickets', () => {
		for (const raw of [
			'nkm2' + ticket.slice(4), 'nKm1' + ticket.slice(4), '##' + ticket, '# ' + ticket, '#', '', '  ',
			null, undefined, 42, [ticket]
		]) {
			assert.equal(normalizeMeshTicket(raw), null);
		}
		for (const char of ['0', '1', '8', '9', '-', '_', '+', '=', '?', '&', '#', ' ', '\n', '%20', 'K']) {
			assert.equal(normalizeMeshTicket(ticket.slice(0, 10) + char + ticket.slice(11)), null);
		}
	});

	it('builds a lowercase deep link only for a valid ticket', () => {
		assert.equal(MESH_PAIR_SCHEME, 'nikgob://pair');
		assert.equal(buildMeshPairDeepLink(' #' + ticket.toUpperCase()), 'nikgob://pair?t=' + ticket);
		for (const raw of [null, undefined, '', 'bad', ticket + '&extra=1']) {
			assert.equal(buildMeshPairDeepLink(raw), null);
		}
	});

	it('builds a package-pinned Android intent URI with a ticket-free fallback URL', () => {
		const encodedFallback = encodeURIComponent(ANDROID_PAIR_FALLBACK_URL);
		for (const raw of [ticket, join]) {
			const uri = buildAndroidPairIntent(' #' + raw.toUpperCase());
			assert.equal(
				uri,
				`intent://pair?t=${raw}#Intent;scheme=nikgob;package=${ANDROID_PAIR_PACKAGE};S.browser_fallback_url=${encodedFallback};end`
			);
			const [beforeIntent, afterIntent, ...extraHashes] = uri.split('#');
			assert.equal(beforeIntent, 'intent://pair?t=' + raw);
			assert.equal(extraHashes.length, 0);
			assert.ok(afterIntent.startsWith('Intent;scheme=nikgob;package=dev.nikgob.music;'));
			const fallbackMatch = /S\.browser_fallback_url=([^;]+);/.exec(afterIntent);
			assert.ok(fallbackMatch);
			const decodedFallback = decodeURIComponent(fallbackMatch[1]);
			assert.equal(decodedFallback, ANDROID_PAIR_FALLBACK_URL);
			assert.ok(!decodedFallback.includes(raw));
		}
		for (const raw of [null, undefined, '', 'bad', ticket + '&extra=1']) {
			assert.equal(buildAndroidPairIntent(raw), null);
		}
		assert.equal(isAndroidUserAgent('Mozilla/5.0 (Linux; Android 14; Pixel 8) Chrome/130.0.0.0 Mobile'), true);
		assert.equal(isAndroidUserAgent('Mozilla/5.0 (Windows NT 10.0; Win64; x64)'), false);
		assert.equal(isAndroidUserAgent(undefined), false);
	});
});

describe('/pair privacy', () => {
	it('sets the five security headers and returns no ticket data even with a query string', async () => {
		const url = new URL('https://music.nikgob.com/pair?t=' + join);
		const headers = {};
		const data = await load({
			url,
			request: new Request(url),
			setHeaders: (values) => Object.assign(headers, values)
		});
		assert.deepEqual(PAIR_SECURITY_HEADERS, expectedHeaders);
		assert.deepEqual(headers, expectedHeaders);
		assert.deepEqual(data, {});
	});

	// Exercise the pre-hydration app.html script and the page's actual mount callback.
	const appHtml = readFileSync(new URL('../src/app.html', import.meta.url), 'utf8');
	const [, headScript] = appHtml.match(/<script nonce="%sveltekit\.nonce%">([\s\S]+?)<\/script>/) ?? [];
	const page = readFileSync(new URL('../src/routes/pair/+page.svelte', import.meta.url), 'utf8');
	const mount = ts.transpile(page.slice(page.indexOf('onMount('), page.indexOf('</script>')), {
		target: ts.ScriptTarget.ESNext
	});
	// Re-evaluate the page's derived strings against the current ticket and locale.
	const labels = page.slice(page.indexOf('const isJoin ='), page.indexOf('let toast =')) +
		'({ title, subtitle, copyLabel, copyFailed, privacyHint })';

	function mountPage(
		suffix,
		blockHistory = false,
		{ runHead = true, path = '/pair/', userAgent = 'Mozilla/5.0 (X11; Linux x86_64)' } = {}
	) {
		const location = new URL('https://music.nikgob.com' + path + suffix);
		const replacements = [];
		const window = {
			location,
			addEventListener(event, listener) { this[event] = listener; },
			removeEventListener(event, listener) {
				if (this[event] === listener) delete this[event];
			}
		};
		const history = {
			replaceState(...args) {
				replacements.push(args);
				if (blockHistory) throw new Error('History unavailable');
				location.href = new URL(args[2], location).href;
			}
		};
		let hrefAfterHead = location.href;
		if (runHead) {
			assert.ok(headScript, 'app.html must contain a nonced pre-hydration script');
			runInNewContext(headScript, {
				window,
				location,
				history,
				localStorage: { getItem: () => null },
				document: { documentElement: { dataset: {} } }
			}, { timeout: 1000 });
			hrefAfterHead = location.href;
		}
		const state = {
			window, parseMeshTicket, replacements, hrefAfterHead,
			isAndroid: isAndroidUserAgent(userAgent),
			launchTimer: undefined, copyReset: undefined, copyAttempt: 0,
			get deepLink() { return buildMeshPairDeepLink(state.parsed?.ticket); },
			labels(locale) {
				return runInNewContext(labels, {
					parsed: state.parsed, i18n: { t: MESSAGES[locale] }, $derived: (value) => value
				}, { timeout: 1000 });
			},
			history,
			onMount(fn) { state.unmount = fn(); },
			onOpen() {},
			setTimeout(fn) { state.launch = fn; return fn; },
			clearTimeout(fn) { if (fn === state.launch) delete state.launch; }
		};
		runInNewContext(mount, state, { timeout: 1000 });
		return state;
	}

	it('strips hash and query synchronously before hydration, accepts fragment-only tickets, and rejects ?t= queries', () => {
		for (const [suffix, expected, expectedHasTicket] of [
			['#' + mixed.toUpperCase(), mixed, true],
			['#t=' + ticket.toUpperCase(), ticket, true],
			['#ticket=' + join.toUpperCase(), join, true],
			['?t=' + ticket, null, false],
			['#' + join.toUpperCase(), join, true],
			['?t=' + join.toUpperCase(), null, false],
			['?t=' + ticket + '#' + join, join, true],
			['?t=' + join + '#' + mixed, mixed, true],
			['?t=bad', null, false],
			['?t=' + join + '#bad', null, true]
		]) {
			const state = mountPage(suffix);
			assert.equal(state.hrefAfterHead, 'https://music.nikgob.com/pair/');
			assert.equal(state.window.location.href, 'https://music.nikgob.com/pair/');
			assert.equal(state.window.__nikgobPairHash, undefined);
			assert.deepEqual(state.parsed, parseMeshTicket(expected));
			assert.equal(state.hasTicket, expectedHasTicket);
			if (expected) {
				state.launch();
				assert.equal(state.window.location.href, 'nikgob://pair?t=' + expected);
			} else {
				assert.equal(state.launch, undefined);
			}
		}
	});

	it('disables automatic nikgob:// redirect on Android so package pinning is never bypassed', () => {
		const androidUa = 'Mozilla/5.0 (Linux; Android 14; Pixel 8) AppleWebKit/537.36 Chrome/130.0.0.0 Mobile Safari/537.36';
		for (const raw of [ticket, join]) {
			const state = mountPage('#' + raw, false, { userAgent: androidUa });
			assert.equal(state.hrefAfterHead, 'https://music.nikgob.com/pair/');
			assert.equal(state.window.location.href, 'https://music.nikgob.com/pair/');
			assert.equal(state.parsed?.ticket, raw);
			assert.equal(state.launch, undefined);
		}
	});

	it('does not strip hashes on unrelated routes in the pre-hydration head script', () => {
		const location = new URL('https://music.nikgob.com/pl#d=abc123');
		const replacements = [];
		const window = { location };
		runInNewContext(headScript, {
			window,
			location,
			history: { replaceState: (...args) => replacements.push(args) },
			localStorage: { getItem: () => null },
			document: { documentElement: { dataset: {} } }
		}, { timeout: 1000 });
		assert.deepEqual(replacements, []);
		assert.equal(location.hash, '#d=abc123');
		assert.equal(window.__nikgobPairHash, undefined);
	});

	it('uses consistent informal RU tone on /pair', () => {
		assert.equal(
			MESSAGES.ru.pairJoinSubtitle,
			'Открой music.nikgob на устройстве из твоей Mesh-сети, чтобы добавить это устройство.'
		);
		assert.doesNotMatch(MESSAGES.ru.pairJoinSubtitle, /\bваш/i);
	});

	it('switches trusted English and Russian copy across ticket kinds, invalid and empty fragments', () => {
		const state = mountPage('');
		assert.equal(state.hasTicket, false);
		for (const [hash, kind] of [
			[ticket, 'invite'], [join, 'join'], ['bad', null], [join, 'join'], [mixed, 'invite'], ['', null]
		]) {
			state.window.location.hash = hash;
			state.window.hashchange();
			assert.equal(state.hasTicket, Boolean(hash));
			assert.equal(state.parsed?.kind ?? null, kind);
			assert.equal(state.launch, undefined);
			for (const locale of ['ru', 'en']) {
				const t = MESSAGES[locale];
				const text = state.labels(locale);
				if (!kind) {
					assert.equal(text.title, t.pairTitle);
					assert.equal(state.deepLink, null);
					continue;
				}
				const addingDevice = kind === 'join';
				assert.equal(text.title, addingDevice ? t.pairJoinTitle : t.pairInviteTitle);
				assert.equal(text.subtitle, addingDevice ? t.pairJoinSubtitle : t.pairInviteSubtitle);
				assert.equal(text.copyLabel, addingDevice ? t.pairCopyCode : t.pairCopyInvitation);
				assert.equal(text.copyFailed, addingDevice ? t.pairCopyCodeFailed : t.pairCopyFailed);
				assert.equal(text.privacyHint, addingDevice ? t.pairJoinPrivacyHint : t.pairPrivacyHint);
				assert.doesNotMatch(JSON.stringify(text), /Untrusted|012349|nk[mj]1/i);
			}
		}
	});

	it('clears subsequent fragments, cancels pending launches and removes the listener', () => {
		const state = mountPage('#' + ticket);
		state.window.location.hash = join;
		state.window.hashchange();
		assert.equal(state.window.location.hash, '');
		assert.deepEqual(state.parsed, { kind: 'join', ticket: join });
		assert.equal(state.launch, undefined);
		state.unmount();
		assert.equal(state.window.hashchange, undefined);
	});

	it('keeps both kinds usable when history changes are blocked', () => {
		for (const raw of [ticket, join]) {
			const state = mountPage('#' + raw, true);
			assert.equal(state.parsed.ticket, raw);
			assert.equal(state.deepLink, 'nikgob://pair?t=' + raw);
		}
	});

	it('keeps server data, page script and referrers free of query tickets and configures nonce CSP', () => {
		const server = readFileSync(new URL('../src/routes/pair/+page.server.ts', import.meta.url), 'utf8');
		assert.doesNotMatch(server, /\bsearchParams\b|\blocation\s*\.\s*search\b/);
		assert.doesNotMatch(page, /\bURLSearchParams\b|\blocation\s*\.\s*search\b/);
		assert.match(page, /<meta name="robots" content="noindex, nofollow"/);
		assert.match(page, /<meta name="referrer" content="no-referrer"/);
		assert.equal(svelteConfig.kit.csp.mode, 'nonce');
		assert.deepEqual(svelteConfig.kit.csp.directives['script-src'], ['self']);
		assert.deepEqual(svelteConfig.kit.csp.directives['frame-ancestors'], ['none']);
		assert.deepEqual(svelteConfig.kit.csp.directives['base-uri'], ['none']);
		assert.deepEqual(svelteConfig.kit.csp.directives['form-action'], ['none']);
		assert.match(appHtml, /<script nonce="%sveltekit\.nonce%">/);
	});

	it('preserves a route referrer policy, enforces strict CSP on /pair, and supplies the defaults when absent', async () => {
		const source = readFileSync(new URL('../src/hooks.server.ts', import.meta.url), 'utf8');
		assert.match(source, /if\s*\(!response\.headers\.has\(['"]Referrer-Policy['"]\)\)/);

		const defaults = {
			'Referrer-Policy': 'strict-origin-when-cross-origin',
			'X-Content-Type-Options': 'nosniff',
			'X-Frame-Options': 'DENY',
			'Permissions-Policy': 'camera=(), microphone=(), geolocation=()'
		};
		const custom = {
			'Referrer-Policy': 'no-referrer',
			'X-Content-Type-Options': 'custom',
			'X-Frame-Options': 'SAMEORIGIN',
			'Permissions-Policy': 'camera=()',
			'Content-Security-Policy': "default-src 'none'; script-src 'self' 'nonce-AbCdEf1234567890=='"
		};
		for (const headers of [{}, custom]) {
			const url = new URL('https://music.nikgob.com/pair');
			const response = await handle({
				event: {
					url, request: new Request(url), locals: {},
					cookies: { get: () => undefined }, getClientAddress: () => '127.0.0.1'
				},
				resolve: () => new Response(null, { headers })
			});
			for (const [name, value] of Object.entries({ ...defaults, ...headers })) {
				if (name === 'Content-Security-Policy') continue;
				assert.equal(response.headers.get(name), value);
			}
			assert.equal(response.headers.get('Vary'), 'Accept-Language');
			const csp = response.headers.get('Content-Security-Policy');
			assert.equal(csp, buildPairCsp(headers['Content-Security-Policy'] ?? null, false));
			assert.ok(csp.includes("default-src 'none'"));
			assert.ok(csp.includes("connect-src 'none'"));
			assert.ok(csp.includes("img-src 'self'"));
			assert.ok(csp.includes("frame-ancestors 'none'"));
			assert.ok(!csp.includes('unsafe-inline'));
			if (headers['Content-Security-Policy']) {
				assert.ok(csp.includes("script-src 'self' 'nonce-AbCdEf1234567890=='"));
			}
		}
	});
});
