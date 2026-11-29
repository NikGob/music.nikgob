//! Dedicated native GLSL fragment shader for matte ocean-tumbled Sea Glass
//! («Морское стекло»): isotropic sandblasted frosted diffusion all the way to
//! the edge, inward-clamped refraction that never pulls external text onto the
//! rim, soft overcast velvet depth, whisper mist-tinted hairline edges, fine
//! mineral grain, and post-composition WCAG legibility clamping.

use super::shaders::COMMON;

/// Sea Glass surface fragment shader (desktop GLSL 1.40 and GLSL ES 3.00).
pub fn surface() -> String {
    format!(
        "{COMMON}
    uniform vec4 u_rect;
    uniform vec4 u_radii;
    uniform float u_smooth;
    uniform vec4 u_fill;
    uniform vec4 u_optics;
    uniform vec4 u_light;
    uniform vec4 u_tone;
    uniform vec4 u_pointer;
    uniform vec4 u_shadow;
    uniform vec2 u_scale;
    // x: velvet frost micro-grain, y: subsurface milky scatter, z: unused, w: subtle shadow tint mix
    uniform vec4 u_extra;
    // rgb: pale mist-tinted hairline/overcast colour (gamma), a: dark mode flag
    uniform vec4 u_tint;

    float sd(vec2 p) {{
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
    }}

    // Soft sandblasted mineral grain: two smooth octaves, band-limited hash.
    float hash12(vec2 c) {{
        return fract(sin(dot(c, vec2(127.1, 311.7))) * 43758.5453);
    }}

    float octave(vec2 px, float scale, vec2 seed) {{
        vec2 cell = floor(px * scale) + seed;
        float h1 = hash12(cell);
        float h2 = hash12(cell + vec2(1.0, 0.0));
        float h3 = hash12(cell + vec2(0.0, 1.0));
        float h4 = hash12(cell + vec2(1.0, 1.0));
        vec2 f = fract(px * scale);
        f = f * f * (3.0 - 2.0 * f);
        return mix(mix(h1, h2, f.x), mix(h3, h4, f.x), f.y) - 0.5;
    }}

    float grain(vec2 px) {{
        return octave(px, 0.60, vec2(0.0)) + 0.25 * octave(px, 1.55, vec2(37.0, 17.0));
    }}

    void main() {{
        vec2 frag = gl_FragCoord.xy;
        vec2 p = frag - u_rect.xy;
        float ppx = u_scale.x;
        float mat = u_shadow.w;
        float fade_in = smoothstep(0.0, 0.85, mat);

        float d = sd(p);
        float cover = clamp(0.5 - d, 0.0, 1.0);

        // Quiet neutral ambient shadow, feathered cleanly before the callback quad edge.
        float ds = sd(p + vec2(0.0, u_shadow.z));
        float sigma = max(u_shadow.y * 0.40, 1.0);
        float ds_n = max(ds, 0.0) / sigma;
        float sh_fade = 1.0 - smoothstep(u_shadow.y * 0.55, u_shadow.y * 0.96, max(ds, 0.0));
        float sh = u_shadow.x * exp(-0.5 * ds_n * ds_n) * sh_fade * fade_in;
        vec3 shadow_col = mix(vec3(0.0), u_tint.rgb * 0.16, u_extra.w);

        if (cover <= 0.0) {{
            float a = sh * u_scale.y;
            if (a < 0.002) discard;
            f_color = vec4(shadow_col * a, a);
            return;
        }}

        vec2 e = vec2(0.5, 0.0);
        vec2 g = vec2(sd(p + e.xy) - sd(p - e.xy), sd(p + e.yx) - sd(p - e.yx));
        vec2 nrm = dot(g, g) > 1e-8 ? normalize(g) : vec2(0.0);
        float t = max(-d, 0.0);
        float band = max(u_optics.x, 1.0);
        float edge = 1.0 - smoothstep(0.0, band, t);

        // Gentle inward-clamped refraction (never samples pixels outside u_rect)
        // with uniform matte frosted blur all the way to the rim.
        float dome = sqrt(max(1.0 - (1.0 - edge) * (1.0 - edge), 0.0));
        float bend = edge * dome * u_optics.y * mat;
        vec2 half_b = max(u_rect.zw - vec2(1.0), vec2(0.0));
        vec2 at = clamp(frag - nrm * bend, u_rect.xy - half_b, u_rect.xy + half_b);
        float mix_blur = u_optics.w * mat;
        vec3 col = backdrop(at, mix_blur);

        // Calm isotropic subsurface diffusion through frosted silica: backlit
        // blurred artwork softly warms the milky frosted interior.
        vec3 soft_bg = backdrop(frag, 1.0);
        float luma = dot(col, vec3(0.2126, 0.7152, 0.0722));
        col = clamp(mix(vec3(luma), col, mix(1.0, u_tone.x, mat)), 0.0, 1.0);
        float bright = dot(soft_bg, vec3(0.2126, 0.7152, 0.0722));
        vec3 scatter = soft_bg * (1.0 + 0.28 * smoothstep(0.06, 0.65, bright));
        col = mix(col, clamp(scatter, 0.0, 1.0), u_extra.y * 0.45 * fade_in);
        col *= 1.0 - u_tone.w * smoothstep(0.45, 0.88, bright) * mat;

        // Milky frosted sea-glass body veil.
        col = col * (1.0 - u_fill.a * fade_in) + u_fill.rgb * fade_in;

        // Soft overcast top-down velvet internal diffusion + gentle cloudy edge
        // cushion (zero specular glare or white chrome rim).
        vec2 np = p / max(u_rect.zw, vec2(1.0));
        float overcast = clamp(0.5 + 0.5 * np.y, 0.0, 1.0);
        float cushion = edge * edge * 0.045 * fade_in;
        col = mix(col, u_tint.rgb, (u_light.w * overcast + cushion) * fade_in);

        // Whisper 1px mist-tinted diffuse hairline and soft tumbled outer lip.
        float outer = 1.0 - smoothstep(0.0, 0.9 * ppx, t);
        float hairline = smoothstep(0.0, 0.65 * ppx, t) * (1.0 - smoothstep(0.75 * ppx, 1.65 * ppx, t));
        float top_bias = 0.55 + 0.45 * clamp(nrm.y, 0.0, 1.0);
        float rim_mix = u_light.x * hairline * top_bias * (1.0 + 0.25 * u_pointer.w) * fade_in;
        col = mix(col, u_tint.rgb, clamp(rim_mix, 0.0, 0.22));
        col *= 1.0 - u_light.z * outer * fade_in;

        // Gentle internal mist warming under pointer (no white specular sweep).
        float r0 = 56.0 * ppx;
        vec2 dp = frag - u_pointer.xy;
        float glow = exp(-dot(dp, dp) / (2.0 * r0 * r0)) * (0.032 * u_pointer.z + 0.055 * u_pointer.w) * fade_in;
        col = mix(col, u_tint.rgb, clamp(glow, 0.0, 0.12));

        // Subtle sandblasted mineral micro-grain.
        col += vec3(grain(frag) * u_extra.x * fade_in);

        // WCAG legibility guard applied AFTER rim, mist, and grain composition.
        vec3 lin = to_linear(clamp(col, 0.0, 1.0));
        float l = dot(lin, vec3(0.2126, 0.7152, 0.0722));
        if (l > u_tone.z) lin *= u_tone.z / max(l, 1e-4);
        if (l < u_tone.y) lin = mix(lin, vec3(1.0), (u_tone.y - l) / max(1.0 - l, 1e-4));
        col = to_gamma(lin);

        col += (ign(frag) - 0.5) / 255.0;
        float a = cover * u_scale.y * fade_in;
        float sh_a = sh * u_scale.y * (1.0 - a);
        float total = a + sh_a;
        vec3 premul_out = clamp(col, 0.0, 1.0) * a + shadow_col * sh_a;
        f_color = vec4(premul_out, total);
    }}"
    )
}
