//! Dedicated native GLSL fragment shader for Apple Liquid Glass (iOS 26 /
//! macOS 26 style): 3D meniscus height-field Snell-like edge lensing, prism
//! chromatic dispersion along the curved bevel, razor-sharp dual-lobe
//! crystalline white Fresnel rim highlights, and interactive liquid pointer
//! shimmer.

use super::shaders::COMMON;

/// Apple Liquid Glass surface fragment shader (desktop GLSL 1.40 and GLSL ES 3.00).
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
    // x: meniscus power, y: center clarity lens, z: specular crystal sheen, w: dark flag
    uniform vec4 u_extra;
    // reserved neutral/accent tint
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

    void main() {{
        vec2 frag = gl_FragCoord.xy;
        vec2 p = frag - u_rect.xy;
        float ppx = u_scale.x;
        float mat = u_shadow.w;

        float d = sd(p);
        float cover = clamp(0.5 - d, 0.0, 1.0);

        float ds = sd(p + vec2(0.0, u_shadow.z));
        float sigma = max(u_shadow.y * 0.5, 1.0);
        float ds_n = max(ds, 0.0) / sigma;
        float sh = u_shadow.x * exp(-0.5 * ds_n * ds_n) * mat;

        if (cover <= 0.0) {{
            float a = sh * u_scale.y;
            if (a < 0.002) discard;
            f_color = vec4(0.0, 0.0, 0.0, a);
            return;
        }}

        vec2 e = vec2(0.5, 0.0);
        vec2 g = vec2(sd(p + e.xy) - sd(p - e.xy), sd(p + e.yx) - sd(p - e.yx));
        vec2 nrm = dot(g, g) > 1e-8 ? normalize(g) : vec2(0.0);
        float t = max(-d, 0.0);
        float band = max(u_optics.x, 1.0);
        float edge = 1.0 - smoothstep(0.0, band, t);

        // Curved liquid meniscus lens profile: inward Snell bending strictly
        // clamped inside u_rect so exterior text can never smear onto the rim.
        float dome = sqrt(max(1.0 - (1.0 - edge) * (1.0 - edge), 0.0));
        float meniscus = pow(max(edge, 1e-5), max(u_extra.x * 0.75, 1.0)) * dome * step(1e-5, edge);
        float bend = meniscus * u_optics.y * mat;
        vec2 half_b = max(u_rect.zw - vec2(1.0), vec2(0.0));
        vec2 lo = u_rect.xy - half_b;
        vec2 hi = u_rect.xy + half_b;
        vec2 at = clamp(frag - nrm * bend, lo, hi);
        // Gentle convex dome magnification in the flat centre.
        at += (u_rect.xy - at) * (u_extra.y * 0.05 * (1.0 - edge) * mat);
        at = clamp(at, lo, hi);
        // Prism fringe rides the curved meniscus only, clamped inside u_rect.
        float fringe = u_optics.z * meniscus * mat;
        // Keep sufficient bezel diffusion so complex scrolling text never stamps
        // sharp ghost letters onto the curved rim.
        float mix_blur = u_optics.w * mat * (1.0 - 0.22 * edge * edge);
        vec3 col;
        col.r = backdrop(clamp(at - nrm * fringe, lo, hi), mix_blur).r;
        col.g = backdrop(at, mix_blur).g;
        col.b = backdrop(clamp(at + nrm * fringe, lo, hi), mix_blur).b;

        // Clean crystal vibrancy (linear luminance).
        float luma = dot(to_linear(col), vec3(0.2126, 0.7152, 0.0722));
        col = clamp(mix(vec3(pow(max(luma, 1e-5), 1.0 / 2.2)), col, mix(1.0, u_tone.x, mat)), 0.0, 1.0);
        float bright = dot(to_linear(backdrop(frag, 1.0)), vec3(0.2126, 0.7152, 0.0722));
        col *= 1.0 - u_tone.w * smoothstep(0.35, 0.85, bright) * mat;

        // Pure neutral translucent crystal veil.
        col = col * (1.0 - u_fill.a * mat) + u_fill.rgb * mat;

        // Soft legibility protection in the label interior only: the curved
        // crystalline rim keeps its light, never turns to flat grey sludge.
        float inner_mask = smoothstep(0.0, band * 0.65, t);
        vec3 lin = to_linear(col);
        float l = dot(lin, vec3(0.2126, 0.7152, 0.0722));
        vec3 guarded = lin;
        if (l > u_tone.z) guarded *= u_tone.z / max(l, 1e-4);
        if (l < u_tone.y) guarded = mix(guarded, vec3(1.0), (u_tone.y - l) / max(1.0 - l, 1e-4));
        col = to_gamma(mix(lin, guarded, mix(0.25, 1.0, inner_mask)));

        // Crystalline dual-lobe Fresnel specular rim + interactive light sweep.
        vec2 key = normalize(vec2(-0.58, 0.81));
        vec2 to_ptr = u_pointer.xy - u_rect.xy;
        if (dot(to_ptr, to_ptr) > 1.0) key = normalize(mix(key, normalize(to_ptr), 0.65 * u_pointer.z));
        float ndl = dot(nrm, key);
        float outer = 1.0 - smoothstep(0.0, 0.85 * ppx, t);
        float rim_w = 2.3 * ppx / max(u_extra.z, 0.5);
        float crisp_rim = smoothstep(0.0, 0.75 * ppx, t) * (1.0 - smoothstep(0.85 * ppx, rim_w, t));
        float inner_glint = smoothstep(1.2 * ppx, 2.4 * ppx, t) * (1.0 - smoothstep(2.4 * ppx, 5.5 * ppx, t));
        float fres = edge * edge * edge;
        float pos_ndl = max(ndl, 0.0);
        float neg_ndl = max(-ndl, 0.0);
        float top_lobe = crisp_rim * pow(max(pos_ndl, 1e-5), 1.35) * step(1e-5, pos_ndl)
            + 0.35 * inner_glint * pow(max(pos_ndl, 1e-5), 1.8) * step(1e-5, pos_ndl)
            + 0.28 * fres * pos_ndl;
        float bot_lobe = crisp_rim * pow(max(neg_ndl, 1e-5), 1.75) * step(1e-5, neg_ndl)
            + 0.20 * inner_glint * neg_ndl * neg_ndl;
        float all_rim = crisp_rim * (0.20 + 0.14 * (1.0 - u_extra.w));
        // A press swells the glass and gathers its edge brilliance.
        float lit = (u_light.x * top_lobe + u_light.y * bot_lobe + all_rim) * u_extra.z * (1.0 + 0.55 * u_pointer.w);
        col = col + (1.0 - col) * clamp(lit, 0.0, 1.0);
        col *= 1.0 - u_light.z * outer;
        col += vec3(u_light.w * edge * edge * nrm.y);

        // Fluid highlight pool tracking the pointer inside the glass: a soft
        // caustic sheen gliding under the surface, a brighter one pressed.
        float r0 = 56.0 * ppx;
        vec2 dp = frag - u_pointer.xy;
        dp.y /= 0.78;
        float glow = exp(-dot(dp, dp) / (2.0 * r0 * r0)) * (0.09 * u_pointer.z + 0.16 * u_pointer.w);
        col = col + (1.0 - col) * glow;

        col += (ign(frag) - 0.5) / 255.0;
        float a = cover * u_scale.y * smoothstep(0.0, 0.35, mat);
        float total = a + sh * u_scale.y * (1.0 - a);
        f_color = vec4(clamp(col, 0.0, 1.0) * a, total);
    }}"
    )
}
