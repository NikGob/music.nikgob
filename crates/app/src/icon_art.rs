// The app's icon, drawn in code: the window, the tray and (through the
// build script, which includes this file) the icon inside the .exe.

/// The app icon: a refined 9-lobed Cookie badge in the MD3E primary palette
/// (`#6750A4`) with an optically centered, anti-aliased single eighth-note.
pub fn icon_rgba(size: usize) -> Vec<u8> {
    let mut px = vec![0u8; size * size * 4];
    let sub: usize = if size <= 64 { 4 } else if size <= 192 { 3 } else { 2 };
    let inv_sub = 1.0 / (sub * sub) as f32;
    let c = size as f32 * 0.5;
    let scale = 1.0 / c;
    let tilt = (-18.0_f32).to_radians();
    let (cos_t, sin_t) = (tilt.cos(), tilt.sin());

    for y in 0..size {
        for x in 0..size {
            let (mut ar, mut ag, mut ab, mut aa) = (0.0_f32, 0.0_f32, 0.0_f32, 0.0_f32);
            for sy in 0..sub {
                let ny_raw = (y as f32 + (sy as f32 + 0.5) / sub as f32 - c) * scale;
                for sx in 0..sub {
                    let nx_raw = (x as f32 + (sx as f32 + 0.5) / sub as f32 - c) * scale;
                    // Nine soft lobes like Cookie9Sided, with a lobe cleanly at 12 o'clock.
                    let d_outer = sd_cookie9(nx_raw, ny_raw, 0.880, 0.056);
                    if d_outer > 0.0 {
                        continue;
                    }
                    let (mut r, mut g, mut b) = bg_color(nx_raw, ny_raw);

                    // Soft drop shadow beneath the single note.
                    let ns = 1.04_f32;
                    let dn_sh = sd_single_note(nx_raw / ns, (ny_raw - 0.028 * ns) / ns, cos_t, sin_t);
                    if dn_sh < 0.048 {
                        let sh_a = smoothstep(0.048, -0.022, dn_sh) * 0.24;
                        r = mix(r, 26.0, sh_a);
                        g = mix(g, 14.0, sh_a);
                        b = mix(b, 64.0, sh_a);
                    }

                    // Optically centered, sculpted white single eighth-note.
                    if sd_single_note(nx_raw / ns, ny_raw / ns, cos_t, sin_t) < 0.0 {
                        r = 255.0;
                        g = 255.0;
                        b = 255.0;
                    }

                    // Subtle top inner rim highlight.
                    if d_outer > -0.032 {
                        let rim = smoothstep(-0.032, 0.0, d_outer) * ((-ny_raw + 0.4) * 0.5).clamp(0.0, 1.0) * 0.16;
                        r = mix(r, 255.0, rim);
                        g = mix(g, 255.0, rim);
                        b = mix(b, 255.0, rim);
                    }

                    ar += r;
                    ag += g;
                    ab += b;
                    aa += 1.0;
                }
            }
            if aa > 0.0 {
                let i = (y * size + x) * 4;
                let inv_a = 1.0 / aa;
                px[i] = (ar * inv_a).round().clamp(0.0, 255.0) as u8;
                px[i + 1] = (ag * inv_a).round().clamp(0.0, 255.0) as u8;
                px[i + 2] = (ab * inv_a).round().clamp(0.0, 255.0) as u8;
                px[i + 3] = (aa * inv_sub * 255.0).round().clamp(0.0, 255.0) as u8;
            }
        }
    }
    px
}

fn mix(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

fn smoothstep(e0: f32, e1: f32, x: f32) -> f32 {
    let t = ((x - e0) / (e1 - e0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

fn sd_cookie9(nx: f32, ny: f32, base_r: f32, amp: f32) -> f32 {
    let r = nx.hypot(ny);
    let a = ny.atan2(nx);
    r - (base_r + amp * (9.0 * (a + std::f32::consts::FRAC_PI_2)).cos())
}

fn sd_rounded_segment(px: f32, py: f32, ax: f32, ay: f32, bx: f32, by: f32, r: f32) -> f32 {
    let (pax, pay) = (px - ax, py - ay);
    let (bax, bay) = (bx - ax, by - ay);
    let h = ((pax * bax + pay * bay) / (bax * bax + bay * bay)).clamp(0.0, 1.0);
    (pax - bax * h).hypot(pay - bay * h) - r
}

fn sd_tilted_ellipse(px: f32, py: f32, cx: f32, cy: f32, rx: f32, ry: f32, ca: f32, sa: f32) -> f32 {
    let (dx, dy) = (px - cx, py - cy);
    let ux = dx * ca + dy * sa;
    let uy = -dx * sa + dy * ca;
    let (nx, ny) = (ux / rx, uy / ry);
    let k0 = nx.hypot(ny);
    if k0 < 1e-6 {
        return -rx.min(ry);
    }
    let k1 = (nx / rx).hypot(ny / ry);
    k0 * (k0 - 1.0) / k1
}

fn flag_pt(t: f32) -> (f32, f32) {
    let u = 1.0 - t;
    let (p0x, p0y) = (0.048_f32, -0.375_f32);
    let (p1x, p1y) = (0.245_f32, -0.360_f32);
    let (p2x, p2y) = (0.375_f32, -0.200_f32);
    (
        u * u * p0x + 2.0 * u * t * p1x + t * t * p2x,
        u * u * p0y + 2.0 * u * t * p1y + t * t * p2y,
    )
}

fn sd_single_note(nx: f32, ny: f32, ca: f32, sa: f32) -> f32 {
    let head = sd_tilted_ellipse(nx, ny, -0.115, 0.275, 0.225, 0.168, ca, sa);
    let stem = sd_rounded_segment(nx, ny, 0.048, 0.230, 0.048, -0.375, 0.062);
    let mut flag = f32::MAX;
    const STEPS: usize = 12;
    for i in 0..STEPS {
        let t0 = i as f32 / STEPS as f32;
        let t1 = (i + 1) as f32 / STEPS as f32;
        let (ax, ay) = flag_pt(t0);
        let (bx, by) = flag_pt(t1);
        let rad = mix(0.062, 0.050, 0.5 * (t0 + t1));
        flag = flag.min(sd_rounded_segment(nx, ny, ax, ay, bx, by, rad));
    }
    head.min(stem).min(flag)
}

fn bg_color(nx: f32, ny: f32) -> (f32, f32, f32) {
    // Grounded in the original MD3 primary `#6750A4` (103, 80, 164).
    let t = ((nx * 0.50 + ny * 0.65 + 0.85) / 1.70).clamp(0.0, 1.0);
    let (mut r, mut g, mut b) = if t < 0.5 {
        let u = t * 2.0;
        (mix(126.0, 103.0, u), mix(102.0, 80.0, u), mix(188.0, 164.0, u))
    } else {
        let u = (t - 0.5) * 2.0;
        (mix(103.0, 77.0, u), mix(80.0, 56.0, u), mix(164.0, 136.0, u))
    };
    let gd = (nx + 0.36).hypot(ny + 0.42);
    let glow = (-gd * gd * 1.8).exp() * 0.14;
    r = (r + glow * (232.0 - r)).clamp(0.0, 255.0);
    g = (g + glow * (212.0 - g)).clamp(0.0, 255.0);
    b = (b + glow * (255.0 - b)).clamp(0.0, 255.0);
    (r, g, b)
}
