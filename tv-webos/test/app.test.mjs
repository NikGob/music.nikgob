import test from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { runInNewContext } from 'node:vm';
import { setImmediate } from 'node:timers/promises';

const source = readFileSync(new URL('../js/app.js', import.meta.url), 'utf8');

async function app(remote = false) {
  const handlers = {}, calls = [];
  const track = { id: 'song', title: 'Song', local: !remote };
  const client = {
    rights: ['queue'], cover: () => '',
    browse: async () => ({ items: [track] }),
    lyrics: async () => ({ plain: 'line' }),
    queue: async () => ({ prev: [], current: { entry: 42, track }, next: [] }),
    playEntry: async entry => calls.push(entry)
  };
  class Player {
    tracks = [track];
    index = 0;
    follow() {}
    receive() {}
    select(i) { calls.push(i); }
    start(items, i) { calls.push(items[i].id); this.current = items[i]; }
    send(cmd, body) { calls.push([cmd, body.kind, body.id]); return false; }
  }
  const node = {
    style: { setProperty() {} }, classList: { remove() {}, toggle() {} },
    contains: () => true, querySelectorAll: () => [], querySelector: () => ({}), setAttribute() {}
  };
  const drawer = { ...node };
  const document = {
    documentElement: {},
    addEventListener(type, fn) { handlers[type] = fn; },
    querySelector(sel) {
      if (sel === 'aside') return drawer;
      if (sel === '#lyrics' || sel === '.preview') return null;
      return node;
    }
  };
  const active = { host: 'pc' };
  const linked = { client, active, localDaemon: remote };
  runInNewContext(source, {
    document, window: { addEventListener() {} }, innerWidth: 1920, innerHeight: 1080,
    setInterval() {}, setTimeout() {}, clearTimeout() {}, AbortController, fetch() {},
    translate: key => key, TVPlayer: { Player },
    localStorage: {
      getItem: () => JSON.stringify({ pool: { token: 'test', hosts: [active] } }), setItem() {}
    },
    TVApi: { connectLocalDaemon: async () => linked }
  });
  await setImmediate();
  const click = cmd => handlers.click({ target: { closest: () => ({ dataset: { do: cmd } }) } });
  return { click, handlers, calls, drawer, client, track };
}

function stale(click, key) {
  for (const suffix of ['-1', '', '0-1', '0.5', '1']) click(key + '-' + suffix);
}

test('stale picks and rows are ignored, including during page loading', async () => {
  const { click, calls, handlers } = await app();
  click('kind-track');
  await setImmediate();
  stale(click, 'pick');
  click('library');
  click('row-0');
  await setImmediate();
  handlers.focusin({ target: { dataset: { do: 'row-0' } } });
  stale(click, 'row');
  assert.deepEqual(calls, []);
  click('row-0');
  assert.deepEqual(calls, ['song']);
});

test('invalid queue commands leave local and remote selection intact', async () => {
  for (const remote of [false, true]) {
    const { click, calls, drawer, client } = await app(remote);
    click('queue');
    await setImmediate();
    stale(click, 'queue');
    assert.deepEqual(calls, []);
    assert.equal(drawer.hidden, false);
    click('queue-0');
    assert.deepEqual(calls, [remote ? 42 : 0]);
    if (remote) {
      client.rights = [];
      click('queue');
      await setImmediate();
      click('queue-0');
      assert.deepEqual(calls[1], ['play', 'track', 'song']);
    }
  }
});

test('remote picks play without a local file', async () => {
  const { click, calls, track } = await app(true);
  click('kind-track');
  await setImmediate();
  stale(click, 'pick');
  delete track.id;
  click('pick-0');
  assert.deepEqual(calls, []);
  track.id = 0;
  click('pick-0');
  assert.deepEqual(calls, [['play', 'track', 0]]);
});

test('missing event targets and lyrics container are harmless', async () => {
  const { click, handlers, calls } = await app();
  for (const event of ['error', 'focusin', 'focusout', 'input', 'click']) handlers[event]({});
  click('kind-track');
  await setImmediate();
  click('pick-0');
  await setImmediate();
  click('fullscreen');
  assert.deepEqual(calls, ['song']);
});
