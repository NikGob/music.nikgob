import test from 'node:test';
import assert from 'node:assert/strict';
import api from '../js/api.js';

const {Api, origin, stateOf} = api;
const state = {status:'playing',track:{id:'a'},rate:1,position_ms:42};
const guest = {actor:'guest',preset:'full',rights:['media','player','read']};
function mock(...answers) {
  const calls = [];
  const client = new Api('192.168.1.2:4000', ' nk_A+&? ', async (url, opts) => {
    calls.push({url,...opts});
    const answer = answers.shift();
    if (answer instanceof Error) throw answer;
    return answer instanceof Response ? answer : Response.json(answer);
  });
  return {client,calls};
}

test('host parsing, default port, IPv6 and invalid inputs', () => {
  assert.equal(origin(' pc.local '),'http://pc.local:47210');
  assert.equal(origin('https://[::1]:8012/'),'https://[::1]:8012');
  assert.equal(origin('http://host:80'),'http://host');
  for(const s of ['file:///x','http://user@pc','a/b','pc?name=2','pc:70000',''])
    assert.throws(() => origin(s), {code:'address'});
});

test('Guest verification precedes state, bearer headers stay out of REST URLs', async () => {
  const {client,calls} = mock(guest,state,{state,matched:null});
  assert.deepEqual(await client.connect(false),state);
  await client.command('play',{kind:'part',id:'2'});
  assert.deepEqual(calls.map(x=>new URL(x.url).pathname),['/v1/token','/v1/state','/v1/player/play']);
  for(const c of calls) {
    assert.equal(c.headers.Authorization,'Bearer nk_A+&?');
    assert.equal(new URL(c.url).search,'');
    assert.equal(c.redirect,'error');
  }
  assert.equal(calls[2].method,'POST');
  assert.equal(calls[2].headers['Content-Type'],'application/json');
  assert.deepEqual(JSON.parse(calls[2].body),{kind:'part',id:'2'});
  await assert.rejects(client.command('stop'),{code:'bad_request'});
});

test('fail closed on non-guest, unexpected rights or insufficient preset', async () => {
  for(const [info,remote,code] of [
    [{...guest,actor:'owner'},true,'guestOnly'],
    [{...guest,actor:'agent'},false,'guestOnly'],
    [{...guest,rights:guest.rights.concat('library')},false,'guestOnly'],
    [{...guest,rights:['read','player']},false,'needMedia'],
    [{...guest,rights:['read']},true,'needPlayer']
  ]) {
    const {client,calls}=mock(info);
    await assert.rejects(client.connect(remote),{code});
    await assert.rejects(client.command('next'),{code:'needPlayer'});
    assert.throws(()=>client.audio('x'),{code:'needMedia'});
    assert.equal(calls.length,1);
  }
});

test('media paths use encoded query credentials and reject arbitrary cover origins', async () => {
  const {client}=mock(guest,state);
  await client.connect(false);
  assert.equal(client.audio('song'),'http://192.168.1.2:4000/v1/media/tracks/song/audio?token=nk_A%2B%26%3F');
  assert.equal(client.cover({cover:'/v1/media/albums/3-4/cover'}),
    'http://192.168.1.2:4000/v1/media/albums/3-4/cover?token=nk_A%2B%26%3F');
  assert.equal(client.cover({cover:'https://elsewhere/cover'}),'');
  assert.equal(client.cover({cover:null}),'');
});

test('host queue uses stable entry IDs and rejects rounded 64-bit values', async () => {
  const {client,calls}=mock({...guest,rights:guest.rights.concat('queue')},state,{state});
  await client.connect(true);
  assert.deepEqual(await client.playEntry(72),state);
  assert.equal(calls[2].url,'http://192.168.1.2:4000/v1/queue/72/play');
  assert.equal(calls[2].method,'POST');
  await assert.rejects(client.playEntry(Number.MAX_SAFE_INTEGER+1),{code:'invalid'});
});

test('search limits, escaping, album pages, playlist and artist totals', async () => {
  const {client,calls}=mock({tracks:[1,2],track_total:300},{tracks:[1,2,3]},
    {tracks:[4],playlist:{track_count:7}}, {tracks:[5],tracks_total:3},{lines:[]});
  assert.deepEqual(await client.search('Я & R','track',248),{items:[1,2],more:false});
  assert.equal(new URL(calls[0].url).search,'?q=%D0%AF%20%26%20R&kind=track&offset=248&limit=2');
  await assert.rejects(client.search(' ','album'),{code:'bad_request'});
  await assert.rejects(client.search('x','artist',250),{code:'bad_request'});
  assert.deepEqual(await client.detail('album','a',2,1),{items:[3],more:false,total:3});
  assert.deepEqual(await client.detail('playlist','liked',6),{items:[4],more:false,total:7});
  assert.equal((await client.detail('artist','b')).more,true);
  await client.lyrics('abc');
  assert.deepEqual(calls.slice(1).map(x=>x.url.split('/v1/')[1]),
    ['albums/a','playlists/liked?offset=6&limit=6','artists/b?offset=0&limit=6','tracks/abc/lyrics']);
});

test('state envelopes and backend, non-JSON and network errors', async () => {
  assert.equal(stateOf({state}),state);
  assert.equal(stateOf(state),state);
  assert.throws(()=>stateOf({}),{code:'invalid'});
  const {client}=mock(Response.json({error:'unauthorized',message:'Expired'},{status:401}),
    new Response('bad response',{status:502}),new TypeError(),new Response('<html>'));
  for(const [code,status] of [['unauthorized',401],['http',502],['network',0],['invalid',0]])
    await assert.rejects(client.playlists(),{code,status});
});

test('SSE listens to named state events, ignores malformed data and closes on disconnect', async t => {
  let stream, seen, errors = 0;
  const old = globalThis.EventSource;
  t.after(()=>{globalThis.EventSource=old});
  globalThis.EventSource = class {
    constructor(url) { this.url=url; stream=this; }
    addEventListener(name,fn) { this[name]=fn; }
    close() {this.closed=true;}
  };
  const {client}=mock({...guest,rights:['read','player']},state);
  await client.connect(true);
  assert.equal(client.cover({cover:'/v1/media/albums/a/cover'}),'');
  const stop=client.subscribe(s=>{seen=s},()=>errors++);
  assert.equal(stream.url,'http://192.168.1.2:4000/v1/events?token=nk_A%2B%26%3F');
  stream.state({data:'oops'});
  assert.equal(seen,undefined);
  stream.state({data:JSON.stringify(state)});
  assert.deepEqual(seen,state);
  stream.onerror();
  assert.equal(errors,1);
  assert.ok(stream.closed);
  stop();
});
