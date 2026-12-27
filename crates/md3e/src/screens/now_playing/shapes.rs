//! Cover shape geometry: the shape a [`CoverShape`] stands for, the random
//! pick, the morph caches, the outline the ring is built around, and the
//! turn it takes as it morphs.

use std::collections::HashMap;
use std::f32::consts::TAU;
use std::hash::{Hash, Hasher};
use std::sync::{Mutex, OnceLock};

use egui::{Color32, Mesh, Pos2, Rect, Shape, Ui, pos2, vec2};
use nikgob_shapes::{Cubic, MaterialShape, Morph, Point, RoundedPolygon, paint as shape_paint};
use nikgob_view::{Command, CoverShape, TrackRow};

use crate::{
    Icon, Theme,
    components::anim,
    screens::stage::Stage,
};

/// The shape a [`CoverShape`] stands for; `None` keeps the square cover.
pub(crate) fn material(shape: CoverShape) -> Option<MaterialShape> {
    Some(match shape {
        CoverShape::Original | CoverShape::Random => return None,
        CoverShape::Cookie12 => MaterialShape::Cookie12Sided,
        CoverShape::Cookie9 => MaterialShape::Cookie9Sided,
        CoverShape::Cookie7 => MaterialShape::Cookie7Sided,
        CoverShape::Cookie6 => MaterialShape::Cookie6Sided,
        CoverShape::Cookie4 => MaterialShape::Cookie4Sided,
        CoverShape::Sunny => MaterialShape::Sunny,
        CoverShape::VerySunny => MaterialShape::VerySunny,
        CoverShape::Flower => MaterialShape::Flower,
        CoverShape::Clover4 => MaterialShape::Clover4Leaf,
        CoverShape::Clover8 => MaterialShape::Clover8Leaf,
        CoverShape::SoftBurst => MaterialShape::SoftBurst,
        CoverShape::SoftBoom => MaterialShape::SoftBoom,
        CoverShape::Puffy => MaterialShape::Puffy,
        CoverShape::PuffyDiamond => MaterialShape::PuffyDiamond,
        CoverShape::Circle => MaterialShape::Circle,
        CoverShape::Pentagon => MaterialShape::Pentagon,
        CoverShape::Gem => MaterialShape::Gem,
        CoverShape::Heart => MaterialShape::Heart,
    })
}

/// The shapes the random mode picks from: the user's range, or every
/// shape when it is empty.
pub(crate) fn random_pool(chosen: &[CoverShape]) -> Vec<CoverShape> {
    let pool: Vec<CoverShape> = CoverShape::shapes().iter().copied().filter(|c| chosen.contains(c)).collect();
    if pool.is_empty() { CoverShape::shapes().to_vec() } else { pool }
}

fn random_id() -> egui::Id {
    egui::Id::new("np-random-shape")
}

/// The random mode draws another shape on the next frame (the double
/// click gesture).
pub(crate) fn reroll_shape(ctx: &egui::Context) {
    ctx.data_mut(|d| d.insert_temp(random_id().with("reroll"), true));
}

/// The outline for `track` under the user's choice: a fixed shape, none,
/// or a random one from `range` drawn whenever another track starts
/// (nothing is remembered per track, and never the same shape twice in a
/// row).
pub fn cover_shape(
    ctx: &egui::Context,
    choice: CoverShape,
    range: &[CoverShape],
    track: Option<&TrackRow>,
) -> Option<MaterialShape> {
    cover_shape_in(ctx, random_id(), choice, range, track)
}

