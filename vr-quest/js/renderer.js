import * as shader from './shaders.js'
import { panels, multiply, inverse, intersect } from './spatial.js'
import { attenuation, spring, lastStarted } from './lyrics.js'
import { Paint, Stage } from './panels.js'
import { randomSeed } from './art.js'
import { hit, t } from './ui.js'

function program(gl, vertex, fragment) {
  const id = gl.createProgram()
  for (const [type,src] of [[gl.VERTEX_SHADER,vertex],[gl.FRAGMENT_SHADER,fragment]]) {
    const s = gl.createShader(type)
    gl.shaderSource(s,src)
    gl.compileShader(s)
    if (!gl.getShaderParameter(s,gl.COMPILE_STATUS)) throw Error(gl.getShaderInfoLog(s))
    gl.attachShader(id,s)
    gl.deleteShader(s)
  }
  gl.linkProgram(id)
  if (!gl.getProgramParameter(id,gl.LINK_STATUS)) throw Error(gl.getProgramInfoLog(id))
  const p = {id}
  for (let i=0;i<gl.getProgramParameter(id,gl.ACTIVE_UNIFORMS);i++) {
    const name = gl.getActiveUniform(id,i).name
    p[name] = gl.getUniformLocation(id,name)
  }
  return p
}

function noise(gl) {
  const r = randomSeed(77), data = new Uint8Array(512*512*4)
  for (let i=0;i<data.length;i+=4) {
    data[i] = r()*255
    data[i+1] = r()>.995 ? 255 : 0
    data[i+2] = r()*255
    data[i+3] = r()>.999 ? 255 : 0
  }
  const tex = gl.createTexture()
  gl.bindTexture(gl.TEXTURE_2D,tex)
  gl.texImage2D(gl.TEXTURE_2D,0,gl.RGBA,512,512,0,gl.RGBA,gl.UNSIGNED_BYTE,data)
  gl.texParameteri(gl.TEXTURE_2D,gl.TEXTURE_MIN_FILTER,gl.LINEAR)
  return tex
}

