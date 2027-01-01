import test from 'node:test';
import assert from 'node:assert/strict';
import lib from '../js/player.js';
const {Player,WebAudioElement,clock,lineAt}=lib;

const a={id:'a',local:true}, b={id:'b',local:true}, missing={id:'c',local:false};
function fixture(autoPlay = true) {
  const audio=[], errors=[];
  const player=new Player({audio:id=>'/'+id},false,()=>{},e=>errors.push(e),()=>{
    const el={duration:30,currentTime:0,paused:true,
      async play(){this.paused=false; if(autoPlay)this.onplaying()},
      pause(){this.paused=true; if(this.onpause)this.onpause()},
      removeAttribute(){delete this.src},load(){}};
    audio.push(el);
    return el;
  });
  return {audio,errors,player};
}

test('only host files play, preload one track near the end and reuse it', () => {
  const {audio,player:p,errors}=fixture();
  p.start([missing],0);
  assert.equal(errors[0].code,'noFile');
  p.start([a,missing,b],0);
  assert.equal(p.status,'playing');
  p.control('pause');
  assert.equal(p.status,'paused');
  p.control('toggle');
  p.control('forward');
  audio[0].ontimeupdate();
  assert.equal(audio.length,1);
  p.control('forward');
  audio[0].ontimeupdate();
  audio[0].ontimeupdate();
  assert.equal(audio.length,2);
  assert.equal(audio[1].src,'/b');
  audio[0].onended();
  assert.equal(p.current,b);
  assert.equal(p.audio,audio[1]);
  assert.equal(audio[0].src,undefined);
  p.control('previous');
  assert.equal(p.current,a);
  p.control('rewind');
  assert.equal(p.position,0);
  p.control('stop');
  assert.equal(p.status,'stopped');
  assert.ok(audio.every(el=>!el.src));
});

test('manual next pages the queue, finishes cleanly, and discards stale pages', async () => {
  const {player:p}=fixture();
  p.start([a],0,async()=>({items:[b],more:false}));
  await p.advance();
  assert.equal(p.current,b);
  await p.advance();
  assert.equal(p.status,'stopped');
  p.start([a],0,async()=>({items:[b],more:true}));
  const next=p.advance();
  p.start([a],0);
  await next;
  assert.deepEqual(p.tracks,[a]);
  p.audio.onerror();
  assert.equal(p.status,'error');
  p.control('play');
  assert.equal(p.status,'playing');
  p.close();
});

test('two failing hosts stop after one stream attempt each and allow a fresh retry', async () => {
  const {player:p,audio,errors}=fixture(false);
  const hosts=['https://one','https://two'];
  const attempts=[];
  p.api.base=hosts[0];
  p.api.audio=id=>p.api.base+'/'+id;
  p.onFailover=async()=>{
    attempts.push(p.api.base);
    p.api.base=hosts[attempts.length%2];
    return true;
  };
  p.start([a],0);
  const pending=p.audio.onerror();
  p.audio.onerror(); // A second report while the first switch is pending.
  await pending;
  assert.equal(p.audio.src,hosts[1]+'/a');
  await p.audio.onerror();
  assert.deepEqual(attempts,hosts);
  assert.equal(audio.length,2);
  assert.equal(p.status,'error');
  assert.deepEqual(errors,[{code:'streamError'}]);

  p.control('play');
  await p.audio.onerror();
  assert.equal(p.audio.src,hosts[1]+'/a');
  p.audio.onplaying();
  assert.equal(p.status,'playing');
  p.close();
});

test('two hosts that emit onplaying then fail mid-stream do not oscillate', async () => {
  const {player:p,audio,errors}=fixture(true);
  const hosts=['https://one','https://two'];
  const attempts=[];
  p.api.base=hosts[0];
  p.api.audio=id=>p.api.base+'/'+id;
  p.onFailover=async failed=>{
    attempts.push(p.api.base);
    const next=hosts.find(h=>!failed.has(h));
    if (!next) return false;
    p.api.base=next;
    return true;
  };
  p.start([a],0);
  assert.equal(p.status,'playing');
  await p.audio.onerror();
  assert.equal(p.audio.src,hosts[1]+'/a');
  assert.equal(p.status,'playing');
  await p.audio.onerror();
  assert.deepEqual(attempts,hosts);
  assert.equal(audio.length,2);
  assert.equal(p.status,'error');
  assert.deepEqual(errors,[{code:'streamError'}]);
  p.close();
});

