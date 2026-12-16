//! The glass's GLSL, written once for desktop GLSL 1.40 and GLSL ES 3.00
//! (the version line is prepended at compile time, as for the ambient
//! clouds). Every pass draws two triangles over the viewport and works in
//! window pixels (`gl_FragCoord`), so the geometry never depends on the
//! viewport egui set.
//!
//! The backdrop pyramid: every level covers the whole window at its own
//! scale, so one uv (`gl_FragCoord / size`) addresses the same spot in all
//! of them; each pass only fills the region around the surface being drawn
//! and clamps its taps to the region the level below filled.

pub const VERTEX: &str = "
    void main() {
        float x = float(gl_VertexID % 2) * 2.0 - 1.0;
        float y = float(gl_VertexID / 2) * 2.0 - 1.0;
        gl_Position = vec4(x, y, 0.0, 1.0);
    }
";

const KAWASE_HEAD: &str = "
    #ifdef GL_ES
        precision highp float;
    #endif
    uniform sampler2D u_src;
    // The destination level's size in texels.
    uniform vec2 u_dst;
    // Half a source texel times the pass's spread.
    uniform vec2 u_half;
    // The uv region of the source the level below filled.
    uniform vec4 u_clamp;
    out vec4 f_color;
    vec4 tap(vec2 uv) { return texture(u_src, clamp(uv, u_clamp.xy, u_clamp.zw)); }
";

/// Dual Kawase, downsampling: the centre and four diagonal taps.
pub fn down() -> String {
    format!(
        "{KAWASE_HEAD}
        void main() {{
            vec2 uv = gl_FragCoord.xy / u_dst;
            vec2 h = u_half;
            vec4 s = tap(uv) * 4.0;
            s += tap(uv - h);
            s += tap(uv + h);
            s += tap(uv + vec2(h.x, -h.y));
            s += tap(uv - vec2(h.x, -h.y));
            f_color = s * 0.125;
        }}"
    )
}

/// Dual Kawase, upsampling: a ring of eight taps.
pub fn up() -> String {
    format!(
        "{KAWASE_HEAD}
        void main() {{
            vec2 uv = gl_FragCoord.xy / u_dst;
            vec2 h = u_half;
            vec4 s = tap(uv + vec2(-h.x * 2.0, 0.0));
            s += tap(uv + vec2(-h.x, h.y)) * 2.0;
            s += tap(uv + vec2(0.0, h.y * 2.0));
            s += tap(uv + vec2(h.x, h.y)) * 2.0;
            s += tap(uv + vec2(h.x * 2.0, 0.0));
            s += tap(uv + vec2(h.x, -h.y)) * 2.0;
            s += tap(uv + vec2(0.0, -h.y * 2.0));
            s += tap(uv + vec2(-h.x, -h.y)) * 2.0;
            f_color = s / 12.0;
        }}"
    )
}

pub(super) const COMMON: &str = "
    #ifdef GL_ES
        precision highp float;
    #endif
    uniform sampler2D u_blur;
    uniform sampler2D u_sharp;
    // The window pixels the backdrop textures cover (the pyramid's first
    // level is half of it exactly, so a window pixel maps to a texel without
    // a fractional drift on odd sizes).
    uniform vec2 u_screen;
    // The uv region of the backdrop that was filled.
    uniform vec4 u_clamp;
    out vec4 f_color;

    const vec3 LUMA = vec3(0.2126, 0.7152, 0.0722);

    float ign(vec2 n) {
        float f = 0.06711056 * n.x + 0.00583715 * n.y;
        return fract(52.9829189 * fract(f));
    }

    // The backdrop at window pixel `px`: the sharp copy, the blurred one or
    // a mix. Fully frosted or fully clear glass reads one texture only.
    // Explicit LOD: the reads sit in branches, and the levels have no mips.
    vec3 backdrop(vec2 px, float mix_blur) {
        vec2 uv = clamp(px / u_screen, u_clamp.xy, u_clamp.zw);
        if (mix_blur >= 0.999) return textureLod(u_blur, uv, 0.0).rgb;
        vec3 sharp = textureLod(u_sharp, uv, 0.0).rgb;
        if (mix_blur <= 0.001) return sharp;
        return mix(sharp, textureLod(u_blur, uv, 0.0).rgb, mix_blur);
    }

    // The exact sRGB transfer functions, the same the contrast range is
    // worked out with on the CPU (a 2.2 power would let a label slip under
    // its contrast at the edge of the range).
    vec3 to_linear(vec3 c) {
        c = clamp(c, 0.0, 1.0);
        vec3 lo = c / 12.92;
        vec3 hi = pow((c + 0.055) / 1.055, vec3(2.4));
        return mix(lo, hi, step(vec3(0.04045), c));
    }
    vec3 to_gamma(vec3 c) {
        c = clamp(c, 0.0, 1.0);
        vec3 lo = c * 12.92;
        vec3 hi = 1.055 * pow(c, vec3(1.0 / 2.4)) - 0.055;
        return mix(lo, hi, step(vec3(0.0031308), c));
    }

    // Keeps a gamma colour's linear luminance inside `range` (floor,
    // ceiling): darker by scale above the ceiling (hue kept), lifted towards
    // white under the floor. Applied last, after every light the glass adds.
    vec3 legible(vec3 col, vec2 range) {
        vec3 lin = to_linear(col);
        float l = dot(lin, LUMA);
        if (l > range.y) lin *= range.y / max(l, 1e-5);
        if (l < range.x) lin = mix(lin, vec3(1.0), (range.x - l) / max(1.0 - l, 1e-5));
        return to_gamma(lin);
    }
