use super::*;

/// The soft edges' settings: how deep each band reaches (a share of the
/// view's height, «Глубина»), how early a line fades in it («Затухание»)
/// and how much it blurs right at the edge («Размытие у края»). With the
/// text it is for ([`Soft::text`]) the band never takes less than about a
/// line and the blur goes with the size of the letters, so a smaller copy
/// of the view (the settings' scene) looks the same.
#[derive(Clone, Copy, Debug)]
pub(super) struct Soft {
    pub(super) depth: f32,
    pub(super) fade: f32,
    /// «Размытие у края», 0..1.5.
    pub(super) strength: f32,
    /// From one line to the next, px: the least band.
    pub(super) pitch: f32,
    /// The text's size, px: what the blur is measured by.
    pub(super) size: f32,
}

/// A band takes at least this many lines, so one always rolls through it.
pub(super) const BAND_LINES: f32 = 1.25;
/// The blur's reach right at the edge at full strength, in text sizes.
pub(super) const EDGE_BLUR: f32 = 0.16;
/// Below this reach (px) a line is not blurred at all.
pub(super) const BLUR_MIN: f32 = 0.35;

impl Soft {
    pub(super) fn of(p: &Prefs) -> Self {
        Self {
            depth: p.lyrics_soft_depth.clamp(0.08, 0.4),
            fade: p.lyrics_soft_fade.clamp(0.0, 1.0),
            strength: p.lyrics_soft_strength.clamp(0.0, 1.5),
            pitch: 0.0,
            size: 0.0,
        }
    }

    /// For text `size` px big, its lines `pitch` px apart.
    pub(super) fn text(self, pitch: f32, size: f32) -> Self {
        Self { pitch: pitch.max(0.0), size: size.max(0.0), ..self }
    }

    /// How deep the band at each edge of `rect` reaches: its share of the
    /// height, at least about a line, never more than 0.42 of it.
    pub(super) fn band(self, rect: Rect) -> f32 {
        let h = rect.height().max(0.0);
        (h * self.depth).max(self.pitch * BAND_LINES).max(12.0).min(h * 0.42)
    }
}

/// Where the current line's middle rests, down from `rect`'s top: `share`
/// of its height; with the soft edges (`soft`) never so high that the line
/// (`half` its height, its ink `ink` beyond it) reaches into the top band,
/// though never below the middle.
pub(super) fn rest_at(rect: Rect, share: f32, soft: Option<Soft>, half: f32, ink: f32) -> f32 {
    let at = rect.height() * share;
    match soft {
        Some(soft) => at.max((soft.band(rect) + ink + half).min(rect.height() * 0.5)),
        None => at,
    }
}

/// The soft edges of a view from `top` to `bottom` (on screen, where it is
/// seen): the text is whole and sharp in the middle and fades over a
/// `band` at either edge, to nothing at the edge itself, so lines come in
/// and go out through it with no line where they are cut. A mask over the
/// view by height, on each glyph's own vertices: no picture of the text,
/// nothing drawn into a texture. Close to the edge the letters also blur a
/// little ([`Fade::blur_at`]); the middle never does.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Fade {
    pub(super) top: f32,
    pub(super) bottom: f32,
    pub(super) band: f32,
    /// How the opacity rises over the band ([`Fade::at`]): less keeps the
    /// text brighter until nearer the edge, more fades it from further in.
    pub(super) gamma: f32,
    /// How far (px) the letters spread right at the edge.
    pub(super) blur: f32,
}

impl Fade {
    pub(super) fn of(rect: Rect, soft: Soft) -> Self {
        Fade {
            top: rect.top(),
            bottom: rect.bottom(),
            band: soft.band(rect),
            gamma: 0.6 + 1.4 * soft.fade,
            blur: EDGE_BLUR * soft.size * soft.strength,
        }
    }