test('a late failover cannot replace a newer track in the same queue', async () => {
  const {player:p,audio,errors}=fixture();
  let resolve;
  p.api.base='https://one';
  p.onFailover=()=>new Promise(done=>{resolve=done});
  p.start([a,b],0);
  const pending=p.audio.onerror();
  p.control('next');
  const current=p.audio;
  p.api.base='https://two';
  resolve(true);
  await pending;
  assert.equal(p.current,b);
  assert.equal(p.audio,current);
  assert.equal(audio.length,2);
  assert.equal(p.status,'playing');
  assert.deepEqual(errors,[]);
  p.close();
});

test('advance keeps paging across pages with only non-local tracks', async () => {
  const {player:p}=fixture();
  const pages=[
    {items:[missing],more:true},
    {items:[{id:'m2',local:false}],more:true},
    {items:[b],more:false},
  ];
  let fetches=0;
  p.start([a],0,async()=>pages[fetches++]);
  await p.advance();
  assert.equal(fetches,3);
  assert.equal(p.current,b);
  assert.equal(p.status,'playing');
  p.close();
});

test('remote clock uses host time, rate and duration', () => {
  const state={at_ms:50,server_time_ms:150,position_ms:600,rate:1.5,track:{duration_ms:2000}};
  assert.equal(clock(state,100),900);
  assert.equal(clock(state,2000),2000);
  assert.equal(clock({...state,rate:0},100),600);
});

test('remote commands, state ordering and SSE teardown', async () => {
  let closed=false;
  const calls=[];
  const state={status:'playing',server_time_ms:10,position_ms:5,track:a};
  const p=new Player({subscribe:()=>()=>{closed=true},command:async(...args)=>{calls.push(args);return state}},
    true,()=>{},assert.fail);
  p.follow(state);
  await p.start([a],0);
  await p.control('forward');
  await p.control('stop');
  assert.deepEqual(calls,[['play',{kind:'track',id:'a'}],['seek',{delta_ms:10000}],['pause',undefined]]);
  p.receive({...state,track:b,server_time_ms:9});
  assert.equal(p.current,a);
  p.close();
  assert.ok(closed);
});

test('lyrics respect starts, explicit ends, breaks, duplicate times and reverse seeks', () => {
  const lines=[{start_ms:20,end_ms:40},{start_ms:50},{start_ms:50},{start_ms:80,end_ms:null}];
  assert.equal(lineAt([],100),-1);
  assert.deepEqual([0,20,39,40,49,50,79,80,900,23].map(ms=>lineAt(lines,ms)),[-1,0,0,-1,-1,2,2,3,3,0]);
});

test('karaoke words use absolute start times, gaps, end boundaries and reverse seeks', () => {
  const words=[{text:'שלום',start_ms:1010,end_ms:1050},{text:'עולם',start_ms:1070,end_ms:1100}];
  assert.equal(lib.wordAt([],0),-1);
  assert.deepEqual([1000,1010,1049,1050,1069,1070,1100,1030].map(ms=>lib.wordAt(words,ms)),
    [-1,0,0,-1,-1,1,-1,0]);
});

test('TV shuffle keeps the playing decoder, releases stale preload and restores original order', t => {
  t.mock.method(Math,'random',()=>0);
  const {player:p}=fixture();
  const c={id:'c',local:true}, tracks=[a,b,c];
  p.start(tracks,0);
  const playing=p.audio;
  p.prepare(true);
  const spare=p.spare;
  p.control('shuffle');
  assert.equal(p.audio,playing);
  assert.equal(spare.src,undefined);
  assert.equal(p.shuffle,true);
  assert.equal(p.next,c);
  p.control('shuffle');
  assert.equal(p.next,b);
  p.start(tracks,0,null,true);
  assert.deepEqual(p.tracks,[b,c,a]);
  assert.deepEqual(tracks,[a,b,c]);
  p.control('shuffle');
  assert.equal(p.current,b);
  assert.deepEqual(p.tracks,tracks);
  p.close();
});

test('TV repeat all wraps, repeat one permits manual skip, mute and volume survive reuse', async () => {
  const {player:p}=fixture();
  p.start([a,b],0);
  p.prepare(true);
  p.control('volDown');
  p.control('mute');
  p.control('repeat');
  assert.equal(p.repeat,'all');
  await p.audio.onended();
  assert.equal(p.current,b);
  assert.equal(p.next,a);
  assert.equal(p.audio.volume,0.92);
  assert.equal(p.audio.muted,true);
  await p.audio.onended();
  assert.equal(p.current,a);
  p.control('repeat');
  assert.equal(p.repeat,'one');
  assert.equal(p.next,a);
  await p.audio.onended();
  assert.equal(p.current,a);
  p.control('next');
  assert.equal(p.current,b);
  p.control('repeat');
  assert.equal(p.repeat,'off');
  p.control('volUp');
  p.control('volUp');
  assert.equal(p.audio.volume,1);
  for(let i=0;i<15;i++) p.control('volDown');
  assert.equal(p.audio.volume,0);
  await p.audio.onended();
  assert.equal(p.status,'stopped');
});

