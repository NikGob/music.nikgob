import test from 'node:test';
import assert from 'node:assert/strict';
import { parseClientIp, extractClientIp } from '../src/lib/server/client-ip.ts';

test('strict client IP parsing', () => {
  assert.equal(parseClientIp('192.0.2.1'), '192.0.2.1');
  assert.equal(parseClientIp('::ffff:192.0.2.1'), '192.0.2.1');
  assert.equal(parseClientIp('[2001:db8::1]:443'), '2001:db8::1');
  assert.equal(parseClientIp(' 192.0.2.1'), null);
  assert.equal(parseClientIp('not-an-ip'), null);
});

test('CF-Connecting-IP and X-Forwarded-For are ignored unless explicitly enabled', () => {
  const req = new Request('https://music.nikgob.com', {
    headers: {
      'cf-connecting-ip': '198.51.100.99',
      'x-forwarded-for': '1.2.3.4, 203.0.113.5'
    }
  });
  const event = { request: req, getClientAddress: () => '192.0.2.10' };
  assert.equal(extractClientIp(event, {}), '192.0.2.10');
  assert.equal(extractClientIp(event, { TRUST_CLOUDFLARE: '0', TRUST_PROXY_HOPS: '0' }), '192.0.2.10');
  assert.equal(extractClientIp(event, { TRUST_CLOUDFLARE: '1' }), '198.51.100.99');
});

test('X-Forwarded-For is selected right-to-left only when configured and falls back on short/invalid chains', () => {
  const makeEvent = (xff, fallback = '127.0.0.1') => ({
    request: new Request('https://music.nikgob.com', { headers: { 'x-forwarded-for': xff } }),
    getClientAddress: () => fallback
  });
  assert.equal(extractClientIp(makeEvent('1.2.3.4, 198.51.100.7'), { TRUST_PROXY_HOPS: '1' }), '198.51.100.7');
  assert.equal(extractClientIp(makeEvent('1.2.3.4, 198.51.100.7, 10.0.0.5'), { TRUST_PROXY_HOPS: '2' }), '198.51.100.7');
  assert.equal(extractClientIp(makeEvent('1.2.3.4', '192.0.2.5'), { TRUST_PROXY_HOPS: '2' }), '192.0.2.5');
  assert.equal(extractClientIp(makeEvent('1.2.3.4, garbage', '192.0.2.5'), { TRUST_PROXY_HOPS: '1' }), '192.0.2.5');
});
