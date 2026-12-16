import { clamp } from './spatial.js'
import { demo, demoRate, phrase } from './demo.js'
import { ApiError, clock } from './api.js'

export function bands(bytes, rate, out = [0,0,0]) {
  const hz = rate / (2 * bytes.length)
  let start = 1
  for (let b = 0; b < 3; b++) {
    const end = Math.min(bytes.length, Math.ceil([200,2000,12000][b] / hz))
    let sum = 0
    for (let i = start; i < end; i++) sum += bytes[i] ** 2
    out[b] = Math.sqrt(sum / Math.max(1, end-start)) / 255
    start = end
  }
  return out
}
export function smooth(previous, target, dt) {
  return previous + (target-previous)*(1-Math.exp(-dt*(target > previous ? 19 : 4)))
}

export class Sound {
  phrases = new Map()
  warmup() {
    if (typeof Worker === 'undefined') return
    try {
      const worker = new Worker(new URL('./synthesis.js',import.meta.url),{type:'module'})
      worker.onmessage = ({data}) => this.phrases.set(data.root,data.samples)
      worker.postMessage(demo.map(t=>t.hz))
    } catch { /* The same synthesis runs on demand when workers are unavailable. */ }
  }
  unlock() {
    if (!this.ctx) {
      this.ctx = new AudioContext()
      this.fft = this.ctx.createAnalyser()
      this.fft.fftSize = 1024
      this.fft.smoothingTimeConstant = .55
      this.bytes = new Uint8Array(this.fft.frequencyBinCount)
      this.output = this.ctx.createGain()
      this.fft.connect(this.output).connect(this.ctx.destination)
    }
    return this.ctx.resume()
  }
  setVolume(v) { this.output?.gain.setTargetAtTime(v, this.ctx.currentTime, .02) }
  start(track, pos, audio) {
    this.stop()
    if (audio) this.node = this.ctx.createMediaElementSource(audio)
    else {
      if (this.root !== track.hz) {
        const samples = this.phrases.get(track.hz) ?? phrase(track.hz)
        this.buffer = this.ctx.createBuffer(1,samples.length,demoRate)
        this.buffer.copyToChannel(samples,0)
        this.root = track.hz
      }
      this.node = this.ctx.createBufferSource()
      this.node.buffer = this.buffer
      this.node.loop = true
      this.node.start(0, pos/1000 % this.buffer.duration)
    }
    this.node.connect(this.fft)
  }
  stop() {
    this.node?.stop?.()
    this.node?.disconnect()
    this.node = null
  }
  energy = [0,0,0]
  raw = [0,0,0]
  sample(dt, remote, playing, ms, bpm = 80) {
    if (remote || !playing || !this.fft) {
      const beat = playing ? (.5 + .5*Math.cos(ms*bpm*Math.PI/30000))**3 : 0
      this.raw[0] = beat*.65
      this.raw[1] = beat*.33
      this.raw[2] = beat*.15
    } else {
      this.fft.getByteFrequencyData(this.bytes)
      bands(this.bytes, this.ctx.sampleRate, this.raw)
    }
    for (let i=0; i<3; i++) this.energy[i] = smooth(this.energy[i], this.raw[i], dt)
    return this.energy
  }
}

function release(audio) {
  if (!audio) return
  audio.onended = audio.onerror = audio.onplaying = audio.onwaiting = audio.onpause = null
  audio.pause()
  audio.removeAttribute('src')
  audio.load()
}