/// [`cover_shape`] with the random pick kept under `id` (the settings'
/// stage keeps its own, [`Stage::id`]).
pub(super) fn cover_shape_in(
    ctx: &egui::Context,
    id: egui::Id,
    choice: CoverShape,
    range: &[CoverShape],
    track: Option<&TrackRow>,
) -> Option<MaterialShape> {
    if choice != CoverShape::Random {
        return material(choice);
    }
    let key = track.map(|t| t.id);
    let reroll = ctx.data_mut(|d| d.remove_temp::<bool>(id.with("reroll"))).unwrap_or(false);
    let (seen, last): (Option<nikgob_view::TrackId>, Option<CoverShape>) =
        ctx.data(|d| d.get_temp(id)).unwrap_or((None, None));
    let in_pool = |c: CoverShape| {
        CoverShape::shapes().contains(&c)
            && (range.contains(&c) || !CoverShape::shapes().iter().any(|s| range.contains(s)))
    };
    let pick = match last {
        Some(last) if seen == key && !reroll && in_pool(last) => last,
        _ => {
            let pool = random_pool(range);
            let mut h = std::collections::hash_map::DefaultHasher::new();
            std::time::SystemTime::now().hash(&mut h);
            key.hash(&mut h);
            let mut next = (h.finish() % pool.len() as u64) as usize;
            if pool.len() > 1 && Some(pool[next]) == last {
                next = (next + 1) % pool.len();
            }
            let pick = pool[next];
            ctx.data_mut(|d| d.insert_temp(id, (key, Some(pick))));
            pick
        }
    };
    material(pick)
}

/// The playing outline of `shape`, centred (see [`centred`]), built once
/// per shape.
pub(crate) fn shape_cubics(shape: MaterialShape) -> &'static [Cubic] {
    shape_paint::centred_cubics(shape)
}

/// `from` → `to`, both playing outlines, built once per pair.
pub(crate) fn pair_morph(from: MaterialShape, to: MaterialShape) -> &'static Morph {
    static CACHE: OnceLock<Mutex<HashMap<(MaterialShape, MaterialShape), &'static Morph>>> = OnceLock::new();
    let mut cache = CACHE
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    cache.entry((from, to)).or_insert_with(|| {
        Box::leak(Box::new(Morph::new(
            shape_paint::centred_polygon(from),
            shape_paint::centred_polygon(to),
        )))
    })
}

/// `shape` (playing) ↔ rounded square with radius 48/480 (paused), built
/// once per shape.
pub(super) fn cover_morph(shape: MaterialShape) -> &'static Morph {
    static CACHE: OnceLock<Mutex<HashMap<MaterialShape, &'static Morph>>> = OnceLock::new();
    let mut cache = CACHE
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    cache.entry(shape).or_insert_with(|| {
        Box::leak(Box::new(Morph::new(
            shape_paint::cover_square_polygon(),
            shape_paint::centred_polygon(shape),
        )))
    })
}

/// The most [`optical_boost`] grows a shape over the paused square.
pub(super) const OPTICAL_MAX: f32 = 1.06;

/// How much bigger the playing `shape` is drawn than the paused square so
/// the two look as big: `(square's area / shape's area)^0.25`, halfway (in
/// log) between the same box and the same area, at most [`OPTICAL_MAX`].
/// Built once per shape.
pub(super) fn optical_boost(shape: MaterialShape) -> f32 {
    static CACHE: OnceLock<Mutex<HashMap<MaterialShape, f32>>> = OnceLock::new();
    let mut cache = CACHE
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    *cache.entry(shape).or_insert_with(|| {
        let square = area(&cover_morph(shape).as_cubics(0.0));
        let own = area(shape_cubics(shape));
        if own <= 1e-6 || square <= 1e-6 {
            return 1.0;
        }
        (square / own).powf(0.25).clamp(1.0, OPTICAL_MAX)
    })
}

/// The area inside a closed outline (shoelace over its flattened curves).
fn area(cubics: &[Cubic]) -> f32 {
    let pts: Vec<Point> = cubics
        .iter()
        .flat_map(|c| (0..16).map(move |k| c.point_on_curve(k as f32 / 16.0)))
        .collect();
    if pts.len() < 3 {
        return 0.0;
    }
    let twice: f32 = pts.iter().enumerate().map(|(i, a)| {
        let b = pts[(i + 1) % pts.len()];
        a.x * b.y - b.x * a.y
    }).sum();
    (twice * 0.5).abs()
}

/// `polygon` moved so its centre of area sits at the middle of the unit
/// square, and scaled to fit the circle there. Shapes come normalised by
/// their bounds, which puts a pentagon or a heart off centre: it would sit
/// lopsided in the ring and wobble as it turns.
#[allow(dead_code)]
pub(crate) fn centred(polygon: &RoundedPolygon) -> RoundedPolygon {
    shape_paint::centre_polygon(polygon)
}

