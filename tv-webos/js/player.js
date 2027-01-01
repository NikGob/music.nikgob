(function (root) {
  'use strict';

  function lineAt(lines, ms, includeGaps = false) {
    let a = 0, b = lines.length;
    while (a < b) {
      const mid = (a + b) >>> 1;
      if (lines[mid].start_ms <= ms) a = mid + 1;
      else b = mid;
    }
    const line = lines[a - 1];
    return !line || (!includeGaps && line.end_ms != null && ms >= line.end_ms) ? -1 : a - 1;
  }

  const wordAt = lineAt;

  function shuffled(items) {
    const result = items.slice();
    for (let i = result.length - 1; i > 0; --i) {
      const j = Math.floor(Math.random() * (i + 1));
      [result[i], result[j]] = [result[j], result[i]];
    }
    return result;
  }

  function clock(state, elapsed) {
    const ms = state.position_ms + (elapsed + state.server_time_ms - state.at_ms) * state.rate;
    return Math.max(0, Math.min(ms, state.track && state.track.duration_ms || Infinity));
  }

  function isWebOS() {
    const ua = typeof navigator !== 'undefined' && navigator && navigator.userAgent || '';
    return /\bWeb0S\b|\bSmartTV\b/i.test(ua);
  }

  let sharedAudioCtx = null;
  function getAudioContext() {
    const Ctor = root.AudioContext || root.webkitAudioContext;
    if (!Ctor) return null;
    if (!sharedAudioCtx || sharedAudioCtx.state === 'closed') sharedAudioCtx = new Ctor();
    return sharedAudioCtx;
  }

  // LG webOS <audio> stalls on audio/ogg (.opus) and enforces --max-activated-media-players=1.
  // Web Audio API decodes Opus/FLAC/MP3/AAC natively via Chromium FFmpeg with clean seek/volume.
  class WebAudioElement {
    constructor(getCtx = getAudioContext, fetcher = (u, o) => fetch(u, o)) {
      this._getCtx = getCtx;
      this._fetch = fetcher;
      this._src = '';
      this._volume = 1;
      this._muted = false;
      this._buffer = null;
      this._source = null;
      this._gain = null;
      this._offset = 0;
      this._startedAt = 0;
      this._playing = false;
      this._ended = false;
      this._loading = null;
      this._abort = null;
      this._tick = null;
      this._gen = 0;
      this.error = null;
      this.preload = 'none';
      this.onplaying = this.onpause = this.onwaiting = this.onerror = null;
      this.ontimeupdate = this.onended = null;
    }

    get src() { return this._src; }
    set src(url) {
      this._reset(true);
      this._src = String(url || '');
    }
    get duration() { return this._buffer ? this._buffer.duration : NaN; }
    get paused() { return !this._playing; }
    get ended() { return this._ended; }
    get volume() { return this._volume; }
    set volume(v) {
      this._volume = Math.max(0, Math.min(1, Number(v) || 0));
      this._syncGain();
    }
    get muted() { return this._muted; }
    set muted(m) {
      this._muted = Boolean(m);
      this._syncGain();
    }
    get currentTime() {
      const ctx = this._getCtx();
      let pos = this._offset;
      if (this._playing && ctx) pos += Math.max(0, ctx.currentTime - this._startedAt);
      return this._buffer ? Math.max(0, Math.min(pos, this._buffer.duration)) : Math.max(0, pos);
    }
    set currentTime(sec) {
      const target = Math.max(0, Number(sec) || 0);
      const clamped = this._buffer ? Math.min(target, this._buffer.duration) : target;
      const wasPlaying = this._playing;
      this._stopNode();
      this._offset = clamped;
      this._ended = false;
      if (wasPlaying && this._buffer) this._startNode();
    }

    _syncGain() {
      if (this._gain) this._gain.gain.value = this._muted ? 0 : this._volume;
    }

    _stopNode() {
      clearInterval(this._tick);
      this._tick = null;
      if (this._source) {
        this._source.onended = null;
        try { this._source.stop(); } catch (_) {}
        try { this._source.disconnect(); } catch (_) {}
        this._source = null;
      }
      if (this._gain) {
        try { this._gain.disconnect(); } catch (_) {}
        this._gain = null;
      }
      this._playing = false;
    }

    _reset(dropBuffer) {
      ++this._gen;
      if (this._abort) {
        try { this._abort.abort(); } catch (_) {}
        this._abort = null;
      }
      this._loading = null;
      this._stopNode();
      this._offset = 0;
      this._ended = false;
      this.error = null;
      if (dropBuffer) this._buffer = null;
    }

    _startNode() {
      const ctx = this._getCtx();
      if (!ctx || !this._buffer) return;
      this._stopNode();
      const src = ctx.createBufferSource();
      const gain = ctx.createGain();
      src.buffer = this._buffer;
      gain.gain.value = this._muted ? 0 : this._volume;
      src.connect(gain);
      gain.connect(ctx.destination);
      const gen = this._gen;
      const offset = Math.max(0, Math.min(this._offset, this._buffer.duration));
      this._source = src;
      this._gain = gain;
      this._offset = offset;
      this._startedAt = ctx.currentTime;
      this._playing = true;
      this._ended = false;
      src.onended = () => {
        if (gen !== this._gen || src !== this._source) return;
        this._stopNode();
        this._offset = this._buffer ? this._buffer.duration : this._offset;
        this._ended = true;
        if (this.onended) this.onended();
      };
      src.start(0, offset);
      this._tick = setInterval(() => {
        if (gen === this._gen && this._playing && this.ontimeupdate) this.ontimeupdate();
      }, 250);
      if (this.onplaying) this.onplaying();
    }

    async play() {
      if (!this._src) return;
      const ctx = this._getCtx();
      if (!ctx) {
        this.error = { code: 4, message: 'No AudioContext' };
        if (this.onerror) this.onerror();
        throw new Error('No AudioContext');
      }
      if (this._playing) return;
      if (this._buffer) {
        if (this._ended) this._offset = 0;
        if (ctx.state === 'suspended') await ctx.resume();
        this._startNode();
        return;
      }
      const gen = this._gen;
      const url = this._src;
      if (this.onwaiting) this.onwaiting();
      if (!this._loading) {
        const ctrl = typeof AbortController !== 'undefined' ? new AbortController() : null;
        this._abort = ctrl;
        this._loading = (async () => {
          const opts = { credentials: 'omit', cache: 'no-store' };
          if (ctrl) opts.signal = ctrl.signal;
          const fetchFn = this._fetch;
          const res = await fetchFn(url, opts);
          if (!res.ok) throw new Error('HTTP ' + res.status);
          const raw = await res.arrayBuffer();
          if (gen !== this._gen) return null;
          return await new Promise((resolve, reject) => {
            try {
              const p = ctx.decodeAudioData(raw, resolve, reject);
              if (p && typeof p.then === 'function') p.then(resolve, reject);
            } catch (e) { reject(e); }
          });
        })();
      }
      try {
        const buf = await this._loading;
        if (gen !== this._gen || !buf) return;
        this._loading = null;
        this._abort = null;
        this._buffer = buf;
        if (ctx.state === 'suspended') await ctx.resume();
        if (gen !== this._gen) return;
        this._startNode();
      } catch (e) {
        if (gen !== this._gen || (e && e.name === 'AbortError')) return;
        this._loading = null;
        this._abort = null;
        this.error = { code: 4, message: String(e && e.message || e) };
        if (this.onerror) this.onerror();
        throw e;
      }
    }

    pause() {
      if (this._playing) {
        const pos = this.currentTime;
        this._stopNode();
        this._offset = pos;
        if (this.onpause) this.onpause();
      } else if (this._abort) {
        this._reset(false);
        if (this.onpause) this.onpause();
      }
    }

    removeAttribute(attr) {
      if (attr === 'src') {
        this._reset(true);
        this._src = '';
      }
    }

    load() {
      if (!this._src) this._reset(true);
    }
  }

  function defaultMakeAudio() {
    return new Audio();
  }

  function release(audio) {
    audio.onplaying = audio.onpause = audio.onwaiting = audio.onerror = null;
    audio.ontimeupdate = audio.onended = null;
    audio.pause();
    audio.removeAttribute('src');
    audio.load();
  }

  class Player {
    constructor(api, remote, change, error, makeAudio = defaultMakeAudio, onFailover = null) {
      Object.assign(this, { api, remote, change, error, makeAudio, onFailover });
      this.webos = isWebOS() && makeAudio === defaultMakeAudio;
      this.allowPreload = !this.webos;
      this.triedWebAudio = false;
      this.failedHosts = new Set();
      this.selectGen = 0;
      this.status = 'stopped';
      this.order = this.tracks = [];
      this.index = -1;
      this.closed = false;
      this.generation = 0;
      this.volume = 1;
      this.muted = this.shuffle = false;
      this.repeat = 'off';
    }

    follow(initial) {
      this.receive(initial);
      this.unsubscribe = this.api.subscribe(s => this.receive(s), () => {
        this.offline = true;
        this.change();
      });
    }

    receive(state) {
      if (this.closed) return;
      if (this.state && state.server_time_ms < this.state.server_time_ms && !this.offline) return;
      this.state = state;
      this.offline = false;
      this.received = performance.now();
      this.status = state.status;
      this.volume = state.volume;
      this.muted = !!state.muted;
      this.shuffle = !!state.shuffle;
      this.repeat = state.repeat || 'off';
      this.change();
    }

    get current() { return this.remote ? this.state && this.state.track : this.tracks[this.index]; }
    get next() {
      if (this.remote) return this.state && this.state.next;
      if (this.repeat === 'one') return this.current;
      if (this.tracks[this.index + 1]) return this.tracks[this.index + 1];
      if (!this.more && this.repeat === 'all') return this.first ? this.first[0] : this.tracks[0];
    }
    get duration() {
      if (this.audio && Number.isFinite(this.audio.duration)) return this.audio.duration * 1000;
      return this.current && this.current.duration_ms || 0;
    }
    get position() {
      if (this.remote && this.state) return clock(this.state, performance.now() - this.received);
      return this.audio ? this.audio.currentTime * 1000 : 0;
    }

    async send(action, body) {
      if (this.closed || this.busy) return;
      this.busy = true;
      try {
        this.receive(await this.api.command(action, body));
        return true;
      } catch (e) {
        if (!this.closed) this.error(e);
      } finally { this.busy = false; }
    }

    // Resolve toggles against the last reply, including rapid presses on the remote.
    hostSetting(action) {
      const update = async () => {
        if (this.closed) return;
        try {
          const body = this.settingBody(action);
          const mode = action === 'shuffle' || action === 'repeat';
          this.receive(await (mode ? this.api.mode(body) : this.api.volume(body)));
        } catch (e) {
          if (!this.closed) this.error(e);
        }
      };
      this.settings = (this.settings || Promise.resolve()).then(update);
      return this.settings;
    }

    settingBody(action) {
      if (action === 'repeat') return {repeat: {off:'all', all:'one', one:'off'}[this.repeat]};
      if (action === 'shuffle') return {shuffle: !this.shuffle};
      if (action === 'mute') return {muted: !this.muted};
      return {delta: action === 'volUp' ? 0.08 : -0.08};
    }

    start(tracks, index, more, shuffle = false) {
      if (this.remote) return this.send('play', { kind: 'track', id: tracks[index].id });
      if (!tracks[index].local) return this.error({ code: 'noFile' });
      this.drop();
      this.shuffle = shuffle;
      this.order = tracks.filter(t => t.local);
      this.tracks = shuffle ? shuffled(this.order) : this.order;
      this.first = this.tracks;
      this.firstOrder = this.order;
      this.continueAt = 0;
      this.restart = more;
      this.more = more;
      this.select(shuffle ? 0 : this.tracks.indexOf(tracks[index]));
    }

    applyVolume() {
      if (this.audio) {
        this.audio.volume = this.volume;
        this.audio.muted = this.muted;
      }
    }

    setShuffle(on) {
      const current = this.current;
      if (!current) return;
      if (this.spare) release(this.spare);
      this.spare = null;
      this.shuffle = on;
      // Changing mode must not interrupt playback or reuse a stale preloaded track.
      this.tracks = on ? this.tracks.slice(0, this.index + 1).concat(shuffled(this.tracks.slice(this.index + 1))) :
        this.order;
      this.first = this.continueAt ? (on ? shuffled(this.firstOrder) : this.firstOrder) : this.tracks;
      this.index = this.tracks.indexOf(current);
    }

    // Keep at most one extra decoder and a bounded window of queue metadata.
    prepare(force = false) {
      if (this.closed || !this.audio || (!force && (!this.duration || this.duration - this.position > 12000))) return;
      const next = this.tracks[this.index + 1];
      if (!next && this.more && !this.loading) {
        const generation = this.generation;
        this.loading = this.more(this.continueAt).then(page => {
          if (generation !== this.generation) return;
          this.continueAt += page.items.length;
          const trim = Math.max(0, this.index - 12);
          const kept = this.tracks.slice(trim);
          const added = page.items.filter(t => t.local);
          this.order = this.order.filter(t => kept.includes(t)).concat(added);
          this.tracks = this.shuffle ? kept.concat(shuffled(added)) : this.order;
          this.index -= trim;
          if (!page.more || !page.items.length) this.more = null;
          this.loading = null;
          if (this.tracks[this.index + 1]) this.prepare();
          this.change();
        }).catch(e => {
          if (generation === this.generation) {
            this.loading = this.more = this.restart = null;
            this.error(e);
          }
        });
      }
      if (!next || this.spare || !this.allowPreload) return;
      const audio = this.makeAudio();
      audio.preload = 'auto';
      this.spareBase = this.api.base;
      audio.src = this.api.audio(next.id);
      this.spare = audio;
    }

    select(index, useWebAudio = false, failedHosts = new Set()) {
      if (!this.tracks[index] || this.closed) return;
      ++this.selectGen;
      this.failedHosts = failedHosts;
      this.triedWebAudio = useWebAudio;
      const reuse = !useWebAudio && this.spare && index === this.index + 1 && !this.spare.error;
      const audio = useWebAudio ? new WebAudioElement() : (reuse ? this.spare : this.makeAudio());
      if (this.audio) release(this.audio);
      if (this.spare && !reuse) release(this.spare);
      this.spare = null;
      this.audio = audio;
      this.audioBase = reuse ? this.spareBase : this.api.base;
      this.applyVolume();
      this.index = index;
      const update = status => {
        if (audio !== this.audio) return;
        this.status = status;
        this.change();
      };
      audio.onplaying = () => update('playing');
      audio.onpause = () => { if (!audio.ended) update('paused'); };
      audio.onwaiting = () => update('buffering');
      audio.ontimeupdate = () => this.prepare();
      audio.onended = () => this.repeat === 'one' ? this.select(this.index) : this.advance();
      audio.onerror = () => this.failed(audio);
      if (!reuse) audio.src = this.api.audio(this.current.id, this.webos && !useWebAudio ? 'wav' : undefined);
      update('buffering');
      this.play();
    }

    async failed(audio) {
      if (this.closed || audio !== this.audio || this.status === 'error') return;
      if (this.onFailover && !this.triedWebAudio) {
        // A media error and a rejected play() can report the same failure.
        const failedHosts = this.failedHosts;
        if (failedHosts.has(this.audioBase)) return;
        failedHosts.add(this.audioBase);
        const gen = this.generation;
        const sel = this.selectGen;
        const current = () => !this.closed && gen === this.generation && sel === this.selectGen &&
          audio === this.audio && failedHosts === this.failedHosts;
        let switched = false;
        try { switched = await this.onFailover(failedHosts, current); } catch (_) {}
        if (!current()) return;
        if (switched && !failedHosts.has(this.api.base)) {
          this.select(this.index, false, failedHosts);
          return;
        }
      }
      // Try WebAudio once for an older host without ?compat=wav.
      if (this.webos && !(audio instanceof WebAudioElement) && getAudioContext()) {
        this.select(this.index, true, this.failedHosts);
        return;
      }
      this.status = 'error';
      this.error({ code: 'streamError' });
      this.change();
    }

    play() {
      const audio = this.audio;
      if (!audio) return;
      audio.play().catch(e => { if (e.name !== 'AbortError') this.failed(audio); });
    }

    async advance() {
      const current = this.audio;
      while (this.index + 1 >= this.tracks.length && this.more && !this.closed) {
        if (!this.loading) {
          // A manual skip can arrive before the prebuffer threshold, or an
          // intermediate page may contain only non-local tracks.
          this.prepare(true);
        }
        const pending = this.loading;
        if (!pending) break;
        await pending;
        if (current !== this.audio || this.closed) return;
      }
      if (this.tracks[this.index + 1]) this.select(this.index + 1);
      else if (this.repeat === 'all') {
        // Replay the first batch and refetch subsequent pages, even after trimming history.
        this.tracks = this.first;
        this.order = this.firstOrder;
        this.continueAt = 0;
        this.more = this.restart;
        this.select(0);
      }
      else this.stop();
    }

    control(action) {
      if (['volUp','volDown','mute','shuffle','repeat'].includes(action)) {
        if (this.remote) return this.hostSetting(action);
        const body = this.settingBody(action);
        if (action === 'shuffle') this.setShuffle(body.shuffle);
        else if (action === 'repeat') this.repeat = body.repeat;
        else {
          if (action === 'mute') this.muted = body.muted;
          else this.volume = Math.max(0, Math.min(1, this.volume + body.delta));
          this.applyVolume();
        }
        this.change();
        return;
      }
      const delta = action === 'forward' ? 10000 : action === 'rewind' ? -10000 : 0;
      if (this.remote) {
        if (delta) return this.send('seek', { delta_ms: delta });
        return this.send(action === 'stop' ? 'pause' : action === 'play' ? 'resume' : action);
      }
      if (!this.audio) return;
      if (delta) {
        this.audio.currentTime = Math.max(0, Math.min(this.position + delta, this.duration || Infinity)) / 1000;
      } else if (action === 'next') this.advance();
      else if (action === 'previous') {
        if (this.position > 3000 || this.index === 0) this.audio.currentTime = 0;
        else this.select(this.index - 1);
      } else if (action === 'stop') this.stop();
      else if (action === 'pause' || (action === 'toggle' && !this.audio.paused)) this.audio.pause();
      else if (this.status === 'error') this.select(this.index);
      else this.play();
    }

    drop() {
      ++this.generation;
      ++this.selectGen;
      this.failedHosts.clear();
      if (this.audio) release(this.audio);
      if (this.spare) release(this.spare);
      this.audio = this.spare = this.more = this.loading = this.restart = null;
      this.first = this.firstOrder = null;
      this.order = this.tracks = [];
      this.index = -1;
      this.status = 'stopped';
    }
    stop() { this.drop(); this.change(); }
    close() {
      this.closed = true;
      if (this.unsubscribe) this.unsubscribe();
      this.drop();
    }
  }

  const lib = { Player, WebAudioElement, clock, lineAt, wordAt, shuffled };
  if (typeof module !== 'undefined') module.exports = lib;
  else root.TVPlayer = lib;
})(globalThis);
