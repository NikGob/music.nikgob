//! Liquid Glass's fragment shader: clear, colourless optical glass. The
//! backdrop bends inward along a rim band whose profile never folds the
//! image (the bend stays under half the band, see `optics::Lens`), splits
//! a little into colour right at the rim, and is otherwise left alone: a
//! quiet interior, a thin specular rim that turns to the pointer, and the
//! labels' contrast kept last, after every light the glass adds.

use super::shaders::{COMMON, SURFACE};

/// The Liquid Glass surface shader (desktop GLSL 1.40 and GLSL ES 3.00).
///
/// `u_extra`: x unused, y the centre's magnification, z the rim's
/// sharpness, w 1 in dark mode.
pub fn surface() -> String {
    format!(
        "{COMMON}{SURFACE}
    void main() {{
        vec2 frag = gl_FragCoord.xy;
        vec2 p = frag - u_rect.xy;
        float ppx = u_scale.x;
        float mat = u_shadow.w;

        float d = sd(p);
        float cover = clamp(0.5 - d, 0.0, 1.0);
        float sh = drop_shadow(p, 0.5) * mat;

        if (cover <= 0.0) {{
            float a = sh * u_scale.y;
            if (a < 0.002) discard;
            f_color = vec4(0.0, 0.0, 0.0, a);
            return;
        }}

        float t = max(-d, 0.0);
        float band = max(u_optics.x, 1.0);
        float edge = 1.0 - smoothstep(0.0, band, t);
        // Past the lens band and the rim's light the normal is unused: the
        // flat interior skips its four extra distance evaluations.
        vec2 nrm = vec2(0.0);
        if (t < max(band, 6.0 * ppx) + 1.0) nrm = normal_at(p);

        // The lens: bend inward along the rim, a whisper of magnification
        // over the whole surface, clamped inside it so nothing outside the
        // glass is ever pulled onto the rim.
        float lens = lens_profile(t, band);
        float bend = lens * u_optics.y * mat;
        float fringe = lens * u_optics.z * mat;
        vec2 half_b = max(u_rect.zw - vec2(1.0), vec2(0.0));
        vec2 lo = u_rect.xy - half_b;
        vec2 hi = u_rect.xy + half_b;
        vec2 at = frag - nrm * bend;
        at = clamp(at + (u_rect.xy - at) * (u_extra.y * 0.05 * mat), lo, hi);
        // A little sharper at the rim, so the bend reads as glass, but never
        // sharp enough to stamp ghost letters there.
        float mix_blur = u_optics.w * mat * (1.0 - 0.22 * edge * edge);
        vec3 col;
        if (fringe > 0.02) {{
            col.r = backdrop(clamp(at - nrm * fringe, lo, hi), mix_blur).r;
            col.g = backdrop(at, mix_blur).g;
            col.b = backdrop(clamp(at + nrm * fringe, lo, hi), mix_blur).b;
        }} else {{
            col = backdrop(at, mix_blur);
        }}

        // Vibrancy, in linear light.
        vec3 lin = to_linear(col);
        float luma = dot(lin, LUMA);
        col = to_gamma(mix(vec3(luma), lin, mix(1.0, u_tone.x, mat)));
        // Clear glass dims what is bright behind it.
        if (u_tone.w > 0.0) {{
            float bright = dot(to_linear(backdrop(frag, 1.0)), LUMA);
            col *= 1.0 - u_tone.w * smoothstep(0.35, 0.85, bright) * mat;
        }}

        // The colourless veil.
        col = col * (1.0 - u_fill.a * mat) + u_fill.rgb * mat;

        // The rim's light: a thin bright line where the normal faces the key
        // (which turns to the pointer), a weaker one opposite, a soft glint
        // just inside, and depth across the band.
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
        float top_lobe = crisp_rim * pow(pos_ndl, 1.35)
            + 0.30 * inner_glint * pos_ndl * pos_ndl
            + 0.18 * fres * pos_ndl;
        float bot_lobe = crisp_rim * pow(neg_ndl, 1.75) + 0.16 * inner_glint * neg_ndl * neg_ndl;
        float all_rim = crisp_rim * (0.18 + 0.12 * (1.0 - u_extra.w));
        // A press swells the glass and gathers its edge brilliance.
        float lit = (u_light.x * top_lobe + u_light.y * bot_lobe + all_rim) * u_extra.z * (1.0 + 0.55 * u_pointer.w) * mat;
        col = col + (1.0 - col) * clamp(lit, 0.0, 1.0);
        col *= 1.0 - u_light.z * outer * mat;
        col = clamp(col + vec3(u_light.w * edge * edge * nrm.y * mat), 0.0, 1.0);

        // A soft pool of light under the pointer, brighter pressed.
        float r0 = 56.0 * ppx;
        vec2 dp = frag - u_pointer.xy;
        dp.y /= 0.78;
        float glow = exp(-dot(dp, dp) / (2.0 * r0 * r0)) * (0.09 * u_pointer.z + 0.16 * u_pointer.w) * mat;
        col = col + (1.0 - col) * glow;

        // The labels' contrast, last: everything but the outermost couple of
        // pixels (the rim line, where no label sits) is kept in range.
        col = mix(col, legible(col, u_tone.yz), smoothstep(1.0 * ppx, 3.0 * ppx, t));

        col += (ign(frag) - 0.5) / 255.0;
        float a = cover * u_scale.y * formed(mat);
        float total = a + sh * u_scale.y * (1.0 - a);
        f_color = vec4(clamp(col, 0.0, 1.0) * a, total);
    }}"
    )
}