export class Renderer {
  scroll = {value:0,speed:0}
  stage = new Stage()
  glyphs = Array.from({length:9},(_,i)=>({
    id:'lyrics', angle:panels[2].angle, arc:.543, height:.128, w:1100,h:148,i
  }))
  dim = 0
  rotation = 0
  constructor(canvas,s) {
    const gl = canvas.getContext('webgl2',{alpha:true,antialias:false,depth:false,premultipliedAlpha:true})
    if (!gl) throw Error(t('webgl',s.lang))
    this.gl = gl
    this.s = s
    this.sky = program(gl,shader.skyVertex,shader.skyFragment)
    this.glass = program(gl,shader.arcVertex,shader.glassFragment)
    this.line = program(gl,shader.arcVertex,shader.lineFragment)
    this.beam = program(gl,shader.beamVertex,shader.beamFragment)
    this.field = noise(gl)
    this.views = panels.map(p => new Paint(p,s))
    this.cards = Array.from({length:5}, (_,i) => new Paint({
      id:'card'+i, radius:1.75, y:-.887, height:.268, arc:.268/1.75, w:256,h:256
    },s))
    this.toast = new Paint({id:'toast',radius:1.74,y:.78,height:.135,arc:.89,w:1500,h:130},s)
    gl.pixelStorei(gl.UNPACK_PREMULTIPLY_ALPHA_WEBGL,true)
    gl.enable(gl.BLEND)
    gl.blendFunc(gl.ONE,gl.ONE_MINUS_SRC_ALPHA)
  }
  upload(view) {
    const gl = this.gl
    if (!view.tex) {
      view.tex = gl.createTexture()
      gl.bindTexture(gl.TEXTURE_2D,view.tex)
      for (const axis of [gl.TEXTURE_WRAP_S,gl.TEXTURE_WRAP_T]) gl.texParameteri(gl.TEXTURE_2D,axis,gl.CLAMP_TO_EDGE)
      gl.texParameteri(gl.TEXTURE_2D,gl.TEXTURE_MIN_FILTER,gl.LINEAR_MIPMAP_LINEAR)
      gl.texImage2D(gl.TEXTURE_2D,0,gl.RGBA,gl.RGBA,gl.UNSIGNED_BYTE,view.c)
    } else {
      gl.bindTexture(gl.TEXTURE_2D,view.tex)
      gl.texSubImage2D(gl.TEXTURE_2D,0,0,0,gl.RGBA,gl.UNSIGNED_BYTE,view.c)
    }
    gl.generateMipmap(gl.TEXTURE_2D)
  }
  pick(ray) {
    if (this.s.dim) return null
    for (const glyph of this.glyphs) {
      if (!glyph.visible) continue
      const match = intersect(ray,glyph)
      if (match) return {...match,id:'line',row:glyph.index}
    }
    for (const view of this.pickable || []) {
      const match = intersect(ray,view.p)
      if (!match) continue
      const {x,y,panel} = match
      if (view.item) return {...match,id:panel,item:view.item}
      return {...match,...hit(view.regions,x,y)}
    }
    return null
  }
  update(time,dt) {
    const s = this.s, p = s.player, st = p.settings
    this.time = time
    this.dim += (Number(s.dim)-this.dim)*(1-Math.exp(-dt*7))
    this.tint = s.art.tint(s.cover || p.current,p.api)
    this.energy = p.sound.sample(dt,p.remote,p.playing,p.position,p.current?.bpm)
    const keys = [
      [s.libraryVersion,s.art.revision,s.typing,s.letters,s.draft,p.current?.id],
      [p.current?.id,s.art.revision,s.cover?.cover,p.remote,p.offline,!!p.api,p.playing,
        st.shuffle,st.repeat,st.volume,st.muted,p.duration,Math.floor(p.position/500),s.drag?.id,s.drag?.ratio,s.dim,s.mode],
      [s.lines.length,s.manual,Math.floor(p.position/1000),p.duration]
    ]
    for (const [i,v] of this.views.entries()) {
      const key = [s.lang,s.hover[v.p.id],...keys[i]].join('|')
      if (key !== v.key) {
        if (s.drag && v.p.id==='deck' && time-v.updated < 1/24) continue
        v.draw()
        this.upload(v)
        v.key = key
        v.updated = time
      }
    }
    this.pickable = [...this.views]
    this.rotation *= Math.exp(-dt*8)
    for (const [i,card] of this.cards.entries()) {
      const n = s.albums.length
      card.item = i<n ? s.albums[(s.carousel+i)%n] : null
      if (!card.item) continue
      this.pickable.push(card)
      const k = i-(Math.min(n,5)-1)/2+this.rotation
      card.p.angle = k*.184
      card.p.y = -.872-.008*Math.abs(k)+.007*Math.sin(time*.7+i)
      card.p.radius = s.hover[card.p.id] ? 1.65 : 1.75+.016*Math.abs(k)
      if (card.last !== card.item || card.revision !== s.art.revision) {
        card.last = card.item
        card.revision = s.art.revision
        card.g.clearRect(0,0,256,256)
        card.image(card.item,6,6,244)
        this.upload(card)
      }
    }
    if (s.message && this.toast.last !== s.message) {
      this.toast.last = s.message
      this.toast.p.angle = 0
      this.toast.g.clearRect(0,0,1500,130)
      this.toast.text(s.message,750,65,48,undefined,600,'center',1440)
      this.upload(this.toast)
    }
    const target = s.manual ?? Math.max(0,s.line<0 ? lastStarted(s.lines,p.position) : s.line)
    if (Math.abs(target-this.scroll.value)>5) Object.assign(this.scroll,{value:target,speed:0})
    spring(this.scroll,target,dt)
    if (this.stage.update(s.lines,Math.round(this.scroll.value),s.line)) this.upload(this.stage)
    for (const glyph of this.glyphs) {
      glyph.index = this.stage.center+glyph.i-4
      const delta = glyph.index-this.scroll.value
      const {depth,opacity,blur} = attenuation(delta)
      glyph.visible = !!s.lines[glyph.index] && opacity>=.08
      glyph.radius = 1.71+depth
      glyph.y = -.01-delta*.139
      glyph.opacity = opacity
      glyph.blur = blur
    }
  }
  draw(eye,projection,beams=[]) {
    const gl = this.gl, mr = this.s.mode==='mr'
    const vp = multiply(projection,inverse(eye))
    const use = prog => {
      gl.useProgram(prog.id)
      gl.uniformMatrix4fv(prog.vp ?? null,false,vp)
    }
    const light = prog => {
      gl.uniform1f(prog.time,this.time)
      gl.uniform3fv(prog.tint,this.tint)
      gl.uniform3fv(prog.energy,this.energy)
      gl.uniform1f(prog.dim,this.dim)
    }
    if (!mr) {
      const sky = this.sky
      gl.useProgram(sky.id)
      light(sky)
      gl.uniformMatrix4fv(sky.eye,false,eye)
      gl.uniformMatrix4fv(sky.projection,false,projection)
      gl.uniform3fv(sky.origin,eye,12,3)
      gl.bindTexture(gl.TEXTURE_2D,this.field)
      gl.drawArrays(gl.TRIANGLES,0,3)
    }
    const arc = (prog,angle,width,radius,h,y) => {
      gl.uniform4f(prog.arc,angle,width,radius,h)
      gl.uniform1f(prog.centerY,y)
      gl.drawArrays(gl.TRIANGLE_STRIP,0,130)
    }
    const glass = this.glass
    use(glass)
    light(glass)
    gl.uniform1i(glass.mr,mr)
    const panel = ({p,tex}) => {
      gl.uniform1f(glass.aspect,p.w/p.h)
      gl.uniform1i(glass.deck,p.id==='deck')
      gl.bindTexture(gl.TEXTURE_2D,tex)
      arc(glass,p.angle,p.arc,p.radius,p.height,p.y)
    }
    for (const view of this.pickable) if (this.dim<.999 || view.p.id==='deck') panel(view)
    if (this.s.message) panel(this.toast)
    const line = this.line, stage = this.stage
    use(line)
    gl.bindTexture(gl.TEXTURE_2D,stage.tex)
    for (const glyph of this.glyphs) {
      if (!glyph.visible) continue
      gl.uniform3f(line.row,glyph.i,glyph.opacity,glyph.blur)
      arc(line,glyph.angle,glyph.arc,glyph.radius,glyph.height,glyph.y)
    }
    if (beams.length) {
      const b = this.beam
      use(b)
      for (const {start,end} of beams) {
        gl.uniform3fv(b.start,start); gl.uniform3fv(b.end,end)
        gl.uniform1f(b.dotSize,1)
        gl.drawArrays(gl.LINES,0,2)
        gl.uniform1f(b.dotSize,15)
        gl.drawArrays(gl.POINTS,1,1)
      }
    }
  }
}
