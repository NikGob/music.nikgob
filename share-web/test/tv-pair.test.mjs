import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { describe, it } from 'node:test';
import { runInNewContext } from 'node:vm';
import ts from 'typescript';
import { isAndroidUserAgent } from '../src/lib/mesh-pair.ts';
import {
	ANDROID_TV_PAIR_FALLBACK_URL,
	ANDROID_TV_PAIR_PACKAGE,
	buildAndroidTvPairIntent,
	buildTvPairDeepLink,
	formatTvCode,
	normalizeTvCode,
	resolveTvPair,
	shouldScrubTvUrl
} from '../src/lib/tv-pair.ts';

describe('TV pairing URLs', () => {
	it('scrubs any fragment or code parameter, including empty values', () => {
		const base = 'https://example.test/tv';
		for (const suffix of ['#', '#other', '#code=', '#482917', '?code', '?code=', '?code=bad', '?code=482917']) {
			assert.equal(shouldScrubTvUrl(new URL(base + suffix)), true, suffix);
		}
		assert.equal(shouldScrubTvUrl(new URL(base)), false);
		assert.equal(shouldScrubTvUrl(new URL(base + '?other=%23')), false);
	});

	it('uses the Android query before either fragment format', () => {
		for (const hash of ['#code=482917', '#482917']) {
			assert.deepEqual(resolveTvPair(new URLSearchParams('?code=000-042'), hash), {
				code: '000042',
				formattedCode: '000 042',
				deepLink: 'nikgob://tv-pair?code=000042',
				hasRawCode: true
			});
			assert.deepEqual(resolveTvPair(new URLSearchParams(), hash), {
				code: '482917',
				formattedCode: '482 917',
				deepLink: 'nikgob://tv-pair?code=482917',
				hasRawCode: true
			});
		}
	});

	it('distinguishes missing input from empty or invalid codes', () => {
		const missing = { code: null, formattedCode: null, deepLink: 'nikgob://tv-pair', hasRawCode: false };
		assert.deepEqual(resolveTvPair(new URLSearchParams('?other=1')), missing);
		const invalid = { ...missing, hasRawCode: true };
		for (const query of ['?code', '?code=', '?code=bad']) {
			assert.deepEqual(resolveTvPair(new URLSearchParams(query), '#482917'), invalid);
		}
		for (const hash of ['#code=', '#code=bad', '#123', '#other']) {
			assert.deepEqual(resolveTvPair(new URLSearchParams(), hash), invalid);
		}
	});
});

describe('TV pairing deep-link helpers', () => {
	it('normalizes 6-digit codes with spaces or dashes and rejects malformed values', () => {
		assert.equal(normalizeTvCode('482917'), '482917');
		assert.equal(normalizeTvCode(' 482 917 '), '482917');
		assert.equal(normalizeTvCode('482-917'), '482917');
		assert.equal(normalizeTvCode('000 042'), '000042');
		assert.equal(normalizeTvCode('12345'), null);
		assert.equal(normalizeTvCode('1234567'), null);
		assert.equal(normalizeTvCode('48291a'), null);
		assert.equal(normalizeTvCode(''), null);
		assert.equal(normalizeTvCode(null), null);
		assert.equal(normalizeTvCode(undefined), null);
	});

	it('formats valid 6-digit codes with a clean space separator', () => {
		assert.equal(formatTvCode('482917'), '482 917');
		assert.equal(formatTvCode('482-917'), '482 917');
		assert.equal(formatTvCode('001234'), '001 234');
		assert.equal(formatTvCode('bad'), '');
	});

	it('builds nikgob://tv-pair deep links with or without a valid code', () => {
		assert.equal(buildTvPairDeepLink('482 917'), 'nikgob://tv-pair?code=482917');
		assert.equal(buildTvPairDeepLink('482-917'), 'nikgob://tv-pair?code=482917');
		assert.equal(buildTvPairDeepLink(null), 'nikgob://tv-pair');
		assert.equal(buildTvPairDeepLink('invalid'), 'nikgob://tv-pair');
	});

	it('builds package-pinned Android intent:// URIs with code-free fallback URLs', () => {
		const encodedDefault = encodeURIComponent(ANDROID_TV_PAIR_FALLBACK_URL);
		assert.equal(
			buildAndroidTvPairIntent('482 917'),
			`intent://tv-pair?code=482917#Intent;scheme=nikgob;package=${ANDROID_TV_PAIR_PACKAGE};S.browser_fallback_url=${encodedDefault};end`
		);
		assert.equal(
			buildAndroidTvPairIntent(null),
			`intent://tv-pair#Intent;scheme=nikgob;package=${ANDROID_TV_PAIR_PACKAGE};S.browser_fallback_url=${encodedDefault};end`
		);
		const customFallback = 'https://music.nikgob.com/download';
		assert.equal(
			buildAndroidTvPairIntent('482917', customFallback),
			`intent://tv-pair?code=482917#Intent;scheme=nikgob;package=dev.nikgob.music;S.browser_fallback_url=${encodeURIComponent(customFallback)};end`
		);
		// Non-http(s) fallbacks fall back safely to the default releases URL.
		assert.equal(
			buildAndroidTvPairIntent('482917', 'javascript:alert(1)'),
			`intent://tv-pair?code=482917#Intent;scheme=nikgob;package=${ANDROID_TV_PAIR_PACKAGE};S.browser_fallback_url=${encodedDefault};end`
		);
	});
});

