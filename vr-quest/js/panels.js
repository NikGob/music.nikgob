import { icons, layout, t, deck, kinds } from './ui.js'
import { canvas } from './art.js'
import { clamp } from './spatial.js'

const mint = '#84ffe1', white = '#f6f7ff', muted = '#b7bfd6', soft = '#ffffff10'
const paths = new Map()
const font = (size,weight) => weight + ' ' + size + 'px "Segoe UI", "Carmel UI Hebrew", Arial, sans-serif'
const time = ms => Math.floor(ms/60000) + ':' + String(Math.floor(ms/1000)%60).padStart(2,'0')

class Paint {
  constructor(p,state) {
    this.c = canvas(p.w,p.h)
    this.g = this.c.getContext('2d')
    this.p = p
    this.s = state
    this.T = key => t(key,state.lang)
  }
  rect(x,y,w,h,r,color) {
    const g = this.g
    g.fillStyle = color
    g.beginPath(); g.roundRect(x,y,w,h,r); g.fill()
  }
  icon(name,x,y,size,color=white) {
    const g = this.g
    if (!paths.has(name)) paths.set(name,new Path2D(icons[name]))
    g.save()
    g.translate(x-size/2,y-size/2); g.scale(size/24,size/24)
    g.lineWidth = 1.8; g.lineCap = g.lineJoin = 'round'
    g.strokeStyle = g.fillStyle = color
    if (['play','pause','next','previous'].includes(name)) g.fill(paths.get(name))
    else g.stroke(paths.get(name))
    g.restore()
  }
  text(str,x,y,size,color=white,weight=500,align='center',max=Infinity) {
    const g = this.g
    g.textAlign = align; g.textBaseline = 'middle'
    g.font = font(size,weight); g.fillStyle = color
    let label = str ?? ''
    if (g.measureText(label).width > max) {
      let n = Math.floor(max/size*2)
      while (n > 0 && g.measureText(label.slice(0,n)+'…').width>max) n--
      label = label.slice(0,n)+'…'
    }
    g.fillText(label,x,y)
  }
  image(item,x,y,w) {
    const g = this.g
    g.save()
    g.beginPath(); g.roundRect(x,y,w,w,w*.078); g.clip()
    g.drawImage(this.s.art.get(item,this.s.player.api).image,x,y,w,w)
    g.lineWidth = 3; g.strokeStyle = '#ffffff35'; g.stroke()
    g.restore()
  }
  box(b,selected=false,r=40,fill=soft) {
    const hover = this.s.hover[this.p.id] === b.id
    this.rect(b.x,b.y,b.w,b.h,r,hover?'#ffffff30':selected?'#67ffdc26':fill)
  }
  draw() {
    this.g.clearRect(0,0,this.c.width,this.c.height)
    this.regions = layout(this.p.id,this.s)
    this[this.p.id]()
  }
  deck() {
    const { player, hover, dim, mode, drag } = this.s
    const song = player.current
    const st = player.settings
    const active = player.playing
    const pos = drag?.id === 'seek' ? drag.ratio*player.duration : player.position
    const vol = drag?.id === 'volume' ? drag.ratio : st.muted ? 0 : st.volume
    const badge = player.offline ? 'offline' : player.api ? 'LAN' : 'demo'
    this.box(deck[0])
    this.icon(player.remote?'speaker':'headphones',88,76,39,mint)
    this.text(this.T(player.remote?'remote':'local'),190,75,29,white,600)
    this.icon('down',276,76,27,muted)
    this.box(deck[1],false,40,'#00000000')
    this.rect(492,69,14,14,7,player.offline?'#ff8b89':mint)
    this.text(this.T(badge),564,75,29,muted,600)
    this.rect(754,38,298,76,38,soft)
    for (const b of deck.slice(2,5)) {
      const on = b.id === mode || (b.id === 'dim' && dim)
      this.box(b,on,40,'#00000000')
      const x = b.x+b.w/2
      if (b.id === 'dim') this.icon('dim',x,76,39,on?mint:white)
      else this.text(b.id.toUpperCase(),x,76,28,on?mint:white,600)
    }
    this.image(this.s.cover || song,310,134,480)
    this.text(song?.title || this.T('choose'),550,668,62,white,700,'center',1000)
    this.text(song ? [song.artists.join(', '),song.album].filter(Boolean).join('   ·   ') : 'music.nikgob',
      550,730,35,muted,500,'center',965)
    const slider = (x,y,w,ratio,id) => {
      const end = clamp(ratio || 0)*w
      this.rect(x,y-5,w,10,5,'#ffffff3b')
      this.rect(x,y-5,end,10,5,mint)
      const size = hover.deck === id || drag?.id === id ? 32 : 23
      this.rect(x+end-size/2,y-size/2,size,size,size/2,white)
    }
    slider(91,793,918,pos/player.duration,'seek')
    this.text(time(pos),90,837,27,muted,500,'left')
    this.text(time(player.duration),1010,837,27,muted,500,'right')
    for (const b of deck.slice(6,11)) {
      const x = b.x+b.w/2
      const on = b.id==='shuffle' && st.shuffle || b.id==='repeat' && st.repeat!=='off'
      if (b.id === 'toggle') {
        this.g.shadowColor = '#63fdd466'; this.g.shadowBlur = 35
        this.rect(b.x,b.y,b.w,b.h,77,hover.deck===b.id?white:mint)
        this.g.shadowBlur = 0
        this.icon(active?'pause':'play',x,912,76,'#092433')
      } else {
        this.box(b,false,58,'#00000000')
        const skip = ['previous','next'].includes(b.id)
        this.icon(b.id,x,912,skip?65:48,on?mint:skip?white:muted)
        if (b.id==='repeat' && st.repeat==='one') this.text('1',x,912,18,mint,700)
      }
    }
    this.icon('volume',320,1031,41,muted)
    slider(368,1031,390,vol,'volume')
    this.text(Math.round(vol*100)+'%',824,1031,28,muted)
  }
  footer(label) {
    this.rect(54,887,792,2,1,'#ffffff1c')
    this.text(label,65,939,29,muted,500,'left',498)
    for (const b of this.regions.filter(b => ['up','down'].includes(b.id))) {
      this.box(b)
      this.icon(b.id,b.x+60,938,43)
    }
  }
  library() {
    const { kind,rows,query,detail,typing,letters,draft,offset,items,loading,player } = this.s
    if (typing) {
      this.icon('back',79,81,48)
      this.text(this.T('search'),151,81,42,white,600,'left')
      this.text(this.T('clear'),787,81,29,mint)
      this.rect(44,150,812,114,30,soft)
      this.text(draft+'│',80,206,43,mint,500,'left',742)
      for (const b of this.regions.slice(2)) {
        this.box(b,b.id==='submit',22)
        const label = {lang:letters.toUpperCase(),space:'␣',erase:'⌫',submit:'OK'}[b.id] || b.id.slice(4)
        this.text(label,b.x+b.w/2,b.y+b.h/2,40)
      }
      return
    }
    const sub = detail || query
    this.icon(sub?'back':'library',80,78,49,mint)
    this.text(sub || this.T('library'),130,76,46,white,650,'left',585)
    for (const b of this.regions) {
      const idx = Number(b.id.slice(3))
      if (kinds.includes(b.id)) {
        this.box(b,kind===b.id,38,'#00000000')
        this.text(this.T(b.id),b.x+b.w/2,181,30,kind===b.id?mint:muted,600)
      } else if (b.id==='search') {
        this.box(b); this.icon('search',799,78,46)
      } else if (b.id==='more') {
        this.box(b); this.text(this.T('more'),450,b.y+58,34,mint)
      } else if (b.id.startsWith('row')) {
        const row = rows[idx], y = b.y+58
        const current = player.current?.id === row.id
        this.box(b,current,24,'#00000000')
        this.image(row,58,y-46,92)
        this.text(row.title || row.name,178,y-21,37,current?mint:white,600,'left',517)
        this.text(row.artists?.join(', ') || this.T('playlist'),178,y+25,29,muted,400,'left',517)
        if (current) {
          for (let j=0;j<5;j++) {
            const h = [19,34,48,25,39][j]
            this.rect(744+j*13,y-h/2,7,h,4,mint)
          }
        } else this.text(row.duration_ms?time(row.duration_ms):'›',812,y,row.duration_ms?29:49,muted,500,'right')
      }
    }
    if (!rows.length) this.text(this.T(loading?'loading':'empty'),450,513,38,muted)
    this.footer(items.length ? (offset+1)+' – '+(offset+rows.length)+'   /   '+items.length : '')
  }
  lyrics() {
    const { lines, manual, line, player } = this.s
    this.icon('lyrics',79,79,49,mint)
    this.text(this.T('lyrics'),129,77,46,white,650,'left',444)
    this.box(this.regions[0],true)
    const timed = lines[0]?.start_ms != null
    this.text(this.T(!timed?'plain':manual==null?'sync':'manual'),717,81,29,mint,600)
    if (!lines.length) this.text(this.T('noLyrics'),450,505,39,muted)
    this.footer(timed ? time(player.position)+'   /   '+time(player.duration) :
      lines.length ? String((manual ?? Math.max(line,0))+1)+' / '+lines.length : '')
  }
}

// A fixed nine-row atlas follows the viewport. The GPU moves and softens
// individual lines without repainting glyphs during a spring transition.
export class Stage {
  c = canvas(1100,9*148)
  g = this.c.getContext('2d')
  update(lines,center,active) {
    if (this.lines === lines && this.center === center && this.active === active) return false
    Object.assign(this,{lines,center,active})
    const g = this.g
    g.clearRect(0,0,this.c.width,this.c.height)
    g.textAlign = 'center'; g.textBaseline = 'middle'
    for (let row=0; row<9; row++) {
      const i = center+row-4, line = lines[i]
      if (!line) continue
      const focus = i===active
      g.font = font(focus?61:52,focus?700:500)
      g.fillStyle = focus?mint:white
      const y = row*148+74
      const str = line.text.trim()
      if (g.measureText(str).width < 1040) g.fillText(str,550,y)
      else {
        const split = str.indexOf(' ',Math.floor(str.length*.36))
        const k = split>0 && split<str.length*.7 ? split : Math.floor(str.length/2)
        g.fillText(str.slice(0,k),550,y-32,1030)
        g.fillText(str.slice(k).trim(),550,y+32,1030)
      }
    }
    return true
  }
}
export { Paint }
