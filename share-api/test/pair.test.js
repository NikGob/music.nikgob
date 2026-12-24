import assert from 'node:assert/strict';
import { once } from 'node:events';
import { createServer } from 'node:http';
import { describe, it } from 'node:test';
import { runInNewContext } from 'node:vm';
import { createApiHandler } from '../dist/server.js';

async function serve(t, androidAppSha256 = '') {
	const handler = createApiHandler({ androidAppSha256 });
	const server = createServer((req, res) => {
		handler(req, res).catch(() => {
			res.writeHead(500);
			res.end();
		});
	});
	server.listen(0, '127.0.0.1');
	await once(server, 'listening');
	t.after(() => new Promise((resolve) => server.close(resolve)));
	const base = `http://127.0.0.1:${server.address().port}`;
	return (path, init) => fetch(base + path, init);
}

function assertPairHeaders(res) {
	assert.equal(res.status, 200);
	const headers = res.headers;
	assert.equal(headers.get('content-type'), 'text/html; charset=utf-8');
	assert.equal(headers.get('cache-control'), 'no-store');
	assert.equal(headers.get('referrer-policy'), 'no-referrer');
	assert.equal(headers.get('x-content-type-options'), 'nosniff');
	assert.equal(headers.get('x-frame-options'), 'DENY');
	assert.equal(headers.get('x-robots-tag'), 'noindex, nofollow');
	assert.equal(headers.get('vary'), 'Accept-Language');
	const csp = headers.get('content-security-policy').split(/;\s*/);
	for (const directive of ['default-src', 'base-uri', 'form-action', 'frame-ancestors']) {
		assert.ok(csp.includes(`${directive} 'none'`));
	}
	const script = csp.find((directive) => directive.startsWith('script-src '));
	const [, nonce] = /^script-src 'nonce-([A-Za-z0-9+/]+=*)'$/.exec(script) ?? [];
	assert.ok(nonce && Buffer.from(nonce, 'base64').length >= 16);
	assert.ok(csp.includes(`style-src 'nonce-${nonce}'`));
	return nonce;
}

describe('Mesh pairing page', () => {
	it('serves a self-contained page with fresh CSP nonces and equivalent HEAD headers', async (t) => {
		const request = await serve(t);
		const get = await request('/pair');
		const nonce = assertPairHeaders(get);
		const html = await get.text();
		assert.equal(Number(get.headers.get('content-length')), Buffer.byteLength(html));
		assert.deepEqual(html.match(/<script\b[^>]*>/g), [`<script nonce="${nonce}">`]);
		assert.deepEqual(html.match(/<style\b[^>]*>/g), [`<style nonce="${nonce}">`]);
		assert.doesNotMatch(html, /\b(?:src|href)=|\b(?:fetch|sendBeacon|XMLHttpRequest)\b|\.innerHTML/);

		const head = await request('/pair', { method: 'HEAD' });
		assert.notEqual(assertPairHeaders(head), nonce);
		assert.equal(head.headers.get('content-length'), get.headers.get('content-length'));
		assert.equal(await head.text(), '');
	});

	it('ignores query tickets, injected markup and language overrides', async (t) => {
		const request = await serve(t);
		const secret = 'nkm1secret12345678901234567890';
		const injection = '</script><img src=x onerror=alert(1)>';
		const clean = await request('/pair');
		const dirty = await request(`/pair?t=${secret}&lang=ru&x=${encodeURIComponent(injection)}`);
		const cleanNonce = assertPairHeaders(clean);
		const dirtyNonce = assertPairHeaders(dirty);
		assert.notEqual(cleanNonce, dirtyNonce);
		const html = await dirty.text();
		assert.ok(!html.includes(secret) && !html.includes(injection));
		assert.ok(!JSON.stringify([...dirty.headers]).includes(secret));
		assert.equal(html.replaceAll(dirtyNonce, cleanNonce), await clean.text());
	});

	it('chooses RU or EN by language tag, quality and order, defaulting to English', async (t) => {
		const request = await serve(t);
		for (const [header, lang] of [
			['de, en-US;q=0.5, RU-ru;q=0.9', 'ru'],
			['ru, en', 'ru'],
			['ru;q=0.5, en-GB', 'en'],
			['fr, ru;q=0', 'en'],
			['ru;q=bogus, es', 'en']
		]) {
			const res = await request('/pair', { headers: { 'Accept-Language': header } });
			assert.equal(res.headers.get('content-language'), lang);
			const html = await res.text();
			assert.ok(html.includes(`<html lang="${lang}">`));
			assert.ok(html.includes(lang === 'ru' ? 'Открыть в music.nikgob' : 'Open in music.nikgob'));
			assert.ok(html.includes(lang === 'ru' ? 'Скопировать приглашение' : 'Copy invitation'));
			assert.ok(html.includes(lang === 'ru' ? '15 минут' : '15 minutes'));
			assert.ok(html.includes('Tailscale'));
		}
	});
});

