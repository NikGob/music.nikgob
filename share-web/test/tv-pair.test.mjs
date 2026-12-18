import assert from 'node:assert/strict';
import { describe, it } from 'node:test';
import { buildTvPairDeepLink, formatTvCode, normalizeTvCode } from '../src/lib/tv-pair.ts';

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