export class Player {
  constructor(sound, changed, failed, now = () => performance.now(), makeAudio = () => new Audio()) {
    Object.assign(this, { sound, changed, failed, now, makeAudio })
    this.local = { volume: .65, shuffle: false, repeat: 'all' }
    this.reset()
  }
  reset(api = null, initial = null) {
    this.unsubscribe?.()
    this.clear()
    this.api = api
    this.remote = !!api && !api.has('media')
    this.offline = false
    this.state = null
    this.tracks = api ? [] : demo
    this.index = api ? -1 : 0
    this.offset = api ? 0 : 18000
    if (api) {
      this.receive(initial)
      this.unsubscribe = api.subscribe(s => this.receive(s), () => { this.offline = true; this.changed() })
    }
  }
  clear() {
    this.sound.stop()
    release(this.audio)
    this.discardSpare()
    this.audio = null
    this.offset = 0
    this.status = 'paused'
  }
  discardSpare() {
    release(this.spare)
    this.spare = null
    this.planned = null
  }
  receive(s) {
    if (!this.offline && this.state?.server_time_ms > s.server_time_ms) return
    this.state = s
    this.received = this.now()
    this.offline = false
    if (this.remote) this.changed()
  }
  async send(operation) {
    const api = this.api
    const state = await operation
    if (this.api === api) this.receive(state)
  }
  get settings() { return this.remote ? this.state : this.local }
  get current() { return this.remote ? this.state.track : this.tracks[this.index] }
  get playing() { return (this.remote ? this.state.status : this.status) === 'playing' }
  get duration() {
    return !this.remote && Number.isFinite(this.audio?.duration)
      ? this.audio.duration*1000 : this.current?.duration_ms || 0
  }
  get position() {
    if (this.remote) return clock(this.state, this.now()-this.received)
    if (this.audio) return this.audio.currentTime*1000
    return this.offset + (this.playing ? (this.sound.ctx.currentTime - this.anchor)*1000 : 0)
  }
  async route() {
    if (!this.api) throw new ApiError('connect')
    if (!this.api.has(this.remote ? 'media' : 'player')) throw new ApiError(this.remote ? 'needMedia' : 'needPlayer')
    if (!this.remote) this.pause()
    this.remote = !this.remote
    this.changed()
  }
  async launch(items, index) {
    const track = items[index]
    if (!track) return
    if (this.remote) return this.send(track.entry != null && this.api.has('queue')
      ? this.api.playEntry(track.entry) : this.api.command('play', { kind:'track', id:track.id }))
    if (!track.local) throw new ApiError('noFile')
    this.discardSpare()
    this.tracks = items.filter(t => t.local)
    this.select(this.tracks.indexOf(track))
  }
  make(track) {
    const a = this.makeAudio()
    a.crossOrigin = 'anonymous'
    a.preload = 'auto'
    a.src = this.api.audio(track.id)
    return a
  }
  select(i) {
    const reused = i === this.planned && !this.spare?.error ? this.spare : null
    if (reused) this.spare = null
    this.clear()
    this.index = i
    this.play(reused)
  }
  play(reused) {
    if (!this.current) return this.failed(new ApiError('choose'))
    this.sound.unlock().catch(this.failed)
    this.sound.setVolume(this.local.volume)
    if (!this.api) {
      this.sound.start(this.current, this.offset)
      this.anchor = this.sound.ctx.currentTime
      this.status = 'playing'
    } else {
      if (!this.audio) {
        const a = this.audio = reused || this.make(this.current)
        if (this.offset > 0) a.currentTime = this.offset / 1000
        this.sound.start(this.current, 0, a)
        a.onplaying = () => { this.status = 'playing' }
        a.onwaiting = () => { this.status = 'buffering' }
        a.onpause = () => { this.status = 'paused' }
        a.onended = () => this.skip(1, true)
        a.onerror = () => this.streamError(a)
      }
      const a = this.audio
      this.status = 'buffering'
      a.play().catch(e => { if (e.name !== 'AbortError') this.streamError(a) })
    }
    this.changed()
  }
  streamError(a) {
    if (a !== this.audio) return
    this.clear()
    this.failed(new ApiError('stream'))
  }
  pause() {
    this.offset = this.position
    if (this.audio) this.audio.pause()
    else this.sound.stop()
    this.status = 'paused'
  }
  nextIndex(dir) {
    const n = this.tracks.length
    if (this.local.shuffle && dir > 0 && n > 1) return (this.index+1+Math.floor(Math.random()*(n-1)))%n
    return (this.index+dir+n)%n
  }
  skip(dir, ended = false) {
    if (!this.tracks.length) return
    if (ended && this.local.repeat === 'one') return this.select(this.index)
    if (ended && this.index === this.tracks.length-1 && !this.local.shuffle && this.local.repeat === 'off') {
      this.pause()
      this.seek(0)
      return
    }
    this.select(dir > 0 && this.planned != null ? this.planned : this.nextIndex(dir))
  }
  tick() {
    if (this.remote || !this.playing || !this.duration) return
    const left = this.duration - this.position
    if (!this.api && left <= 0) this.skip(1, true)
    if (this.api && left < 12000 && !this.spare && this.tracks.length > 1
        && this.local.repeat !== 'one' && (this.local.repeat === 'all' || this.local.shuffle || this.index+1 < this.tracks.length)) {
      this.planned = this.nextIndex(1)
      this.spare = this.make(this.tracks[this.planned])
    }
  }
  seek(ms) {
    if (this.audio) this.audio.currentTime = ms/1000
    else {
      this.offset = ms
      if (this.playing) this.play()
    }
  }
  async control(action, ratio) {
    const s = this.settings
    const ms = Math.round(this.duration*clamp(ratio))
    if (action === 'repeat' || action === 'shuffle') {
      const next = action === 'shuffle' ? !s.shuffle : { off:'all', all:'one', one:'off' }[s.repeat]
      if (this.remote) return this.send(this.api.command('mode', { [action]:next }))
      s[action] = next
      this.discardSpare()
    } else if (action === 'volume') {
      if (this.remote) return this.send(this.api.command('volume', { volume:clamp(ratio) }))
      this.sound.setVolume(s.volume = clamp(ratio))
    } else if (this.remote) {
      return this.send(this.api.command(action, action === 'seek' ? { position_ms:ms } : {}))
    } else if (action === 'toggle') {
      if (this.playing || this.status === 'buffering') this.pause()
      else this.play()
    } else if (action === 'seek') this.seek(ms)
    else this.skip(action === 'next' ? 1 : -1)
  }
}
