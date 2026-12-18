(function (root) {
  'use strict';

  // GF(256) with QR primitive polynomial x^8 + x^4 + x^3 + x^2 + 1 (0x11d)
  const EXP = new Uint8Array(512);
  const LOG = new Uint8Array(256);
  for (let i = 0, x = 1; i < 255; i++) {
    EXP[i] = x;
    EXP[i + 255] = x;
    LOG[x] = i;
    x <<= 1;
    if (x & 0x100) x ^= 0x11d;
  }

  function gfMul(a, b) {
    return a && b ? EXP[LOG[a] + LOG[b]] : 0;
  }

  function rsGenerator(degree) {
    let poly = [1];
    for (let i = 0; i < degree; i++) {
      const next = new Array(poly.length + 1).fill(0);
      const factor = EXP[i];
      for (let j = 0; j < poly.length; j++) {
        next[j] ^= poly[j];
        next[j + 1] ^= gfMul(poly[j], factor);
      }
      poly = next;
    }
    return poly;
  }

  function rsEncode(data, ecLen) {
    const gen = rsGenerator(ecLen);
    const rem = new Uint8Array(ecLen);
    for (let i = 0; i < data.length; i++) {
      const factor = data[i] ^ rem[0];
      rem.copyWithin(0, 1);
      rem[ecLen - 1] = 0;
      if (factor) {
        for (let j = 0; j < ecLen; j++) {
          rem[j] ^= gfMul(gen[j + 1], factor);
        }
      }
    }
    return rem;
  }

  // ISO/IEC 18004 Table 9 — Error Correction Level H, Versions 1..6
  // blocks: [count, dataCodewordsPerBlock, ecCodewordsPerBlock]
  const VERSIONS_H = [
    null,
    { version: 1, size: 21, align: [], totalData: 9, ecPerBlock: 17, blocks: [[1, 9, 17]] },
    { version: 2, size: 25, align: [6, 18], totalData: 16, ecPerBlock: 28, blocks: [[1, 16, 28]] },
    { version: 3, size: 29, align: [6, 22], totalData: 26, ecPerBlock: 22, blocks: [[2, 13, 22]] },
    { version: 4, size: 33, align: [6, 26], totalData: 36, ecPerBlock: 16, blocks: [[4, 9, 16]] },
    { version: 5, size: 37, align: [6, 30], totalData: 46, ecPerBlock: 22, blocks: [[2, 11, 22], [2, 12, 22]] },
    { version: 6, size: 41, align: [6, 34], totalData: 60, ecPerBlock: 28, blocks: [[4, 15, 28]] }
  ];

  // Format information bits for EC Level H (indicator 0b10 = 2) and mask 0..7
  function formatBits(mask) {
    const data = (2 << 3) | (mask & 7);
    let rem = data << 10;
    for (let i = 14; i >= 10; i--) {
      if ((rem >>> i) & 1) rem ^= 0x537 << (i - 10);
    }
    return ((data << 10) | rem) ^ 0x5412;
  }

  function toUtf8Bytes(text) {
    if (typeof TextEncoder !== 'undefined') return new TextEncoder().encode(text);
    const out = [];
    for (let i = 0; i < text.length; i++) {
      let c = text.charCodeAt(i);
      if (c < 0x80) out.push(c);
      else if (c < 0x800) out.push(0xc0 | (c >> 6), 0x80 | (c & 0x3f));
      else out.push(0xe0 | (c >> 12), 0x80 | ((c >> 6) & 0x3f), 0x80 | (c & 0x3f));
    }
    return Uint8Array.from(out);
  }

  function pickVersion(byteLen) {
    const neededBits = 4 + 8 + byteLen * 8;
    for (let v = 1; v < VERSIONS_H.length; v++) {
      if (neededBits <= VERSIONS_H[v].totalData * 8) return VERSIONS_H[v];
    }
    throw new RangeError('QR payload too long for EC-H versions 1..6 (' + byteLen + ' bytes)');
  }

  function buildDataCodewords(bytes, totalData) {
    const bits = [];
    const pushBits = (val, count) => {
      for (let i = count - 1; i >= 0; i--) bits.push((val >>> i) & 1);
    };
    pushBits(0b0100, 4); // Byte mode
    pushBits(bytes.length, 8); // Character count (V1..V9)
    for (let i = 0; i < bytes.length; i++) pushBits(bytes[i], 8);
    const capacityBits = totalData * 8;
    const term = Math.min(4, capacityBits - bits.length);
    for (let i = 0; i < term; i++) bits.push(0);
    while (bits.length % 8 !== 0) bits.push(0);

    const out = new Uint8Array(totalData);
    let idx = 0;
    for (let i = 0; i < bits.length; i += 8) {
      let b = 0;
      for (let j = 0; j < 8; j++) b = (b << 1) | bits[i + j];
      out[idx++] = b;
    }
    const pads = [0xec, 0x11];
    for (let p = 0; idx < totalData; p++) out[idx++] = pads[p & 1];
    return out;
  }

  function interleaveBlocks(dataCodewords, spec) {
    const dataBlocks = [];
    const ecBlocks = [];
    let offset = 0;
    let maxData = 0;
    for (const [count, dataLen, ecLen] of spec.blocks) {
      for (let i = 0; i < count; i++) {
        const chunk = dataCodewords.subarray(offset, offset + dataLen);
        offset += dataLen;
        dataBlocks.push(chunk);
        ecBlocks.push(rsEncode(chunk, ecLen));
        if (dataLen > maxData) maxData = dataLen;
      }
    }
    const result = [];
    for (let i = 0; i < maxData; i++) {
      for (let b = 0; b < dataBlocks.length; b++) {
        if (i < dataBlocks[b].length) result.push(dataBlocks[b][i]);
      }
    }
    for (let i = 0; i < spec.ecPerBlock; i++) {
      for (let b = 0; b < ecBlocks.length; b++) {
        result.push(ecBlocks[b][i]);
      }
    }
    return Uint8Array.from(result);
  }

  function createGrid(size, fill = 0) {
    return Array.from({ length: size }, () => new Uint8Array(size).fill(fill));
  }

  function placeFunctions(modules, isFunc, spec) {
    const size = spec.size;
    const setFn = (r, c, v) => {
      if (r >= 0 && r < size && c >= 0 && c < size) {
        modules[r][c] = v ? 1 : 0;
        isFunc[r][c] = 1;
      }
    };

    // Finder patterns (7x7) + 1-module white separator
    const finder = (top, left) => {
      for (let dr = -1; dr <= 7; dr++) {
        for (let dc = -1; dc <= 7; dc++) {
          const r = top + dr, c = left + dc;
          if (r < 0 || r >= size || c < 0 || c >= size) continue;
          const dist = Math.max(Math.abs(dr - 3), Math.abs(dc - 3));
          setFn(r, c, dist !== 2 && dist !== 4);
        }
      }
    };
    finder(0, 0);
    finder(0, size - 7);
    finder(size - 7, 0);

    // Alignment patterns (5x5)
    for (const r0 of spec.align) {
      for (const c0 of spec.align) {
        if (isFunc[r0][c0]) continue;
        for (let dr = -2; dr <= 2; dr++) {
          for (let dc = -2; dc <= 2; dc++) {
            const dist = Math.max(Math.abs(dr), Math.abs(dc));
            setFn(r0 + dr, c0 + dc, dist !== 1);
          }
        }
      }
    }

    // Timing patterns
    for (let i = 8; i < size - 8; i++) {
      const dark = (i & 1) === 0 ? 1 : 0;
      if (!isFunc[6][i]) setFn(6, i, dark);
      if (!isFunc[i][6]) setFn(i, 6, dark);
    }

    // Always-dark module
    setFn(4 * spec.version + 9, 8, 1);

    // Reserve format info cells
    for (let i = 0; i <= 8; i++) {
      if (!isFunc[8][i]) setFn(8, i, 0);
      if (!isFunc[i][8]) setFn(i, 8, 0);
    }
    for (let i = size - 8; i < size; i++) {
      if (!isFunc[8][i]) setFn(8, i, 0);
      if (i >= size - 7 && !isFunc[i][8]) setFn(i, 8, 0);
    }
  }

  function writeFormat(modules, size, mask) {
    const bits = formatBits(mask);
    const bit = i => (bits >>> i) & 1;

    // Copy 1 around top-left finder
    for (let i = 0; i <= 5; i++) modules[i][8] = bit(i);
    modules[7][8] = bit(6);
    modules[8][8] = bit(7);
    modules[8][7] = bit(8);
    for (let i = 9; i <= 14; i++) modules[8][14 - i] = bit(i);

    // Copy 2 top-right & bottom-left
    for (let i = 0; i <= 7; i++) modules[8][size - 1 - i] = bit(i);
    for (let i = 8; i <= 14; i++) modules[size - 15 + i][8] = bit(i);
  }

  function placeData(modules, isFunc, codewords) {
    const size = modules.length;
    let bitIdx = 0;
    const totalBits = codewords.length * 8;
    let upward = true;
    for (let col = size - 1; col >= 1; col -= 2) {
      if (col === 6) col = 5;
      for (let step = 0; step < size; step++) {
        const r = upward ? size - 1 - step : step;
        for (let dx = 0; dx < 2; dx++) {
          const c = col - dx;
          if (isFunc[r][c]) continue;
          let v = 0;
          if (bitIdx < totalBits) {
            v = (codewords[bitIdx >>> 3] >>> (7 - (bitIdx & 7))) & 1;
            bitIdx++;
          }
          modules[r][c] = v;
        }
      }
      upward = !upward;
    }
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

  function applyMask(base, isFunc, mask) {
    const size = base.length;
    const fn = MASKS[mask];
    const grid = createGrid(size);
    for (let r = 0; r < size; r++) {
      for (let c = 0; c < size; c++) {
        grid[r][c] = isFunc[r][c] ? base[r][c] : base[r][c] ^ (fn(r, c) ? 1 : 0);
      }
    }
    writeFormat(grid, size, mask);
    return grid;
  }

  function penaltyLine(line) {
    let score = 0;
    let runColor = line[0], runLen = 1;
    for (let i = 1; i < line.length; i++) {
      if (line[i] === runColor) {
        runLen++;
      } else {
        if (runLen >= 5) score += 3 + (runLen - 5);
        runColor = line[i];
        runLen = 1;
      }
    }
    if (runLen >= 5) score += 3 + (runLen - 5);

    // Finder-like 1:1:3:1:1 with 4 light modules on either side
    for (let i = 0; i <= line.length - 11; i++) {
      const a = line[i] === 1 && line[i + 1] === 0 && line[i + 2] === 1 && line[i + 3] === 1 &&
        line[i + 4] === 1 && line[i + 5] === 0 && line[i + 6] === 1 &&
        line[i + 7] === 0 && line[i + 8] === 0 && line[i + 9] === 0 && line[i + 10] === 0;
      const b = line[i] === 0 && line[i + 1] === 0 && line[i + 2] === 0 && line[i + 3] === 0 &&
        line[i + 4] === 1 && line[i + 5] === 0 && line[i + 6] === 1 && line[i + 7] === 1 &&
        line[i + 8] === 1 && line[i + 9] === 0 && line[i + 10] === 1;
      if (a || b) score += 40;
    }
    return score;
  }

  function penaltyScore(grid) {
    const size = grid.length;
    let score = 0;
    const col = new Uint8Array(size);
    let dark = 0;
    for (let r = 0; r < size; r++) {
      score += penaltyLine(grid[r]);
      for (let c = 0; c < size; c++) {
        dark += grid[r][c];
        if (r < size - 1 && c < size - 1) {
          const sum = grid[r][c] + grid[r][c + 1] + grid[r + 1][c] + grid[r + 1][c + 1];
          if (sum === 0 || sum === 4) score += 3;
        }
      }
    }
    for (let c = 0; c < size; c++) {
      for (let r = 0; r < size; r++) col[r] = grid[r][c];
      score += penaltyLine(col);
    }
    const pct = (dark * 100) / (size * size);
    score += Math.floor(Math.abs(pct - 50) / 5) * 10;
    return score;
  }

  function encode(text) {
    const bytes = toUtf8Bytes(String(text));
    const spec = pickVersion(bytes.length);
    const dataCodewords = buildDataCodewords(bytes, spec.totalData);
    const codewords = interleaveBlocks(dataCodewords, spec);
    const base = createGrid(spec.size);
    const isFunc = createGrid(spec.size);
    placeFunctions(base, isFunc, spec);
    placeData(base, isFunc, codewords);

    let bestMask = 0, bestScore = Infinity, bestGrid = null;
    for (let m = 0; m < 8; m++) {
      const candidate = applyMask(base, isFunc, m);
      const score = penaltyScore(candidate);
      if (score < bestScore) {
        bestScore = score;
        bestMask = m;
        bestGrid = candidate;
      }
    }

    return {
      version: spec.version,
      size: spec.size,
      mask: bestMask,
      ecLevel: 'H',
      modules: bestGrid,
      isFunc,
      codewords,
      dataCodewords
    };
  }

  function isFinderCell(r, c, size) {
    return (r < 7 && c < 7) || (r < 7 && c >= size - 7) || (r >= size - 7 && c < 7);
  }

  function badgeBounds(size) {
    // The full backing plate fits within these cells (at most 7/37 of the symbol).
    const span = size >= 37 ? 7 : size >= 29 ? 5 : 0;
    if (!span) return null;
    const start = Math.floor((size - span) / 2);
    return { start, end: start + span - 1, span };
  }

  function renderFinder(x, y, darkColor) {
    // Keep the outer corners close to square for camera perspective detection.
    return '<rect x="' + x + '" y="' + y + '" width="7" height="7" rx=".4" fill="' + darkColor + '"/>' +
      '<rect x="' + (x + 1) + '" y="' + (y + 1) + '" width="5" height="5" rx=".45" fill="#ffffff"/>' +
      '<rect x="' + (x + 2) + '" y="' + (y + 2) + '" width="3" height="3" rx=".7" fill="' + darkColor + '"/>';
  }

  function renderCenterBadge(bounds, quiet) {
    const start = quiet + bounds.start;
    // The white rim and tilted TV smile scale together inside the reserved square.
    return '<g class="qr-badge" transform="translate(' + start + ' ' + start + ') scale(' + bounds.span / 28 + ')">' +
      '<rect width="28" height="28" rx="8" fill="#ffffff"/>' +
      '<rect x="2" y="2" width="24" height="24" rx="6" fill="#111118"/>' +
      '<g transform="rotate(-18 14 14)" fill="#111118">' +
      '<circle cx="14" cy="14" r="9.5" fill="#ffce69"/>' +
      '<ellipse cx="11" cy="11.3" rx="1.65" ry="3.4"/>' +
      '<ellipse cx="15.8" cy="11.3" rx="1.65" ry="3.4"/>' +
      '<path d="M8.5 15.6C9.5 21.3 18.5 21.3 19.5 15.6" fill="none" stroke="#111118" stroke-width="2.2" stroke-linecap="round"/>' +
      '</g></g>';
  }

  function renderSvg(text, options = {}) {
    const qr = typeof text === 'string' ? encode(text) : text;
    const quiet = Number.isInteger(options.quiet) && options.quiet >= 4 ? options.quiet : 4;
    const darkColor = options.darkColor || '#111118';
    const badge = options.badge === false ? null : badgeBounds(qr.size);
    const total = qr.size + quiet * 2;

    const parts = [];
    for (let r = 0; r < qr.size; r++) {
      for (let c = 0; c < qr.size; c++) {
        if (!qr.modules[r][c]) continue;
        if (isFinderCell(r, c, qr.size)) continue;
        if (badge && r >= badge.start && r <= badge.end && c >= badge.start && c <= badge.end) continue;
        const x = quiet + c;
        const y = quiet + r;
        parts.push('M' + x + ' ' + y + 'h1v1h-1z');
      }
    }

    const finders =
      renderFinder(quiet, quiet, darkColor) +
      renderFinder(quiet + qr.size - 7, quiet, darkColor) +
      renderFinder(quiet, quiet + qr.size - 7, darkColor);

    return '<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 ' + total + ' ' + total +
      '" shape-rendering="geometricPrecision" role="img" aria-label="QR">' +
      '<rect width="' + total + '" height="' + total + '" fill="#ffffff"/>' +
      '<path d="' + parts.join('') + '" fill="' + darkColor + '" shape-rendering="crispEdges"/>' +
      finders +
      (badge ? renderCenterBadge(badge, quiet) : '') +
      '</svg>';
  }

  const qrApi = { encode, renderSvg, rsEncode, formatBits, badgeBounds, VERSIONS_H };
  if (typeof module !== 'undefined') module.exports = qrApi;
  else root.TVQr = qrApi;
})(globalThis);