";

/// What both surface shaders share after [`COMMON`]: the surface's
/// uniforms, its outline, the lens profile and the drop shadow. Plain GLSL
/// (no `format!` braces), concatenated in front of each shader's `main`.
pub(super) const SURFACE: &str = "
    // Centre and half size, window pixels (y up).
    uniform vec4 u_rect;
    uniform vec4 u_radii;
    uniform float u_smooth;
    uniform vec4 u_fill;
    // x: lens band, y: bend at the rim, z: fringe at the rim (pixels),
    // w: blur mix.
    uniform vec4 u_optics;
    uniform vec4 u_light;
    // x: saturation, y/z: legible linear luminance floor/ceiling, w: bright dim.
    uniform vec4 u_tone;
    uniform vec4 u_pointer;
    // x: alpha, y: blur, z: offset (pixels), w: materialization.
    uniform vec4 u_shadow;
    // x: pixels per point (layer scale included), y: opacity.
    uniform vec2 u_scale;
    uniform vec4 u_extra;
    uniform vec4 u_tint;

    float sd(vec2 p) {
        vec2 b = u_rect.zw;
        float r = p.x > 0.0 ? (p.y > 0.0 ? u_radii.y : u_radii.z) : (p.y > 0.0 ? u_radii.x : u_radii.w);
        float lim = min(b.x, b.y);
        float rr = min(r * mix(1.0, 1.32, u_smooth), lim);
        float n = mix(2.0, 3.6, u_smooth);
        vec2 q = abs(p) - b + rr;
        vec2 m = max(q, 0.0);
        float corner = (u_smooth > 0.0)
            ? pow(max(pow(max(m.x, 1e-5), n) + pow(max(m.y, 1e-5), n), 1e-5), 1.0 / n) * step(1e-5, m.x + m.y)
            : length(m);
        return min(max(q.x, q.y), 0.0) + corner - rr;
    }

    // The outward normal of the outline (four more distance evaluations:
    // only worth it near the rim).
    vec2 normal_at(vec2 p) {
        vec2 e = vec2(0.5, 0.0);
        vec2 g = vec2(sd(p + e.xy) - sd(p - e.xy), sd(p + e.yx) - sd(p - e.yx));
        return dot(g, g) > 1e-8 ? normalize(g) : vec2(0.0);
    }

    // How much of the rim's bend a point `t` pixels inside gets: 1 at the
    // rim, 0 from `band` in, with a flat tangent there. Its slope is at most
    // 2 / band, so a bend under half the band never folds the image
    // (mirrored by `optics::lens_profile`).
    float lens_profile(float t, float band) {
        float w = clamp(1.0 - t / max(band, 1.0), 0.0, 1.0);
        return w * w;
    }

    // How solid the surface is while it materializes: it is there early,
    // its optics keep forming (`optics::formed`).
    float formed(float mat) {
        return smoothstep(0.0, 0.35, mat);
    }

    // The drop shadow under the outline at `p`: a Gaussian of the distance
    // to the outline moved down, tapered to nothing before the callback's
    // quad ends so it never stops in a visible line.
    float drop_shadow(vec2 p, float sigma_k) {
        float ds = max(sd(p + vec2(0.0, u_shadow.z)), 0.0);
        float n = ds / max(u_shadow.y * sigma_k, 1.0);
        float taper = 1.0 - smoothstep(u_shadow.y * 0.55, u_shadow.y * 0.96, ds);
        return u_shadow.x * exp(-0.5 * n * n) * taper;
    }
";

/// A scroll edge: what scrolls under a floating bar dissolves into the
/// window's surface, blurring progressively towards the edge, with an optional
/// outer cap zone (`u_cap` pixels) that smoothly reaches `0.95 * opacity` over
/// the open gap above floating top capsules.
pub fn edge() -> String {
    format!(
        "{COMMON}
    // The band in window pixels (y up): left, bottom, right, top.
    uniform vec4 u_band;
    // 1: the edge is the band's top, -1: its bottom.
    uniform float u_dir;
    // The surface the content dissolves into (opaque, gamma).
    uniform vec4 u_surface;
    // How much of the surface at the edge, opacity.
    uniform vec2 u_amount;
    // Outer gap cap height in pixels (0 disables cap boost).
    uniform float u_cap;

    void main() {{
        vec2 frag = gl_FragCoord.xy;
        float h = max(u_band.w - u_band.y, 1.0);
        float dist_edge = u_dir > 0.0 ? max(u_band.w - frag.y, 0.0) : max(frag.y - u_band.y, 0.0);
        float f = clamp(1.0 - dist_edge / h, 0.0, 1.0);
        float m = f * f * (3.0 - 2.0 * f);
        float cap = u_cap > 0.5 ? (1.0 - smoothstep(0.0, u_cap, dist_edge)) : 0.0;
        float alpha_k = max(m, cap * 0.95);
        if (alpha_k <= 0.001) discard;
        vec3 b = backdrop(frag, clamp(max(m * 1.6, cap), 0.0, 1.0));
        float surf_mix = clamp(max(u_amount.x * m, cap * 0.95), 0.0, 1.0);
        vec3 col = mix(b, u_surface.rgb, surf_mix);
        col += (ign(frag) - 0.5) / 255.0;
        float a = alpha_k * u_amount.y;
        f_color = vec4(clamp(col, 0.0, 1.0) * a, a);
    }}"
    )
}
