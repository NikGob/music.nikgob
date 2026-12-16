export function parseLyrics(data) {
  const plain = typeof data === 'string' ? data : data.plain || ''
  const lines = (data.lines || []).filter(l => !l.background && Number.isFinite(l.start_ms))
    .map(l => ({ ...l, text: l.text || l.words?.map(w => w.text).join('') || '♪' }))
  if (!lines.length) {
    const offset = Number(plain.match(/\[offset:([+-]?\d+)\]/i)?.[1] || 0)
    for (const row of plain.split(/\r?\n/)) {
      const stamp = /\[(\d+):(\d{2})(?:[.:](\d{1,3}))?\]/g
      const text = row.replace(stamp, '').trim() || '♪'
      for (const [, min, sec, frac = ''] of row.matchAll(stamp)) {
        const start = (+min * 60 + +sec) * 1000 + +frac.padEnd(3, '0')
        lines.push({ text, start_ms: Math.max(0, start - offset) })
      }
    }
  }
  if (!lines.length) return plain.split(/\r?\n/).filter(s => s.trim()).map(text => ({ text }))
  return lines.sort((a,b) => a.start_ms - b.start_ms)
}

export function lastStarted(lines, ms) {
  let a = 0, b = lines.length
  while (a < b) {
    const mid = (a + b) >>> 1
    if (lines[mid].start_ms <= ms) a = mid + 1
    else b = mid
  }
  return a - 1
}

export function activeLine(lines, ms) {
  const index = lastStarted(lines, ms)
  const line = lines[index]
  return !line || (line.end_ms != null && ms >= line.end_ms) ? -1 : index
}

export function attenuation(delta) {
  const d = Math.abs(delta)
  return {
    depth: .088 * d,
    opacity: Math.max(0, 1 - d * .265),
    blur: Math.min(3, d * .55)
  }
}

// Analytic critically damped spring, in line units.
export function spring(state, target, dt) {
  const offset = state.value - target
  const impulse = state.speed + 14 * offset
  const decay = Math.exp(-14 * dt)
  state.value = target + (offset + impulse * dt) * decay
  state.speed = (state.speed - 14 * impulse * dt) * decay
}
