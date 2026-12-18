import test from 'node:test';
import assert from 'node:assert/strict';
import { once } from 'node:events';
import http from 'node:http';
import { preview } from '../scripts/preview.mjs';

async function local(server,t) {
  server.listen(0,'127.0.0.1');
  await once(server,'listening');
  t.after(() => {
    server.close();
    server.closeAllConnections();
  });
  return 'http://127.0.0.1:' + server.address().port;
}

test('bridge handles file-origin preflight, REST, media ranges and restricted routes', { timeout:5000 }, async t=>{
  const calls=[];
  const host=await local(http.createServer((req,res)=>{
    calls.push(req);
    if(req.headers.range) {
      res.writeHead(206,{'Content-Range':'bytes 1-3/7','Accept-Ranges':'bytes','Content-Type':'audio/mpeg'});
      res.end('abc');
    } else res.end('{"actor":"guest"}');
  }),t);
  const base=await local(preview(host,'null'),t);
  const headers={Origin:'null',Authorization:'Bearer test'};
  const preflight=await fetch(base+'/v1/token',{method:'OPTIONS',headers:{Origin:'null',
    'Access-Control-Request-Method':'GET','Access-Control-Request-Headers':'authorization'}});
  assert.equal(preflight.status,204);
  assert.match(preflight.headers.get('access-control-allow-headers'),/Authorization/);
  assert.match(preflight.headers.get('access-control-allow-methods'),/PUT/);
  assert.equal(calls.length,0);
  const token=await fetch(base+'/v1/token',{headers});
  assert.equal(token.headers.get('access-control-allow-origin'),'null');
  assert.equal((await token.json()).actor,'guest');
  assert.equal(calls[0].headers.authorization,headers.Authorization);
  const path='/v1/media/tracks/abc/audio?token=test';
  const audio=await fetch(base+path,{headers:{Range:'bytes=1-3'}});
  assert.equal(audio.status,206);
  assert.equal(audio.headers.get('content-range'),'bytes 1-3/7');
  assert.equal(audio.headers.get('cache-control'),'no-store');
  assert.equal(await audio.text(),'abc');
  assert.equal(calls[1].url,path);
  assert.equal((await fetch(base+'/v1/state',{headers:{Origin:'https://example.org'}})).status,403);
  assert.equal((await fetch(base+'/v1/playlists',{method:'POST',headers})).status,404);
  assert.equal((await fetch(base+'/scripts/preview.mjs')).status,404);
  const qrAsset=await fetch(base+'/js/qr.js');
  assert.equal(qrAsset.status,200);
  assert.equal(qrAsset.headers.get('content-type'),'text/javascript');
  assert.equal(calls.length,2);
  for (const kind of ['albums','artists','tracks']) {
    const route='/v1/'+kind+'?offset=6&limit=6&local_only=1';
    assert.equal((await fetch(base+route,{headers})).status,200);
    assert.equal(calls.at(-1).url,route);
  }
  for (const action of ['volume','mode']) {
    const route='/v1/player/'+action;
    assert.equal((await fetch(base+route,{method:'PUT',body:'{}',headers})).status,200);
    assert.equal(calls.at(-1).method,'PUT');
    assert.equal(calls.at(-1).url,route);
    assert.equal((await fetch(base+route,{method:'POST',headers})).status,404);
  }
  for (const route of ['/v1/player/play','/v1/tracks','/v1/player/other'])
    assert.equal((await fetch(base+route,{method:'PUT',headers})).status,404);
  assert.equal(calls.length,7);
});
