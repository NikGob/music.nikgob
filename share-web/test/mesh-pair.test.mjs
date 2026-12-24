import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { registerHooks } from 'node:module';
import { describe, it } from 'node:test';
import { runInNewContext } from 'node:vm';
import ts from 'typescript';
import {
	buildMeshPairDeepLink,
	MESH_PAIR_SCHEME,
	normalizeMeshTicket,
	PAIR_SECURITY_HEADERS
} from '../src/lib/mesh-pair.ts';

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

function encodeTicket(bytes) {
	const alphabet = 'abcdefghijklmnopqrstuvwxyz234567';
	const bits = bytes.map((byte) => byte.toString(2).padStart(8, '0')).join('');
	let result = 'nkm1';
	for (let i = 0; i < bits.length; i += 5) {
		result += alphabet[Number.parseInt(bits.slice(i, i + 5).padEnd(5, '0'), 2)];
	}
	return result;
}

function header(count, version = 1) {
	return [version, ...Array(64).fill(0), count];
}

const ipv4 = [4, 192, 168, 0, 10, 0xb8, 0x74];
const ipv6 = [6, 0xfe, 0x80, ...Array(13).fill(0), 1, 0xb8, 0x74];
const ticket = encodeTicket(header(0));
const mixed = encodeTicket([...header(2), ...ipv4, ...ipv6]);
const expectedHeaders = {
	'Cache-Control': 'no-store',
	'Referrer-Policy': 'no-referrer',
	'X-Robots-Tag': 'noindex, nofollow',
	'X-Frame-Options': 'DENY',
	'X-Content-Type-Options': 'nosniff'
};

describe('Mesh invitations', () => {
	it('normalizes case, outer whitespace and one optional fragment marker', () => {
		assert.equal(normalizeMeshTicket(ticket), ticket);
		assert.equal(normalizeMeshTicket(ticket.toUpperCase()), ticket);
		assert.equal(normalizeMeshTicket('  #NkM1' + mixed.slice(4).toUpperCase() + '\t'), mixed);
		assert.equal(normalizeMeshTicket('#' + ticket), ticket);
		assert.equal(normalizeMeshTicket(' \n' + ticket + '  '), ticket);
	});

	it('accepts zero, mixed and up to eight addresses', () => {
		for (const addresses of [[], [ipv4], [ipv6], [ipv4, ipv6], [ipv6, ipv4], Array(8).fill(ipv6)]) {
			const raw = encodeTicket([...header(addresses.length), ...addresses.flat()]);
			assert.equal(normalizeMeshTicket(raw), raw);
		}
	});

	it('rejects unsupported versions, excessive counts and unknown address families', () => {
		for (const bytes of [
			header(0, 0), header(0, 2),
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

	it('rejects padding, redundant base32 symbols and nonzero unused bits', () => {
		// The zero-address ticket ends with two unused bits in the last symbol.
		assert.equal(normalizeMeshTicket(ticket + '======'), null);
		assert.equal(normalizeMeshTicket(ticket + 'a'), null);
		assert.equal(normalizeMeshTicket(ticket.slice(0, -1) + 'b'), null);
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

	it('builds a lowercase deep link only for a valid invitation', () => {
		assert.equal(MESH_PAIR_SCHEME, 'nikgob://pair');
		assert.equal(buildMeshPairDeepLink(' #' + ticket.toUpperCase()), 'nikgob://pair?t=' + ticket);
		for (const raw of [null, undefined, '', 'bad', ticket + '&extra=1']) {
			assert.equal(buildMeshPairDeepLink(raw), null);
		}
	});
});

describe('/pair privacy', () => {
	it('sets the five security headers and returns no ticket data even with a query string', async () => {
		const url = new URL('https://music.nikgob.com/pair?t=' + ticket);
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

	// Exercise the page's actual mount callback with a mutable URL and a controllable launch timer.
	const page = readFileSync(new URL('../src/routes/pair/+page.svelte', import.meta.url), 'utf8');
	const mount = ts.transpile(page.slice(page.indexOf('onMount('), page.indexOf('</script>')), {
		target: ts.ScriptTarget.ESNext
	});

	function mountPage(suffix, blockHistory = false) {
		const location = new URL('https://music.nikgob.com/pair/' + suffix);
		const replacements = [];
		const window = {
			location,
			addEventListener(event, listener) { this[event] = listener; },
			removeEventListener(event, listener) {
				if (this[event] === listener) delete this[event];
			}
		};
		const state = {
			window, URLSearchParams, normalizeMeshTicket, replacements,
			launchTimer: undefined, copyReset: undefined, copyAttempt: 0,
			get deepLink() { return buildMeshPairDeepLink(state.ticket); },
			history: {
				replaceState(...args) {
					replacements.push(args);
					if (blockHistory) throw new Error('History unavailable');
					location.href = new URL(args[2], location).href;
				}
			},
			onMount(fn) { state.unmount = fn(); },
			onOpen() {},
			setTimeout(fn) { state.launch = fn; return fn; },
			clearTimeout(fn) { if (fn === state.launch) delete state.launch; }
		};
		runInNewContext(mount, state, { timeout: 1000 });
		return state;
	}

	it('clears the address before launch and prefers a fragment over the query', () => {
		for (const [suffix, expected] of [
			['#' + mixed.toUpperCase(), mixed],
			['?t=' + ticket, ticket],
			['?t=' + ticket + '#' + mixed, mixed],
			['?t=bad', null],
			['?t=' + ticket + '#bad', null]
		]) {
			const state = mountPage(suffix);
			assert.deepEqual(state.replacements, [[null, '', '/pair/']]);
			assert.equal(state.window.location.href, 'https://music.nikgob.com/pair/');
			assert.equal(state.ticket, expected);
			assert.equal(state.hasInvitation, true);
			if (expected) {
				state.launch();
				assert.equal(state.window.location.href, 'nikgob://pair?t=' + expected);
			} else {
				assert.equal(state.launch, undefined);
			}
		}
	});

	it('clears subsequent fragments, cancels pending launches and removes the listener', () => {
		const state = mountPage('#' + ticket);
		state.window.location.hash = mixed;
		state.window.hashchange();
		assert.equal(state.window.location.hash, '');
		assert.equal(state.ticket, mixed);
		assert.equal(state.launch, undefined);
		state.unmount();
		assert.equal(state.window.hashchange, undefined);
	});

	it('keeps the invitation usable when history changes are blocked', () => {
		const state = mountPage('#' + ticket, true);
		assert.equal(state.ticket, ticket);
		assert.equal(state.deepLink, 'nikgob://pair?t=' + ticket);
	});

	it('keeps server data and referrers free of invitations', () => {
		const server = readFileSync(new URL('../src/routes/pair/+page.server.ts', import.meta.url), 'utf8');
		assert.doesNotMatch(server, /\bsearchParams\b|\blocation\s*\.\s*search\b/);
		assert.match(page, /<meta name="robots" content="noindex, nofollow"/);
		assert.match(page, /<meta name="referrer" content="no-referrer"/);
	});

	it('preserves a route referrer policy and supplies the defaults when absent', async () => {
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
			'Permissions-Policy': 'camera=()'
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
				assert.equal(response.headers.get(name), value);
			}
			assert.equal(response.headers.get('Vary'), 'Accept-Language');
		}
	});
});
