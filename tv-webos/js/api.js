(function (root) {
  'use strict';
  const enc = encodeURIComponent;
  const kinds = ['track', 'album', 'artist', 'playlist'];
  const PAIR_API_BASE = 'https://music-api.nikgob.com';
  const PAIR_WEB_BASE = 'https://music.nikgob.com/tv';
  class ApiError extends Error {
    constructor(code, status = 0, message = code) {
      super(message);
      this.code = code;
      this.status = status;
    }
  }

  function origin(input) {
    const raw = input.trim();
    if (!raw || /[\\?#@\s]/.test(raw)) throw new ApiError('address');
    let url;
    try {
      url = new URL(/:\/\//.test(raw) ? raw : 'http://' + raw);
    } catch (_) { throw new ApiError('address'); }
    if (!/^https?:$/.test(url.protocol) || url.pathname !== '/') throw new ApiError('address');
    if (!/:\d+\/?$/.test(raw)) url.port = '47210';
    return url.origin;
  }

  function stateOf(data) {
    const s = data && (data.state || data);
    if (!s || !['playing', 'paused', 'stopped', 'buffering'].includes(s.status) ||
        !Number.isFinite(s.position_ms) || !Number.isFinite(s.rate)) throw new ApiError('invalid');
    return s;
  }

  function list(value) {
    if (!Array.isArray(value)) throw new ApiError('invalid');
    return value;
  }

  class Api {
    constructor(host, secret, request = fetch) {
      this.base = origin(host);
      this.token = secret.trim();
      if (!this.token || /\s/.test(this.token)) throw new ApiError('unauthorized');
      this.request = (url, options) => request(url, options);
      this.rights = [];
    }

    async json(path, body, method, controller = new AbortController()) {
      const headers = { Authorization: 'Bearer ' + this.token };
      const options = { headers, signal: controller.signal, credentials: 'omit',
        redirect: 'error', cache: 'no-store', referrerPolicy: 'same-origin' };
      if (body !== undefined) {
        headers['Content-Type'] = 'application/json';
        options.method = method || 'POST';
        options.body = JSON.stringify(body);
      } else if (method) options.method = method;
      const timer = setTimeout(() => controller.abort(), 9000);
      try {
        const response = await this.request(this.base + '/v1/' + path, options);
        const data = await response.json().catch(() => null);
        if (!response.ok) throw new ApiError(data && data.error || 'http', response.status, data && data.message);
        if (!data) throw new ApiError('invalid');
        return data;
      } catch (e) {
        if (e instanceof ApiError) throw e;
        throw new ApiError(controller.signal.aborted ? 'timeout' : 'network');
      } finally { clearTimeout(timer); }
    }

    async connect(remote, controller) {
      this.rights = [];
      const info = await this.json('token', undefined, 'GET', controller);
      if (info.actor !== 'guest' || !Array.isArray(info.rights) || info.rights.includes('library'))
        throw new ApiError('guestOnly');
      if (!info.rights.includes('read') || !info.rights.includes(remote ? 'player' : 'media'))
        throw new ApiError(remote ? 'needPlayer' : 'needMedia');
      const state = stateOf(await this.json('state', undefined, 'GET', controller));
      this.rights = info.rights;
      return state;
    }

    tokenUrl(path) {
      return this.base + '/v1/' + path + '?token=' + enc(this.token);
    }
    audio(id) {
      if (!this.rights.includes('media')) throw new ApiError('needMedia');
      return this.tokenUrl('media/tracks/' + enc(id) + '/audio');
    }
    cover(item) {
      // Only accept relative album paths. A service cover may redirect.
      const m = /^\/v1\/media\/albums\/([a-zA-Z0-9_-]+)\/cover$/.exec(item.cover);
      return m && this.rights.includes('media') ? this.tokenUrl('media/albums/' + m[1] + '/cover') : '';
    }
    playlists() { return this.json('playlists').then(list); }
    async browse(kind, offset = 0, limit = 6, localOnly = false) {
      if (!kinds.includes(kind) || !Number.isSafeInteger(offset) || offset < 0 ||
          !Number.isSafeInteger(limit) || limit < 1) throw new ApiError('bad_request');
      if (kind === 'playlist') {
        const all = await this.playlists();
        return { items: all.slice(offset, offset + limit), more: offset + limit < all.length, total: all.length };
      }
      const key = kind + 's';
      const data = await this.json(key + '?offset=' + offset + '&limit=' + limit +
        (localOnly ? '&local_only=1' : '') + '&sort=' + (kind === 'artist' ? 'name' : 'added'));
      const items = list(data[key]);
      if (!Number.isSafeInteger(data.total) || data.total < 0) throw new ApiError('invalid');
      return { items, more: items.length > 0 && offset + items.length < data.total, total: data.total };
    }
    track(id) { return this.json('tracks/' + enc(id)); }
    lyrics(id) { return this.json('tracks/' + enc(id) + '/lyrics'); }
    queue() { return this.json('queue'); }
    async playEntry(entry) {
      if (!this.rights.includes('queue')) throw new ApiError('needPlayer');
      if (!Number.isSafeInteger(entry) || entry < 0) throw new ApiError('invalid');
      return stateOf(await this.json('queue/' + entry + '/play', {}));
    }

    async search(query, kind, offset = 0, limit = 6) {
      if (!query.trim() || !kinds.includes(kind) || offset < 0 || offset >= 250)
        throw new ApiError('bad_request');
      limit = Math.min(limit, 50, 250 - offset);
      const data = await this.json('search?q=' + enc(query.trim()) + '&kind=' + kind +
        '&offset=' + offset + '&limit=' + limit);
      const items = list(data[kind + 's']);
      const end = offset + items.length;
      return { items, more: end < 250 && items.length === limit && (kind !== 'track' || end < data.track_total) };
    }

    async detail(kind, id, offset = 0, limit = 6) {
      if (!['album', 'artist', 'playlist'].includes(kind)) throw new ApiError('bad_request');
      const path = kind + 's/' + enc(id);
      const d = await this.json(kind === 'album' ? path : path + '?offset=' + offset + '&limit=' + limit);
      const tracks = list(d.tracks);
      const total = kind === 'playlist' ? d.playlist.track_count : kind === 'artist' ? d.tracks_total : tracks.length;
      const items = kind === 'album' ? tracks.slice(offset, offset + limit) : tracks;
      return { items, more: offset + items.length < total, total };
    }

    async volume(body) {
      if (!this.rights.includes('volume')) throw new ApiError('needVolume');
      return stateOf(await this.json('player/volume', body, 'PUT'));
    }
    async mode(body) {
      if (!this.rights.includes('player')) throw new ApiError('needPlayer');
      return stateOf(await this.json('player/mode', body, 'PUT'));
    }
    async command(action, body = {}) {
      if (!this.rights.includes('player')) throw new ApiError('needPlayer');
      if (!['play', 'resume', 'pause', 'toggle', 'seek', 'previous', 'next'].includes(action))
        throw new ApiError('bad_request');
      if (action === 'play' && !kinds.includes(body.kind)) throw new ApiError('bad_request');
      return stateOf(await this.json('player/' + action, body));
    }

    subscribe(onState, onOffline) {
      let source, timer, closed = false, delay = 1000;
      const retry = () => {
        source.close();
        if (closed) return;
        onOffline();
        timer = setTimeout(open, delay);
        delay = Math.min(30000, delay * 2);
      };
      const open = () => {
        if (closed) return;
        source = new EventSource(this.tokenUrl('events'));
        source.addEventListener('state', e => {
          if (closed) return;
          let state;
          try { state = stateOf(JSON.parse(e.data)); } catch (_) { return; }
          delay = 1000;
          onState(state);
        });
        source.onerror = retry;
      };
      open();
      return () => { closed = true; clearTimeout(timer); source.close(); };
    }
  }
  async function pairJson(url, body, request = fetch, controller = new AbortController()) {
    const options = {
      method: body !== undefined ? 'POST' : 'GET',
      signal: controller.signal,
      credentials: 'omit',
      cache: 'no-store',
      referrerPolicy: 'no-referrer'
    };
    if (body !== undefined) {
      options.headers = { 'Content-Type': 'application/json' };
      options.body = JSON.stringify(body);
    }
    const timer = setTimeout(() => controller.abort(), 9000);
    try {
      const response = await request(url, options);
      const data = await response.json().catch(() => null);
      return { status: response.status, ok: response.ok, data };
    } catch (_) {
      throw new ApiError(controller.signal.aborted ? 'timeout' : 'network');
    } finally { clearTimeout(timer); }
  }

  async function startPairing(device = 'LG webOS TV', request = fetch, controller, base = PAIR_API_BASE) {
    const { ok, status, data } = await pairJson(base + '/api/tv-pair/start', { device }, request, controller);
    if (!ok) throw new ApiError(status === 429 ? 'rate_limited' : 'network', status, data && data.error);
    if (!data || !/^\d{6}$/.test(String(data.code || '')) || !data.pair_id || !data.poll_secret)
      throw new ApiError('invalid', status);
    return {
      code: String(data.code),
      pair_id: String(data.pair_id),
      poll_secret: String(data.poll_secret),
      expires_in: Number.isFinite(data.expires_in) ? data.expires_in : 300
    };
  }

  async function pollPairing(pairId, pollSecret, request = fetch, controller, base = PAIR_API_BASE) {
    const url = base + '/api/tv-pair/poll?id=' + enc(pairId) + '&secret=' + enc(pollSecret);
    const { ok, status, data } = await pairJson(url, undefined, request, controller);
    if (status === 404) return { status: 'expired' };
    if (!ok) throw new ApiError(status === 429 ? 'rate_limited' : 'network', status, data && data.error);
    if (!data || !data.status) throw new ApiError('invalid', status);
    return data;
  }

  function pairUrl(code) {
    return PAIR_WEB_BASE + '?code=' + enc(String(code).replace(/[\s-]+/g, ''));
  }

  function formatCode(code) {
    const clean = String(code || '').replace(/[\s-]+/g, '');
    return clean.length === 6 ? clean.slice(0, 3) + ' ' + clean.slice(3) : clean;
  }

  const api = { Api, ApiError, stateOf, origin, PAIR_API_BASE, PAIR_WEB_BASE, startPairing, pollPairing, pairUrl, formatCode };
  if (typeof module !== 'undefined') module.exports = api;
  else root.TVApi = api;
})(globalThis);