enum OutlineKind {
    /// Settled playing outline of a centred [`MaterialShape`] — renders via the
    /// pre-triangulated shape cache and precomputed unit radii without allocating.
    Steady(MaterialShape),
    /// Settled paused rounded square — renders via the pre-triangulated cover
    /// square cache and precomputed unit radii without ear-clipping per frame.
    Square,
    /// In-flight morph outline.
    Dynamic(Vec<Cubic>),
}

/// The cover's outline this frame: the morph towards `shape` at
/// `progress` (`None`: the square cover) placed in `rect`, turned by
/// `rotation`. The ring is built around it, so dots and bars follow the
/// shape as it turns and swells.
pub struct Outline {
    kind: OutlineKind,
    pub(super) rect: Rect,
    rotation: f32,
}

/// Bins of [`Outline::radii`]: one per degree.
pub(super) const BINS: usize = 360;
/// Oversampling for [`shape_unit_radii`] (`0.25°` spacing so 16-lobe shapes
/// like `SoftBoom` rotate by `22.5°` with zero peak clipping).
const UNIT_OVERSAMPLE: usize = 4;
const UNIT_BINS: usize = BINS * UNIT_OVERSAMPLE;

fn compute_radii<const N: usize>(cubics: &[Cubic], rect: Rect, rotation: f32, tolerance: f32) -> [f32; N] {
    let c = rect.center();
    let path = shape_paint::shape_path(cubics, rect, rotation, tolerance);
    let mut out = [0.0f32; N];
    let step = TAU / N as f32;
    let polar = |v: egui::Vec2| v.x.atan2(-v.y).rem_euclid(TAU);
    let cross = |a: egui::Vec2, b: egui::Vec2| a.x * b.y - a.y * b.x;
    for (k, a) in path.iter().enumerate() {
        let (a, b) = (*a - c, path[(k + 1) % path.len()] - c);
        let (ta, tb) = (polar(a), polar(b));
        let span = (tb - ta + std::f32::consts::PI).rem_euclid(TAU) - std::f32::consts::PI;
        let (from, len) = if span >= 0.0 { (ta, span) } else { (tb, -span) };
        let first = (from / step).ceil() as i64;
        let last = ((from + len) / step).floor() as i64;
        let e = b - a;
        for bin in first..=last {
            let th = bin as f32 * step;
            let d = vec2(th.sin(), -th.cos());
            let den = cross(d, e);
            if den.abs() < 1e-6 {
                continue;
            }
            let t = cross(a, e) / den;
            let i = bin.rem_euclid(N as i64) as usize;
            out[i] = out[i].max(t);
        }
    }
    // Bins a segment skipped (path points exactly on a bin edge).
    let fallback = rect.width() * 0.5;
    for i in 0..N {
        if out[i] <= 0.0 {
            out[i] = [out[(i + N - 1) % N], out[(i + 1) % N]]
                .into_iter()
                .fold(0.0, f32::max)
                .max(if out.iter().all(|r| *r <= 0.0) { fallback } else { 0.0 });
        }
    }
    out
}

/// Precomputed high-resolution polar radii for a centred [`MaterialShape`]
/// normalised to a `1 × 1` square at rotation `0`.
fn shape_unit_radii(shape: MaterialShape) -> &'static [f32; UNIT_BINS] {
    static CACHE: [OnceLock<[f32; UNIT_BINS]>; MaterialShape::ALL.len()] =
        [const { OnceLock::new() }; MaterialShape::ALL.len()];
    CACHE[shape.index()].get_or_init(|| {
        const REF_SIZE: f32 = 1000.0;
        let ref_rect = Rect::from_min_size(pos2(0.0, 0.0), vec2(REF_SIZE, REF_SIZE));
        let mut r = compute_radii::<UNIT_BINS>(shape_cubics(shape), ref_rect, 0.0, 0.25);
        for v in &mut r {
            *v /= REF_SIZE;
        }
        r
    })
}

