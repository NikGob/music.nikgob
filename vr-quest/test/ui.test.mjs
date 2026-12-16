import test from 'node:test'
import assert from 'node:assert/strict'
import { readFile } from 'node:fs/promises'
import { panels } from '../js/spatial.js'
import { hit,layout,reduceInput,phrases,t,pulse } from '../js/ui.js'
import { Room } from '../js/library.js'

test('deck, keyboard, library and lyrics regions fit and have no overlaps',()=>{
  for (const panel of panels) for (const typing of [true,false]) {
    const regions=layout(panel.id,{rows:Array(5).fill({}),typing,letters:'ru'})
    for (const b of regions) {
      assert.ok(b.x>=0 && b.y>=0 && b.x+b.w<=panel.w && b.y+b.h<=panel.h,b.id)
      assert.equal(hit(regions,b.x+b.w/2,b.y+b.h/2).id,b.id)
      for (const a of regions) if (a!==b) {
        assert.ok(a.x+a.w<=b.x || b.x+b.w<=a.x || a.y+a.h<=b.y || b.y+b.h<=a.y,a.id+' '+b.id)
      }
    }
  }
})
test('slider UV maps to exact seek fraction',()=>{
  const deck=layout('deck',{})
  assert.equal(hit(deck,91+918*.75,793).ratio,.75)
  assert.equal(hit(deck,0,0),undefined)
})
test('trigger and pinch edges are deduplicated and grip recenters',()=>{
  let state
  const events=['pinchstart','selectstart','pinchend','selectend','squeezestart','selectstart','selectend']
  assert.deepEqual(events.map(type=>{
    const result=reduceInput(state,{type})
    state=result.state
    return result.action
  }),['press',undefined,'release',undefined,'center','press','release'])
  assert.doesNotThrow(()=>pulse({}))
})
test('thumbstick deadzone, vertical hold repeat, horizontal single step',()=>{
  let state
  function move(x,y,time) {
    const result=reduceInput(state,{type:'stick',x,y,time})
    state=result.state
    return result.action
  }
  assert.equal(move(0,.3,0),undefined)
  assert.equal(move(0,1,10),'down')
  assert.equal(move(0,1,20),undefined)
  assert.equal(move(.12,1,400),'down')
  assert.equal(move(.8,0,500),'next')
  assert.equal(move(.8,0,1200),undefined)
  move(0,0,1250)
  assert.equal(move(-.8,0,1300),'previous')
})
test('locales cover HTML labels, input and transport',async()=>{
  const html=await readFile(new URL('../index.html',import.meta.url),'utf8')
  const labels=[...html.matchAll(/data-label="(\w+)"/g)].map(m=>m[1])
  for (const k of [...labels,'shuffle','repeat','volume','next','previous','seek','lyrics','album','track']) assert.ok(phrases[k],k)
  for (const key of Object.keys(phrases)) {
    assert.equal(phrases[key].length,2)
    assert.ok(t(key,'ru').length && t(key,'en').length)
    assert.equal(t(key),phrases[key][0])
  }
})
test('demo filters in two scripts, opens album and playlist, browses queue and lyrics',async()=>{
  const room=new Room('ru',assert.fail)
  await room.browse('track','ГЛУБ')
  assert.equal(room.rows[0].title,'Глубина')
  await room.browse('album','gravity')
  await room.row(0)
  assert.equal(room.rows.length,2)
  await room.browse('playlist')
  await room.row(1)
  assert.equal(room.rows.length,4)
  await room.browse('queue')
  room.scroll('library',100)
  assert.equal(room.offset,3)
  room.tick()
  room.scroll('lyrics',1)
  assert.equal(room.manual,4)
})
test('a late response cannot replace a newer search',async()=>{
  const room=new Room('en',assert.fail)
  let done
  room.player.api={search:async q=>q==='first'?new Promise(r=>done=r):{items:[{title:q}]}}
  const slow=room.browse('track','first')
  await room.browse('track','second')
  done({items:[{title:'first'}]})
  await slow
  assert.equal(room.rows[0].title,'second')
})