describe('/tv page Android package-pinning and launch timer behavior', () => {
	const page = readFileSync(new URL('../src/routes/tv/+page.svelte', import.meta.url), 'utf8');
	const mountCode = ts.transpile(page.slice(page.indexOf('onMount('), page.indexOf('</script>')), {
		target: ts.ScriptTarget.ESNext
	});

	function mountTvPage(suffix, userAgent) {
		const location = new URL('https://music.nikgob.com/tv' + suffix);
		const history = {
			replaceState(_s, _t, next) {
				location.href = new URL(next, location).href;
			}
		};
		const toasts = [];
		const state = {
			URL,
			window: { location, history },
			resolveTvPair,
			shouldScrubTvUrl,
			isAndroid: isAndroidUserAgent(userAgent),
			mountedPair: null,
			launchTimer: undefined,
			copyReset: undefined,
			copyAttempt: 0,
			toasts,
			onOpen() {
				state.clearTimeout(state.launchTimer);
				toasts.push('opening');
			},
			onMount(fn) {
				state.unmount = fn();
			},
			setTimeout(fn) {
				state.launch = fn;
				return fn;
			},
			clearTimeout(fn) {
				if (fn === state.launch) delete state.launch;
			}
		};
		runInNewContext(mountCode, state, { timeout: 1000 });
		return state;
	}

	it('skips automatic nikgob:// redirect on Android and wires Android intent CTA', () => {
		const androidUa = 'Mozilla/5.0 (Linux; Android 14; Pixel 8) AppleWebKit/537.36 Chrome/130.0.0.0 Mobile Safari/537.36';
		const state = mountTvPage('#482917', androidUa);
		assert.equal(state.window.location.href, 'https://music.nikgob.com/tv');
		assert.equal(state.mountedPair.code, '482917');
		assert.equal(state.launch, undefined, 'Android must not auto-redirect via unpinned nikgob://');
		assert.match(page, /const openHref = \$derived\(isAndroid \? buildAndroidTvPairIntent\(pair\.code\) : pair\.deepLink\);/);
		assert.match(page, /href=\{openHref\}\s+onclick=\{onOpen\}/);
	});

	it('auto-redirects off Android and cancels launchTimer when CTA is clicked', () => {
		const desktopUa = 'Mozilla/5.0 (X11; Linux x86_64)';
		const state = mountTvPage('#482917', desktopUa);
		assert.equal(typeof state.launch, 'function');
		// Clicking the CTA cancels the pending auto-launch timer.
		state.onOpen();
		assert.equal(state.launch, undefined);
		assert.deepEqual(state.toasts, ['opening']);

		// Without clicking CTA, timer fires and navigates to nikgob://tv-pair?code=482917.
		const state2 = mountTvPage('#482917', desktopUa);
		state2.launch();
		assert.equal(state2.window.location.href, 'nikgob://tv-pair?code=482917');
		assert.deepEqual(state2.toasts, ['opening']);
	});
});
