import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { describe, it } from 'node:test';
import {
	buildAssetLinksResponse,
	parseAndroidSha256Fingerprints
} from '../src/lib/server/assetlinks.ts';

const first = Array(32).fill('AB').join(':');
const second = Array.from({ length: 32 }, (_, i) => i.toString(16).padStart(2, '0')).join(':');
const mixed = `  ${first.replaceAll('A', 'a')}, bad, ${second}, ${first}, ${second.toUpperCase()},,`;

describe('Android App Links', () => {
	it('rejects missing and malformed fingerprints with a non-cacheable JSON 404', async () => {
		for (const raw of [
			undefined, null, '', ' \n\t', ',,', first.slice(3), first + ':00',
			'XZ' + first.slice(2), first.replaceAll(':', ''), 'invalid, ab:cd, '
		]) {
			assert.deepEqual(parseAndroidSha256Fingerprints(raw), []);
			const response = buildAssetLinksResponse(raw);
			assert.equal(response.status, 404);
			assert.equal(response.headers.get('Content-Type'), 'application/json; charset=utf-8');
			assert.equal(response.headers.get('Cache-Control'), 'no-store');
			assert.deepEqual(await response.json(), { error: 'Not found' });
		}
	});

	it('publishes valid fingerprints once in their original order with a one-hour cache', async () => {
		const expected = [first, second.toUpperCase()];
		assert.deepEqual(parseAndroidSha256Fingerprints(mixed), expected);
		const response = buildAssetLinksResponse(mixed);
		assert.equal(response.status, 200);
		assert.equal(response.headers.get('Content-Type'), 'application/json; charset=utf-8');
		assert.equal(response.headers.get('Cache-Control'), 'public, max-age=3600');
		assert.deepEqual(await response.json(), [
			{
				relation: ['delegate_permission/common.handle_all_urls'],
				target: {
					namespace: 'android_app',
					package_name: 'dev.nikgob.music',
					sha256_cert_fingerprints: expected
				}
			}
		]);
	});

	it('wires GET to the private Android fingerprint setting and its process fallback', () => {
		const route = readFileSync(
			new URL('../src/routes/.well-known/assetlinks.json/+server.ts', import.meta.url), 'utf8'
		);
		assert.match(route, /import\s*\{\s*env\s*\}\s*from\s*['"]\$env\/dynamic\/private['"]/);
		assert.match(route, /export const GET:\s*RequestHandler/);
		assert.match(route, /buildAssetLinksResponse\(\s*env\.ANDROID_APP_SHA256\s*\?\?\s*process\.env\.ANDROID_APP_SHA256\s*\)/);
	});
});
