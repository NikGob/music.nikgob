import { parseLyrics } from './lyrics.js'

export class ApiError extends Error {
  constructor(code, status = 0) {
    super(code)
    Object.assign(this, { code, status })
  }
}

export function origin(input) {
  if (typeof input !== 'string') throw new ApiError('address')
  const raw = input.trim()
  if (!raw || /[\\?#@\s]/.test(raw)) throw new ApiError('address')
  const hasScheme = raw.includes('://')
  let url
  try { url = new URL(hasScheme ? raw : 'http://' + raw) }
  catch { throw new ApiError('address') }
  if (!/^https?:$/.test(url.protocol) || url.pathname !== '/') throw new ApiError('address')
  if (!hasScheme && !/:\d+\/?$/.test(raw)) url.port = '47210'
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
    this.actor = null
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
    this.actor = null
    const info = await this.json('token')
    if (info.actor !== 'guest') throw new ApiError('guestOnly')
    const rights = list(info.rights)
    if (rights.includes('library')) throw new ApiError('guestOnly')
    if (!rights.includes('read')) throw new ApiError('unauthorized')
    if (!rights.includes('media') && !rights.includes('player')) throw new ApiError('needMedia')
    const state = stateOf(await this.json('state'))
    this.actor = info.actor
    this.rights = rights
    return state
  }
  audio(id) {
    if (this.actor !== 'guest') throw new ApiError('guestOnly')
    if (!this.has('media')) throw new ApiError('needMedia')
    return this.base + '/v1/media/tracks/' + enc(id) + '/audio?token=' + enc(this.token)
  }
  cover(track) {
    if (this.actor !== 'guest' || !this.has('media') || typeof track?.cover !== 'string') return ''
    const match = /^\/v1\/media\/albums\/([\w-]+)\/cover$/.exec(track.cover)
    return match ? this.base + '/v1/media/albums/' + match[1] + '/cover' : ''
  }
  async fetchCover(track) {
    const url = this.cover(track)
    if (!url) return null
    try {
      const response = await this.request(url, {
        method: 'GET', headers: {
          Authorization: 'Bearer ' + this.token,
          Accept: 'image/*'
        }, credentials: 'omit', redirect: 'follow', cache: 'no-store', referrerPolicy: 'no-referrer'
      })
      const ok = response.ok ?? (response.status >= 200 && response.status < 300)
      if (!ok) return null
      const ct = (response.headers?.get?.('content-type') || '').toLowerCase()
      if (ct && (!ct.startsWith('image/') || ct.startsWith('image/svg'))) return null
      return await response.blob()
    } catch { return null }
  }
  async tracks(offset = 0, limit = 100, localOnly = false) {
    const data = await this.json('tracks?offset=' + offset + '&limit=' + limit +
      (localOnly ? '&local_only=1' : '') + '&sort=added')
    return list(data.tracks).map(item)
  }
  async albums(offset = 0, limit = 50, localOnly = false) {
    const data = await this.json('albums?offset=' + offset + '&limit=' + limit +
      (localOnly ? '&local_only=1' : '') + '&sort=added')
    return list(data.albums).map(item)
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
  subscribe(receive, offline, heartbeatMs = 45000) {
    let timer, watchdog, reader, controller, closed = false, delay = 1000
    const clearWatchdog = () => {
      clearTimeout(watchdog)
      watchdog = null
    }
    const armWatchdog = ctrl => {
      clearWatchdog()
      if (!Number.isFinite(heartbeatMs) || heartbeatMs <= 0) return
      watchdog = setTimeout(() => {
        if (closed || controller !== ctrl) return
        ctrl.abort()
        Promise.resolve(reader?.cancel?.()).catch(() => {})
      }, heartbeatMs)
    }
    const reconnect = () => {
      clearWatchdog()
      if (closed) return
      offline()
      if (closed) return
      timer = setTimeout(open, delay)
      delay = Math.min(delay * 2, 30000)
    }
    const open = async () => {
      if (closed) return
      const ctrl = new AbortController()
      controller = ctrl
      armWatchdog(ctrl)
      try {
        const response = await this.request(this.base + '/v1/events', {
          method: 'GET',
          headers: {
            Authorization: 'Bearer ' + this.token,
            Accept: 'text/event-stream'
          },
          signal: ctrl.signal,
          credentials: 'omit', redirect: 'error', cache: 'no-store', referrerPolicy: 'no-referrer'
        })
        if (closed) {
          Promise.resolve(response.body?.cancel?.()).catch(() => {})
          return
        }
        const ok = response.ok ?? (response.status >= 200 && response.status < 300)
        if (!ok) {
          if (response.status === 401 || response.status === 403) {
            clearWatchdog()
            offline()
            closed = true
            return
          }
          Promise.resolve(response.body?.cancel?.()).catch(() => {})
          reconnect()
          return
        }
        if (!response.body?.getReader) {
          reconnect()
          return
        }
        reader = response.body.getReader()
        armWatchdog(ctrl)
        const decoder = new TextDecoder()
        let buffer = '', type = '', data = []
        const dispatch = () => {
          if (!data.length) { type = ''; return }
          const state = eventState({type: type || 'message', data: data.join('\n')})
          if (!closed && state) {
            delay = 1000
            receive(state)
          }
          type = ''
          data = []
        }
        const line = value => {
          if (!value) return dispatch()
          if (value.startsWith(':')) return
          const separator = value.indexOf(':')
          const field = separator < 0 ? value : value.slice(0, separator)
          const content = separator < 0 ? '' : value.slice(separator + (value[separator + 1] === ' ' ? 2 : 1))
          if (field === 'event') type = content
          else if (field === 'data') data.push(content)
        }
        while (!closed) {
          const result = await reader.read()
          if (result.done) {
            buffer += decoder.decode()
            if (buffer) {
              for (const part of buffer.split(/\r\n|\n|\r/)) line(part)
              buffer = ''
            }
            break
          }
          armWatchdog(ctrl)
          buffer += decoder.decode(result.value, {stream:true})
          let match
          while ((match = /\r\n|\n|\r(?!$)/.exec(buffer))) {
            line(buffer.slice(0, match.index))
            buffer = buffer.slice(match.index + match[0].length)
          }
        }
        if (!closed) reconnect()
      } catch (error) {
        if (!closed) reconnect()
      } finally {
        clearWatchdog()
        reader = null
      }
    }
    open()
    return () => {
      closed = true
      clearTimeout(timer)
      clearWatchdog()
      controller?.abort()
      Promise.resolve(reader?.cancel()).catch(() => {})
    }
  }
}
