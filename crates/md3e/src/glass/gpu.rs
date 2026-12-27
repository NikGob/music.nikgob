//! The glass on the GPU, as `egui_glow` paint callbacks.
//!
//! A callback runs in paint order, so when a surface's callback runs the
//! framebuffer already holds everything drawn under it: the content, and
//! for a menu the bars under the menu too. Per surface:
//!
//! 1. the region under it (plus how far the lens and the blur reach) is
//!    blitted into the first level of a pyramid at half resolution: one
//!    copy that also scales, and that converts between the window's and
//!    the texture's formats where a plain copy may not (GLES);
//! 2. dual Kawase: down the pyramid and back up into a texture of its own,
//!    so the sharp half-resolution copy stays for the clear glass;
//! 3. the surface shader reads both: lens, fringe, tone, light, shadow.
//!
//! Every level covers the same window extent at its scale (the first is
//! half the window rounded up to 8 texels, each next one exactly half of
//! it, so a window pixel lands on the same spot in all of them at any size
//! and any scale factor) and is reused by every surface in turn (each pass
//! only fills its region and clamps its taps to what the level below
//! filled), so nothing is allocated per frame; the pyramid is made again
//! only when the window outgrows or shrinks out of its 16-pixel steps. No
//! readback, no `glFinish`. GL objects are kept per context, as the ambient
//! clouds keep their program. Surfaces that are invisible or clipped away
//! cost nothing; one only captures as much as its clip lets show.

use std::sync::{
    Arc, Mutex, PoisonError, Weak,
    atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering},
};

use egui::{Color32, Context, PaintCallbackInfo, Painter, Rect};
use egui_glow::glow::{self, HasContext as _};

use super::{
    GlassStyle, Touch,
    liquid_shader,
    optics::{Params, SHADOW_BLUR, SHADOW_Y, Shape, kernel_scale},
    sea_shader, shaders,
};

/// Whether the GPU path works: unknown until a callback has run.
static STATE: AtomicU8 = AtomicU8::new(UNKNOWN);
const UNKNOWN: u8 = 0;
const YES: u8 = 1;
const NO: u8 = 2;
/// The fallback asked for (tests).
static FORCED: AtomicBool = AtomicBool::new(false);
/// The frame the GPU path was first asked for, and whether any callback
/// ran since: a renderer that is not `egui_glow` drops them silently.
static FIRST_ASKED: AtomicU64 = AtomicU64::new(u64::MAX);
static RAN: AtomicBool = AtomicBool::new(false);

pub fn force_fallback(on: bool) {
    FORCED.store(on, Ordering::Relaxed);
}

/// Whether to paint with the GPU this frame.
pub fn usable(ctx: &Context) -> bool {
    if FORCED.load(Ordering::Relaxed) {
        return false;
    }
    match STATE.load(Ordering::Relaxed) {
        YES => true,
        NO => false,
        _ => {
            let frame = ctx.cumulative_frame_nr();
            let first = FIRST_ASKED.load(Ordering::Relaxed);
            if first == u64::MAX {
                FIRST_ASKED.store(frame, Ordering::Relaxed);
                return true;
            }
            // Three frames of callbacks nobody ran: no glow here.
            if frame > first.saturating_add(3) && !RAN.load(Ordering::Relaxed) {
                STATE.store(NO, Ordering::Relaxed);
                ctx.request_repaint();
                return false;
            }
            true
        }
    }
}

/// Records whether a callback worked. The first failure asks for another
/// frame at once: the surfaces of this one were lost, the next draws them
/// frosted.
fn settle(ctx: &Context, ok: bool) {
    RAN.store(true, Ordering::Relaxed);
    if !ok {
        if STATE.swap(NO, Ordering::Relaxed) != NO {
            log::warn!("glass: the GPU path failed, drawing frosted glass instead");
            ctx.request_repaint();
        }
    } else if STATE.load(Ordering::Relaxed) == UNKNOWN {
        STATE.store(YES, Ordering::Relaxed);
    }
}

// ---------------------------------------------------------------- programs

struct Prog {
    program: glow::Program,
    at: Vec<Option<glow::UniformLocation>>,
}

impl Prog {
    fn u(&self, i: usize) -> Option<&glow::UniformLocation> {
        self.at.get(i).and_then(Option::as_ref)
    }
}

