import assert from 'node:assert/strict';
import { describe, it } from 'node:test';
import {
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
});