    /// How far into the band (0 at the edge .. 1 at its inner end and
    /// beyond) height `y` is.
    pub(super) fn depth_at(self, y: f32) -> f32 {
        let room = (y - self.top).min(self.bottom - y);
        (room / self.band.max(1.0)).clamp(0.0, 1.0)
    }

    /// How opaque (0..1) the text is at height `y` on screen: an S-curve
    /// over the band (no step at either end of it), shaped by «Затухание».
    pub(super) fn at(self, y: f32) -> f32 {
        let f = self.depth_at(y);
        if f >= 1.0 {
            return 1.0;
        }
        smoothstep(f).powf(self.gamma)
    }

    /// How far (px) the letters spread at height `y`: nothing in the inner
    /// half of the band and in the middle, growing towards the edge.
    pub(super) fn blur_at(self, y: f32) -> f32 {
        let near = (1.0 - self.depth_at(y) * 2.0).max(0.0);
        self.blur * near * near
    }

    /// Whether everything from `y0` down to `y1` is clear of both bands.
    pub(super) fn clear(self, y0: f32, y1: f32) -> bool {
        y0 - self.top >= self.band && self.bottom - y1 >= self.band
    }
}

/// The directions of a blurred glyph's copies around it.
pub(super) const BLUR_TAPS: [egui::Vec2; 8] = [
    vec2(1.0, 0.0),
    vec2(0.7071, 0.7071),
    vec2(0.0, 1.0),
    vec2(-0.7071, 0.7071),
    vec2(-1.0, 0.0),
    vec2(-0.7071, -0.7071),
    vec2(0.0, -1.0),
    vec2(0.7071, -0.7071),
];
/// How much of a glyph's opacity goes to its copies where the blur is
/// full (at the very edge); the rest stays on the glyph.
pub(super) const BLUR_SPREAD: f32 = 0.75;

/// How many lines from the current one a line stays sharp: the current
/// line and its neighbours are read, never softened.
pub(super) const FAR_FROM: f32 = 1.0;
/// How many lines from the current one the distant softening is whole.
pub(super) const FAR_FULL: f32 = 4.0;
/// The distant lines' reach at its whole, in text sizes: gentle optical
/// softness so lines further off stay readable without harsh halos.
pub(super) const FAR_BLUR: f32 = 0.044;
/// «Размытие у края» from which the distant softening is whole (the first
/// start's); below it, less, and none at nothing.
pub(super) const FAR_STRENGTH: f32 = 0.25;
/// How much of a glyph's opacity goes to its copies at the whole distant
/// softening (the glyph keeps the rest): gentler than at the edge.
pub(super) const FAR_SPREAD: f32 = 0.30;
/// The directions of a softened distant glyph's copies: four diagonal taps
/// (`±45°`) avoid stamping a directional `+` onto stems and bars while
/// cutting distant-line glyph overdraw and vertex count nearly in half (5× vs 9×).
pub(super) const FAR_TAPS: [egui::Vec2; 4] = [
    vec2(0.7071, 0.7071),
    vec2(-0.7071, 0.7071),
    vec2(-0.7071, -0.7071),
    vec2(0.7071, -0.7071),
];

/// How a whole line is softened for being far from the current one: how
/// far (px) its glyphs' copies spread and how much of their opacity goes
/// to them. The same at every height of the line, apart from the edges'
/// blur ([`Fade::blur_at`]), which stays as it is.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct Haze {
    pub(super) reach: f32,
    pub(super) spread: f32,
}

impl Haze {
    pub(super) const NONE: Self = Haze { reach: 0.0, spread: 0.0 };

