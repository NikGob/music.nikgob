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

  function release(audio) {
    audio.onplaying = audio.onpause = audio.onwaiting = audio.onerror = null;
    audio.ontimeupdate = audio.onended = null;
    audio.pause();
    audio.removeAttribute('src');
    audio.load();
  }

  class Player {
    constructor(api, remote, change, error, makeAudio = () => new Audio()) {
      Object.assign(this, { api, remote, change, error, makeAudio });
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
      if (!next || this.spare) return;
      const audio = this.makeAudio();
      audio.preload = 'auto';
      audio.src = this.api.audio(next.id);
      this.spare = audio;
    }

    select(index) {
      if (!this.tracks[index] || this.closed) return;
      const reuse = this.spare && index === this.index + 1 && !this.spare.error;
      const audio = reuse ? this.spare : this.makeAudio();
      if (this.audio) release(this.audio);
      if (this.spare && !reuse) release(this.spare);
      this.spare = null;
      this.audio = audio;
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
      if (!reuse) audio.src = this.api.audio(this.current.id);
      update('buffering');
      this.play();
    }

    failed(audio) {
      if (audio !== this.audio || this.status === 'error') return;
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

  const lib = { Player, clock, lineAt, wordAt, shuffled };
  if (typeof module !== 'undefined') module.exports = lib;
  else root.TVPlayer = lib;
})(globalThis);
