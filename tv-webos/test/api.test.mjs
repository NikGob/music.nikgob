import test from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { createHash } from 'node:crypto';
import api from '../js/api.js';

const {Api, origin, stateOf, sha256, solvePow} = api;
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
  assert.equal(origin('192.168.1.2'),'http://192.168.1.2:47210');
  assert.equal(origin('[::1]'),'http://[::1]:47210');
  assert.equal(origin('https://music.example.com'),'https://music.example.com');
  assert.equal(origin('https://music.example.com/'),'https://music.example.com');
  assert.equal(origin('https://[::1]:8012/'),'https://[::1]:8012');
  assert.equal(origin('http://host'),'http://host');
  assert.equal(origin('http://host:80'),'http://host');
  assert.equal(origin('http://192.168.1.2:47210'),'http://192.168.1.2:47210');
  for(const s of ['file:///x','http://user@pc','a/b','pc?name=2','pc:70000',''])
    assert.throws(() => origin(s), {code:'address'});
});

test('pure JavaScript SHA-256 and pairing PoW match Node crypto', () => {
  const body = '{"device":"TV"}';
  assert.equal(sha256(body), createHash('sha256').update(body).digest('hex'));
  const header = solvePow(body, 0, 1700000000);
  const nonce = header.split(':')[3];
  const bodyHash = createHash('sha256').update(body).digest('hex');
  assert.equal(createHash('sha256').update(`nikgob-pow:v1:1700000000:0:${bodyHash}:${nonce}`).digest('hex').length, 64);
});

test('Guest verification precedes state, bearer headers stay out of REST URLs', async () => {
  const {client,calls} = mock(guest,state,{state,matched:null});
  assert.deepEqual(await client.connect(false),state);
  await client.command('play',{kind:'album',id:'2',shuffle:true});
  assert.deepEqual(calls.map(x=>new URL(x.url).pathname),['/v1/token','/v1/state','/v1/player/play']);
  for(const c of calls) {
    assert.equal(c.headers.Authorization,'Bearer nk_A+&?');
    assert.equal(new URL(c.url).search,'');
    assert.equal(c.redirect,'error');
  }
  assert.equal(calls[2].method,'POST');
  assert.equal(calls[2].headers['Content-Type'],'application/json');
  assert.deepEqual(JSON.parse(calls[2].body),{kind:'album',id:'2',shuffle:true});
  await assert.rejects(client.command('stop'),{code:'bad_request'});
});

test('cancelling startup aborts the active request and leaves rights empty', async () => {
  const controller=new AbortController();
  const client=new Api('localhost','fake',async (_,options)=>{
    assert.equal(options.signal,controller.signal);
    controller.abort();
    throw new Error('aborted');
  });
  await assert.rejects(client.connect(true,controller));
  assert.deepEqual(client.rights,[]);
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
  assert.deepEqual(await client.detail('playlist','mix',6),{items:[4],more:false,total:7});
  assert.equal((await client.detail('artist','b')).more,true);
  await client.lyrics('abc');
  assert.deepEqual(calls.slice(1).map(x=>x.url.split('/v1/')[1]),
    ['albums/a','playlists/mix?offset=6&limit=6','artists/b?offset=0&limit=6','tracks/abc/lyrics']);
});

test('catalog paging uses local files only for TV audio, with no search offset cap', async () => {
  const {client,calls}=mock({albums:[1,2],offset:300,total:303},{artists:[3],offset:0,total:1},
    {tracks:[4],offset:0,total:72},[5,6,7],{tracks:[]});
  assert.deepEqual(await client.browse('album',300,2,true),{items:[1,2],more:true,total:303});
  assert.deepEqual(await client.browse('artist',0,6,false),{items:[3],more:false,total:1});
  assert.deepEqual(await client.browse('track',0,48,true),{items:[4],more:true,total:72});
  assert.deepEqual(await client.browse('playlist',2,2,true),{items:[7],more:false,total:3});
  assert.deepEqual(calls.map(x=>x.url.split('/v1/')[1]),[
    'albums?offset=300&limit=2&local_only=1&sort=added','artists?offset=0&limit=6&sort=name',
    'tracks?offset=0&limit=48&local_only=1&sort=added','playlists']);
  await assert.rejects(client.browse('track'),{code:'invalid'});
  await assert.rejects(client.browse('album',-1),{code:'bad_request'});
});

test('volume and mode use PUT, decode state and check independent rights before sending', async () => {
  const {client,calls}=mock({state},{state},{state});
  client.rights=['volume'];
  await assert.rejects(client.mode({repeat:'one'}),{code:'needPlayer'});
  assert.deepEqual(await client.volume({delta:-0.08}),state);
  assert.deepEqual(await client.volume({muted:true}),state);
  client.rights=['player'];
  await assert.rejects(client.volume({volume:0.5}),{code:'needVolume'});
  assert.deepEqual(await client.mode({shuffle:true,repeat:'one'}),state);
  assert.deepEqual(calls.map(c=>[c.method,new URL(c.url).pathname,JSON.parse(c.body)]),[
    ['PUT','/v1/player/volume',{delta:-0.08}],['PUT','/v1/player/volume',{muted:true}],
    ['PUT','/v1/player/mode',{shuffle:true,repeat:'one'}]]);
});

