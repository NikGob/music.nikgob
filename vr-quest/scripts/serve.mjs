import http from 'node:http'
import https from 'node:https'
import { networkInterfaces } from 'node:os'
import { readFileSync } from 'node:fs'
import { readFile } from 'node:fs/promises'
import { parseArgs } from 'node:util'
import { origin } from '../js/api.js'

const {values} = parseArgs({options:{
  port:{type:'string',default:'8443'}, tls:{type:'boolean'}, cert:{type:'string'},
  key:{type:'string'}, upstream:{type:'string'}, bind:{type:'string',default:'0.0.0.0'}
}})
const port = Number(values.port)
const scheme = values.tls ? 'https' : 'http'
const upstream = values.upstream && new URL(origin(values.upstream))
if (values.tls && !(values.cert && values.key)) throw Error('Use --tls --cert cert.pem --key key.pem')
if (!Number.isInteger(port) || port<1 || port>65535) throw Error('Invalid port')

const mime = {
  html:'text/html; charset=utf-8',
  css:'text/css; charset=utf-8',
  js:'text/javascript; charset=utf-8',
  svg:'image/svg+xml; charset=utf-8',
  webmanifest:'application/manifest+json; charset=utf-8',
  woff2:'font/woff2'
}
const root = new URL('../',import.meta.url)

function reject(res,status) {
  res.writeHead(status).end()
}

// A fixed target and restricted routes keep the LAN server from becoming
// a general proxy. Forward only client-supplied credentials and range headers.
function relay(req,res,path) {
  const routes = {
    GET:/^\/v1\/(token|state|events|queue|search|tracks|albums|playlists|(?:albums|playlists)\/[\w-]+|tracks\/[\w-]+(?:\/lyrics)?|media\/(?:tracks\/[\w-]+\/audio|albums\/[\w-]+\/cover))$/,
    POST:/^\/v1\/(player\/(play|pause|resume|toggle|next|previous|seek)|queue\/\d+\/play)$/,
    PUT:/^\/v1\/player\/(volume|mode)$/
  }
  if (!Object.hasOwn(routes,req.method) || !routes[req.method].test(path)) return reject(res,404)
  const sameSite = req.headers['sec-fetch-site']==='same-origin'
  if (req.headers.origin && req.headers.origin!==scheme+'://'+req.headers.host &&
      !(sameSite && req.headers.origin==='null')) return reject(res,403)
  const headers = {}
  for (const key of ['content-type','authorization','range','accept','last-event-id']) {
    if (req.headers[key]) headers[key]=req.headers[key]
  }
  const client = upstream.protocol==='https:' ? https : http
  const isCover = req.method==='GET' && /^\/v1\/media\/albums\/[\w-]+\/cover$/.test(path)
  const forward = client.request(upstream,{method:req.method,path:req.url,headers}, response=>{
    if (response.statusCode>=300 && response.statusCode<400) {
      const loc = response.headers.location
      response.resume()
      if (isCover && response.statusCode===307 && typeof loc==='string' && /^https?:\/\/[^\r\n]+$/i.test(loc)) {
        res.setHeader('Location', loc)
        res.writeHead(307).end()
        return
      }
      return reject(res,502)
    }
    for (const key of ['content-type','content-range','accept-ranges','content-length']) {
      if (response.headers[key]) res.setHeader(key,response.headers[key])
    }
    res.writeHead(response.statusCode)
    response.on('error',()=>res.destroy())
    response.pipe(res)
  })
  res.on('close',()=>forward.destroy())
  if (path !== '/v1/events') forward.setTimeout(45000,()=>forward.destroy())
  forward.on('error',()=>res.headersSent?res.destroy():reject(res,502))
  req.pipe(forward)
}

async function serve(req,res) {
  res.setHeader('Cache-Control','private, no-store')
  res.setHeader('Referrer-Policy','no-referrer')
  res.setHeader('X-Content-Type-Options','nosniff')
  res.setHeader('Cross-Origin-Resource-Policy','same-origin')
  let path = req.url.split('?')[0]
  if (upstream && path.startsWith('/v1/')) return relay(req,res,path)
  if (path==='/') path='/index.html'
  if (!/^\/(index\.html|style\.css|icon\.svg|manifest\.webmanifest|js\/[\w-]+\.js|fonts\/[\w-]+\.woff2)$/.test(path)) return reject(res,404)
  try {
    const file = await readFile(new URL(path.slice(1),root))
    res.setHeader('Content-Type',mime[path.split('.').pop()])
    res.end(file)
  } catch { reject(res,404) }
}
const server = values.tls ? https.createServer({
  key:readFileSync(values.key),cert:readFileSync(values.cert)
},serve) : http.createServer(serve)
server.listen(port,values.bind,()=>{
  const addresses = Object.values(networkInterfaces()).flat().filter(i=>i.family==='IPv4' && !i.internal)
  for (const host of ['localhost',...addresses.map(i=>i.address)]) {
    if (values.bind==='0.0.0.0' || values.bind===host || (host==='localhost' && values.bind==='127.0.0.1'))
      console.log(scheme+'://'+host+':'+port+'/')
  }
  console.log('adb reverse tcp:'+port+' tcp:'+port)
  if (upstream) console.log('Use the page origin as the server address for the /v1 relay.')
})
