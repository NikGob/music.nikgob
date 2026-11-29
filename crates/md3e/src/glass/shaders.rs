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
    // The window in pixels.
    uniform vec2 u_screen;
    // The uv region of the backdrop that was filled.
    uniform vec4 u_clamp;
    out vec4 f_color;

    float ign(vec2 n) {
        float f = 0.06711056 * n.x + 0.00583715 * n.y;
        return fract(52.9829189 * fract(f));
    }

    vec3 backdrop(vec2 px, float mix_blur) {
        vec2 uv = clamp(px / u_screen, u_clamp.xy, u_clamp.zw);
        vec3 sharp = texture(u_sharp, uv).rgb;
        vec3 soft = texture(u_blur, uv).rgb;
        return mix(sharp, soft, mix_blur);
    }

    vec3 to_linear(vec3 c) { return pow(max(c, vec3(0.0)), vec3(2.2)); }
    vec3 to_gamma(vec3 c) { return pow(max(c, vec3(0.0)), vec3(1.0 / 2.2)); }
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
