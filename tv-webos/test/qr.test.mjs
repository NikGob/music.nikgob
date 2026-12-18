import test from 'node:test';
import assert from 'node:assert/strict';
import qr from '../js/qr.js';

const { encode, renderSvg, formatBits, badgeBounds, VERSIONS_H } = qr;

// Independent GF(256) arithmetic for verifying Reed-Solomon syndromes & decoding
const EXP = new Uint8Array(512);
const LOG = new Uint8Array(256);
for (let i = 0, x = 1; i < 255; i++) {
  EXP[i] = x;
  EXP[i + 255] = x;
  LOG[x] = i;
  x <<= 1;
  if (x & 0x100) x ^= 0x11d;
}
const gfMul = (a, b) => (a && b ? EXP[LOG[a] + LOG[b]] : 0);

function evalPoly(coeffs, x) {
  let y = 0;
  for (let i = 0; i < coeffs.length; i++) {
    y = gfMul(y, x) ^ coeffs[i];
  }
  return y;
}

const MASKS = [
  (r, c) => ((r + c) & 1) === 0,
  (r) => (r & 1) === 0,
  (_, c) => c % 3 === 0,
  (r, c) => (r + c) % 3 === 0,
  (r, c) => (((r >> 1) + Math.floor(c / 3)) & 1) === 0,
  (r, c) => ((r * c) % 2) + ((r * c) % 3) === 0,
  (r, c) => ((((r * c) % 2) + ((r * c) % 3)) & 1) === 0,
  (r, c) => ((((r + c) % 2) + ((r * c) % 3)) & 1) === 0
];

function readFormatCopy1(modules) {
  let bits = 0;
  for (let i = 0; i <= 5; i++) bits |= modules[i][8] << i;
  bits |= modules[7][8] << 6;
  bits |= modules[8][8] << 7;
  bits |= modules[8][7] << 8;
  for (let i = 9; i <= 14; i++) bits |= modules[8][14 - i] << i;
  return bits;
}

function readFormatCopy2(modules) {
  const size = modules.length;
  let bits = 0;
  for (let i = 0; i <= 7; i++) bits |= modules[8][size - 1 - i] << i;
  for (let i = 8; i <= 14; i++) bits |= modules[size - 15 + i][8] << i;
  return bits;
}

function decodeMatrix(encoded) {
  const { modules, isFunc, version, size } = encoded;
  const spec = VERSIONS_H[version];

  // Verify both format copies match and carry EC Level H (indicator 0b10)
  const f1 = readFormatCopy1(modules);
  const f2 = readFormatCopy2(modules);
  assert.equal(f1, f2, 'Both format information copies must match');
  const unmaskedFmt = f1 ^ 0x5412;
  const ecIndicator = (unmaskedFmt >>> 13) & 0b11;
  const mask = (unmaskedFmt >>> 10) & 0b111;
  assert.equal(ecIndicator, 0b10, 'Format info must encode EC Level H (10)');
  assert.equal(f1, formatBits(mask));

  // Verify BCH(15, 5) remainder of format info is zero
  let rem = unmaskedFmt;
  for (let i = 14; i >= 10; i--) {
    if ((rem >>> i) & 1) rem ^= 0x537 << (i - 10);
  }
  assert.equal(rem, 0, 'Format info BCH remainder must be 0');

  // Extract raw interleaved bits in standard zig-zag order and unmask
  const maskFn = MASKS[mask];
  const bits = [];
  let upward = true;
  for (let col = size - 1; col >= 1; col -= 2) {
    if (col === 6) col = 5;
    for (let step = 0; step < size; step++) {
      const r = upward ? size - 1 - step : step;
      for (let dx = 0; dx < 2; dx++) {
        const c = col - dx;
        if (isFunc[r][c]) continue;
        bits.push(modules[r][c] ^ (maskFn(r, c) ? 1 : 0));
      }
    }
    upward = !upward;
  }

  const totalCodewords = spec.totalData + spec.blocks.reduce((s, [cnt, , ec]) => s + cnt * ec, 0);
  const codewords = new Uint8Array(totalCodewords);
  for (let i = 0; i < totalCodewords; i++) {
    let b = 0;
    for (let j = 0; j < 8; j++) b = (b << 1) | bits[i * 8 + j];
    codewords[i] = b;
  }

  // De-interleave into data + EC blocks and check every Reed-Solomon syndrome
  const blockDefs = [];
  for (const [count, dataLen, ecLen] of spec.blocks) {
    for (let i = 0; i < count; i++) blockDefs.push({ data: new Uint8Array(dataLen), ec: new Uint8Array(ecLen) });
  }
  const maxData = Math.max(...blockDefs.map(b => b.data.length));
  let idx = 0;
  for (let i = 0; i < maxData; i++) {
    for (const blk of blockDefs) {
      if (i < blk.data.length) blk.data[i] = codewords[idx++];
    }
  }
  for (let i = 0; i < spec.ecPerBlock; i++) {
    for (const blk of blockDefs) {
      blk.ec[i] = codewords[idx++];
    }
  }

  // Every block codeword polynomial must evaluate to 0 at alpha^0 .. alpha^(ecLen-1)
  for (const blk of blockDefs) {
    const full = new Uint8Array(blk.data.length + blk.ec.length);
    full.set(blk.data, 0);
    full.set(blk.ec, blk.data.length);
    for (let r = 0; r < blk.ec.length; r++) {
      assert.equal(evalPoly(full, EXP[r]), 0, `RS syndrome S_${r} must be 0`);
    }
  }

  // Reassemble data stream and parse Byte mode payload
  const allData = [];
  for (const blk of blockDefs) allData.push(...blk.data);
  const dataBits = [];
  for (const byte of allData) {
    for (let i = 7; i >= 0; i--) dataBits.push((byte >>> i) & 1);
  }
  const readBits = (offset, len) => {
    let v = 0;
    for (let i = 0; i < len; i++) v = (v << 1) | dataBits[offset + i];
    return v;
  };
  assert.equal(readBits(0, 4), 0b0100, 'Mode must be Byte (0100)');
  const charCount = readBits(4, 8);
  const out = new Uint8Array(charCount);
  for (let i = 0; i < charCount; i++) out[i] = readBits(12 + i * 8, 8);
  return new TextDecoder().decode(out);
}