const KAWASE_U: [&str; 4] = ["u_src", "u_dst", "u_half", "u_clamp"];
const K_SRC: usize = 0;
const K_DST: usize = 1;
const K_HALF: usize = 2;
const K_CLAMP: usize = 3;

const SURFACE_U: [&str; 16] = [
    "u_blur", "u_sharp", "u_screen", "u_clamp", "u_rect", "u_radii", "u_smooth", "u_fill", "u_optics", "u_light", "u_tone",
    "u_pointer", "u_shadow", "u_scale", "u_extra", "u_tint",
];
const S_BLUR: usize = 0;
const S_SHARP: usize = 1;
const S_SCREEN: usize = 2;
const S_CLAMP: usize = 3;
const S_RECT: usize = 4;
const S_RADII: usize = 5;
const S_SMOOTH: usize = 6;
const S_FILL: usize = 7;
const S_OPTICS: usize = 8;
const S_LIGHT: usize = 9;
const S_TONE: usize = 10;
const S_POINTER: usize = 11;
const S_SHADOW: usize = 12;
const S_SCALE: usize = 13;
const S_EXTRA: usize = 14;
const S_TINT: usize = 15;

const EDGE_U: [&str; 9] = [
    "u_blur", "u_sharp", "u_screen", "u_clamp", "u_band", "u_dir", "u_surface", "u_amount", "u_cap",
];
const E_BLUR: usize = 0;
const E_SHARP: usize = 1;
const E_SCREEN: usize = 2;
const E_CLAMP: usize = 3;
const E_BAND: usize = 4;
const E_DIR: usize = 5;
const E_SURFACE: usize = 6;
const E_AMOUNT: usize = 7;
const E_CAP: usize = 8;

unsafe fn compile(gl: &glow::Context, name: &str, fragment: &str, uniforms: &[&str]) -> Option<Prog> {
    let version = egui_glow::ShaderVersion::get(gl);
    // gl_VertexID, `out` and `texture` need GLSL 1.40 / ES 3.00.
    if !version.is_new_shader_interface() {
        return None;
    }
    let head = version.version_declaration();
    unsafe {
        let program = gl.create_program().ok()?;
        let mut shaders = Vec::new();
        for (kind, src) in [(glow::VERTEX_SHADER, shaders::VERTEX), (glow::FRAGMENT_SHADER, fragment)] {
            let Ok(shader) = gl.create_shader(kind) else {
                gl.delete_program(program);
                return None;
            };
            gl.shader_source(shader, &format!("{head}{src}"));
            gl.compile_shader(shader);
            if !gl.get_shader_compile_status(shader) {
                log::warn!("glass {name} shader: {}", gl.get_shader_info_log(shader));
                gl.delete_shader(shader);
                for s in shaders {
                    gl.delete_shader(s);
                }
                gl.delete_program(program);
                return None;
            }
            gl.attach_shader(program, shader);
            shaders.push(shader);
        }
        gl.link_program(program);
        for shader in shaders {
            gl.detach_shader(program, shader);
            gl.delete_shader(shader);
        }
        if !gl.get_program_link_status(program) {
            log::warn!("glass {name} program: {}", gl.get_program_info_log(program));
            gl.delete_program(program);
            return None;
        }
        let at = uniforms.iter().map(|u| gl.get_uniform_location(program, u)).collect();
        Some(Prog { program, at })
    }
}

// ----------------------------------------------------------------- pyramid

struct Level {
    tex: glow::Texture,
    fbo: glow::Framebuffer,
    w: i32,
    h: i32,
}

/// Levels at 1/2, 1/4, 1/8 and 1/16 of the window, and the blurred result
/// at 1/2.
struct Pyramid {
    /// The first level's size ([`base_size`]).
    base: [i32; 2],
    levels: Vec<Level>,
    blurred: Level,
}

const LEVELS: usize = 4;

/// The pyramid's first level for a window of `screen` pixels: half of it,
/// rounded up to a multiple of 8 texels, so every level below halves it
/// exactly and they all cover the same [`extent`].
pub(super) fn base_size(screen: [u32; 2]) -> [i32; 2] {
    let f = |v: u32| (v.max(1).div_ceil(16) * 8) as i32;
    [f(screen[0]), f(screen[1])]
}