const ipv4 = [4, 192, 168, 0, 10, 0xb8, 0x74];
const ipv6 = [6, 0xfe, 0x80, ...Array(13).fill(0), 1, 0xb8, 0x74];

function ticketBytes(...addresses) {
	return [1, ...Array(64).fill(0), addresses.length, ...addresses.flat()];
}

function encodeTicket(bytes) {
	const alphabet = 'abcdefghijklmnopqrstuvwxyz234567';
	const bits = bytes.map((byte) => byte.toString(2).padStart(8, '0')).join('');
	return 'nkm1' + bits.replace(/.{1,5}/g, (group) => alphabet[parseInt(group.padEnd(5, '0'), 2)]);
}

// Run the actual inline script with only the browser capabilities the page needs.
function runPage(html, hash, { clipboard, search = '', blockHistory = false, beforeLoad } = {}) {
	const elements = {
		scan: { hidden: false },
		open: { hidden: true, removeAttribute(name) { delete this[name]; } },
		copy: { hidden: true, disabled: true, focus() {}, addEventListener(name, fn) { this[name] = fn; } },
		status: {}
	};
	const attempts = [];
	const fallback = [];
	const replacements = [];
	let field;
	const document = {
		getElementById: (id) => elements[id],
		createElement: (tag) => {
			assert.equal(tag, 'textarea');
			return { select() { this.selected = true; }, remove() { field = undefined; } };
		},
		body: { appendChild(input) { field = input; } },
		execCommand(command) {
			if (command !== 'copy' || !field?.selected) return false;
			fallback.push(field.value);
			return true;
		}
	};
	const window = {
		location: {
			pathname: '/pair',
			search,
			hash,
			replace(url) {
				attempts.push(url);
				throw new Error('Browser requires a user gesture');
			}
		},
		addEventListener(name, fn) { this[name] = fn; }
	};
	const history = {
		replaceState(...args) {
			replacements.push(args);
			if (blockHistory) throw new Error('History access denied');
			window.location.hash = '';
			window.location.search = '';
		}
	};
	const [, script] = html.match(/<script nonce="[^"]+">([\s\S]+?)<\/script>/);
	runInNewContext(script, { window, history, document, navigator: { clipboard } }, { timeout: 1000 });
	const hashBeforeLoad = window.location.hash;
	beforeLoad?.(window);
	window.load?.();
	return {
		...elements, attempts, fallback, replacements, hashBeforeLoad, location: window.location,
		hasField: () => Boolean(field),
		changeHash(hash) {
			window.location.hash = hash;
			window.hashchange();
		}
	};
}

