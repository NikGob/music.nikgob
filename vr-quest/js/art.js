import { clamp } from './spatial.js'

export function palette(bytes) {
  let weight = 0, r = 0, g = 0, b = 0
  for (let i=0; i<bytes.length; i+=4) {
    const [x,y,z,a] = [bytes[i], bytes[i+1], bytes[i+2], bytes[i+3]]
    const w = a * (Math.max(x,y,z)-Math.min(x,y,z))**2
    weight += w
    r += x*w; g += y*w; b += z*w
  }
  if (!weight) return [.36,.65,1]
  const top = Math.max(r,g,b)
  return [r,g,b].map(n => clamp(.19 + .81*n/top,.22,1))
}

export function randomSeed(seed) {
  return () => {
    seed = (Math.imul(seed,1664525)+1013904223) >>> 0
    return seed / 4294967296
  }
}

export function canvas(w,h) {
  const c = document.createElement('canvas')
  c.width = w; c.height = h
  return c
}

const paints = [
  ['#20143f','#ac4781','#ff704f','#ffca75','#31173e','#090d25'],
  ['#030527','#243789','#9278df','#efcffc','#272459','#060c23'],
  ['#01223c','#026887','#1bbfc5','#d1ffef','#054575','#00142c'],
  ['#580e42','#e74e72','#ff9982','#ffecb7','#6b1647','#2f0425'],
  ['#060828','#4435b1','#c769ff','#ffd9fe','#391553','#0a0626'],
  ['#251402','#aa3713','#ff9f35','#fff5a5','#723115','#1b1019']
]

function paint(index) {
  const r = randomSeed(index+186)
  const c = canvas(640,640), g = c.getContext('2d')
  const [night, sky, dusk, light, hills, dark] = paints[index]
  const bg = g.createLinearGradient(0,0,0,640)
  ;[night,sky,dusk,light,dusk,hills,dark].forEach((col,i) => bg.addColorStop([0,.25,.43,.63,.66,.82,1][i],col))
  g.fillStyle = bg
  g.fillRect(0,0,640,640)
  for (let i=0;i<470;i++) {
    g.fillStyle = 'rgba(255,244,235,'+r()*.85+')'
    g.fillRect(r()*640,r()*320,r()*2,r()*2)
  }
  const x = [342,218,360,470,320,228][index], y = [286,200,260,238,270,314][index]
  const size = [144,91,55,126,185,152][index]
  const disc = g.createLinearGradient(0,y-size,0,y+size)
  disc.addColorStop(0,'#fffad6')
  disc.addColorStop(1,light)
  g.fillStyle = disc
  g.shadowColor = light; g.shadowBlur = 65
  g.beginPath(); g.arc(x,y,size,0,7); g.fill()
  g.shadowBlur = 0
  if (index === 4) {
    g.strokeStyle = light; g.lineWidth = 6
    g.beginPath(); g.ellipse(x,y,340,38,-.4,0,7); g.stroke()
  }
  for (let i=0; i<460; i++) {
    g.globalAlpha = r()*.36
    g.fillStyle = r()>.5 ? dusk : light
    g.fillRect(r()*750-100,150+r()*245,140*r(),r()*4)
  }
  // Stacked ridgelines with trees in the foreground and a reflected inlet.
  for (let layer=0;layer<6;layer++) {
    g.globalAlpha = .4+layer*.12
    g.fillStyle = layer < 4 ? hills : dark
    let jitter = 0
    for (let i=0;i<640;i++) {
      jitter = .94*jitter + (r()-.5)*8
      const d = Math.abs(i-x)/320
      const ridge = 334+layer*16 - d*(100+layer*15)
        + 32*Math.sin(i/70+layer*1.6+index)+11*Math.sin(i/24+layer) + jitter
      const base = 390+layer*8
      if (ridge > base) continue
      g.fillRect(i,ridge,1,base-ridge)
      if (layer >= 4 && r()<.46) g.fillRect(i,ridge-r()*18,1,20)
    }
  }
  for (let i=0;i<7000;i++) {
    const h = r()*240
    const px = r()*640
    g.globalAlpha = r()*.7
    g.fillStyle = Math.abs(px-x) < r()*(90+h*.46) ? light : r()>.5 ? dark : hills
    g.fillRect(px,411+h,1+r()*35,1+r()*2)
  }
  for (let side of [-1,1]) {
    g.fillStyle = dark; g.globalAlpha = 1
    for (let i=0;i<235;i++) {
      const px = side<0 ? i : 640-i, level = 510+i*.57+10*Math.sin(i*.05)
      g.fillRect(px,level,2,200)
      if (r()>.19) continue
      const h = (1-i/235)*(.3+r())*250
      for (let j=0;j<h;j++) {
        const a = j*(.015+.155*r())
        g.fillRect(px-a,level-h+j,a*2+1,2)
      }
    }
  }
  const pixels = g.getImageData(0,0,640,640)
  for (let i=0;i<pixels.data.length;i+=4) {
    const n = (r()-.5)*19
    for (let j=0;j<3;j++) pixels.data[i+j] += n
  }
  g.putImageData(pixels,0,0)
  return c
}

export class Artwork {
  cache = new Map()
  revision = 0
  get(item,api) {
    const url = api?.cover(item)
    const index = item?.art ?? ((item?.title || '').charCodeAt(0) || 0)%6
    const key = url || index
    if (this.cache.has(key)) return this.cache.get(key)
    const record = { image: url ? this.get({art:index}).image : paint(index) }
    if (this.cache.size >= 48) this.cache.delete(this.cache.keys().next().value)
    this.cache.set(key,record)
    if (url && typeof api?.fetchCover === 'function') {
      api.fetchCover(item).then(blob => {
        if (!blob) return
        const objectUrl = URL.createObjectURL(blob)
        const image = new Image()
        const release = () => URL.revokeObjectURL(objectUrl)
        image.onload = () => {
          try {
            const c = canvas(640,640)
            c.getContext('2d').drawImage(image,0,0,640,640)
            record.image = c
            record.tint = null
            this.revision++
          } finally { release() }
        }
        image.onerror = release
        image.src = objectUrl
      }).catch(() => {})
    }
    return record
  }
  tint(item,api) {
    const art = this.get(item,api)
    if (!art.tint) {
      const g = canvas(32,32).getContext('2d')
      g.drawImage(art.image,0,0,32,32)
      art.tint = palette(g.getImageData(0,0,32,32).data)
    }
    return art.tint
  }
}