test('encodes production TV pairing URL into ISO-compliant EC-H QR with verified RS parity and round-trip decode', () => {
  const url = 'https://music.nikgob.com/tv?code=482917';
  const res = encode(url);
  assert.equal(res.ecLevel, 'H');
  assert.equal(res.version, 5);
  assert.equal(res.size, 37);
  assert.equal(res.modules.length, 37);
  assert.equal(res.modules[0].length, 37);

  // Verify 3 finder patterns (7x7) and separators
  const checkFinder = (r0, c0) => {
    for (let dr = 0; dr < 7; dr++) {
      for (let dc = 0; dc < 7; dc++) {
        const dist = Math.max(Math.abs(dr - 3), Math.abs(dc - 3));
        const expected = dist !== 2 ? 1 : 0;
        assert.equal(res.modules[r0 + dr][c0 + dc], expected, `finder (${r0 + dr},${c0 + dc})`);
      }
    }
  };
  checkFinder(0, 0);
  checkFinder(0, res.size - 7);
  checkFinder(res.size - 7, 0);

  // Verify always-dark module at (4*version + 9, 8)
  assert.equal(res.modules[4 * res.version + 9][8], 1);

  // Verify timing patterns
  for (let i = 8; i < res.size - 8; i++) {
    const expected = (i & 1) === 0 ? 1 : 0;
    assert.equal(res.modules[6][i], expected);
    assert.equal(res.modules[i][6], expected);
  }

  // Full round-trip decode + RS syndrome check
  assert.equal(decodeMatrix(res), url);
});

test('supports EC-H versions 1 through 6 and round-trips every payload size', () => {
  const cases = [
    ['12345', 1, 21],
    ['https://nik.gb', 2, 25],
    ['https://nikgob.com/tv?c=1', 4, 33],
    ['https://nikgob.com/12345', 3, 29],
    ['https://music.nikgob.com/tv?code=000000', 5, 37],
    ['https://music.nikgob.com/tv?code=482917&extra=123456', 6, 41]
  ];
  for (const [text, expectedVersion, expectedSize] of cases) {
    const encoded = encode(text);
    assert.equal(encoded.version, expectedVersion, text);
    assert.equal(encoded.size, expectedSize, text);
    assert.equal(decodeMatrix(encoded), text, text);
  }
  assert.throws(() => encode('x'.repeat(59)), RangeError);
});

test('formatBits matches ISO/IEC 18004 reference vector for EC-H mask 0', () => {
  assert.equal(formatBits(0), 0b001011010001001);
});

test('center logo badge stays well within EC-H error correction budget per RS block', () => {
  const url = 'https://music.nikgob.com/tv?code=482917';
  const encoded = encode(url);
  const spec = VERSIONS_H[encoded.version];
  const badge = badgeBounds(encoded.size);
  assert.ok(badge, 'V5 QR should include a centered badge');
  assert.ok(badge.span / encoded.size < 0.2, 'Badge width must stay under 20% of QR width');

  // Map every zig-zag bit back to its codeword index and check which codewords overlap the badge
  const corruptedCodewords = new Set();
  let bitIdx = 0;
  let upward = true;
  for (let col = encoded.size - 1; col >= 1; col -= 2) {
    if (col === 6) col = 5;
    for (let step = 0; step < encoded.size; step++) {
      const r = upward ? encoded.size - 1 - step : step;
      for (let dx = 0; dx < 2; dx++) {
        const c = col - dx;
        if (encoded.isFunc[r][c]) continue;
        if (r >= badge.start && r <= badge.end && c >= badge.start && c <= badge.end) {
          corruptedCodewords.add(bitIdx >>> 3);
        }
        bitIdx++;
      }
    }
    upward = !upward;
  }

  // Count corrupted codewords per interleaved RS block
  const blockCount = spec.blocks.reduce((sum, [cnt]) => sum + cnt, 0);
  const perBlockErrors = new Array(blockCount).fill(0);
  for (const cw of corruptedCodewords) {
    perBlockErrors[cw % blockCount]++;
  }
  const maxCorrectableUnknownErrors = Math.floor(spec.ecPerBlock / 2);
  for (const errs of perBlockErrors) {
    assert.ok(
      errs <= Math.floor(maxCorrectableUnknownErrors / 2),
      `Expected <= ${Math.floor(maxCorrectableUnknownErrors / 2)} badge-obscured codewords per block, got ${errs} (budget ${maxCorrectableUnknownErrors})`
    );
  }
});

test('renderSvg produces crisp self-contained SVG with 4-module quiet zone, rounded finders, and brand badge', () => {
  const url = 'https://music.nikgob.com/tv?code=482917';
  const svg = renderSvg(url);
  assert.ok(svg.startsWith('<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 45 45"'));
  assert.ok(svg.endsWith('</svg>'));
  assert.ok(svg.includes('<rect width="45" height="45" fill="#ffffff"/>'));
  assert.ok(svg.includes('fill="#111118"'));
  assert.ok(svg.includes('stroke="#111118"'));
  assert.ok(svg.includes('class="qr-badge"'));
});