/// The level `i`'s size in texels.
pub(super) fn level_size(base: [i32; 2], i: usize) -> [i32; 2] {
    [(base[0] >> i).max(1), (base[1] >> i).max(1)]
}

/// The window pixels every level covers (a little past the window's own
/// right and top edges, never read there).
pub(super) fn extent(base: [i32; 2]) -> [u32; 2] {
    [base[0] as u32 * 2, base[1] as u32 * 2]
}

unsafe fn level(gl: &glow::Context, w: i32, h: i32) -> Option<Level> {
    unsafe {
        let tex = gl.create_texture().ok()?;
        gl.bind_texture(glow::TEXTURE_2D, Some(tex));
        gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MIN_FILTER, glow::LINEAR as i32);
        gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MAG_FILTER, glow::LINEAR as i32);
        gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_WRAP_S, glow::CLAMP_TO_EDGE as i32);
        gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_WRAP_T, glow::CLAMP_TO_EDGE as i32);
        gl.tex_image_2d(
            glow::TEXTURE_2D,
            0,
            glow::RGBA8 as i32,
            w,
            h,
            0,
            glow::RGBA,
            glow::UNSIGNED_BYTE,
            glow::PixelUnpackData::Slice(None),
        );
        let Ok(fbo) = gl.create_framebuffer() else {
            gl.delete_texture(tex);
            return None;
        };
        gl.bind_framebuffer(glow::FRAMEBUFFER, Some(fbo));
        gl.framebuffer_texture_2d(glow::FRAMEBUFFER, glow::COLOR_ATTACHMENT0, glow::TEXTURE_2D, Some(tex), 0);
        if gl.check_framebuffer_status(glow::FRAMEBUFFER) != glow::FRAMEBUFFER_COMPLETE {
            gl.delete_framebuffer(fbo);
            gl.delete_texture(tex);
            return None;
        }
        Some(Level { tex, fbo, w, h })
    }
}

unsafe fn free(gl: &glow::Context, l: &Level) {
    unsafe {
        gl.delete_framebuffer(l.fbo);
        gl.delete_texture(l.tex);
    }
}

unsafe fn pyramid(gl: &glow::Context, base: [i32; 2]) -> Option<Pyramid> {
    let mut levels = Vec::with_capacity(LEVELS);
    for i in 0..LEVELS {
        let [w, h] = level_size(base, i);
        match unsafe { level(gl, w, h) } {
            Some(l) => levels.push(l),
            None => {
                for l in &levels {
                    unsafe { free(gl, l) };
                }
                return None;
            }
        }
    }
    let Some(blurred) = (unsafe { level(gl, base[0], base[1]) }) else {
        for l in &levels {
            unsafe { free(gl, l) };
        }
        return None;
    };
    Some(Pyramid { base, levels, blurred })
}

/// Everything the glass keeps in one GL context.
struct Gl {
    down: Prog,
    up: Prog,
    sea_surface: Prog,
    liquid_surface: Prog,
    /// The scroll edge's program: optional, a driver that refuses it still
    /// gets the glass (the edges are then left out).
    edge: Option<Prog>,
    /// An empty vertex array for the passes (their vertices come from
    /// `gl_VertexID`), so none of egui's attribute arrays is read.
    vao: Option<glow::VertexArray>,
    pyramid: Option<Pyramid>,
}

impl Gl {
    unsafe fn new(gl: &glow::Context) -> Option<Self> {
        unsafe {
            let down = compile(gl, "down", &shaders::down(), &KAWASE_U);
            let up = compile(gl, "up", &shaders::up(), &KAWASE_U);
            let sea = compile(gl, "sea_surface", &sea_shader::surface(), &SURFACE_U);
            let liquid = compile(gl, "liquid_surface", &liquid_shader::surface(), &SURFACE_U);
            let edge = compile(gl, "edge", &shaders::edge(), &EDGE_U);
            match (down, up, sea, liquid) {
                (Some(down), Some(up), Some(sea_surface), Some(liquid_surface)) => {
                    let vao = gl.create_vertex_array().ok();
                    Some(Self { down, up, sea_surface, liquid_surface, edge, vao, pyramid: None })
                }
                (down, up, sea, liquid) => {
                    // Nothing made so far stays behind in the context.
                    for p in [down, up, sea, liquid, edge].into_iter().flatten() {
                        gl.delete_program(p.program);
                    }
                    None
                }
            }
        }
    }
}