/// Precomputed high-resolution polar radii for the paused rounded square
/// normalised to a `1 × 1` square at rotation `0`.
fn square_unit_radii() -> &'static [f32; UNIT_BINS] {
    static CACHE: OnceLock<[f32; UNIT_BINS]> = OnceLock::new();
    CACHE.get_or_init(|| {
        const REF_SIZE: f32 = 1000.0;
        let ref_rect = Rect::from_min_size(pos2(0.0, 0.0), vec2(REF_SIZE, REF_SIZE));
        let mut r = compute_radii::<UNIT_BINS>(shape_paint::cover_square_cubics(), ref_rect, 0.0, 0.25);
        for v in &mut r {
            *v /= REF_SIZE;
        }
        r
    })
}

impl Outline {
    pub fn new(shape: Option<MaterialShape>, progress: f32, rect: Rect, rotation: f32) -> Self {
        match shape {
            Some(shape) => {
                let progress = progress.clamp(0.0, 1.0);
                let kind = if progress >= SHAPED {
                    OutlineKind::Steady(shape)
                } else if progress <= 1.0 - SHAPED {
                    OutlineKind::Square
                } else {
                    OutlineKind::Dynamic(cover_morph(shape).as_cubics(progress))
                };
                Self { kind, rect, rotation }
            }
            // The square cover never turns.
            None => Self {
                kind: OutlineKind::Square,
                rect,
                rotation: 0.0,
            },
        }
    }

    /// The playing outline turning from `from` into `to` (`t` 0 → 1, may
    /// overshoot a little) in `rect`, turned by `rotation`.
    pub fn swap(from: MaterialShape, to: MaterialShape, t: f32, rect: Rect, rotation: f32) -> Self {
        let kind = if from == to {
            OutlineKind::Steady(to)
        } else {
            OutlineKind::Dynamic(pair_morph(from, to).as_cubics(t.clamp(0.0, 1.1)))
        };
        Self { kind, rect, rotation }
    }

    /// True when this outline is a settled centred [`MaterialShape`] inside a
    /// square rect (inscribed in the circle of radius `rect.width() * 0.5`).
    pub(super) fn is_steady_shape(&self) -> bool {
        matches!(self.kind, OutlineKind::Steady(_))
            && (self.rect.width() - self.rect.height()).abs() <= 1e-3
    }

    fn cubics(&self) -> &[Cubic] {
        match &self.kind {
            OutlineKind::Steady(shape) => shape_cubics(*shape),
            OutlineKind::Square => shape_paint::cover_square_cubics(),
            OutlineKind::Dynamic(cubics) => cubics,
        }
    }