test('guest UI and playback use only catalog sources', async () => {
  const {client,calls}=mock();
  client.rights=['player'];
  for(const kind of ['wave','part','liked']) {
    await assert.rejects(client.command('play',{kind}),{code:'bad_request'});
    await assert.rejects(client.browse(kind),{code:'bad_request'});
  }
  assert.equal(calls.length,0);
  for(const file of ['app','i18n','api','player']) {
    const source=readFileSync(new URL('../js/'+file+'.js',import.meta.url),'utf8');
    assert.doesNotMatch(source,/\b(wave|parts?|cycle|liked)\b|Моя волна|Микс из любимого/i);
  }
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

test('Quick Connect pairing helpers start, poll, format code and build TV URL', async () => {
  const { startPairing, pollPairing, pairUrl, formatCode } = api;
  assert.equal(formatCode('482917'), '482 917');
  assert.equal(pairUrl('482 917'), 'https://music.nikgob.com/tv?code=482917');

  const calls = [];
  const answers = [
    Response.json({ code: '482917', pair_id: 'pid_123', poll_secret: 'sec_456', expires_in: 300 }, { status: 201 }),
    Response.json({ status: 'pending', expires_in: 295 }),
    Response.json({ status: 'approved', host: 'http://192.168.1.10:47210', token: 'nk_ok', slot: 'pc', remote: false }),
    Response.json({ status: 'expired' }, { status: 404 })
  ];
  const req = async (url, opts) => { calls.push({ url, ...opts }); return answers.shift(); };

  const started = await startPairing('LG OLED', req, undefined, 'https://relay.test');
  assert.equal(started.code, '482917');
  assert.equal(calls[0].method, 'POST');
  assert.equal(calls[0].url, 'https://relay.test/api/tv-pair/start');
  assert.match(calls[0].headers['X-Share-PoW'], /^v1:\d+:16:[0-9a-z]+$/);
  assert.deepEqual(JSON.parse(calls[0].body), { device: 'LG OLED' });

  const p1 = await pollPairing('pid_123', 'sec_456', req, undefined, 'https://relay.test');
  assert.equal(p1.status, 'pending');
  assert.equal(calls[1].method, 'POST');
  assert.equal(calls[1].url, 'https://relay.test/api/tv-pair/poll');
  assert.deepEqual(JSON.parse(calls[1].body), { pair_id: 'pid_123', poll_secret: 'sec_456' });
  const p2 = await pollPairing('pid_123', 'sec_456', req, undefined, 'https://relay.test');
  assert.equal(p2.status, 'approved');
  assert.equal(p2.host, 'http://192.168.1.10:47210');
  const p3 = await pollPairing('pid_123', 'sec_456', req, undefined, 'https://relay.test');
  assert.equal(p3.status, 'expired');
});

test('connectLocalDaemon binds localhost daemon and uses LAN peers for cover fallbacks', async () => {
  const { isLocalHost, connectLocalDaemon, LOCAL_DAEMON } = api;
  assert.equal(isLocalHost('127.0.0.1:47210'), true);
  assert.equal(isLocalHost('http://localhost:47210'), true);
  assert.equal(isLocalHost('http://192.168.0.157:47210'), false);

  const calls = [];
  const req = async url => {
    calls.push(url);
    if (url.endsWith('/v1/token')) {
      return Response.json({
        ...guest,
        rights: ['read', 'player', 'queue', 'volume', 'media'],
        hosts: [
          { host: 'http://192.168.0.157:47210', label: 'Raspberry Pi', slot: 'pi' },
          { host: 'http://192.168.0.106:47210', label: 'Nik-PCv2', slot: 'pc' }
        ]
      });
    }
    if (url.endsWith('/v1/state')) return Response.json(state);
    return new Response('not found', { status: 404 });
  };

  const res = await connectLocalDaemon([{ host: 'http://192.168.0.106:47210', label: 'PC', slot: 'pc' }], 'nk_tvtok', req);
  assert.equal(res.localDaemon, true);
  assert.equal(res.active.host, LOCAL_DAEMON);
  assert.equal(res.client.base, LOCAL_DAEMON);
  assert.deepEqual(res.client.coverBases, ['http://192.168.0.157:47210', 'http://192.168.0.106:47210']);
  assert.deepEqual(res.client.coverUrls({ cover: '/v1/media/albums/alb1/cover' }), [
    'http://192.168.0.157:47210/v1/media/albums/alb1/cover?token=nk_tvtok',
    'http://192.168.0.106:47210/v1/media/albums/alb1/cover?token=nk_tvtok',
    'http://127.0.0.1:47210/v1/media/albums/alb1/cover?token=nk_tvtok'
  ]);
  assert.equal(calls[0], 'http://127.0.0.1:47210/v1/token');
});