/// Bucketed pyramid base size (multiples of 64 texels = 128 window pixels) so
/// interactive window resizing doesn't destroy and reallocate 5 FBOs + textures
/// on every 16 px drag step; still a multiple of 8 so all levels halve cleanly.
fn pyramid_alloc_size(screen: [u32; 2]) -> [i32; 2] {
    let needed = base_size(screen);
    let bucket = |v: i32| ((v + 63) / 64) * 64;
    [bucket(needed[0]).max(8), bucket(needed[1]).max(8)]
}

/// Makes `slot` the pyramid for a window of `screen` pixels (reallocated only
/// when the window grows past the current bucket or shrinks by >128 texels);
/// false when it cannot be made. Always restores `fb` so callers that return
/// early never leave an offscreen pyramid FBO bound.
unsafe fn ensure_pyramid(gl: &glow::Context, fb: Option<glow::Framebuffer>, slot: &mut Option<Pyramid>, screen: [u32; 2]) -> bool {
    let needed = base_size(screen);
    let realloc = slot.as_ref().is_some_and(|p| {
        p.base[0] < needed[0]
            || p.base[1] < needed[1]
            || p.base[0] > needed[0] + 128
            || p.base[1] > needed[1] + 128
    });
    if realloc && let Some(p) = slot.take() {
        for l in p.levels.iter().chain(std::iter::once(&p.blurred)) {
            unsafe { free(gl, l) };
        }
    }
    if slot.is_none() {
        let base = pyramid_alloc_size(screen);
        *slot = unsafe { pyramid(gl, base) };
        unsafe {
            gl.bind_framebuffer(glow::FRAMEBUFFER, fb);
            gl.bind_texture(glow::TEXTURE_2D, None);
        }
    }
    slot.is_some()
}

/// The GL objects of each context (`None`: the shaders do not compile there).
static CONTEXTS: Mutex<Vec<(Weak<glow::Context>, Option<Gl>)>> = Mutex::new(Vec::new());

/// Runs `f` with the context's objects (made on first use); false when
/// they cannot be made or `f` fails.
fn with_gl(gl: &Arc<glow::Context>, f: impl FnOnce(&glow::Context, &mut Gl) -> bool) -> bool {
    let mut all = CONTEXTS.lock().unwrap_or_else(PoisonError::into_inner);
    all.retain(|(c, _)| c.strong_count() > 0);
    let i = match all.iter().position(|(c, _)| c.upgrade().is_some_and(|c| Arc::ptr_eq(&c, gl))) {
        Some(i) => i,
        None => {
            let made = unsafe { Gl::new(gl) };
            all.push((Arc::downgrade(gl), made));
            all.len() - 1
        }
    };
    match all[i].1.as_mut() {
        Some(state) => f(gl, state),
        None => false,
    }
}

// ----------------------------------------------------------------- regions

/// A pixel region (GL: y up), half open.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Px {
    pub x0: i32,
    pub y0: i32,
    pub x1: i32,
    pub y1: i32,
}

impl Px {
    pub(super) fn is_empty(self) -> bool {
        self.x1 <= self.x0 || self.y1 <= self.y0
    }

    /// What both regions cover.
    pub(super) fn intersect(self, o: Self) -> Self {
        Self { x0: self.x0.max(o.x0), y0: self.y0.max(o.y0), x1: self.x1.min(o.x1), y1: self.y1.min(o.y1) }
    }

    /// The region of window pixels whose surface at `rect` shows through
    /// `clip` (points, window space), grown by the `reach_px` the lens and
    /// the blur read around what shows: a surface clipped to a sliver only
    /// captures and blurs around that sliver.
    pub(super) fn capture(rect: Rect, clip: Rect, reach_px: f32, ppp: f32, screen: [u32; 2]) -> Self {
        let ppp = ppp.max(1e-3);
        let around = Self::of(rect, reach_px / ppp, ppp, screen);
        let seen = rect.intersect(clip);
        if !seen.is_positive() {
            return Self { x0: 0, y0: 0, x1: 0, y1: 0 };
        }
        around.intersect(Self::of(seen, reach_px / ppp, ppp, screen))
    }