    fn unit_radii(&self) -> Option<&'static [f32; UNIT_BINS]> {
        if (self.rect.width() - self.rect.height()).abs() > 1e-3 {
            return None;
        }
        match self.kind {
            OutlineKind::Steady(shape) => Some(shape_unit_radii(shape)),
            OutlineKind::Square => Some(square_unit_radii()),
            OutlineKind::Dynamic(_) => None,
        }
    }

    /// Stack-allocated [`Self::radii`] without heap allocation in hot render paths.
    pub(crate) fn radii_array(&self) -> [f32; BINS] {
        if let Some(unit) = self.unit_radii() {
            let scale = self.rect.width();
            let shift = (-self.rotation * (UNIT_BINS as f32 / TAU)).rem_euclid(UNIT_BINS as f32);
            let base = (shift.floor() as usize) % UNIT_BINS;
            let frac = shift - shift.floor();
            return std::array::from_fn(|i| {
                let i0 = (i * UNIT_OVERSAMPLE + base) % UNIT_BINS;
                let i1 = (i0 + 1) % UNIT_BINS;
                (unit[i0] + (unit[i1] - unit[i0]) * frac) * scale
            });
        }
        compute_radii::<BINS>(self.cubics(), self.rect, self.rotation, 0.5)
    }

    /// Distance from the centre to the outline for [`BINS`] directions,
    /// clockwise from the top. The shapes are star-shaped around their
    /// centre, so each direction meets the outline once; each segment of
    /// the flattened path fills the bins its two ends span.
    #[allow(dead_code)]
    pub(crate) fn radii(&self) -> Vec<f32> {
        self.radii_array().to_vec()
    }

    /// Whether `p` falls inside the outline itself (not just its square).
    pub fn contains(&self, p: Pos2) -> bool {
        if !self.rect.expand(self.rect.width() * 0.1).contains(p) {
            return false;
        }
        if let Some(unit) = self.unit_radii() {
            let v = p - self.rect.center();
            let d2 = v.length_sq();
            if d2 <= 1e-6 {
                return self.rect.width() > 0.0;
            }
            let th = v.x.atan2(-v.y);
            let bin_f = ((th - self.rotation) * (UNIT_BINS as f32 / TAU)).rem_euclid(UNIT_BINS as f32);
            let i0 = (bin_f.floor() as usize) % UNIT_BINS;
            let i1 = (i0 + 1) % UNIT_BINS;
            let frac = bin_f - bin_f.floor();
            let r = (unit[i0] + (unit[i1] - unit[i0]) * frac) * self.rect.width();
            return d2 <= r * r;
        }
        let path = shape_paint::shape_path(self.cubics(), self.rect, self.rotation, 0.5);
        let mut inside = false;
        for (k, a) in path.iter().enumerate() {
            let b = path[(k + 1) % path.len()];
            if (a.y > p.y) != (b.y > p.y) && p.x < a.x + (p.y - a.y) * (b.x - a.x) / (b.y - a.y) {
                inside = !inside;
            }
        }
        inside
    }

    /// The cover texture cropped to the outline. The picture itself never
    /// turns, only its outline.
    pub fn paint(&self, ui: &Ui, uri: Option<&str>) {
        self.paint_at(ui, uri, 1.0);
    }

    /// [`Self::paint`] for a cover that changes with the track: the old one
    /// flows into the new one ([`crate::covers::swap`]) under `id`.
    pub fn paint_swap(&self, ui: &Ui, id: egui::Id, uri: Option<&str>) {
        let swap = crate::covers::swap(ui.ctx(), id, uri, self.rect.size());
        match swap.under {
            Some(under) => {
                self.paint_at(ui, Some(&under), 1.0);
                self.paint_at(ui, uri, swap.k);
            }
            None => self.paint_at(ui, uri, 1.0),
        }
    }

    fn paint_at(&self, ui: &Ui, uri: Option<&str>, alpha: f32) {
        if alpha <= 0.0 {
            return;
        }
        let s = Theme::get(ui.ctx()).scheme;
        let rect = self.rect;
        let (texture, uv) = match uri.and_then(|u| crate::covers::texture(ui.ctx(), u, rect.size(), 1.0)) {
            Some(t) => {
                let (tw, th) = (t.size.x.max(1.0), t.size.y.max(1.0));
                let target = rect.width() / rect.height().max(1.0);
                let aspect = tw / th;
                let uv = if aspect > target {
                    let f = target / aspect;
                    Rect::from_min_max(pos2((1.0 - f) * 0.5, 0.0), pos2((1.0 + f) * 0.5, 1.0))
                } else {
                    let f = aspect / target;
                    Rect::from_min_max(pos2(0.0, (1.0 - f) * 0.5), pos2(1.0, (1.0 + f) * 0.5))
                };
                (Some(t.id), uv)
            }
            None => (None, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0))),
        };
        let ppp = crate::screens::stage::ppp(ui.ctx()).max(0.01);
        let opts = shape_paint::FillOptions::for_ppp(ppp);
        // In-flight cover morphs tolerate 0.5 px curve flattening while moving,
        // keeping crisp 0.2 px cached outlines once settled.
        let dyn_opts = shape_paint::FillOptions {
            tolerance: (0.5 / ppp).max(opts.tolerance),
            feather: opts.feather,
        };
        let tint = Color32::WHITE.gamma_multiply(alpha);
        let fill = s.secondary_container.gamma_multiply(alpha);
        let mesh: Mesh = match (&self.kind, texture) {
            (OutlineKind::Steady(shape), Some(tex)) => shape_paint::texture_material_mesh_centred(
                *shape,
                rect,
                self.rotation,
                tex,
                uv,
                tint,
                &opts,
            ),
            (OutlineKind::Steady(shape), None) => shape_paint::fill_material_mesh_centred(
                *shape,
                rect,
                self.rotation,
                fill,
                &opts,
            ),
            (OutlineKind::Square, Some(tex)) => shape_paint::texture_cover_square_mesh(
                rect,
                self.rotation,
                tex,
                uv,
                tint,
                &opts,
            ),
            (OutlineKind::Square, None) => shape_paint::fill_cover_square_mesh(
                rect,
                self.rotation,
                fill,
                &opts,
            ),
            (OutlineKind::Dynamic(cubics), Some(tex)) => shape_paint::texture_mesh(
                cubics,
                rect,
                self.rotation,
                tex,
                uv,
                tint,
                &dyn_opts,
            ),
            (OutlineKind::Dynamic(cubics), None) => {
                shape_paint::fill_mesh(cubics, rect, self.rotation, fill, &dyn_opts)
            }
        };
        if !mesh.is_empty() {
            ui.painter().add(Shape::mesh(mesh));
        }
        if texture.is_none() {
            let icon = rect.width() * 0.3;
            Icon::MusicNote
                .widget(false, s.on_secondary_container.gamma_multiply(alpha), icon)
                .paint_at(ui, Rect::from_center_size(rect.center(), vec2(icon, icon)));
        }
    }
}

