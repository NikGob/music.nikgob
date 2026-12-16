//! Sea Glass's fragment shader («Морское стекло»): matte, ocean-tumbled
//! frosted glass. Even frosted diffusion all the way to the rim, a barely
//! there inward bend (the same non-folding profile as Liquid Glass's lens),
//! milky subsurface scatter of what is behind, an overcast top-down light,
//! a mist-tinted hairline, fine mineral grain, and the labels' contrast kept
//! last, after everything the glass adds.

use super::shaders::{COMMON, SURFACE};

/// The Sea Glass surface shader (desktop GLSL 1.40 and GLSL ES 3.00).
///
/// `u_extra`: x the grain, y the milky scatter, z unused, w how much of the
/// mist colour the shadow takes. `u_tint`: rgb the mist colour of the rim and
/// the overcast light (gamma), a 1 in dark mode.
pub fn surface() -> String {
    format!(
        "{COMMON}{SURFACE}
    // A cheap, sine-free hash (stable on GLES's lower precision too).
    float hash12(vec2 c) {{
        vec3 p3 = fract(vec3(c.xyx) * 0.1031);
        p3 += dot(p3, p3.yzx + 33.33);
        return fract((p3.x + p3.y) * p3.z);
    }}

    // Sandblasted mineral grain: one smooth value-noise octave a couple of
    // pixels wide, with a pinch of per-pixel noise for the frost's tooth.
    float grain(vec2 px) {{
        vec2 cell = floor(px * 0.6);
        vec2 f = fract(px * 0.6);
        f = f * f * (3.0 - 2.0 * f);
        float a = hash12(cell);
        float b = hash12(cell + vec2(1.0, 0.0));
        float c = hash12(cell + vec2(0.0, 1.0));
        float e = hash12(cell + vec2(1.0, 1.0));
        float v = mix(mix(a, b, f.x), mix(c, e, f.x), f.y) - 0.5;
        return v + 0.25 * (ign(px + vec2(37.0, 17.0)) - 0.5);
    }}

    void main() {{
        vec2 frag = gl_FragCoord.xy;
        vec2 p = frag - u_rect.xy;
        float ppx = u_scale.x;
        float mat = u_shadow.w;

        float d = sd(p);
        float cover = clamp(0.5 - d, 0.0, 1.0);

        // A quiet shadow with a hint of the mist in it.
        float sh = drop_shadow(p, 0.40) * mat;
        vec3 shadow_col = u_tint.rgb * (0.16 * u_extra.w);

        if (cover <= 0.0) {{
            float a = sh * u_scale.y;
            if (a < 0.002) discard;
            f_color = vec4(shadow_col * a, a);
            return;
        }}

        float t = max(-d, 0.0);
        float band = max(u_optics.x, 1.0);
        float edge = 1.0 - smoothstep(0.0, band, t);
        vec2 nrm = vec2(0.0);
        if (t < max(band, 2.0 * ppx) + 1.0) nrm = normal_at(p);

        // An inward bend of a pixel or two, clamped inside the surface; the
        // frost reaches the rim evenly.
        float bend = lens_profile(t, band) * u_optics.y * mat;
        float mix_blur = u_optics.w * mat;
        vec3 soft_bg = backdrop(frag, 1.0);
        vec3 col = soft_bg;
        if (bend > 0.01 || mix_blur < 0.999) {{
            vec2 half_b = max(u_rect.zw - vec2(1.0), vec2(0.0));
            col = backdrop(clamp(frag - nrm * bend, u_rect.xy - half_b, u_rect.xy + half_b), mix_blur);
        }}

        // Calm saturation in linear light, then the milky scatter: bright
        // artwork behind softly warms the frosted interior.
        vec3 lin = to_linear(col);
        float luma = dot(lin, LUMA);
        col = to_gamma(mix(vec3(luma), lin, mix(1.0, u_tone.x, mat)));
        float bright = dot(soft_bg, LUMA);
        vec3 scatter = clamp(soft_bg * (1.0 + 0.28 * smoothstep(0.06, 0.65, bright)), 0.0, 1.0);
        col = mix(col, scatter, u_extra.y * 0.45 * mat);
        col *= 1.0 - u_tone.w * smoothstep(0.45, 0.88, bright) * mat;

        // The milky mineral body.
        col = col * (1.0 - u_fill.a * mat) + u_fill.rgb * mat;

        // Overcast light from above and a soft cushion along the edge: no
        // specular glare, no chrome rim.
        vec2 np = p / max(u_rect.zw, vec2(1.0));
        float overcast = clamp(0.5 + 0.5 * np.y, 0.0, 1.0);
        float cushion = edge * edge * 0.045;
        col = mix(col, u_tint.rgb, (u_light.w * overcast + cushion) * mat);

        // A whisper of a mist-tinted hairline, a tumbled darker lip outside it.
        float outer = 1.0 - smoothstep(0.0, 0.9 * ppx, t);
        float hairline = smoothstep(0.0, 0.65 * ppx, t) * (1.0 - smoothstep(0.75 * ppx, 1.65 * ppx, t));
        float top_bias = 0.55 + 0.45 * clamp(nrm.y, 0.0, 1.0);
        float rim_mix = u_light.x * hairline * top_bias * (1.0 + 0.25 * u_pointer.w) * mat;
        col = mix(col, u_tint.rgb, clamp(rim_mix, 0.0, 0.22));
        col *= 1.0 - u_light.z * outer * mat;

        // The mist gathers gently under the pointer (no white sweep).
        float r0 = 56.0 * ppx;
        vec2 dp = frag - u_pointer.xy;
        float glow = exp(-dot(dp, dp) / (2.0 * r0 * r0)) * (0.032 * u_pointer.z + 0.055 * u_pointer.w) * mat;
        col = mix(col, u_tint.rgb, clamp(glow, 0.0, 0.12));

        col = clamp(col + vec3(grain(frag) * u_extra.x * mat), 0.0, 1.0);

        // The labels' contrast, last; the hairline keeps its whisper.
        col = mix(col, legible(col, u_tone.yz), smoothstep(1.0 * ppx, 3.0 * ppx, t));

        col += (ign(frag) - 0.5) / 255.0;
        float a = cover * u_scale.y * formed(mat);
        float sh_a = sh * u_scale.y * (1.0 - a);
        f_color = vec4(clamp(col, 0.0, 1.0) * a + shadow_col * sh_a, a + sh_a);
    }}"
    )
}