    /// A line `away` lines from the current one (eased between whole lines
    /// as the current one changes, so it never steps), `clear` (0..1) of the
    /// way back to sharp (the line in focus, under the pointer, or the text
    /// being read through by hand), for text `size` px big at «Размытие у
    /// края» `strength`. Sharp up to [`FAR_FROM`] lines, rising on an
    /// S-curve to its whole at [`FAR_FULL`] and no further.
    pub(super) fn far(away: f32, clear: f32, size: f32, strength: f32) -> Self {
        let depth = smoothstep((away.abs() - FAR_FROM) / (FAR_FULL - FAR_FROM));
        let open = 1.0 - clear.clamp(0.0, 1.0);
        let by = (strength / FAR_STRENGTH).clamp(0.0, 1.0);
        let t = depth * open * by;
        let reach = FAR_BLUR * size.max(0.0) * t;
        if !(t > 0.0 && reach.is_finite() && reach >= BLUR_MIN) {
            return Self::NONE;
        }
        Haze { reach, spread: FAR_SPREAD * t }
    }

    pub(super) fn on(self) -> bool {
        self.reach >= BLUR_MIN
    }
}

/// How far (px) a line `away` lines from the current one is softened
/// ([`Haze::far`]).
#[cfg(test)]
pub(super) fn distance_blur(away: f32, clear: f32, size: f32, strength: f32) -> f32 {
    Haze::far(away, clear, size, strength).reach
}

/// [`faded_with`] with no haze: the edges alone.
#[cfg(test)]
pub(super) fn faded(g: &Galley, pos: egui::Pos2, color: Option<Color32>, fade: Fade) -> Arc<Galley> {
    faded_with(g, pos, color, fade, Haze::NONE)
}

/// `g` at `pos` with each glyph vertex in `color` (its own colour when
/// `None`), thinned by `fade` at its height on screen. The glyphs are the
/// galley's own, so the text is as sharp as ever; a row near the edge also
/// gets copies of its glyphs spread around them by [`Fade::blur_at`] (on
/// the same mesh, the opacity shared between the glyph and its copies, so
/// the row is about as opaque as it would be sharp). A row that crosses an
/// edge of the view has its triangles cut there ([`cut_at_edges`]): the
/// opacity is set at each vertex where it finally lies, and the GPU blends
/// it in a straight line between vertices, so without a vertex on the edge
/// a glyph reaching past it would be cut by the clip at what its inside
/// vertex blends to there, not at nothing.
///
/// A line far from the current one is softened whole by `haze` too: one
/// set of copies per glyph, spread by the edge's blur or the haze,
/// whichever reaches further there; the edge's eight where the edge blurs
/// the row, else the haze's four. The glyphs keep the font's own texture.
pub(super) fn faded_with(g: &Galley, pos: egui::Pos2, color: Option<Color32>, fade: Fade, haze: Haze) -> Arc<Galley> {
    let mut out = g.clone();
    let mut reach_all = 0.0_f32;
    let (mut vertices_all, mut indices_all) = (0, 0);
    for placed in &mut out.rows {
        let top = pos.y + placed.pos.y;
        let mut row = (*placed.row).clone();
        let glyphs = row.visuals.glyph_vertex_range.clone();
        // The mesh is glyphs only (no background or line under the text):
        // all of it may be cut and renumbered.
        let whole = glyphs.start == 0 && glyphs.end == row.visuals.mesh.vertices.len();
        let mesh = &mut row.visuals.mesh;
        let Some(vertices) = mesh.vertices.get(glyphs.clone()) else {
            vertices_all += mesh.vertices.len();
            indices_all += mesh.indices.len();
            placed.row = Arc::new(row);
            continue;
        };
        let edge = vertices.iter().map(|v| fade.blur_at(top + v.pos.y)).fold(0.0, f32::max);
        let reach = edge.max(haze.reach);
        // Each glyph vertex in its colour, the copies of a blurred row
        // after them in theirs; the opacity of the fade comes last, where
        // each vertex finally lies.
        for v in &mut mesh.vertices[glyphs.clone()] {
            v.color = color.unwrap_or(v.color);
        }
        let blurred = reach >= BLUR_MIN;
        let before = mesh.vertices.len();
        if blurred {
            reach_all = reach_all.max(reach);
            if edge >= BLUR_MIN {
                blur_copies_with(mesh, glyphs.clone(), top, fade, haze);
            } else {
                haze_copies(mesh, glyphs.clone(), haze);
            }
        }
        let (mut thin, mut copies) = (glyphs.clone(), before..mesh.vertices.len());
        let (lo, hi) = (fade.top - top, fade.bottom - top);
        if whole && mesh.vertices.iter().any(|v| v.pos.y < lo || v.pos.y > hi) {
            cut_at_edges(mesh, lo, hi);
            (thin, copies) = (0..mesh.vertices.len(), 0..0);
        }
        for range in [thin, copies] {
            for v in &mut mesh.vertices[range] {
                v.color = v.color.gamma_multiply(fade.at(top + v.pos.y));
            }
        }
        if whole {
            row.visuals.glyph_vertex_range = 0..row.visuals.mesh.vertices.len();
        }
        if blurred {
            row.visuals.mesh_bounds = row.visuals.mesh_bounds.expand(reach);
        }
        vertices_all += row.visuals.mesh.vertices.len();
        indices_all += row.visuals.mesh.indices.len();
        placed.row = Arc::new(row);
    }
    if reach_all > 0.0 {
        out.mesh_bounds = out.mesh_bounds.expand(reach_all);
    }
    // The totals the painter reserves by, for the rows as they are now.
    out.num_vertices = vertices_all;
    out.num_indices = indices_all;
    Arc::new(out)
}