/// How many times the playing `shape` maps onto itself in one revolution
/// (its lobes), read off the definitions in `nikgob_shapes`: the cookies and
/// clovers are named by it, `repeat`ed custom shapes by their `reps`,
/// the lopsided ones (pentagon, gem, heart) have none. `None`, the square
/// cover, never turns.
pub(super) fn symmetry(shape: Option<MaterialShape>) -> u32 {
    match shape {
        None => 1,
        Some(shape) => match shape {
            MaterialShape::Cookie12Sided => 12,
            MaterialShape::Cookie9Sided => 9,
            MaterialShape::Cookie7Sided => 7,
            MaterialShape::Cookie6Sided => 6,
            MaterialShape::Cookie4Sided | MaterialShape::Clover4Leaf | MaterialShape::PuffyDiamond => 4,
            MaterialShape::Sunny | MaterialShape::VerySunny | MaterialShape::Flower | MaterialShape::Clover8Leaf => 8,
            MaterialShape::SoftBurst | MaterialShape::Circle => 10,
            MaterialShape::SoftBoom => 16,
            MaterialShape::Puffy => 2,
            _ => 1,
        },
    }
}

/// The morph counts as done (the shape reached) from here.
const SHAPED: f32 = 0.999;

/// Where a pause's morph starts from: the playing angle `angle` of a
/// shape of `n` lobes as a quarter turn (`base`, which the square looks
/// the same at) and the `twist` left over, the smallest over the shape's
/// lobes: the outline turns by `twist` alone while it becomes the square.
pub(super) fn square_pose(angle: f32, n: u32) -> (f32, f32) {
    let quarter = TAU / 4.0;
    let lobe = TAU / n.max(1) as f32;
    let mut best = (0.0, f32::MAX);
    for k in 0..n.max(1) {
        let pose = angle + k as f32 * lobe;
        let q = (pose / quarter).round();
        let twist = pose - q * quarter;
        if twist.abs() < best.1.abs() {
            best = ((q * quarter).rem_euclid(TAU), twist);
        }
    }
    best
}

/// The turn of the cover outline. The shape turns only once the morph has
/// reached it, its speed growing from nothing (`ramp`); through a morph
/// (a pause or a resume) it does not spin: a pause turns it the least it
/// must to land on the upright square ([`square_pose`]), and a resume
/// grows the shape straight out of the square, upright.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct CoverTurn {
    seen: bool,
    /// The turn's spin last frame.
    spin: f32,
    pub(super) angle: f32,
    /// The shape is reached and turns with the spin.
    shaped: bool,
    /// The morph's pose: `base + twist * morph`.
    base: f32,
    twist: f32,
}

