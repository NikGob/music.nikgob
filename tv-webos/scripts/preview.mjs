import http from 'node:http';
import https from 'node:https';
import { readFile } from 'node:fs/promises';
import { pathToFileURL } from 'node:url';
import { files } from './pack-ipk.mjs';

const bind = process.env.BIND || '127.0.0.1';
const port = Number(process.env.PORT || 8080);
const address = 'http://' + bind + ':' + port;
const allowed = /^\/v1\/(?:state|token|events|queue|search|albums|artists|tracks|playlists|(?:albums|artists|playlists)\/[\w-]+|tracks\/[\w-]+(?:\/lyrics)?|media\/(?:albums\/[\w-]+\/cover|tracks\/[\w-]+\/audio))$/;
const settings = /^\/v1\/player\/(?:volume|mode)$/;
const commands = /^\/v1\/(?:player\/(?:play|resume|pause|toggle|next|previous|seek)|queue\/\d+\/play)$/;
const types = { html:'text/html', css:'text/css', js:'text/javascript', svg:'image/svg+xml', png:'image/png', json:'application/json', woff2:'font/woff2' };

export function preview(host, tvOrigin) {
  const upstream = host && new URL(host);
  return http.createServer(async (req,res) => {
    const fail = code => { res.writeHead(code); res.end(); };
    const path = req.url.split('?')[0];
    res.setHeader('Cache-Control','no-store');
    if (path.startsWith('/v1/') && upstream) {
      const origin = req.headers.origin;
      if (origin && origin !== address && origin !== tvOrigin) return fail(403);
      if (origin) res.setHeader('Access-Control-Allow-Origin',origin);
      res.setHeader('Vary','Origin');
      res.setHeader('Access-Control-Allow-Headers','Authorization, Content-Type, Range');
      res.setHeader('Access-Control-Allow-Methods','GET, HEAD, POST, PUT, OPTIONS');
      if (req.method === 'OPTIONS') return fail(204);
      if (!(req.method === 'POST' ? commands.test(path) : req.method === 'PUT' ? settings.test(path) :
          ['GET','HEAD'].includes(req.method) && allowed.test(path)))
        return fail(404);
      const headers = {};
      for (const key of ['authorization','content-type','range','content-length','last-event-id'])
        if (req.headers[key]) headers[key] = req.headers[key];
      const client = upstream.protocol === 'https:' ? https : http;
      const pending = client.request(upstream, { method:req.method, path:req.url, headers }, reply => {
        for (const key of ['content-type','content-length','accept-ranges','content-range','location'])
          if (reply.headers[key]) res.setHeader(key, reply.headers[key]);
        res.writeHead(reply.statusCode);
        reply.on('error', () => res.destroy());
        reply.pipe(res);
      });
      pending.on('error', () => res.headersSent ? res.destroy() : fail(502));
      res.on('close', () => pending.destroy());
      req.pipe(pending);
      return;
    }
    const file = path === '/' ? 'index.html' : path.slice(1);
    if (!files.includes(file)) return fail(404);
    try {
      const bytes = await readFile(new URL('../' + file,import.meta.url));
      res.setHeader('Content-Type',types[file.split('.').pop()]);
      res.end(bytes);
    } catch { fail(500); }
  });
}

if (process.argv[1] && pathToFileURL(process.argv[1]).href === import.meta.url) {
  preview(process.env.HOST_API, process.env.TV_ORIGIN)
    .listen(port, bind, () => console.log('Preview', address));
}