    /// The region of the window `rect` (points, y down) covers, grown by
    /// `grow` points, in pixels with y up, clamped to the window.
    pub(super) fn of(rect: Rect, grow: f32, ppp: f32, screen: [u32; 2]) -> Self {
        let (w, h) = (screen[0] as i32, screen[1] as i32);
        let x0 = ((rect.min.x - grow) * ppp).floor() as i32;
        let x1 = ((rect.max.x + grow) * ppp).ceil() as i32;
        let top = ((rect.min.y - grow) * ppp).floor() as i32;
        let bottom = ((rect.max.y + grow) * ppp).ceil() as i32;
        Self { x0: x0.clamp(0, w), y0: (h - bottom).clamp(0, h), x1: x1.clamp(0, w), y1: (h - top).clamp(0, h) }
    }

    /// The same region in a level of `w` × `h` texels covering `screen`
    /// window pixels (the pyramid's [`extent`]), grown by a texel on every
    /// side for the taps.
    pub(super) fn scaled(self, screen: [u32; 2], w: i32, h: i32) -> Self {
        let sx = w as f32 / screen[0].max(1) as f32;
        let sy = h as f32 / screen[1].max(1) as f32;
        Self {
            x0: ((self.x0 as f32 * sx).floor() as i32 - 1).clamp(0, w),
            y0: ((self.y0 as f32 * sy).floor() as i32 - 1).clamp(0, h),
            x1: ((self.x1 as f32 * sx).ceil() as i32 + 1).clamp(0, w),
            y1: ((self.y1 as f32 * sy).ceil() as i32 + 1).clamp(0, h),
        }
    }

    /// The uv rect of a level's region, half a texel in, for clamping taps.
    pub(super) fn uv(self, w: i32, h: i32) -> [f32; 4] {
        let (w, h) = (w.max(1) as f32, h.max(1) as f32);
        [
            (self.x0 as f32 + 0.5) / w,
            (self.y0 as f32 + 0.5) / h,
            ((self.x1 as f32 - 0.5) / w).max((self.x0 as f32 + 0.5) / w),
            ((self.y1 as f32 - 0.5) / h).max((self.y0 as f32 + 0.5) / h),
        ]
    }
}

/// Copies and blurs the window's `region` (of framebuffer `fb`) into the
/// pyramid. Returns the uv rect of the filled region in the
/// half-resolution textures and the window extent they cover; `None` when
/// there is nothing to fill or the pyramid cannot be made (then
/// `Gl::pyramid` is `None`).
#[allow(clippy::too_many_arguments)]
unsafe fn blur(
    gl: &glow::Context,
    state: &mut Gl,
    fb: Option<glow::Framebuffer>,
    screen: [u32; 2],
    region: Px,
    levels: usize,
    offset: f32,
) -> Option<([f32; 4], [u32; 2])> {
    let levels = levels.clamp(1, LEVELS - 1);
    if !unsafe { ensure_pyramid(gl, fb, &mut state.pyramid, screen) } {
        return None;
    }
    let (down, up, vao) = (&state.down, &state.up, state.vao);
    let pyramid = state.pyramid.as_ref()?;
    let l = &pyramid.levels;
    let ext = extent(pyramid.base);
    let mut regions: [Px; LEVELS] = std::array::from_fn(|i| region.scaled(ext, l[i].w, l[i].h));
    // The first level is copied 2:1 from the window, exactly: texel `x`
    // gets window pixels `2x` and `2x + 1`. Past the window's last whole
    // pair there is nothing to copy (the taps clamp to what was).
    regions[0] = regions[0].intersect(Px { x0: 0, y0: 0, x1: screen[0] as i32 / 2, y1: screen[1] as i32 / 2 });
    if regions[0].is_empty() {
        return None;
    }
    unsafe {
        gl.disable(glow::SCISSOR_TEST);
        gl.disable(glow::BLEND);
        if let Some(v) = vao {
            gl.bind_vertex_array(Some(v));
        }
        // 1. The copy, halved on the way (a linear 2:1 blit is a box filter).
        let r0 = regions[0];
        gl.bind_framebuffer(glow::READ_FRAMEBUFFER, fb);
        gl.bind_framebuffer(glow::DRAW_FRAMEBUFFER, Some(l[0].fbo));
        gl.blit_framebuffer(
            r0.x0 * 2,
            r0.y0 * 2,
            r0.x1 * 2,
            r0.y1 * 2,
            r0.x0,
            r0.y0,
            r0.x1,
            r0.y1,
            glow::COLOR_BUFFER_BIT,
            glow::LINEAR,
        );
        gl.active_texture(glow::TEXTURE0);
        let pass = |prog: &Prog, src: &Level, src_region: Px, dst: &Level, dst_region: Px| {
            gl.bind_framebuffer(glow::FRAMEBUFFER, Some(dst.fbo));
            gl.viewport(dst_region.x0, dst_region.y0, dst_region.x1 - dst_region.x0, dst_region.y1 - dst_region.y0);
            gl.bind_texture(glow::TEXTURE_2D, Some(src.tex));
            gl.uniform_1_i32(prog.u(K_SRC), 0);
            gl.uniform_2_f32(prog.u(K_DST), dst.w as f32, dst.h as f32);
            gl.uniform_2_f32(prog.u(K_HALF), 0.5 / src.w as f32 * offset, 0.5 / src.h as f32 * offset);
            let c = src_region.uv(src.w, src.h);
            gl.uniform_4_f32(prog.u(K_CLAMP), c[0], c[1], c[2], c[3]);
            gl.draw_arrays(glow::TRIANGLE_STRIP, 0, 4);
        };
        // 2. Down the pyramid…
        gl.use_program(Some(down.program));
        for i in 0..levels {
            pass(down, &l[i], regions[i], &l[i + 1], regions[i + 1]);
        }
        // …and back up, the last step into the blurred texture.
        gl.use_program(Some(up.program));
        for i in (1..levels).rev() {
            pass(up, &l[i + 1], regions[i + 1], &l[i], regions[i]);
        }
        let b = &pyramid.blurred;
        pass(up, &l[1], regions[1], b, regions[0]);
        Some((r0.uv(l[0].w, l[0].h), ext))
    }
}

