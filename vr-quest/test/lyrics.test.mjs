import test from 'node:test'
import assert from 'node:assert/strict'
import { parseLyrics,activeLine,attenuation,spring } from '../js/lyrics.js'

test('LRC repeated stamps, metadata, offsets, decimal scales and sorting',()=>{
  const lines=parseLyrics('[ar:Sea]\n[offset:+100]\n[01:23.456][00:13.12] Ветер\n[00:02.5]Light')
  assert.deepEqual(lines,[{start_ms:2400,text:'Light'},{start_ms:13020,text:'Ветер'},{start_ms:83356,text:'Ветер'}])
})
test('timed words, background vocals, boundaries and gaps',()=>{
  const lines=parseLyrics({lines:[{start_ms:2000,text:''},{start_ms:300,background:true,text:'skip'},
    {start_ms:200,end_ms:980,words:[{text:'One '},{text:'two'}]}]})
  assert.equal(lines.length,2)
  assert.equal(lines[0].text,'One two')
  assert.equal(lines[1].text,'♪')
  assert.deepEqual([199,200,979,980,1999,2000,5500].map(ms=>activeLine(lines,ms)),[-1,0,0,-1,-1,1,1])
})
test('plain lyrics stay untimed and empty instrumental is safe',()=>{
  const lines=parseLyrics({lines:[],plain:'One\nTwo'})
  assert.equal(lines.length,2)
  assert.equal(activeLine(lines,40000),-1)
  assert.deepEqual(parseLyrics({instrumental:true,lines:[]}),[])
})
test('depth and blur increase, alpha tapers symmetrically',()=>{
  assert.deepEqual(attenuation(0),{depth:0,opacity:1,blur:0})
  assert.deepEqual(attenuation(-2),attenuation(2))
  assert.ok(attenuation(2).depth>attenuation(1).depth)
  assert.ok(attenuation(2).opacity<attenuation(1).opacity)
  assert.ok(attenuation(2).blur>attenuation(1).blur)
  assert.equal(attenuation(7).opacity,0)
})
test('spring converges without overshoot at 90 and 120 Hz',()=>{
  for (const hz of [90,120]) {
    const state={value:0,speed:0}
    for (let i=0;i<hz;i++) {
      spring(state,3,1/hz)
      assert.ok(state.value<=3)
    }
    assert.ok(state.value>2.999)
  }
})
