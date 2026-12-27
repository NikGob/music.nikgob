(function (root) {
  'use strict';
  const enc = encodeURIComponent;
  const kinds = ['track', 'album', 'artist', 'playlist'];
  const PAIR_API_BASE = 'https://music-api.nikgob.com';
  const PAIR_WEB_BASE = 'https://music.nikgob.com/tv';
  const LOCAL_DAEMON = 'http://127.0.0.1:47210';

  function isLocalHost(input) {
    try {
      const h = new URL(origin(input)).hostname;
      return h === '127.0.0.1' || h === 'localhost' || h === '[::1]';
    } catch (_) { return false; }
  }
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
    if (!/:\/\//.test(raw) && !/:\d+\/?$/.test(raw)) url.port = '47210';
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
      this.hosts = [];
      this.coverBases = [];
    }

    async json(path, body, method, controller = new AbortController(), timeoutMs = 9000) {
      const headers = { Authorization: 'Bearer ' + this.token };
      const options = { headers, signal: controller.signal, credentials: 'omit',
        redirect: 'error', cache: 'no-store', referrerPolicy: 'same-origin' };
      if (body !== undefined) {
        headers['Content-Type'] = 'application/json';
        options.method = method || 'POST';
        options.body = JSON.stringify(body);
      } else if (method) options.method = method;
      const timer = setTimeout(() => controller.abort(), timeoutMs);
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

    async connect(remote, controller, timeoutMs = 9000) {
      this.rights = [];
      this.hosts = [];
      const info = await this.json('token', undefined, 'GET', controller, timeoutMs);
      if (info.actor !== 'guest' || !Array.isArray(info.rights) || info.rights.includes('library'))
        throw new ApiError('guestOnly');
      if (!info.rights.includes('read') || !info.rights.includes(remote ? 'player' : 'media'))
        throw new ApiError(remote ? 'needPlayer' : 'needMedia');
      const state = stateOf(await this.json('state', undefined, 'GET', controller, timeoutMs));
      this.rights = info.rights;
      if (Array.isArray(info.hosts)) {
        this.hosts = info.hosts
          .filter(h => h && typeof h.host === 'string' && h.host.trim())
          .map(h => ({ host: h.host.trim(), label: String(h.label || ''), slot: String(h.slot || 'pc') }));
      }
      return state;
    }

    tokenUrl(path, base = this.base) {
      return base + '/v1/' + path + '?token=' + enc(this.token);
    }
    audio(id, compat) {
      if (!this.rights.includes('media')) throw new ApiError('needMedia');
      return this.tokenUrl('media/tracks/' + enc(id) + '/audio') + (compat ? '&compat=' + enc(compat) : '');
    }
    coverUrls(item) {
      // Only accept relative album paths. A service cover may redirect.
      const m = item && /^\/v1\/media\/albums\/([a-zA-Z0-9_-]+)\/cover$/.exec(item.cover);
      if (!m || !this.rights.includes('media')) return [];
      const rel = 'media/albums/' + m[1] + '/cover';
      const bases = [];
      for (const b of (this.coverBases || []).concat([this.base])) {
        if (b && !bases.includes(b)) bases.push(b);
      }
      return bases.map(b => this.tokenUrl(rel, b));
    }
    cover(item) {
      return this.coverUrls(item)[0] || '';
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
  function utf8(value) {
    if (typeof TextEncoder !== 'undefined') return new TextEncoder().encode(value);
    const encoded = unescape(encodeURIComponent(value));
    const out = new Uint8Array(encoded.length);
    for (let i = 0; i < encoded.length; i++) out[i] = encoded.charCodeAt(i);
    return out;
  }
  function sha256Digest(bytes) {
    const K = [0x428a2f98,0x71374491,0xb5c0fbcf,0xe9b5dba5,0x3956c25b,0x59f111f1,0x923f82a4,0xab1c5ed5,0xd807aa98,0x12835b01,0x243185be,0x550c7dc3,0x72be5d74,0x80deb1fe,0x9bdc06a7,0xc19bf174,0xe49b69c1,0xefbe4786,0x0fc19dc6,0x240ca1cc,0x2de92c6f,0x4a7484aa,0x5cb0a9dc,0x76f988da,0x983e5152,0xa831c66d,0xb00327c8,0xbf597fc7,0xc6e00bf3,0xd5a79147,0x06ca6351,0x14292967,0x27b70a85,0x2e1b2138,0x4d2c6dfc,0x53380d13,0x650a7354,0x766a0abb,0x81c2c92e,0x92722c85,0xa2bfe8a1,0xa81a664b,0xc24b8b70,0xc76c51a3,0xd192e819,0xd6990624,0xf40e3585,0x106aa070,0x19a4c116,0x1e376c08,0x2748774c,0x34b0bcb5,0x391c0cb3,0x4ed8aa4a,0x5b9cca4f,0x682e6ff3,0x748f82ee,0x78a5636f,0x84c87814,0x8cc70208,0x90befffa,0xa4506ceb,0xbef9a3f7,0xc67178f2];
    const bitLen = bytes.length * 8, n = (((bytes.length + 9) + 63) >> 6) << 6;
    const data = new Uint8Array(n); data.set(bytes); data[bytes.length] = 0x80;
    for (let i = 0; i < 8; i++) data[n - 1 - i] = (bitLen / Math.pow(2, i * 8)) & 255;
    let h0=0x6a09e667,h1=0xbb67ae85,h2=0x3c6ef372,h3=0xa54ff53a,h4=0x510e527f,h5=0x9b05688c,h6=0x1f83d9ab,h7=0x5be0cd19;
    const w = new Uint32Array(64), rotr = (x,n) => (x >>> n) | (x << (32-n));
    for (let off=0; off<n; off+=64) {
      for (let i=0;i<16;i++) { const j=off+i*4; w[i]=((data[j]<<24)|(data[j+1]<<16)|(data[j+2]<<8)|data[j+3])>>>0; }
      for (let i=16;i<64;i++) { const s0=(rotr(w[i-15],7)^rotr(w[i-15],18)^(w[i-15]>>>3))>>>0; const s1=(rotr(w[i-2],17)^rotr(w[i-2],19)^(w[i-2]>>>10))>>>0; w[i]=(w[i-16]+s0+w[i-7]+s1)>>>0; }
      let a=h0,b=h1,c=h2,d=h3,e=h4,f=h5,g=h6,h=h7;
      for (let i=0;i<64;i++) { const S1=(rotr(e,6)^rotr(e,11)^rotr(e,25))>>>0; const ch=((e&f)^((~e)&g))>>>0; const t1=(h+S1+ch+K[i]+w[i])>>>0; const S0=(rotr(a,2)^rotr(a,13)^rotr(a,22))>>>0; const maj=((a&b)^(a&c)^(b&c))>>>0; const t2=(S0+maj)>>>0; h=g;g=f;f=e;e=(d+t1)>>>0;d=c;c=b;b=a;a=(t1+t2)>>>0; }
      h0=(h0+a)>>>0;h1=(h1+b)>>>0;h2=(h2+c)>>>0;h3=(h3+d)>>>0;h4=(h4+e)>>>0;h5=(h5+f)>>>0;h6=(h6+g)>>>0;h7=(h7+h)>>>0;
    }
    return [h0,h1,h2,h3,h4,h5,h6,h7].map(x => x.toString(16).padStart(8,'0')).join('');
  }
  function sha256(value) { return sha256Digest(utf8(value)); }
  function leadingZeroBits(hex) {
    let count = 0;
    for (let i=0;i<hex.length;i+=2) { const b=parseInt(hex.slice(i,i+2),16); if (!b) { count += 8; continue; } count += Math.clz32(b)-24; break; }
    return count;
  }
  function solvePow(rawBody, bits = 16, timestampSec = Math.floor(Date.now() / 1000)) {
    const bodyHash = sha256(rawBody);
    for (let nonce=0;;nonce++) { const n=nonce.toString(36); const digest=sha256('nikgob-pow:v1:'+timestampSec+':'+bits+':'+bodyHash+':'+n); if (leadingZeroBits(digest) >= bits) return 'v1:'+timestampSec+':'+bits+':'+n; }
  }
  async function pairJson(url, body, request = fetch, controller = new AbortController(), rawBody, extraHeaders) {
    const options = {
      method: body !== undefined ? 'POST' : 'GET',
      signal: controller.signal,
      credentials: 'omit',
      cache: 'no-store',
      referrerPolicy: 'no-referrer'
    };
    if (body !== undefined) {
      options.headers = { 'Content-Type': 'application/json', ...(extraHeaders || {}) };
      options.body = rawBody === undefined ? JSON.stringify(body) : rawBody;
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
    const rawBody = JSON.stringify({ device });
    let attemptedBits = 16;
    let result = await pairJson(base + '/api/tv-pair/start', { device }, request, controller, rawBody, { 'X-Share-PoW': solvePow(rawBody, attemptedBits) });
    if (!result.ok && result.status === 403 && result.data && Number.isInteger(result.data.pow_bits) && result.data.pow_bits >= 1 && result.data.pow_bits <= 20 && result.data.pow_bits > attemptedBits) {
      attemptedBits = result.data.pow_bits;
      result = await pairJson(base + '/api/tv-pair/start', { device }, request, controller, rawBody, { 'X-Share-PoW': solvePow(rawBody, attemptedBits) });
    }
    const { ok, status, data } = result;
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
    const { ok, status, data } = await pairJson(base + '/api/tv-pair/poll', { pair_id: pairId, poll_secret: pollSecret }, request, controller);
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

  function mergeHostList(primary, extra) {
    const out = [];
    const seen = new Set();
    for (const list of [primary || [], extra || []]) {
      for (const item of list) {
        if (!item || !item.host) continue;
        let norm;
        try { norm = origin(item.host); } catch (_) { continue; }
        if (seen.has(norm)) continue;
        seen.add(norm);
        out.push({
          host: norm,
          label: String(item.label || ''),
          slot: ['tv', 'pc', 'pi', 'phone'].includes(item.slot) ? item.slot : 'pc'
        });
      }
    }
    return out;
  }

  async function connectPool(hosts, token, request = fetch, outerController, perHostTimeoutMs = 3500) {
    const list = mergeHostList(hosts);
    if (!list.length) throw new ApiError('address');
    let lastErr = new ApiError('timeout');
    let lastHost = list[0].host;
    for (const entry of list) {
      if (outerController && outerController.signal.aborted) throw new ApiError('timeout');
      const ctrl = new AbortController();
      const onOuterAbort = () => ctrl.abort();
      if (outerController) outerController.signal.addEventListener('abort', onOuterAbort, { once: true });
      try {
        const client = new Api(entry.host, token, request);
        const state = await client.connect(false, ctrl, perHostTimeoutMs);
        const merged = mergeHostList(client.hosts, list);
        const active = merged.find(h => h.host === client.base) || entry;
        return { client, state, active, hosts: merged };
      } catch (e) {
        lastErr = e;
        lastHost = entry.host;
        if (e instanceof ApiError && ['guestOnly', 'needMedia', 'needPlayer'].includes(e.code)) {
          e.host = entry.host;
          throw e;
        }
      } finally {
        if (outerController) outerController.signal.removeEventListener('abort', onOuterAbort);
      }
    }
    lastErr.host = lastHost;
    throw lastErr;
  }

  async function connectLocalDaemon(hosts, token, request = fetch, outerController, timeoutMs = 1500) {
    if (outerController && outerController.signal.aborted) throw new ApiError('timeout');
    const ctrl = new AbortController();
    const onOuterAbort = () => ctrl.abort();
    if (outerController) outerController.signal.addEventListener('abort', onOuterAbort, { once: true });
    try {
      const client = new Api(LOCAL_DAEMON, token, request);
      const state = await client.connect(true, ctrl, timeoutMs);
      const remoteHosts = mergeHostList(client.hosts, hosts).filter(h => !isLocalHost(h.host));
      client.coverBases = remoteHosts.map(h => h.host);
      const active = { host: LOCAL_DAEMON, label: 'LG webOS TV', slot: 'tv' };
      return { client, state, active, hosts: remoteHosts, localDaemon: true };
    } finally {
      if (outerController) outerController.signal.removeEventListener('abort', onOuterAbort);
    }
  }

  const api = { Api, ApiError, stateOf, origin, sha256, solvePow, PAIR_API_BASE, PAIR_WEB_BASE, LOCAL_DAEMON, isLocalHost, startPairing, pollPairing, pairUrl, formatCode, mergeHostList, connectPool, connectLocalDaemon };
  if (typeof module !== 'undefined') module.exports = api;
  else root.TVApi = api;
})(globalThis);
