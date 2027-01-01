import test from 'node:test'
import assert from 'node:assert/strict'
import http from 'node:http'
import { once } from 'node:events'
import { spawn } from 'node:child_process'
import { fileURLToPath } from 'node:url'

async function listen(server) {
  server.listen(0,'127.0.0.1')
  await once(server,'listening')
  return 'http://127.0.0.1:'+server.address().port
}

test('LAN server isolates private files and relays authenticated JSON, SSE and ranges', {timeout:12000}, async t=>{
  const requests=[]
  const host=http.createServer((req,res)=>{
    requests.push({url:req.url,headers:req.headers,method:req.method})
    if (req.url.startsWith('/v1/media/albums/')) {
      res.writeHead(307,{'Location':'https://cdn.example.invalid/cover.jpg'})
      res.end()
    } else if (req.url.startsWith('/v1/media/')) {
      res.writeHead(206,{'Content-Range':'bytes 3-5/6','Content-Type':'audio/mpeg'})
      res.end('def')
    } else if (req.url.startsWith('/v1/events')) {
      res.writeHead(200,{'Content-Type':'text/event-stream'})
      res.write('event: state\ndata: {}\n\n')
    } else if (req.url === '/v1/state') {
      res.writeHead(307,{'Location':'https://evil.example.invalid/'})
      res.end()
    } else {
      req.pipe(res)
    }
  })
  t.after(()=>{host.closeAllConnections(); host.close()})
  const upstream=await listen(host)
  const socket=http.createServer()
  const base=await listen(socket)
  socket.close()
  await once(socket,'close')
  const server=spawn(process.execPath,[fileURLToPath(new URL('../scripts/serve.mjs',import.meta.url)),
    '--bind','127.0.0.1','--port',new URL(base).port,'--upstream',upstream],{windowsHide:true})
  t.after(()=>server.kill())
  await once(server.stdout,'data',{signal:AbortSignal.timeout(4000)})
  const get=(path,options={})=>fetch(base+path,{signal:AbortSignal.timeout(2500),...options})
  assert.match(await (await get('/')).text(),/js\/app.js/)
  assert.match((await get('/js/api.js')).headers.get('content-type'),/javascript/)
  for (const path of ['/package.json','/scripts/serve.mjs','/key.pem','/v1/sync/heads']) {
    assert.equal((await get(path)).status,404)
  }
  assert.equal((await get('/v1/token',{headers:{Origin:'https://other.invalid'}})).status,403)
  const body='{"volume":0.4}'
  const volume=await get('/v1/player/volume',{method:'PUT',body,headers:{
    Authorization:'Bearer example','Content-Type':'application/json',Origin:base
  }})
  assert.equal(await volume.text(),body)
  assert.equal(requests[0].method,'PUT')
  assert.equal(requests[0].headers.authorization,'Bearer example')
  const part=await get('/v1/media/tracks/abc/audio?token=example',{headers:{Range:'bytes=3-5'}})
  assert.equal(part.status,206)
  assert.equal(await part.text(),'def')
  assert.equal(part.headers.get('cache-control'),'private, no-store')
  assert.equal(part.headers.get('content-range'),'bytes 3-5/6')
  assert.equal(requests[1].headers.range,'bytes=3-5')
  assert.equal(requests[1].url,'/v1/media/tracks/abc/audio?token=example')
  const stream=await get('/v1/events',{headers:{Authorization:'Bearer example',Accept:'text/event-stream'}})
  const reader=stream.body.getReader()
  assert.match(new TextDecoder().decode((await reader.read()).value),/^event: state/)
  assert.equal(requests[2].url,'/v1/events')
  assert.equal(requests[2].headers.authorization,'Bearer example')
  const coverRedir=await get('/v1/media/albums/al-1/cover',{redirect:'manual',headers:{Authorization:'Bearer example'}})
  assert.equal(coverRedir.status,307)
  assert.equal(coverRedir.headers.get('location'),'https://cdn.example.invalid/cover.jpg')
  const stateRedir=await get('/v1/state',{redirect:'manual',headers:{Authorization:'Bearer example'}})
  assert.equal(stateRedir.status,502)
  const tracksRes=await get('/v1/tracks?offset=0&limit=10',{headers:{Authorization:'Bearer example'}})
  assert.equal(tracksRes.status,200)
  await reader.cancel()
})
