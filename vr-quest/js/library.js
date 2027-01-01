import { demo, mixes } from './demo.js'
import { clamp } from './spatial.js'
import { activeLine } from './lyrics.js'
import { Artwork } from './art.js'
import { Player, Sound } from './audio.js'

function albumsOf(tracks) {
  const albums = new Map()
  for (const track of tracks) {
    if (track.album_id && !albums.has(track.album_id)) {
      albums.set(track.album_id, { ...track, id:track.album_id,title:track.album,duration_ms:null })
    }
  }
  return [...albums.values()]
}

export class Room {
  art = new Artwork()
  hover = {}
  lines = []
  line = -1
  manual = null
  mode = 'preview'
  dim = false
  kind = 'track'
  letters = 'ru'
  query = ''
  items = []
  rows = []
  albums = []
  offset = 0
  libraryVersion = 0
  request = 0
  carousel = 0
  constructor(lang,failed) {
    this.lang = lang
    this.failed = failed
    this.player = new Player(new Sound(), () => this.updateTrack(),failed)
    this.reset()
  }
  reset(api,initial) {
    this.art = new Artwork()
    this.track = null
    this.lines = []
    this.cover = null
    this.manual = null
    this.line = -1
    this.kind = 'track'
    this.player.reset(api,initial)
    this.updateTrack()
    this.seed = api ? [] : demo
    this.playlists = api ? [] : mixes
    this.albums = albumsOf(this.seed)
    this.carousel = 0
    this.browse('track')
    if (api) this.populate(api).catch(this.failed)
  }
  async populate(api) {
    const playlists = await api.playlists()
    if (api !== this.player.api) return
    this.playlists = playlists
    const first = playlists.find(p => p.track_count)
    let seed = first ? (await api.detail('playlist', first.id)).items : []
    if (api !== this.player.api) return
    if (!seed.length && typeof api.tracks === 'function') {
      seed = await api.tracks(0, 100, !this.player.remote).catch(() => [])
      if (api !== this.player.api) return
    }
    if (!seed.length) {
      seed = await api.queue().catch(() => [])
      if (api !== this.player.api) return
    }
    this.seed = seed
    let albums = albumsOf(this.seed)
    if (!albums.length && typeof api.albums === 'function') {
      albums = await api.albums(0, 50, !this.player.remote).catch(() => [])
      if (api !== this.player.api) return
    }
    this.albums = albums
    if (!this.player.remote && !this.player.current) {
      this.player.tracks = this.seed.filter(song => song.local)
      this.player.index = this.player.tracks.length ? 0 : -1
      this.updateTrack()
    }
    if (!this.query && !this.detail && !this.typing) await this.browse(this.kind)
  }
  updateTrack() {
    const { current,api,remote } = this.player
    if (this.track === current) return
    if (current && current.id === this.track?.id && remote === this.wasRemote) return
    this.wasRemote = remote
    this.track = current
    this.cover = null
    this.manual = null
    this.line = -1
    this.lines = current?.lines || []
    if (this.kind === 'queue' && !this.typing) this.browse('queue',this.query)
    if (!api || !current) return
    const same = () => this.track === current && this.player.api === api
    api.lyrics(current.id).then(lines => { if (same()) this.lines = lines }).catch(() => {})
    if (remote && api.has('media')) {
      api.track(current.id).then(track => { if (same()) this.cover = track }).catch(() => {})
    }
  }
  tick() {
    this.player.tick()
    this.line = activeLine(this.lines,this.player.position)
  }
  refresh() {
    this.offset = clamp(this.offset,0,Math.max(0,this.items.length-5+Number(!!this.more)))
    this.rows = this.items.slice(this.offset,this.offset+5)
    this.libraryVersion++
  }
  async browse(kind,query='',detail=null) {
    const {api,remote,tracks} = this.player
    const request = ++this.request
    Object.assign(this,{kind,query,detail:detail?.name || detail?.title,typing:false,offset:0,
      items:[],more:false,loading:true})
    this.refresh()
    const filter = list => list.filter(row =>
      [row.title,row.name,row.album,...(row.artists || [])].join(' ').toLowerCase().includes(query.toLowerCase()))
    const fetchPage = async offset => {
      if (detail) {
        if (api) return api.detail(kind,detail.id,offset)
        return {items:detail.tracks || demo.filter(t => t.album_id===detail.id)}
      }
      if (kind==='queue') return {items:filter(remote ? await api.queue() : tracks)}
      if (api && query) return api.search(query,kind,offset)
      return {items:filter(kind==='playlist' ? this.playlists : kind==='album' ? this.albums : this.seed)}
    }
    this.load = async () => {
      if (request !== this.request) return
      this.loading = true
      try {
        const {items,more} = await fetchPage(this.items.length)
        if (request !== this.request) return
        this.items.push(...items)
        this.more = !!more
      } catch (e) {
        if (request === this.request) this.failed(e)
      } finally {
        if (request === this.request) { this.loading = false; this.refresh() }
      }
    }
    await this.load()
  }
  scroll(panel,step) {
    if (panel === 'lyrics') {
      this.manual = clamp((this.manual ?? Math.max(0,this.line))+step,0,Math.max(0,this.lines.length-1))
    } else {
      this.offset += step
      this.refresh()
      if (this.more && !this.loading && this.rows.length<5) this.load()
    }
  }
  async row(i) {
    const item = this.rows[i]
    if (!item) return
    if (this.detail || ['track','queue'].includes(this.kind)) return this.player.launch(this.items,this.offset+i)
    return this.browse(this.kind,this.query,item)
  }
}