/// Copies of the glyph quads of `mesh` (its vertices `glyphs`, a row at
/// `top` on screen) spread around them by [`Fade::blur_at`], appended to
/// it; the glyphs' opacity is shared between each and its copies.
/// Where the line is softened by `haze` as well, each vertex's copies
/// spread as far, and take as much of its opacity, as the edge's blur or
/// the haze, whichever is more there.
pub(super) fn blur_copies_with(mesh: &mut egui::epaint::Mesh, glyphs: std::ops::Range<usize>, top: f32, fade: Fade, haze: Haze) {
    let reach = |y: f32| fade.blur_at(y).max(haze.reach);
    let spread = |y: f32| (BLUR_SPREAD * (fade.blur_at(y) / fade.blur.max(1e-3)).clamp(0.0, 1.0)).max(haze.spread);
    spread_copies(mesh, glyphs, top, &BLUR_TAPS, reach, spread);
}

/// The copies of a row softened by `haze` alone (no edge blur near it):
/// four, each the same reach and share at every height.
pub(super) fn haze_copies(mesh: &mut egui::epaint::Mesh, glyphs: std::ops::Range<usize>, haze: Haze) {
    spread_copies(mesh, glyphs, 0.0, &FAR_TAPS, |_| haze.reach, |_| haze.spread);
}

