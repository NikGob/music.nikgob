import test from 'node:test'
import assert from 'node:assert/strict'
import { Api,origin,stateOf,clock,eventState } from '../js/api.js'

const song = {id:'abc',title:'Song',artists:['Sun'],local:true,duration_ms:3000}
const state = {status:'playing',track:song,position_ms:800,server_time_ms:1000,at_ms:900,rate:1.5}
const reply = (data,status=200)=>new Response(JSON.stringify(data),{status})
function fixture(...data) {
  const calls=[]
  const api=new Api('10.0.0.1',' a+b/? ',async (url,options)=>{
    calls.push({url, ...options})
    return reply(data.shift())
  })
  return {api,calls}
}
test('normalizes LAN origins and explicit ports',()=>{
  assert.equal(origin(' 192.168.1.1/ '),'http://192.168.1.1:47210')
  assert.equal(origin('https://Example.local'),'https://example.local:47210')
  assert.equal(origin('http://localhost:80/'),'http://localhost')
  assert.equal(origin('[::1]:8443'),'http://[::1]:8443')
  for (const bad of ['','ftp://pc','a b','pc?x','user@pc','pc/api','pc#foo','pc:99999']) assert.throws(()=>origin(bad),{code:'address'})
  assert.throws(()=>new Api('pc','a b'),{code:'unauthorized'})
})
test('guest with media can stream, only allowlisted media and events carry token',async()=>{
  const {api,calls}=fixture({actor:'guest',rights:['read','media']},state)
  assert.deepEqual(await api.connect(),state)
  assert.equal(calls[0].url,'http://10.0.0.1:47210/v1/token')
  assert.ok(calls[1].url.endsWith('/v1/state'))
  assert.equal(calls[0].headers.Authorization,'Bearer a+b/?')
  assert.equal(calls[0].credentials,'omit')
  assert.equal(calls[0].redirect,'error')
  assert.equal(api.audio('a/b'),'http://10.0.0.1:47210/v1/media/tracks/a%2Fb/audio?token=a%2Bb%2F%3F')
  assert.ok(api.cover({cover:'/v1/media/albums/A_B-1/cover'}).endsWith('/cover?token=a%2Bb%2F%3F'))
  for (const cover of ['//example.org','/v1/media/albums/../cover','/v1/media/albums/a/cover?x']) assert.equal(api.cover({cover}),'')
  await assert.rejects(api.command('toggle'),{code:'needPlayer'})
})
test('read-only without media reports required rights and control-only cannot stream',async()=>{
  await assert.rejects(fixture({rights:['read']}).api.connect(),{code:'needMedia'})
  const {api}=fixture({rights:['read','player']},state)
  await api.connect()
  assert.throws(()=>api.audio('abc'),{code:'needMedia'})
  await assert.rejects(api.command('volume',{volume:.4}),{code:'needPlayer'})
  await assert.rejects(api.playEntry(3),{code:'needPlayer'})
})
test('POST transport, PUT mode and volume, stable queue entry',async()=>{
  const {api,calls}=fixture(...Array(5).fill({state}))
  api.rights=['read','player','volume','queue']
  assert.deepEqual(await api.command('play',{kind:'track',id:'abc'}),state)
  await api.command('seek',{position_ms:213})
  await api.command('mode',{repeat:'one'})
  await api.command('volume',{volume:.35})
  await api.playEntry(8)
  assert.deepEqual(calls.map(c=>[c.method,c.url.split('/v1/')[1],JSON.parse(c.body)]),[
    ['POST','player/play',{kind:'track',id:'abc'}],['POST','player/seek',{position_ms:213}],
    ['PUT','player/mode',{repeat:'one'}],['PUT','player/volume',{volume:.35}],['POST','queue/8/play',{}]
  ])
  await assert.rejects(api.command('foo'),{code:'invalid'})
  await assert.rejects(api.playEntry(-1),{code:'invalid'})
})
test('tracks, album search, playlist pagination, queue and timed lyrics',async()=>{
  const album={id:'a',title:'Sea',artists:[]}
  const {api,calls}=fixture(song,{albums:[album]},{tracks:[song]},[{name:'Mix',id:'p'}],
    {tracks:[song],playlist:{track_count:107}},{prev:[],current:{entry:5,track:song},next:[]},
    {lines:[{start_ms:20,text:'Hi'}]}, {tracks:[{}]})
  assert.deepEqual(await api.track('abc'),song)
  assert.deepEqual(await api.search('Sea +','album'),{items:[album],more:false})
  assert.match(calls[1].url,/search\?q=Sea%20%2B&kind=album&offset=0&limit=50$/)
  assert.deepEqual(await api.detail('album','a'),{items:[song],more:false})
  assert.equal((await api.playlists())[0].id,'p')
  assert.equal((await api.detail('playlist','p',100)).more,true)
  assert.ok(calls[4].url.endsWith('playlists/p?offset=100&limit=100'))
  assert.deepEqual(await api.queue(),[{...song,entry:5}])
  assert.equal((await api.lyrics('abc'))[0].text,'Hi')
  await assert.rejects(api.detail('album','b'),{code:'invalid'})
  await assert.rejects(api.search('','track'),{code:'invalid'})
})
test('SSE named events, malformed payloads, clock and cleanup',()=>{
  for (const data of ['bad','{}','null']) assert.equal(eventState({type:'state',data}),null)
  assert.equal(eventState({type:'zone',data:JSON.stringify(state)}),null)
  assert.throws(()=>stateOf({...state,status:'idle'}),{code:'invalid'})
  assert.equal(clock(state,100),1100)
  assert.equal(clock(state,3000),3000)
  assert.equal(clock({...state,rate:0},3000),800)
  let source,received
  class Source {
    constructor(url) {source=this; this.url=url}
    addEventListener(name,fn){this[name]=fn}
    close(){this.closed=true}
  }
  const close=fixture().api.subscribe(s=>received=s,()=>{},Source)
  assert.ok(source.url.endsWith('events?token=a%2Bb%2F%3F'))
  source.state({type:'state',target:source,data:JSON.stringify(state)})
  assert.deepEqual(received,state)
  close()
  assert.ok(source.closed)
})
test('offline host, auth rejection and invalid JSON are distinct',async()=>{
  for (const [request,code] of [[async()=>{throw Error()},'network'],
    [async()=>reply({error:'unauthorized'},401),'unauthorized'],[async()=>new Response('bad'),'invalid']]) {
    const api=new Api('localhost','abc',request)
    await assert.rejects(api.connect(),{code})
  }
})
