import { readFileSync, mkdirSync, writeFileSync } from 'node:fs';
import { fileURLToPath, pathToFileURL } from 'node:url';
import { join } from 'node:path';
import { gzipSync } from 'node:zlib';
import { createHash } from 'node:crypto';

const root = fileURLToPath(new URL('../', import.meta.url));
export const files = ['index.html', 'appinfo.json', 'css/tv.css', 'assets/mark.svg',
  'assets/icon.png', 'assets/large.png', 'fonts/CarmelUIHebrew-Regular.woff2',
  ...['i18n','qr','api','player','nav','app'].map(n => 'js/' + n + '.js')];

function tar(entries) {
  const buffers = [];
  for (const [path, bytes] of entries) {
    const dir = path.endsWith('/');
    const header = Buffer.alloc(512);
    if (Buffer.byteLength(path) > 100) throw Error('Long tar path ' + path);
    header.write(path);
    const octal = (n, offset, length) => header.write(n.toString(8).padStart(length - 1, '0') + '\0', offset);
    octal(dir ? 0o755 : 0o644, 100, 8);
    octal(0, 108, 8);
    octal(0, 116, 8);
    octal(bytes.length, 124, 12);
    octal(0, 136, 12);
    header.fill(32, 148, 156);
    header.write(dir ? '5' : '0', 156);
    header.write('ustar\0' + '00', 257);
    header.write('root', 265);
    header.write('root', 297);
    octal(header.reduce((a,b) => a+b, 0), 148, 7);
    buffers.push(header, bytes, Buffer.alloc((512 - bytes.length % 512) % 512));
  }
  return gzipSync(Buffer.concat([...buffers, Buffer.alloc(1024)]), { level:9 });
}

function member(name, data) {
  const header = [name + '/', '0', '0', '0', '100644', String(data.length)]
    .map((x,i) => x.padEnd([16,12,6,6,8,10][i])).join('') + '`\n';
  return Buffer.concat([Buffer.from(header), data, Buffer.from(data.length % 2 ? '\n' : '')]);
}

export function build() {
  const {id,version,title,vendor} = JSON.parse(readFileSync(join(root,'appinfo.json')));
  const entries = new Map();
  function add(path, data) {
    const parts = path.split('/');
    for (let i=1; i<parts.length; i++) entries.set('./' + parts.slice(0,i).join('/') + '/', Buffer.alloc(0));
    entries.set('./' + path, data);
  }
  for (const file of files) add('usr/palm/applications/' + id + '/' + file, readFileSync(join(root,file)));
  add('usr/palm/packages/' + id + '/packageinfo.json', Buffer.from(JSON.stringify({
    id, version, vendor, app:id
  })));
  const size = [...entries.values()].reduce((s,b) => s+b.length, 0);
  const control = [
    'Package: ' + id, 'Version: ' + version, 'Section: misc', 'Priority: optional',
    'Architecture: all', 'Maintainer: ' + vendor, 'Installed-Size: ' + Math.ceil(size/1024),
    'Description: ' + title + ' for LG webOS TV',
    'webOS-Package-Format-Version: 2', 'webOS-Packager-Version: 1.0.0', ''
  ].join('\n');
  const bytes = Buffer.concat([Buffer.from('!<arch>\n'), member('debian-binary', Buffer.from('2.0\n')),
    member('control.tar.gz', tar([['./control', Buffer.from(control)]])), member('data.tar.gz', tar(entries))]);
  if (bytes.length >= 200000) throw Error('Package exceeds TV budget');
  return { bytes, name:id + '_' + version + '_all.ipk', hash:createHash('sha256').update(bytes).digest('hex') };
}

if (process.argv[1] && pathToFileURL(process.argv[1]).href === import.meta.url) {
  const {bytes, name, hash} = build();
  const out = join(root, 'dist');
  mkdirSync(out, { recursive:true });
  writeFileSync(join(out,name), bytes);
  writeFileSync(join(out,name + '.sha256'), hash + '  ' + name + '\n');
  console.log(name, bytes.length, 'bytes\nSHA-256', hash);
}