describe('Mesh invitation in the browser', () => {
	it('keeps links and copy disabled for missing or invalid fragments, even with a valid query ticket', async (t) => {
		const request = await serve(t);
		const ticket = encodeTicket(ticketBytes());
		const html = await (await request('/pair?t=' + ticket, { headers: { 'Accept-Language': 'ru' } })).text();
		assert.ok(html.includes('Отсканируй QR-код приглашения из music.nikgob'));
		assert.match(html, /<a id="open" hidden>/);
		assert.match(html, /<button id="copy"[^>]*hidden disabled>/);
		for (const hash of [
			'', '#', '#nkm1' + 'a'.repeat(20), '#nkm1' + 'a'.repeat(513), '#' + ticket.replace('nkm1', 'nkm2'),
			'#' + ticket.replace('k', 'K'), '#' + ticket.replace('aaa', 'a a'),
			'#' + ticket + '0', '#' + ticket + '=', '#' + ticket + '%22', '#' + ticket + '&x=1'
		]) {
			const page = runPage(html, hash, { search: '?t=' + ticket });
			assert.deepEqual(page.replacements, [[null, '', '/pair']]);
			assert.equal(page.hashBeforeLoad, '');
			assert.equal(page.scan.hidden, false);
			assert.equal(page.open.href, undefined);
			assert.equal(page.copy.disabled, true);
			await page.copy.click();
			assert.deepEqual(page.fallback, []);
			assert.deepEqual(page.attempts, []);
		}
	});

	it('rejects invalid versions, incomplete or extra bytes and malformed address records', async (t) => {
		const request = await serve(t);
		const html = await (await request('/pair')).text();
		const header = ticketBytes();
		for (const bytes of [
			[0, ...header.slice(1)],
			[2, ...header.slice(1)],
			header.slice(0, -1),
			[...header, 0],
			ticketBytes([]),
			ticketBytes(ipv4).slice(0, -1),
			ticketBytes(ipv4, ipv6).slice(0, -1),
			ticketBytes([5, ...ipv4.slice(1)]),
			ticketBytes(...Array(9).fill(ipv4)),
			[...ticketBytes(ipv6), ...ipv4]
		]) {
			const page = runPage(html, '#' + encodeTicket(bytes));
			assert.equal(page.hashBeforeLoad, '');
			assert.equal(page.open.href, undefined);
			assert.equal(page.copy.disabled, true);
			assert.deepEqual(page.attempts, []);
		}
	});

	it('rejects redundant base32 symbols and nonzero unused bits', async (t) => {
		const request = await serve(t);
		const html = await (await request('/pair')).text();
		const ticket = encodeTicket(ticketBytes());
		for (const invalid of [ticket + 'a', ticket.slice(0, -1) + 'b']) {
			const page = runPage(html, '#' + invalid);
			assert.equal(page.hashBeforeLoad, '');
			assert.equal(page.open.href, undefined);
			assert.equal(page.copy.disabled, true);
			assert.deepEqual(page.attempts, []);
		}
	});

	it('clears stale actions on fragment changes without repeating the automatic launch', async (t) => {
		const request = await serve(t);
		const html = await (await request('/pair')).text();
		const first = encodeTicket(ticketBytes(ipv4));
		const next = encodeTicket(ticketBytes(ipv6));
		const page = runPage(html, '#' + first);
		await page.copy.click();
		page.changeHash('#bad');
		assert.equal(page.location.hash, '');
		assert.equal(page.open.href, undefined);
		assert.equal(page.open.hidden, true);
		assert.equal(page.copy.disabled, true);
		assert.equal(page.status.textContent, '');
		assert.equal(page.scan.hidden, false);
		page.changeHash('#' + next);
		assert.equal(page.location.hash, '');
		assert.equal(page.open.href, 'nikgob://pair?t=' + next);
		await page.copy.click();
		assert.deepEqual(page.replacements, Array(3).fill([null, '', '/pair']));
		assert.deepEqual(page.fallback, [first, next]);
		assert.deepEqual(page.attempts, ['nikgob://pair?t=' + first]);
	});

	it('does not auto-open a replacement invitation or copy a stale ticket on clipboard failure', async (t) => {
		const request = await serve(t);
		const html = await (await request('/pair')).text();
		const first = encodeTicket(ticketBytes());
		const next = encodeTicket(ticketBytes(ipv4));
		const page = runPage(html, '#' + first, {
			beforeLoad(window) {
				window.location.hash = '#' + next;
				window.hashchange();
			},
			clipboard: { async writeText() { throw new Error('Denied'); } }
		});
		assert.equal(page.location.hash, '');
		assert.equal(page.open.href, 'nikgob://pair?t=' + next);
		assert.deepEqual(page.attempts, []);
		const pending = page.copy.click();
		page.changeHash('#bad');
		await pending;
		assert.deepEqual(page.fallback, []);
		assert.equal(page.status.textContent, '');
	});

	it('normalizes valid fragments, tries once and preserves manual opening and copying when blocked', async (t) => {
		const request = await serve(t);
		const html = await (await request('/pair')).text();
		for (const bytes of [ticketBytes(), ticketBytes(ipv4, ipv6), ticketBytes(...Array(8).fill(ipv6))]) {
			const ticket = encodeTicket(bytes);
			const written = [];
			const clipboard = { writeText: async (value) => written.push(value) };
			const page = runPage(html, '# ' + ticket.toUpperCase() + ' ', { clipboard });
			const deepLink = 'nikgob://pair?t=' + ticket;
			assert.equal(page.hashBeforeLoad, '');
			assert.deepEqual(page.attempts, [deepLink]);
			assert.equal(page.scan.hidden, true);
			assert.equal(page.open.hidden, false);
			assert.equal(page.open.href, deepLink);
			assert.equal(page.copy.hidden, false);
			assert.equal(page.copy.disabled, false);
			assert.deepEqual(written, []);
			await page.copy.click();
			assert.deepEqual(written, [ticket]);
			assert.deepEqual(page.replacements, [[null, '', '/pair']]);
			assert.deepEqual(page.fallback, []);
			assert.equal(page.status.textContent, 'Copied');
		}
	});

	it('still opens and copies the invitation when history changes are blocked', async (t) => {
		const request = await serve(t);
		const html = await (await request('/pair')).text();
		const ticket = encodeTicket(ticketBytes(ipv4));
		const page = runPage(html, '#' + ticket, { blockHistory: true });
		assert.deepEqual(page.replacements, [[null, '', '/pair']]);
		assert.deepEqual(page.attempts, ['nikgob://pair?t=' + ticket]);
		await page.copy.click();
		assert.deepEqual(page.fallback, [ticket]);
	});

	it('copies only the ticket and removes the fallback textarea when clipboard access fails', async (t) => {
		const request = await serve(t);
		const html = await (await request('/pair', { headers: { 'Accept-Language': 'ru' } })).text();
		const ticket = encodeTicket(ticketBytes());
		const clipboard = { async writeText() { throw new Error('Denied'); } };
		const page = runPage(html, '#' + ticket, { clipboard });
		await page.copy.click();
		assert.deepEqual(page.fallback, [ticket]);
		assert.equal(page.hasField(), false);
		assert.equal(page.status.textContent, 'Скопировано');
	});
});