/// Binds the window's framebuffer back, with egui's blending, the
/// callback's viewport and clip.
unsafe fn back_to_window(gl: &glow::Context, fb: Option<glow::Framebuffer>, info: &PaintCallbackInfo) {
    let vp = info.viewport_in_pixels();
    let clip = info.clip_rect_in_pixels();
    unsafe {
        gl.bind_framebuffer(glow::FRAMEBUFFER, fb);
        gl.viewport(vp.left_px, vp.from_bottom_px, vp.width_px, vp.height_px);
        gl.enable(glow::SCISSOR_TEST);
        gl.scissor(clip.left_px, clip.from_bottom_px, clip.width_px, clip.height_px);
        gl.enable(glow::BLEND);
        gl.blend_equation_separate(glow::FUNC_ADD, glow::FUNC_ADD);
        gl.blend_func_separate(glow::ONE, glow::ONE_MINUS_SRC_ALPHA, glow::ONE_MINUS_DST_ALPHA, glow::ONE);
    }
}

/// Binds the blurred and the sharp backdrop to units 0 and 1.
unsafe fn bind_backdrop(gl: &glow::Context, p: &Pyramid) {
    unsafe {
        gl.active_texture(glow::TEXTURE1);
        gl.bind_texture(glow::TEXTURE_2D, Some(p.levels[0].tex));
        gl.active_texture(glow::TEXTURE0);
        gl.bind_texture(glow::TEXTURE_2D, Some(p.blurred.tex));
    }
}

unsafe fn unbind(gl: &glow::Context) {
    unsafe {
        gl.active_texture(glow::TEXTURE1);
        gl.bind_texture(glow::TEXTURE_2D, None);
        gl.active_texture(glow::TEXTURE0);
        gl.bind_vertex_array(None);
    }
}

// ----------------------------------------------------------------- surface

/// The room around a surface its callback covers: the shadow.
fn pad() -> f32 {
    SHADOW_BLUR + SHADOW_Y + 2.0
}

/// The surface's callback.
pub fn surface(ctx: &Context, shape: Shape, params: Params, touch: Touch, materialize: f32, opacity: f32) -> egui::Shape {
    let outer = shape.rect.expand(pad());
    let ctx = ctx.clone();
    let callback = egui_glow::CallbackFn::new(move |info, p| {
        let fb = p.intermediate_fbo();
        let ok = with_gl(p.gl(), |gl, state| unsafe { draw_surface(gl, state, fb, &info, outer, shape, &params, touch, materialize, opacity) });
        settle(&ctx, ok);
    });
    egui::Shape::Callback(egui::PaintCallback { rect: outer, callback: Arc::new(callback) })
}

