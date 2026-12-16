import test from 'node:test'
import assert from 'node:assert/strict'
import { panels, intersect, point, pose, ray, recenter, inverse, multiply, projection } from '../js/spatial.js'
import { hit,deck } from '../js/ui.js'

function near(a,b) { assert.ok(Math.abs(a-b)<.00001,a+' ≠ '+b) }
for (const p of panels) test(p.id+' arc inverts UV for an offset controller',()=>{
  for (const [u,v] of [[.5,.5],[.02,.08],[.98,.965]]) {
    const pos = point(p,u,v)
    const origin = [.11,-.26,-.33]
    const direction = pos.map((n,i)=>n-origin[i])
    const match = intersect({origin,direction},p)
    near(match.t,1)
    near(match.u,u); near(match.v,v)
    near(match.x,p.w*u); near(match.y,p.h*v)
  }
})
test('center ray hits at 1.75 m and maps a button from UV',()=>{
  const p = panels[1]
  near(intersect(ray(pose([0,0,0])),p).t,1.75)
  const direction=point(p,.5,912/p.h)
  const {x,y}=intersect({origin:[0,0,0],direction},p)
  assert.equal(hit(deck,x,y).id,'toggle')
})
test('rejects vertical, missed cylinder, behind, outside height and arc rays',()=>{
  for (const [origin,direction] of [
    [[0,0,0],[0,1,0]],[[2,0,0],[0,0,-1]],[[0,0,-2],[0,0,-1]],
    [[0,1,0],[0,0,-1]],[[0,0,0],[1,0,-1]],[[0,0,0],[0,0,1]]
  ]) assert.equal(intersect({origin,direction},panels[1]),null)
})
test('tests the second root when entering from beyond the opposite arc',()=>{
  near(intersect({origin:[0,0,3],direction:[0,0,-1]},panels[1]).t,4.75)
})
test('recenter retains gaze yaw and eye height, discards pitch',()=>{
  const head=pose([2,1.67,-4],1.2,.3)
  const anchor=recenter(head)
  const local=multiply(inverse(anchor),head)
  const {origin,direction}=ray(local)
  near(origin[0],0); near(origin[1],.14); near(origin[2],0)
  near(direction[0],0); near(direction[1],Math.sin(.3))
  near(direction[2],-Math.cos(.3))
})
test('desktop ray matches the projection with nonzero yaw and pitch',()=>{
  const eye=pose([.2,.1,.7],-.26,.18)
  const r=ray(eye,.36,-.12)
  const vp=multiply(projection(1.5,.4),inverse(eye))
  const p=multiply(vp,pose(r.origin.map((n,i)=>n+r.direction[i])))
  near(p[12]/p[15],.6)
  near(p[13]/p[15],-.3)
})
