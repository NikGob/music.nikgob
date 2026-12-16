import test from 'node:test';
import assert from 'node:assert/strict';
import lib from '../js/player.js';
const {Player,clock,lineAt}=lib;

const a={id:'a',local:true}, b={id:'b',local:true}, missing={id:'c',local:false};
function fixture() {
  const audio=[], errors=[];
  const player=new Player({audio:id=>'/'+id},false,()=>{},e=>errors.push(e),()=>{
    const el={duration:30,currentTime:0,paused:true,
      async play(){this.paused=false; this.onplaying()},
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