#[allow(clippy::too_many_arguments)]
unsafe fn draw_surface(
    gl: &glow::Context,
    state: &mut Gl,
    fb: Option<glow::Framebuffer>,
    info: &PaintCallbackInfo,
    outer: Rect,
    shape: Shape,
    params: &Params,
    touch: Touch,
    materialize: f32,
    opacity: f32,
) -> bool {
    // Invisible: no capture, no blur, nothing drawn.
    if opacity <= 0.002 || materialize <= 0.0 {
        return true;
    }
    let ppp = info.pixels_per_point;
    let screen = info.screen_size_px;
    // The layer's transform (Now Playing scales its layer): where the
    // surface really is, in window points.
    let s = info.viewport.width() / outer.width().max(1e-3);
    let to_window = |p: egui::Pos2| info.viewport.min + (p - outer.min) * s;
    let rect = Rect::from_min_max(to_window(shape.rect.min), to_window(shape.rect.max));
    let k = ppp * s;
    // A surface just outside the clip may still cast its shadow into it.
    let region = Px::capture(rect, info.clip_rect.expand(pad() * s), params.reach_px(k), ppp, screen);
    if region.is_empty() {
        return true;
    }
    let blur_offset = params.blur_offset * kernel_scale(k);
    let Some((clamp, ext)) = (unsafe { blur(gl, state, fb, screen, region, usize::from(params.blur_levels), blur_offset) }) else {
        // Off the window: nothing to draw, nothing wrong.
        return state.pyramid.is_some();
    };
    let Some(pyramid) = state.pyramid.as_ref() else { return false };
    let half = rect.size() * 0.5 * ppp;
    let center = rect.center() * ppp;
    let (cx, cy) = (center.x, screen[1] as f32 - center.y);
    let lim = half.x.min(half.y);
    let r = shape.radii.0.map(|r| (r * k).min(lim));
    let lens = params.lens_px(k, lim);
    let pointer = touch.pointer.map_or([-1.0e6, -1.0e6], |at| {
        let w = to_window(at) * ppp;
        [w.x, screen[1] as f32 - w.y]
    });
    let prog = match params.style {
        GlassStyle::Sea => &state.sea_surface,
        GlassStyle::Liquid => &state.liquid_surface,
    };
    unsafe {
        back_to_window(gl, fb, info);
        gl.use_program(Some(prog.program));
        if let Some(v) = state.vao {
            gl.bind_vertex_array(Some(v));
        }
        bind_backdrop(gl, pyramid);
        gl.uniform_1_i32(prog.u(S_BLUR), 0);
        gl.uniform_1_i32(prog.u(S_SHARP), 1);
        gl.uniform_2_f32(prog.u(S_SCREEN), ext[0] as f32, ext[1] as f32);
        gl.uniform_4_f32(prog.u(S_CLAMP), clamp[0], clamp[1], clamp[2], clamp[3]);
        gl.uniform_4_f32(prog.u(S_RECT), cx, cy, half.x, half.y);
        gl.uniform_4_f32(prog.u(S_RADII), r[0], r[1], r[2], r[3]);
        gl.uniform_1_f32(prog.u(S_SMOOTH), shape.smooth);
        let f = params.fill;
        gl.uniform_4_f32(prog.u(S_FILL), f[0], f[1], f[2], f[3]);
        gl.uniform_4_f32(prog.u(S_OPTICS), lens.band, lens.bend, lens.fringe, params.blur_mix);
        gl.uniform_4_f32(prog.u(S_LIGHT), params.specular, params.counter, params.rim_dark, params.depth);
        gl.uniform_4_f32(prog.u(S_TONE), params.saturation, params.lum.0, params.lum.1, params.dim_bright);
        gl.uniform_4_f32(prog.u(S_POINTER), pointer[0], pointer[1], touch.hover, touch.press);
        gl.uniform_4_f32(prog.u(S_SHADOW), params.shadow_alpha, SHADOW_BLUR * k, SHADOW_Y * k, materialize);
        gl.uniform_2_f32(prog.u(S_SCALE), k, opacity);
        let ex = params.extra;
        gl.uniform_4_f32(prog.u(S_EXTRA), ex[0], ex[1], ex[2], ex[3]);
        let ti = params.tint_rgb;
        gl.uniform_4_f32(prog.u(S_TINT), ti[0], ti[1], ti[2], ti[3]);
        gl.draw_arrays(glow::TRIANGLE_STRIP, 0, 4);
        unbind(gl);
    }
    true
}

