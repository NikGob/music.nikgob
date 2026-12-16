import { clamp, pose, ray, projection, multiply, inverse, recenter } from './spatial.js'
import { reduceInput, pulse } from './ui.js'

export class Controls {
  constructor(canvas,renderer,act,fail) {
    Object.assign(this,{canvas,renderer,act,fail,s:renderer.s})
    this.keys = new Set()
    this.inputs = new Map()
    this.reset()
    this.desktop()
    this.previewId = requestAnimationFrame(this.preview)
  }
  reset() {
    this.yaw = this.pitch = this.targetYaw = this.targetPitch = 0
    this.z = this.targetZ = 1.03
    this.anchor = null
    this.s.hover = {}
    this.s.drag = null
    this.pointer = null
  }
  update(time) {
    const dt = clamp((time-(this.last ?? time))/1000,0,.1)
    this.last = time
    this.s.tick()
    this.renderer.update(time/1000,dt)
    return dt
  }
  preview = time => {
    if (this.session) return
    const {canvas,renderer} = this, gl = renderer.gl
    const dt = this.update(time)
    const scale = Math.min(1.7,devicePixelRatio,2400/innerWidth)
    const width = Math.round(innerWidth*scale),height = Math.round(innerHeight*scale)
    if (canvas.width!==width || canvas.height!==height) {
      canvas.width=width; canvas.height=height
    }
    const key = c => Number(this.keys.has(c))
    this.targetYaw += (key('d')-key('a'))*dt
    this.targetZ = clamp(this.targetZ+(key('s')-key('w'))*dt,-.45,3)
    const blend = 1-Math.exp(-dt*13)
    this.yaw += (this.targetYaw-this.yaw)*blend
    this.pitch += (this.targetPitch-this.pitch)*blend
    this.z += (this.targetZ-this.z)*blend
    const aspect = width/height
    this.fov = Math.max(.428, .836/Math.max(.88,aspect))
    this.eye = pose([.32*Math.sin(this.yaw),.08,this.z+.32*(1-Math.cos(this.yaw))],this.yaw,this.pitch-.092)
    gl.bindFramebuffer(gl.FRAMEBUFFER,null)
    gl.viewport(0,0,width,height)
    renderer.draw(this.eye,projection(aspect,this.fov))
    this.previewId = requestAnimationFrame(this.preview)
  }
  point(e) {
    if (!this.eye) return null
    const x = (2*e.clientX-innerWidth)/innerHeight
    const y = 1-2*e.clientY/innerHeight
    return this.renderer.pick(ray(this.eye,x*this.fov,y*this.fov))
  }
  press(hit,owner) {
    if (this.s.dim) { this.act('dim'); return }
    if (!hit?.id) return
    if (['volume','seek'].includes(hit.id)) this.s.drag = {...hit,owner}
    else this.act(hit.id,hit)
  }
  drag(hit,owner,release=false) {
    const d = this.s.drag
    if (!d || d.owner!==owner) return
    if (hit?.panel==='deck') d.ratio = clamp((hit.x-d.box.x)/d.box.w)
    if (release) {
      this.s.drag = null
      this.act(d.id,d)
    } else if (d.id==='volume' && !this.s.player.remote) this.act('volume',d)
  }
  desktop() {
    const c = this.canvas
    c.onpointerdown = e => {
      if (this.session || e.button !== 0) return
      c.setPointerCapture(e.pointerId)
      const hit = this.point(e)
      this.pointer = {x:e.clientX,y:e.clientY,yaw:this.targetYaw,pitch:this.targetPitch,hit}
      if (['volume','seek'].includes(hit?.id)) this.press(hit,c)
    }
    c.onpointermove = e => {
      const hit = this.point(e), p = this.pointer
      this.s.hover = hit?.id ? {[hit.panel]:hit.id} : {}
      c.style.cursor = this.s.dim || hit?.id ? 'pointer' : p?'grabbing':'grab'
      if (!p) return
      if (this.s.drag) return this.drag(hit,c)
      const x = e.clientX-p.x,y = e.clientY-p.y
      if (Math.hypot(x,y)>6) p.moved = true
      if (!p.moved) return
      this.targetYaw = p.yaw - x*.003
      this.targetPitch = clamp(p.pitch+y*.003,-1,1)
    }
    c.onpointerup = e => {
      const p = this.pointer
      this.pointer = null
      if (this.s.drag) this.drag(this.point(e),c,true)
      else if (p && !p.moved) this.press(p.hit,c)
    }
    c.onpointercancel = () => {this.s.drag = this.pointer = null}
    c.onpointerleave = () => {this.s.hover = {}}
    c.onwheel = e => {
      e.preventDefault()
      const panel = this.point(e)?.panel
      if (panel?.startsWith('card')) this.act(e.deltaY>0?'next':'previous',{panel})
      else if (['library','lyrics'].includes(panel)) this.act(e.deltaY>0?'down':'up',{panel})
      else this.targetZ = clamp(this.targetZ+e.deltaY*.0017,-.45,3)
    }
    window.addEventListener('keydown',e => {
      if (document.querySelector('dialog[open]') || this.session || e.ctrlKey || e.metaKey || e.altKey) return
      const k = e.code
      if (k==='Space') e.preventDefault()
      if (e.repeat) return
      if (this.s.typing) {
        if (k==='Enter') this.act('submit')
        else if (k==='Escape') this.act('cancel')
        else if (k==='Backspace') this.act('erase')
        else if (e.key.length===1) this.act('key-'+e.key)
        return
      }
      if (k==='Space') this.act('toggle')
      else if (k==='Escape' && this.s.dim) this.act('dim')
      else if (k==='KeyR') this.reset()
      else if (k==='ArrowRight' || k==='ArrowLeft') this.act(k==='ArrowRight'?'next':'previous')
      if (['KeyW','KeyA','KeyS','KeyD'].includes(k)) this.keys.add(k.slice(3).toLowerCase())
    })
    window.addEventListener('keyup',e => this.keys.delete(e.code.slice(3).toLowerCase()))
    window.addEventListener('blur',() => this.keys.clear())
  }
  async enter(mode) {
    if (this.session) return this.session.end()
    if (mode==='preview') return this.reset()
    if (!navigator.xr || this.pending) return this.fail({code:'xr'})
    this.pending = true
    let session
    try {
      session = await navigator.xr.requestSession(mode==='mr'?'immersive-ar':'immersive-vr',
        {requiredFeatures:['local'],optionalFeatures:['hand-tracking','local-floor']})
      cancelAnimationFrame(this.previewId)
      this.session = session
      session.addEventListener('end',() => {
        this.session = null
        this.inputs.clear()
        this.s.mode = 'preview'
        this.reset()
        this.previewId = requestAnimationFrame(this.preview)
      },{once:true})
      const gl = this.renderer.gl
      await gl.makeXRCompatible()
      this.layer = new XRWebGLLayer(session,gl,{alpha:true,antialias:false,depth:false,framebufferScaleFactor:.95})
      session.updateRenderState({baseLayer:this.layer,depthNear:.03,depthFar:60})
      this.space = await session.requestReferenceSpace('local')
      this.space.onreset = () => {this.anchor=null}
      const target = [120,90].find(rate=>session.supportedFrameRates?.includes(rate))
      if (target) session.updateTargetFrameRate?.(target).catch(()=>{})
      if (this.layer.fixedFoveation != null) this.layer.fixedFoveation = .35
      this.s.mode = mode
      this.keys.clear()
      this.reset()
      for (const type of ['selectstart','selectend','squeezestart']) {
        session.addEventListener(type,e => this.input(e.inputSource,e,e.frame))
      }
      session.addEventListener('inputsourceschange',e => {
        for (const source of e.removed) {
          this.inputs.delete(source)
          if (this.s.drag?.owner===source) this.s.drag=null
        }
      })
      session.requestAnimationFrame(this.frame)
    } catch {
      if (session && this.session===session) await session.end().catch(()=>{})
      this.fail({code:'xr'})
    } finally { this.pending=false }
  }
  input(source,event,frame,hit) {
    const {state,action} = reduceInput(this.inputs.get(source),event)
    this.inputs.set(source,state)
    if (!action) return
    if (action==='center') {this.anchor=null; return}
    if (!hit && this.anchor) hit = this.aim(frame,source)?.hit
    if (action==='press') {
      this.press(hit,source)
      if (hit?.id) pulse(source)
    } else if (action==='release') this.drag(hit,source,true)
    else this.act(action,hit || {})
  }
  aim(frame,source) {
    // WebXR supplies the calibrated index/pinch pointing pose for tracked hands.
    const pose = frame.getPose(source.targetRaySpace,this.space)
    if (!pose) return
    const r = ray(multiply(this.local,pose.transform.matrix))
    const hit = this.renderer.pick(r)
    return {start:r.origin,end:hit?.hit || r.origin.map((x,i)=>x+2.6*r.direction[i]),hit}
  }
  frame = (time,frame) => {
    const {session,space,layer,s} = this
    if (session!==frame.session) return
    session.requestAnimationFrame(this.frame)
    const head = frame.getViewerPose(space)
    if (!head) return
    if (!this.anchor) {
      this.anchor = recenter(head.transform.matrix)
      this.local = inverse(this.anchor)
    }
    const beams = []
    s.hover = {}
    for (const source of session.inputSources) {
      const aim = this.aim(frame,source)
      if (!aim) continue
      beams.push(aim)
      const hit = aim.hit
      if (hit?.id) s.hover[hit.panel] = hit.id
      this.drag(hit,source)
      const axes = source.gamepad?.axes
      if (axes?.length) this.input(source,{type:'stick',time,x:axes[axes.length-2],y:axes[axes.length-1]},frame,hit)
    }
    this.update(time)
    const gl = this.renderer.gl
    gl.bindFramebuffer(gl.FRAMEBUFFER,layer.framebuffer)
    gl.clearColor(0,0,0,0)
    gl.clear(gl.COLOR_BUFFER_BIT)
    for (const view of head.views) {
      const v = layer.getViewport(view)
      gl.viewport(v.x,v.y,v.width,v.height)
      this.renderer.draw(multiply(this.local,view.transform.matrix),view.projectionMatrix,beams)
    }
  }
}