test('host settings and up next reflect the returned player state', async () => {
  const calls=[];
  let state={status:'playing',track:a,next:b,volume:0.5,muted:false,shuffle:false,repeat:'off'};
  const update=async body=>{
    calls.push(body);
    state={...state,...body,volume:state.volume+(body.delta||0)};
    return state;
  };
  const p=new Player({mode:update,volume:update},true,()=>{},assert.fail);
  p.receive(state);
  assert.equal(p.next,b);
  await Promise.all(['volUp','mute','shuffle','repeat','repeat','repeat'].map(cmd=>p.control(cmd)));
  assert.deepEqual(calls,[{delta:0.08},{muted:true},{shuffle:true},{repeat:'all'},{repeat:'one'},{repeat:'off'}]);
  assert.equal(p.muted,true);
  assert.equal(p.shuffle,true);
  assert.equal(p.repeat,'off');
  p.close();
});

test('repeat all returns to the first batch after paging and trimming TV history', async () => {
  const {player:p}=fixture();
  const first=Array.from({length:20},(_,i)=>({id:String(i),local:true}));
  const offsets=[];
  p.start(first,19,async offset=>{
    offsets.push(offset);
    return {items:offset ? [b] : [a,missing],more:!offset};
  });
  p.control('repeat');
  await p.advance();
  assert.equal(p.current,a);
  assert.ok(!p.tracks.includes(first[0]));
  await p.advance();
  assert.equal(p.next,first[0]);
  await p.advance();
  assert.equal(p.current,first[0]);
  p.select(19);
  await p.advance();
  assert.equal(p.current,a);
  assert.deepEqual(offsets,[0,2,0]);
  p.close();
});

test('WebAudioElement decodes, seeks, pauses, resumes, adjusts gain and fires onended', async () => {
  let now = 10;
  let lastSource = null;
  let lastGain = null;
  const ctx = {
    state: 'suspended',
    get currentTime() { return now; },
    async resume() { this.state = 'running'; },
    async decodeAudioData() { return { duration: 120 }; },
    createGain() {
      lastGain = { gain: { value: 1 }, connect() {}, disconnect() {} };
      return lastGain;
    },
    createBufferSource() {
      lastSource = {
        buffer: null,
        startedAt: null,
        stopped: false,
        connect() {},
        disconnect() {},
        start(_when, offset) { this.startedAt = offset; },
        stop() { this.stopped = true; }
      };
      return lastSource;
    },
    destination: {}
  };
  const fetcher = async () => ({ ok: true, status: 200, async arrayBuffer() { return new ArrayBuffer(16); } });
  const events = [];
  const el = new WebAudioElement(() => ctx, fetcher);
  el.onwaiting = () => events.push('waiting');
  el.onplaying = () => events.push('playing');
  el.onpause = () => events.push('pause');
  el.onended = () => events.push('ended');
  el.volume = 0.6;
  el.src = 'http://192.168.0.189:47210/v1/media/tracks/1/audio?token=nk_t';
  await el.play();
  assert.equal(ctx.state, 'running');
  assert.equal(el.duration, 120);
  assert.equal(el.paused, false);
  assert.equal(lastSource.startedAt, 0);
  assert.equal(lastGain.gain.value, 0.6);

  now = 15.5;
  assert.equal(el.currentTime, 5.5);
  el.muted = true;
  assert.equal(lastGain.gain.value, 0);
  el.muted = false;
  assert.equal(lastGain.gain.value, 0.6);

  el.currentTime = 42;
  assert.equal(lastSource.startedAt, 42);
  now = 45;
  el.pause();
  assert.equal(el.paused, true);
  assert.equal(el.currentTime, 71.5);

  now = 50;
  await el.play();
  assert.equal(lastSource.startedAt, 71.5);
  lastSource.onended();
  assert.equal(el.ended, true);
  assert.deepEqual(events, ['waiting', 'playing', 'playing', 'pause', 'playing', 'ended']);
  el.removeAttribute('src');
  assert.ok(Number.isNaN(el.duration));
});