describe('Android App Links', () => {
	const path = '/.well-known/assetlinks.json';
	const first = Array(32).fill('ab').join(':');
	const second = Array(32).fill('3f').join(':');

	it('returns 404 for absent, empty or entirely invalid fingerprints', async (t) => {
		for (const raw of ['', ' , ', 'bad,' + first.slice(3) + ',' + first + ':00,' + first.replaceAll(':', '')]) {
			const request = await serve(t, raw);
			const res = await request(path);
			assert.equal(res.status, 404);
			assert.equal(res.headers.get('cache-control'), 'no-store');
			await res.text();
		}
	});

	it('publishes only distinct, normalized SHA-256 fingerprints for dev.nikgob.music', async (t) => {
		const request = await serve(t, ` ${first}, invalid, ${second}, ${first.toUpperCase()}, ${first.slice(3)}:GG`);
		const res = await request(path);
		assert.equal(res.status, 200);
		assert.equal(res.headers.get('content-type'), 'application/json; charset=utf-8');
		assert.equal(res.headers.get('cache-control'), 'public, max-age=3600');
		assert.deepEqual(await res.json(), [{
			relation: ['delegate_permission/common.handle_all_urls'],
			target: {
				namespace: 'android_app',
				package_name: 'dev.nikgob.music',
				sha256_cert_fingerprints: [first.toUpperCase(), second.toUpperCase()]
			}
		}]);
	});
});