// -------------------------------------------------------------------- edge

/// Adds a scroll edge's callback over `band`, with an optional `top_cap_px`
/// outer gap (logical points) where the fade ramps smoothly up to `0.95 * opacity`.
pub fn edge_with_cap(
    painter: &Painter,
    band: Rect,
    top: bool,
    surface: Color32,
    amount: f32,
    opacity: f32,
    top_cap_px: f32,
) {
    let surface = surface.to_normalized_gamma_f32();
    let ctx = painter.ctx().clone();
    let callback = egui_glow::CallbackFn::new(move |info, p| {
        let fb = p.intermediate_fbo();
        let ok = with_gl(p.gl(), |gl, state| unsafe {
            draw_edge(gl, state, fb, &info, band, top, surface, amount, opacity, top_cap_px)
        });
        settle(&ctx, ok);
    });
    painter.add(egui::PaintCallback { rect: band, callback: Arc::new(callback) });
}

/// The blur a scroll edge reaches for at the edge.
const EDGE_LEVELS: usize = 2;

#[allow(clippy::too_many_arguments)]
unsafe fn draw_edge(
    gl: &glow::Context,
    state: &mut Gl,
    fb: Option<glow::Framebuffer>,
    info: &PaintCallbackInfo,
    band: Rect,
    top: bool,
    surface: [f32; 4],
    amount: f32,
    opacity: f32,
    top_cap_px: f32,
) -> bool {
    // No edge program on this driver: the glass goes on without edges.
    if state.edge.is_none() || opacity <= 0.001 {
        return true;
    }
    let ppp = info.pixels_per_point;
    let screen = info.screen_size_px;
    let s = info.viewport.width() / band.width().max(1e-3);
    let k = ppp * s;
    let rect = info.viewport;
    // Two levels of the unit kernel: 4 · 2² · kernel, as a surface's reach.
    let reach_px = 16.0 * kernel_scale(k) + 8.0 * k;
    let region = Px::capture(rect, info.clip_rect, reach_px, ppp, screen);
    if region.is_empty() {
        return true;
    }
    let Some((clamp, ext)) = (unsafe { blur(gl, state, fb, screen, region, EDGE_LEVELS, kernel_scale(k)) }) else {
        return state.pyramid.is_some();
    };
    let Some(pyramid) = state.pyramid.as_ref() else { return false };
    let Some(prog) = state.edge.as_ref() else { return true };
    let h = screen[1] as f32;
    unsafe {
        back_to_window(gl, fb, info);
        gl.use_program(Some(prog.program));
        if let Some(v) = state.vao {
            gl.bind_vertex_array(Some(v));
        }
        bind_backdrop(gl, pyramid);
        gl.uniform_1_i32(prog.u(E_BLUR), 0);
        gl.uniform_1_i32(prog.u(E_SHARP), 1);
        gl.uniform_2_f32(prog.u(E_SCREEN), ext[0] as f32, ext[1] as f32);
        gl.uniform_4_f32(prog.u(E_CLAMP), clamp[0], clamp[1], clamp[2], clamp[3]);
        gl.uniform_4_f32(prog.u(E_BAND), rect.min.x * ppp, h - rect.max.y * ppp, rect.max.x * ppp, h - rect.min.y * ppp);
        gl.uniform_1_f32(prog.u(E_DIR), if top { 1.0 } else { -1.0 });
        gl.uniform_4_f32(prog.u(E_SURFACE), surface[0], surface[1], surface[2], 1.0);
        gl.uniform_2_f32(prog.u(E_AMOUNT), amount, opacity);
        gl.uniform_1_f32(prog.u(E_CAP), (top_cap_px * k).max(0.0));
        gl.draw_arrays(glow::TRIANGLE_STRIP, 0, 4);
        unbind(gl);
    }
    true
}