impl CoverTurn {
    /// One frame: `spin` the turn's angle, `morph` the cover's morph (1:
    /// the shape, 0: the square), `toward` whether it heads to the shape,
    /// `ramp` (0..1) how much of the spin's step the shape takes, `n` the
    /// shape's lobes. The angle the outline is turned by.
    pub(super) fn step(&mut self, n: u32, spin: f32, morph: f32, toward: bool, ramp: f32) -> f32 {
        let step = if self.seen { (spin - self.spin + std::f32::consts::PI).rem_euclid(TAU) - std::f32::consts::PI } else { 0.0 };
        self.seen = true;
        self.spin = spin;
        let m = morph.clamp(0.0, 1.0);
        if self.shaped && !toward {
            // A pause, before the morph moves: whole lobes of the shape
            // look the same, so its pose is taken where the square is
            // nearest.
            self.shaped = false;
            (self.base, self.twist) = square_pose(self.angle, n);
        } else if !self.shaped && toward && m >= SHAPED {
            self.shaped = true;
            self.angle = self.base + self.twist;
        }
        if self.shaped {
            // A whole turn looks the same: kept small.
            self.angle = (self.angle + step * ramp.clamp(0.0, 1.0)).rem_euclid(TAU);
        } else {
            if m <= 1.0 - SHAPED {
                // The square: any quarter turn of it is the upright one,
                // and the next shape grows from it upright.
                (self.base, self.twist) = (0.0, 0.0);
            }
            self.angle = self.base + self.twist * m;
        }
        self.angle
    }
}

/// The angle the cover outline is turned by ([`CoverTurn`]); `toward`:
/// the morph heads to the shape.
pub(crate) fn cover_angle(ui: &Ui, id: egui::Id, shape: Option<MaterialShape>, spin: f32, morph: f32, toward: bool) -> f32 {
    let ctx = ui.ctx();
    let shaped = ctx.data(|d| d.get_temp::<CoverTurn>(id)).is_some_and(|t| t.shaped);
    // The spin comes in only once the shape is reached, gently.
    let ramp = anim::fraction(
        ctx,
        id.with("ramp"),
        if toward && (shaped || morph >= SHAPED) { 1.0 } else { 0.0 },
        Theme::get(ctx).motion.slow_effects,
    );
    let n = symmetry(shape);
    ctx.data_mut(|d| {
        let turn = d.get_temp_mut_or_default::<CoverTurn>(id);
        turn.step(n, spin, morph, toward, ramp)
    })
}

/// The cover outline turning into another shape (a new random shape, a
/// double click): `(from, to, t)` while it lasts. Only while the outline is
/// fully the playing shape (`live`): a change during a pause or its morph
/// just shows the new shape, and a pause drops a swap under way, so a
/// resume never jumps back to a half-way blend. Remembers the last shape
/// shown, so call it every frame.
pub(crate) fn shape_swap(
    ctx: &egui::Context,
    stage: &Stage,
    shape: Option<MaterialShape>,
    live: bool,
    reduced: bool,
) -> Option<(MaterialShape, MaterialShape, f32)> {
    const DURATION: f64 = 0.65;
    let id = stage.id("np-shape-swap");
    let now = anim::now(ctx);
    let (from, start) = ctx.data_mut(|d| {
        let st = d.get_temp_mut_or_insert_with(id, || (shape, None::<MaterialShape>, 0.0_f64));
        if st.0 != shape {
            st.1 = st.0;
            st.2 = now;
        }
        st.0 = shape;
        st.1 = st.1.filter(|_| live && !reduced);
        (st.1, st.2)
    });
    let (Some(from), Some(to)) = (from, shape) else { return None };
    let x = ((now - start) / DURATION) as f32;
    if reduced || x >= 1.0 {
        return None;
    }
    stage.repaint(ctx);
    // A springy settle: quick, with a small overshoot.
    let t = 1.0 - (-6.0 * x).exp() * (7.0 * x).cos();
    Some((from, to, t))
}

/// The double click gesture: another outline for the cover. The random
/// mode draws a new one; a fixed shape steps to the next one in the range.
pub(crate) fn change_shape(ctx: &egui::Context, prefs: &nikgob_view::Prefs, out: &mut Vec<Command>) {
    if prefs.cover_shape == CoverShape::Random {
        reroll_shape(ctx);
        return;
    }
    let pool = random_pool(&prefs.random_shapes);
    let next = match pool.iter().position(|c| *c == prefs.cover_shape) {
        Some(i) => pool[(i + 1) % pool.len()],
        None => pool[0],
    };
    if next != prefs.cover_shape {
        out.push(Command::SetPref(nikgob_view::PrefPatch::CoverShape(next)));
    }
}
