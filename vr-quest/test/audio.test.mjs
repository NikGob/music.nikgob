import test from 'node:test'
import assert from 'node:assert/strict'
import { Player, Sound, bands, smooth } from '../js/audio.js'
import { palette } from '../js/art.js'
import { phrase,demo } from '../js/demo.js'

test('FFT maps physical frequencies into bass, mid and treble without DC',()=>{
  const bins=new Uint8Array(512)
  bins[0]=255
  assert.deepEqual(bands(bins,48000),[0,0,0])
  for (const [i,band] of [[2,0],[20,1],[85,2]]) {
    bins.fill(0); bins[i]=255
    const values=bands(bins,48000)
    assert.ok(values[band]>0)
    assert.equal(values.filter(Boolean).length,1)
  }
  assert.deepEqual(bands(bins.fill(255),44100),[1,1,1])
})
test('smoothing attack is faster than release and cadence independent',()=>{
  assert.ok(smooth(0,1,.05)>1-smooth(1,0,.05))
  assert.ok(Math.abs(smooth(smooth(0,1,.01),1,.01)-smooth(0,1,.02))<1e-8)
  const sound=new Sound()
  const pulse=sound.sample(.1,true,true,0)[0]
  assert.ok(pulse>sound.sample(.1,true,true,375)[0])
})
test('dominant saturation ignores transparent/neutral pixels and bounds dark channels',()=>{
  const tint=palette([0,255,0,0,240,240,240,255,163,0,22,255])
  assert.equal(tint[0],1)
  assert.equal(tint[1],.22)
  assert.ok(tint.every(n=>n>=.22 && n<=1))
  assert.deepEqual(palette([0,0,0,255]),[.36,.65,1])
})
test('demo harmonic phrase has bounded amplitude and continuous loop edge',()=>{
  const buffer=phrase(demo[0].hz)
  assert.equal(buffer.length,144000)
  assert.ok(buffer.some(n=>Math.abs(n)>.1))
  assert.ok(buffer.every(n=>Math.abs(n)<1))
  assert.ok(Math.abs(buffer[0]-buffer.at(-1))<.1)
})

function fixture(){
  const sound={ctx:{currentTime:0},unlock:async()=>{},start(){},stop(){},setVolume(v){this.volume=v}}
  const audio=[]
  const p=new Player(sound,()=>{},assert.fail,()=>500,()=>{
    const a={pause(){},load(){},removeAttribute(){},play:async()=>{},currentTime:0}
    audio.push(a)
    return a
  })
  return {p,sound,audio}
}
test('demo start, pause, seek, resume, repeat one and advance',async()=>{
  const {p,sound}=fixture()
  assert.equal(p.playing,false)
  await p.control('toggle')
  sound.ctx.currentTime=2
  assert.equal(p.position,20000)
  await p.control('toggle')
  sound.ctx.currentTime=4
  assert.equal(p.position,20000)
  await p.control('seek',.5)
  assert.equal(p.position,p.duration/2)
  await p.control('volume',.2)
  assert.equal(sound.volume,.2)
  await p.control('toggle')
  await p.control('repeat')
  assert.equal(p.local.repeat,'one')
  sound.ctx.currentTime+=p.duration/1000
  p.tick()
  assert.equal(p.current,demo[0])
  assert.equal(p.position,0)
  await p.control('next')
  assert.equal(p.current,demo[1])
  await p.control('previous')
  assert.equal(p.current,demo[0])
  await assert.rejects(p.route(),{code:'connect'})
})
test('stream skips unavailable tracks, prebuffers at most one decoder, reuses it',async()=>{
  const {p,audio}=fixture()
  const state={status:'paused',track:null,position_ms:0,server_time_ms:1000,at_ms:1000,rate:0}
  const api={has:r=>r==='media',audio:id=>'media/'+id,subscribe:()=>()=>{}}
  p.reset(api,state)
  const rows=[demo[0],{...demo[1],local:false},demo[2]]
  await assert.rejects(p.launch(rows,1),{code:'noFile'})
  await p.launch(rows,0)
  assert.equal(audio[0].crossOrigin,'anonymous')
  audio[0].onplaying()
  audio[0].currentTime=185
  p.tick();p.tick()
  assert.equal(audio.length,2)
  assert.equal(audio[1].src,'media/demo2')
  audio[0].onended()
  assert.equal(p.audio,audio[1])
  assert.equal(p.current,demo[2])
  await assert.rejects(p.route(),{code:'needPlayer'})
})
test('remote follows server state, discards stale updates, controls only active route',async()=>{
  const {p}=fixture()
  const state={status:'playing',track:demo[2],position_ms:160,server_time_ms:1000,at_ms:1000,rate:1}
  let commands=[],receive,closed=false
  const api={has:()=>true,subscribe:fn=>{receive=fn;return ()=>closed=true},
    command:async (...args)=>{commands.push(args);return state}}
  p.reset(api,state)
  assert.equal(p.remote,false)
  await p.route()
  assert.equal(p.position,160)
  receive({...state,server_time_ms:10,position_ms:100})
  assert.equal(p.position,160)
  await p.control('seek',.5)
  assert.deepEqual(commands,[['seek',{position_ms:p.duration/2}]])
  await p.route()
  assert.equal(p.remote,false)
  assert.equal(commands.length,1)
  p.reset()
  assert.ok(closed)
})
