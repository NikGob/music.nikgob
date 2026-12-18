import test from 'node:test';
import assert from 'node:assert/strict';
import { gunzipSync } from 'node:zlib';
import { createHash } from 'node:crypto';
import { build, files } from '../scripts/pack-ipk.mjs';

function unpack(gz) {
  const tar=gunzipSync(gz), result={};
  let pos=0;
  for (;pos<tar.length && tar[pos];) {
    const header=Buffer.from(tar.subarray(pos,pos+512));
    const read=(i,n)=>header.toString('ascii',i,i+n).split('\0')[0];
    const path=read(0,100), size=parseInt(read(124,12),8), checksum=parseInt(read(148,8),8);
    assert.equal(read(257,6),'ustar');
    header.fill(32,148,156);
    assert.equal(checksum,header.reduce((a,b)=>a+b,0));
    pos+=512;
    if (!path.endsWith('/')) result[path]=tar.subarray(pos,pos+size);
    pos+=Math.ceil(size/512)*512;
  }
  assert.deepEqual(tar.subarray(pos),Buffer.alloc(1024));
  return result;
}

test('reproducible Debian ar, valid tar checksums, manifest, PNG dimensions, strict payload budget', () => {
  const {bytes,name,hash}=build();
  assert.equal(hash,createHash('sha256').update(bytes).digest('hex'));
  assert.equal(build().hash,hash);
  assert.ok(bytes.length<200000);
  assert.equal(bytes.toString('ascii',0,8),'!<arch>\n');
  const ar={};
  for(let i=8;i<bytes.length;) {
    const file=bytes.toString('ascii',i,i+16).trim().replace(/\/$/,'');
    assert.equal(bytes.toString('ascii',i+58,i+60),'`\n');
    const size=Number(bytes.toString('ascii',i+48,i+58));
    i+=60;
    ar[file]=bytes.subarray(i,i+size);
    i+=size+size%2;
  }
  assert.deepEqual(Object.keys(ar),['debian-binary','control.tar.gz','data.tar.gz']);
  assert.equal(ar['debian-binary'].toString(),'2.0\n');
  const control=unpack(ar['control.tar.gz'])['./control'].toString();
  const data=unpack(ar['data.tar.gz']);
  const id='dev.nikgob.music.tv', root='./usr/palm/applications/'+id+'/';
  const info=JSON.parse(data[root+'appinfo.json']);
  assert.equal(info.id,id);
  assert.equal(name,id+'_'+info.version+'_all.ipk');
  assert.equal(info.disableBackHistoryAPI,true);
  assert.ok(control.includes('Package: '+id+'\n'));
  assert.ok(control.includes('Architecture: all\n'));
  assert.ok(control.includes('webOS-Package-Format-Version: 2\n'));
  assert.equal(JSON.parse(data['./usr/palm/packages/'+id+'/packageinfo.json']).app,id);
  assert.equal(Object.keys(data).length,files.length+1);
  for(const file of files) assert.ok(data[root+file].length);
  assert.equal(data[root+'fonts/CarmelUIHebrew-Regular.woff2'].toString('ascii',0,4),'wOF2');
  for(const [key,n] of [['icon',80],['largeIcon',130]]) {
    const png=data[root+info[key]];
    assert.equal(png.readUInt32BE(16),n);
    assert.equal(png.readUInt32BE(20),n);
  }
});