/// Copies of the glyph quads of `mesh` (its vertices `glyphs`, a row at
/// `top` on screen) moved by `reach` px at their height along each of
/// `taps`, appended to it; `share_of` each glyph's opacity goes to its
/// copies, shared evenly, and the rest stays on the glyph.
fn spread_copies(
    mesh: &mut egui::epaint::Mesh,
    glyphs: std::ops::Range<usize>,
    top: f32,
    taps: &[egui::Vec2],
    reach: impl Fn(f32) -> f32,
    share_of: impl Fn(f32) -> f32,
) {
    // The glyph's own share of its opacity and each copy's.
    let share = |y: f32| {
        let spread = share_of(y).clamp(0.0, 1.0);
        (1.0 - spread, spread / taps.len().max(1) as f32)
    };
    let whole = glyphs.start == 0 && glyphs.end == mesh.vertices.len();
    if whole {
        let base_verts = mesh.vertices.len();
        let base_indices = (mesh.indices.len() / 3) * 3;
        mesh.vertices.reserve(base_verts * taps.len());
        mesh.indices.reserve(base_indices * taps.len());
        for &dir in taps {
            let first = mesh.vertices.len() as u32;
            for idx in 0..base_verts {
                let v = mesh.vertices[idx];
                let y = top + v.pos.y;
                let mut c = v;
                c.pos += dir * reach(y);
                c.color = v.color.gamma_multiply(share(y).1);
                mesh.vertices.push(c);
            }
            for idx in 0..base_indices {
                let i = mesh.indices[idx];
                mesh.indices.push(first + i);
            }
        }
        for v in &mut mesh.vertices[..base_verts] {
            v.color = v.color.gamma_multiply(share(top + v.pos.y).0);
        }
        return;
    }
    let tris: Vec<u32> = mesh
        .indices
        .chunks_exact(3)
        .filter(|t| t.iter().all(|&i| glyphs.contains(&(i as usize))))
        .flatten()
        .copied()
        .collect();
    let base: Vec<egui::epaint::Vertex> = mesh.vertices[glyphs.clone()].to_vec();
    for v in &mut mesh.vertices[glyphs.clone()] {
        v.color = v.color.gamma_multiply(share(top + v.pos.y).0);
    }
    mesh.vertices.reserve(base.len() * taps.len());
    mesh.indices.reserve(tris.len() * taps.len());
    for &dir in taps {
        let first = mesh.vertices.len() as u32;
        for v in &base {
            let y = top + v.pos.y;
            let mut c = *v;
            c.pos += dir * reach(y);
            c.color = v.color.gamma_multiply(share(y).1);
            mesh.vertices.push(c);
        }
        mesh.indices.extend(tris.iter().map(|&i| first + (i - glyphs.start as u32)));
    }
}

/// `a` to `b` by `t`, every part of the vertex (place, texture, colour).
pub(super) fn vertex_between(a: &egui::epaint::Vertex, b: &egui::epaint::Vertex, t: f32) -> egui::epaint::Vertex {
    let c = |x: u8, y: u8| (f32::from(x) + (f32::from(y) - f32::from(x)) * t).round().clamp(0.0, 255.0) as u8;
    let (ca, cb) = (a.color, b.color);
    egui::epaint::Vertex {
        pos: a.pos + (b.pos - a.pos) * t,
        uv: a.uv + (b.uv - a.uv) * t,
        color: Color32::from_rgba_premultiplied(c(ca.r(), cb.r()), c(ca.g(), cb.g()), c(ca.b(), cb.b()), c(ca.a(), cb.a())),
    }
}

/// `mesh` (its own coordinates) cut to the heights `lo..=hi`: every
/// triangle clipped against both lines, with new vertices where it crosses
/// one, so the edge of the view has a vertex wherever a glyph crosses it;
/// what lies wholly outside is dropped.
pub(super) fn cut_at_edges(mesh: &mut egui::epaint::Mesh, lo: f32, hi: f32) {
    let old = std::mem::take(&mut mesh.vertices);
    let indices = std::mem::take(&mut mesh.indices);
    // Stack-buffered Sutherland-Hodgman clip against a single horizontal line
    // (clipping a triangle against 2 parallel lines yields at most 5 vertices).
    fn clip(poly: &[egui::epaint::Vertex], at: f32, keep_below: bool) -> ([egui::epaint::Vertex; 8], usize) {
        let inside = |y: f32| if keep_below { y <= at } else { y >= at };
        let mut out = [egui::epaint::Vertex::default(); 8];
        let mut len = 0usize;
        for (k, a) in poly.iter().enumerate() {
            let b = &poly[(k + 1) % poly.len()];
            let (ia, ib) = (inside(a.pos.y), inside(b.pos.y));
            if ia && len < out.len() {
                out[len] = *a;
                len += 1;
            }
            if ia != ib && len < out.len() {
                let t = (at - a.pos.y) / (b.pos.y - a.pos.y);
                let mut v = vertex_between(a, b, t);
                v.pos.y = at;
                out[len] = v;
                len += 1;
            }
        }
        (out, len)
    }
    mesh.vertices.reserve(old.len());
    mesh.indices.reserve(indices.len());
    for t in indices.chunks_exact(3) {
        let tri = [old[t[0] as usize], old[t[1] as usize], old[t[2] as usize]];
        let ys = tri.map(|v| v.pos.y);
        if ys.iter().all(|&y| y < lo) || ys.iter().all(|&y| y > hi) {
            continue;
        }
        if ys.iter().all(|&y| (lo..=hi).contains(&y)) {
            let first = mesh.vertices.len() as u32;
            mesh.vertices.extend(tri);
            mesh.indices.extend([first, first + 1, first + 2]);
            continue;
        }
        let (buf1, n1) = clip(&tri, lo, false);
        if n1 < 3 {
            continue;
        }
        let (poly, n2) = clip(&buf1[..n1], hi, true);
        if n2 < 3 {
            continue;
        }
        let first = mesh.vertices.len() as u32;
        mesh.vertices.extend_from_slice(&poly[..n2]);
        for k in 1..n2 as u32 - 1 {
            mesh.indices.extend([first, first + k, first + k + 1]);
        }
    }
}

