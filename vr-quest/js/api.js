import { parseLyrics } from './lyrics.js'

export class ApiError extends Error {
  constructor(code, status = 0) {
    super(code)
    Object.assign(this, { code, status })
  }
}

export function origin(input) {
  const raw = input.trim()
  if (!raw || /[\\?#@\s]/.test(raw)) throw new ApiError('address')
  let url
  try { url = new URL(raw.includes('://') ? raw : 'http://' + raw) }
  catch { throw new ApiError('address') }
  if (!/^https?:$/.test(url.protocol) || url.pathname !== '/') throw new ApiError('address')
  if (!/:\d+\/?$/.test(raw)) url.port = '47210'
  return url.origin
}

function requireValid(value) {
  if (!value) throw new ApiError('invalid')
}
function list(items) {
  requireValid(Array.isArray(items))
  return items
}
function item(data) {
  requireValid(typeof data?.id === 'string' && typeof data.title === 'string' && Array.isArray(data.artists))
  return data
}
const enc = encodeURIComponent
export function stateOf(data) {
  const s = data?.state ?? data
  requireValid(['playing', 'paused', 'stopped', 'buffering'].includes(s?.status)
    && [s.position_ms, s.rate, s.at_ms, s.server_time_ms].every(Number.isFinite))
  if (s.track) item(s.track)
  return s
}
export function eventState(event) {
  if (event.type !== 'state') return null
  try { return stateOf(JSON.parse(event.data)) } catch { return null }
}
export function clock(s, elapsed) {
  const pos = s.position_ms + (elapsed + s.server_time_ms - s.at_ms) * s.rate
  return Math.max(0, Math.min(pos, s.track?.duration_ms || Infinity))
}

export class Api {
  constructor(host, secret, request = fetch) {
    this.base = origin(host)
    this.token = secret.trim()
    if (!this.token || /\s/.test(this.token)) throw new ApiError('unauthorized')
    this.request = (...args) => request(...args)
    this.rights = []
  }
  async json(path, body, method = body === undefined ? 'GET' : 'POST') {
    const controller = new AbortController()
    const headers = { Authorization: 'Bearer ' + this.token }
    if (body !== undefined) headers['Content-Type'] = 'application/json'
    const timer = setTimeout(() => controller.abort(), 9000)
    try {
      const response = await this.request(this.base + '/v1/' + path, {
        method, headers, body: JSON.stringify(body), signal: controller.signal,
        credentials: 'omit', redirect: 'error', cache: 'no-store', referrerPolicy: 'no-referrer'
      })
      const data = await response.json().catch(() => null)
      if (!response.ok) throw new ApiError(data?.error || 'http', response.status)
      requireValid(data)
      return data
    } catch (error) {
      if (error instanceof ApiError) throw error
      throw new ApiError(controller.signal.aborted ? 'timeout' : 'network')
    } finally { clearTimeout(timer) }
  }
  has(right) { return this.rights.includes(right) }
  async connect() {
    this.rights = []
    const info = await this.json('token')
    const rights = list(info.rights)
    if (!rights.includes('read')) throw new ApiError('unauthorized')
    if (!rights.includes('media') && !rights.includes('player')) throw new ApiError('needMedia')
    const state = stateOf(await this.json('state'))
    this.rights = rights
    return state
  }
  tokenUrl(path) { return this.base + '/v1/' + path + '?token=' + enc(this.token) }
  audio(id) {
    if (!this.has('media')) throw new ApiError('needMedia')
    return this.tokenUrl('media/tracks/' + enc(id) + '/audio')
  }
  cover(track) {
    const match = /^\/v1\/media\/albums\/([\w-]+)\/cover$/.exec(track?.cover)
    return match && this.has('media') ? this.tokenUrl('media/albums/' + match[1] + '/cover') : ''
  }
  async playlists() { return list(await this.json('playlists')) }
  async track(id) { return item(await this.json('tracks/' + enc(id))) }
  async lyrics(id) {
    const data = await this.json('tracks/' + enc(id) + '/lyrics')
    list(data.lines)
    return parseLyrics(data)
  }
  async queue() {
    const q = await this.json('queue')
    return [...list(q.prev), ...(q.current ? [q.current] : []), ...list(q.next)]
      .map(row => ({ ...item(row.track), entry: row.entry }))
  }
  async search(q, kind, offset = 0) {
    requireValid(['track', 'album', 'playlist'].includes(kind) && q.trim()
      && Number.isInteger(offset) && offset >= 0 && offset < 250)
    const limit = Math.min(50, 250 - offset)
    const data = await this.json('search?q=' + enc(q.trim()) + '&kind=' + kind + '&offset=' + offset + '&limit=' + limit)
    const items = list(data[kind + 's'])
    if (kind !== 'playlist') items.forEach(item)
    const end = offset + items.length
    return { items, more: items.length === limit && end < 250 && (kind !== 'track' || end < data.track_total) }
  }
  async detail(kind, id, offset = 0) {
    requireValid(['album', 'playlist'].includes(kind))
    const path = kind + 's/' + enc(id)
    const data = await this.json(kind === 'album' ? path : path + '?offset=' + offset + '&limit=100')
    const items = list(data.tracks).map(item)
    return { items, more: kind === 'playlist' && items.length > 0 && offset + items.length < data.playlist.track_count }
  }
  async command(action, body = {}) {
    requireValid(['play','pause','toggle','resume','previous','next','seek','mode','volume'].includes(action))
    if (!this.has(action === 'volume' ? 'volume' : 'player')) throw new ApiError('needPlayer')
    const method = ['mode','volume'].includes(action) ? 'PUT' : 'POST'
    return stateOf(await this.json('player/' + action, body, method))
  }
  async playEntry(entry) {
    if (!this.has('queue')) throw new ApiError('needPlayer')
    requireValid(Number.isSafeInteger(entry) && entry >= 0)
    return stateOf(await this.json('queue/' + entry + '/play', {}))
  }
  subscribe(receive, offline, Source = EventSource) {
    let source, timer, closed = false, delay = 1000
    const open = () => {
      if (closed) return
      source = new Source(this.tokenUrl('events'))
      source.addEventListener('state', e => {
        const s = eventState(e)
        if (!closed && s && e.target === source) {
          delay = 1000
          receive(s)
        }
      })
      source.onerror = () => {
        source.onerror = null
        source.close()
        if (closed) return
        offline()
        timer = setTimeout(open, delay)
        delay = Math.min(delay * 2, 30000)
      }
    }
    open()
    return () => { closed = true; clearTimeout(timer); source.close() }
  }
}
