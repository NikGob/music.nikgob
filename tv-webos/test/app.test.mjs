import test from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { runInNewContext } from 'node:vm';
import { setImmediate } from 'node:timers/promises';
import api from '../js/api.js';

const source = readFileSync(new URL('../js/app.js', import.meta.url), 'utf8');

async function app(remote = false, { hosts = [{ host: 'https://pc' }], connectPool } = {}) {
  const handlers = {}, calls = [];
  let player, saved;
  const track = { id: 'song', title: 'Song', local: !remote };
  const client = {
    base: hosts[0].host,
    rights: ['queue'], cover: () => '',
    browse: async () => ({ items: [track] }),
    lyrics: async () => ({ plain: 'line' }),
    queue: async () => ({ prev: [], current: { entry: 42, track }, next: [] }),
    playEntry: async entry => calls.push(entry)
  };
  class Player {
    constructor(client, remote, change, error, makeAudio, onFailover) {
      player = this;
      this.api = client;
      this.onFailover = onFailover;
    }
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
  const linked = { client, active: hosts[0], hosts, localDaemon: remote };
  runInNewContext(source, {
    document, window: { addEventListener() {} }, innerWidth: 1920, innerHeight: 1080,
    setInterval() {}, setTimeout() {}, clearTimeout() {}, AbortController, fetch() {},
    translate: key => key, TVPlayer: { Player },
    localStorage: {
      getItem: () => JSON.stringify({ pool: { token: 'test', hosts } }),
      setItem(key, value) { saved = JSON.parse(value); }
    },
    TVApi: { connectLocalDaemon: async () => linked, connectPool, mergeHostList: api.mergeHostList }
  });
  await setImmediate();
  const click = cmd => handlers.click({ target: { closest: () => ({ dataset: { do: cmd } }) } });
  return { click, handlers, calls, drawer, client, track, player, savedPool: () => saved.pool };
}

test('stream failover skips failed hosts and only stores a current selection', async () => {
  const hosts = ['https://one', 'https://two', 'https://three'].map(host => ({ host }));
  const probes = [];
  const connectPool = async candidates => {
    probes.push(Array.from(candidates, h => h.host));
    const active = candidates[0];
    return { client: { base: active.host }, active, hosts: candidates };
  };
  const { player, client, savedPool } = await app(false, { hosts, connectPool });
  const failed = new Set([hosts[0].host, hosts[1].host]);
  let current = true;
  const pending = player.onFailover(failed, () => current);
  current = false;
  assert.equal(await pending, false);
  assert.equal(player.api, client);
  assert.equal(savedPool().active, hosts[0].host);

  assert.equal(await player.onFailover(failed, () => true), true);
  assert.deepEqual(probes, [[hosts[2].host], [hosts[2].host]]);
  assert.equal(player.api.base, hosts[2].host);
  assert.equal(savedPool().active, hosts[2].host);
  assert.equal(savedPool().hosts.length, hosts.length);
});

test('loadingError cancels stale host failover after navigating away', async () => {
  const hosts = ['https://one', 'https://two'].map(host => ({ host }));
  let finishProbe;
  const connectPool = candidates => new Promise(resolve => {
    finishProbe = () => resolve({ client: { base: candidates[0].host, browse: async () => ({ items: [] }) }, active: candidates[0], hosts: candidates });
  });
  const { click, client, player, savedPool } = await app(false, { hosts, connectPool });
  client.browse = async () => { throw { code: 'network' }; };
  click('kind-track');
  await setImmediate();
  assert.equal(typeof finishProbe, 'function');
  click('library');
  finishProbe();
  await setImmediate();
  assert.equal(player.api, client);
  assert.equal(savedPool().active, hosts[0].host);
});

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
