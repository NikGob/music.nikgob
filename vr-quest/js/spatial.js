export const clamp = (x, lo = 0, hi = 1) => Math.min(hi, Math.max(lo, x))
export const radius = 1.75
// Arc lengths and heights in metres. UI coordinates start in the upper left.
function panel(id, angle, width, height, w, h) {
  return { id, angle, arc: width / radius, y: 0, height, radius, w, h }
}
export const panels = [
  panel('library', -.723, 1.06, 1.18, 900, 1000),
  panel('deck', 0, 1.34, 1.33, 1100, 1092),
  panel('lyrics', .723, 1.06, 1.18, 900, 1000)
]

export function point(p, u, v) {
  const theta = p.angle + (u - .5) * p.arc
  return [p.radius * Math.sin(theta), p.y + (.5 - v) * p.height, -p.radius * Math.cos(theta)]
}

export function intersect({ origin: [x,y,z], direction: [dx,dy,dz] }, p) {
  const a = dx * dx + dz * dz
  const b = x * dx + z * dz
  const c = x*x + z*z - p.radius*p.radius
  const det = b*b - a*c
  if (det < 0 || a < 1e-10) return null
  for (const root of [-Math.sqrt(det), Math.sqrt(det)]) {
    const t = (root - b) / a
    if (t <= 0) continue
    const hit = [x + t*dx, y + t*dy, z + t*dz]
    const angle = Math.atan2(hit[0], -hit[2]) - p.angle
    const u = .5 + Math.atan2(Math.sin(angle), Math.cos(angle)) / p.arc
    const v = .5 - (hit[1] - p.y) / p.height
    if (u < 0 || v < 0 || u > 1 || v > 1) continue
    return { panel: p.id, t, hit, u, v, x: u*p.w, y: v*p.h }
  }
  return null
}

// Column-major transforms shared by desktop, XR eyes and ray picking.
export function multiply(a, b) {
  const out = new Float32Array(16)
  for (let j = 0; j < 16; j += 4) {
    for (let i = 0; i < 4; i++) {
      out[j+i] = a[i]*b[j] + a[i+4]*b[j+1] + a[i+8]*b[j+2] + a[i+12]*b[j+3]
    }
  }
  return out
}
export function pose([x,y,z], yaw = 0, pitch = 0) {
  const c = Math.cos(yaw), s = Math.sin(yaw), a = Math.cos(pitch), b = Math.sin(pitch)
  return new Float32Array([c,0,s,0, -s*b,a,c*b,0, -s*a,-b,c*a,0, x,y,z,1])
}
export function inverse(m) {
  const [x,y,z] = m.slice(12)
  const dot = i => -(m[i]*x + m[i+1]*y + m[i+2]*z)
  return new Float32Array([m[0],m[4],m[8],0, m[1],m[5],m[9],0,
    m[2],m[6],m[10],0, dot(0),dot(4),dot(8),1])
}
export function recenter(head) {
  return pose([head[12], head[13] - .14, head[14]], Math.atan2(-head[8], head[10]))
}
export function projection(aspect, tanHalfFov) {
  const s = 1 / tanHalfFov
  return new Float32Array([s/aspect,0,0,0, 0,s,0,0, 0,0,-1.001,-1, 0,0,-.06003,0])
}
export function ray(m, x = 0, y = 0) {
  const direction = [0,1,2].map(i => m[i]*x + m[i+4]*y - m[i+8])
  const length = Math.hypot(...direction)
  return { origin: [m[12],m[13],m[14]], direction: direction.map(n => n/length) }
}