/// [`faded`] when `g` at `pos` reaches into one of `fade`'s bands; `None`
/// when it lies clear of them (or there is no fade) and is drawn as it is.
pub(super) fn through(g: &Galley, pos: egui::Pos2, color: Option<Color32>, fade: Option<Fade>) -> Option<Arc<Galley>> {
    through_with(g, pos, color, fade, Haze::NONE)
}

/// [`through`] with the line softened by `haze` too: a line with a haze
/// to draw goes through [`faded_with`] in the clear middle as well. The
/// haze needs the soft edges: with them off (`fade` `None`) the line is
/// drawn as it is.
pub(super) fn through_with(g: &Galley, pos: egui::Pos2, color: Option<Color32>, fade: Option<Fade>, haze: Haze) -> Option<Arc<Galley>> {
    let ink = g.mesh_bounds.translate(pos.to_vec2());
    fade.filter(|f| haze.on() || !f.clear(ink.top(), ink.bottom())).map(|f| faded_with(g, pos, color, f, haze))
}

/// `g` at `pos` in `color`, thinned towards the view's edges by `fade`.
pub(super) fn fade_galley(painter: &egui::Painter, pos: egui::Pos2, g: &Arc<Galley>, color: Color32, fade: Option<Fade>) {
    fade_galley_with(painter, pos, g, color, fade, Haze::NONE);
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct FadeCacheKey {
    color: Color32,
    haze_reach_q: u16,
    haze_spread_q: u16,
    /// `None` when completely clear of both fade bands (scroll-invariant!),
    /// `Some(...)` when touching a fade band (quantized to 0.25 physical px).
    band: Option<(i32, u32, u32, u32, u32, u32)>,
}

struct FadeCacheEntry {
    src: Arc<Galley>,
    key: FadeCacheKey,
    out: Arc<Galley>,
    used_pass: u64,
}

struct FadeCache {
    atlas_gen: u64,
    pass: u64,
    entries: Vec<FadeCacheEntry>,
}

impl Default for FadeCache {
    fn default() -> Self {
        Self {
            atlas_gen: 0,
            pass: u64::MAX,
            entries: Vec::new(),
        }
    }
}

const FADE_CACHE_MAX: usize = 40;

fn cached_faded(
    painter: &egui::Painter,
    pos: egui::Pos2,
    g: &Arc<Galley>,
    color: Color32,
    fade: Fade,
    haze: Haze,
    clear_middle: bool,
) -> Arc<Galley> {
    let ctx = painter.ctx();
    let pass = ctx.cumulative_pass_nr();
    let ppp = painter.pixels_per_point().max(0.5);
    let key = FadeCacheKey {
        color,
        haze_reach_q: (haze.reach * 50.0).round().clamp(0.0, f32::from(u16::MAX)) as u16,
        haze_spread_q: (haze.spread * 200.0).round().clamp(0.0, f32::from(u16::MAX)) as u16,
        band: (!clear_middle).then(|| {
            (
                (pos.y * ppp * 4.0).round() as i32,
                fade.top.to_bits(),
                fade.bottom.to_bits(),
                fade.band.to_bits(),
                fade.gamma.to_bits(),
                fade.blur.to_bits(),
            )
        }),
    };
    let cache_id = egui::Id::new("md3e-lyrics-fade-cache");
    let cache = ctx
        .data(|d| d.get_temp::<Arc<std::sync::Mutex<FadeCache>>>(cache_id))
        .unwrap_or_else(|| {
            ctx.data_mut(|d| {
                d.get_temp_mut_or_default::<Arc<std::sync::Mutex<FadeCache>>>(cache_id)
                    .clone()
            })
        });
    {
        let mut c = cache.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if c.pass != pass {
            c.pass = pass;
            let atlas_gen = ctx.fonts(|f| f.font_atlas_generation());
            if c.atlas_gen != atlas_gen {
                c.entries.clear();
                c.atlas_gen = atlas_gen;
            }
        }
        if let Some(entry) = c
            .entries
            .iter_mut()
            .find(|e| e.key == key && Arc::ptr_eq(&e.src, g))
        {
            entry.used_pass = pass;
            return Arc::clone(&entry.out);
        }
    }
    let out = faded_with(g, pos, Some(color), fade, haze);
    let mut c = cache.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    if c.entries.len() >= FADE_CACHE_MAX
        && let Some((oldest, _)) = c.entries.iter().enumerate().min_by_key(|(_, e)| e.used_pass)
    {
        c.entries.swap_remove(oldest);
    }
    c.entries.push(FadeCacheEntry {
        src: Arc::clone(g),
        key,
        out: Arc::clone(&out),
        used_pass: pass,
    });
    out
}

/// [`fade_galley`] with the whole line softened by `haze` (a line far
/// from the current one, [`Haze::far`]).
pub(super) fn fade_galley_with(painter: &egui::Painter, pos: egui::Pos2, g: &Arc<Galley>, color: Color32, fade: Option<Fade>, haze: Haze) {
    if color.a() == 0 {
        return;
    }
    let Some(f) = fade else {
        let (pos, g) = afloat(painter, pos, g);
        painter.galley_with_override_text_color(pos, g, color);
        return;
    };
    let ink = g.mesh_bounds.translate(pos.to_vec2());
    if !haze.on() && f.clear(ink.top(), ink.bottom()) {
        let (pos, g) = afloat(painter, pos, g);
        painter.galley_with_override_text_color(pos, g, color);
        return;
    }
    let clear_middle = f.clear(ink.top() - haze.reach, ink.bottom() + haze.reach);
    let faded = cached_faded(painter, pos, g, color, f, haze, clear_middle);
    let (pos, draw_g) = afloat(painter, pos, &faded);
    painter.galley(pos, draw_g, color);
}

/// `g` to be drawn at `pos` exactly, between whole pixels too: the renderer
/// puts a text's origin on whole pixels, so a line that moves steps from one
/// to the next (seen as a shake while it slows to its place, or during
/// center-aligned / duet focus growth). Returns the origin on whole pixels
/// and the galley with its rows moved by the fractional remainder; what rests
/// on whole pixels is drawn as it is, as sharp as ever.
pub(super) fn afloat(painter: &egui::Painter, pos: egui::Pos2, g: &Arc<Galley>) -> (egui::Pos2, Arc<Galley>) {
    let ppp = painter.pixels_per_point();
    let whole = pos2((pos.x * ppp).round() / ppp, (pos.y * ppp).round() / ppp);
    let rest = pos - whole;
    if !rest.x.is_finite() || !rest.y.is_finite() || (rest.x * ppp).abs().max((rest.y * ppp).abs()) < 0.02 {
        return (whole, g.clone());
    }
    let mut out = (**g).clone();
    for placed in &mut out.rows {
        placed.pos += rest;
    }
    out.mesh_bounds = out.mesh_bounds.translate(rest);
    (whole, Arc::new(out))
}
