//! egui rendering helpers for [`Cubic`] outlines.
//!
//! Outlines are expected in the unit square (as produced by [`crate::MaterialShape::polygon`]
//! and [`crate::Morph::as_cubics`] of normalized polygons) and are scaled into a target
//! [`Rect`], optionally rotated around the rect center.
//!
//! egui's built-in filled paths only support convex polygons, so filling here is done with
//! an ear-clipped [`Mesh`] plus a one-pixel feathered edge for anti-aliasing.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

use egui::epaint::{Mesh, PathShape, Vertex, WHITE_UV};
use egui::{Color32, Painter, Pos2, Rect, Shape, Stroke, TextureId, Vec2, pos2, vec2};

use crate::MaterialShape;
use crate::corner_rounding::CornerRounding;
use crate::cubic::Cubic;
use crate::point::Point;
use crate::polygon::RoundedPolygon;
use crate::triangulate::triangulate;

/// Flattening tolerance used by the `fill_*` helpers, in physical pixels.
pub const DEFAULT_TOLERANCE_PX: f32 = 0.2;
/// Relaxed flattening tolerance on high-DPI mobile screens (`ppp >= 2.5`).
pub const MOBILE_TOLERANCE_PX: f32 = 0.5;

/// Tessellation settings, in egui points.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FillOptions {
    /// Maximum distance between the flattened outline and the true curve.
    pub tolerance: f32,
    /// Width of the anti-aliasing fringe (0 disables it). One physical pixel is ideal.
    pub feather: f32,
}

impl FillOptions {
    /// Options tuned for `pixels_per_point`: sub-pixel tolerance and a one-pixel feather.
    pub fn for_ppp(pixels_per_point: f32) -> Self {
        let ppp = pixels_per_point.max(0.01);
        let tol_px = if ppp >= 2.5 { MOBILE_TOLERANCE_PX } else { DEFAULT_TOLERANCE_PX };
        Self {
            tolerance: tol_px / ppp,
            feather: 1.0 / ppp,
        }
    }
}

impl Default for FillOptions {
    fn default() -> Self {
        Self::for_ppp(1.0)
    }
}

/// Maps a unit-square point into `rect`, then rotates around the rect center.
#[derive(Clone, Copy)]
struct Placement {
    min: Vec2,
    size: Vec2,
    center: Vec2,
    sin: f32,
    cos: f32,
}

impl Placement {
    fn new(rect: Rect, rotation: f32) -> Self {
        let (sin, cos) = rotation.sin_cos();
        Self {
            min: rect.min.to_vec2(),
            size: rect.size(),
            center: rect.center().to_vec2(),
            sin,
            cos,
        }
    }

    #[inline]
    fn apply(&self, p: Point) -> Pos2 {
        let x = self.min.x + p.x * self.size.x - self.center.x;
        let y = self.min.y + p.y * self.size.y - self.center.y;
        pos2(
            self.center.x + x * self.cos - y * self.sin,
            self.center.y + x * self.sin + y * self.cos,
        )
    }
}

/// Flattens a cubic Bezier (screen space) by adaptive subdivision, appending every point
/// after the start point to `out`.
fn flatten(p: [Pos2; 4], tolerance: f32, depth: u32, out: &mut Vec<Pos2>) {
    let chord = p[3] - p[0];
    let len = chord.length();
    let dist = |q: Pos2| {
        if len > 1e-9 {
            ((q - p[0]).x * chord.y - (q - p[0]).y * chord.x).abs() / len
        } else {
            (q - p[0]).length()
        }
    };
    // The curve deviates from its chord by at most 3/4 of the control points' distance.
    let flat = 0.75 * dist(p[1]).max(dist(p[2])) <= tolerance;
    if flat || depth >= 12 {
        out.push(p[3]);
        return;
    }
    let mid = |a: Pos2, b: Pos2| pos2((a.x + b.x) * 0.5, (a.y + b.y) * 0.5);
    let (p01, p12, p23) = (mid(p[0], p[1]), mid(p[1], p[2]), mid(p[2], p[3]));
    let (a, b) = (mid(p01, p12), mid(p12, p23));
    let m = mid(a, b);
    flatten([p[0], p01, a, m], tolerance, depth + 1, out);
    flatten([m, b, p23, p[3]], tolerance, depth + 1, out);
}

/// Flattens `cubics` into a closed polygon in screen space.
///
/// `rect` receives the unit square; `rotation` (radians, clockwise on screen) is applied
/// around the rect center; `tolerance` is the maximum deviation in points. The closing point
/// is not repeated.
pub fn shape_path(cubics: &[Cubic], rect: Rect, rotation: f32, tolerance: f32) -> Vec<Pos2> {
    let place = Placement::new(rect, rotation);
    let tolerance = tolerance.max(1e-3);
    let mut out = Vec::with_capacity(cubics.len() * 4);
    for (i, c) in cubics.iter().enumerate() {
        let p = [
            place.apply(c.anchor0()),
            place.apply(c.control0()),
            place.apply(c.control1()),
            place.apply(c.anchor1()),
        ];
        if i == 0 {
            out.push(p[0]);
        }
        flatten(p, tolerance, 0, &mut out);
    }
    if out.len() > 1 && out[0].distance(out[out.len() - 1]) < 1e-4 {
        out.pop();
    }
    out
}

/// A closed stroked outline as an egui [`Shape`].
pub fn outline_shape(
    cubics: &[Cubic],
    rect: Rect,
    rotation: f32,
    tolerance: f32,
    stroke: Stroke,
) -> Shape {
    Shape::Path(PathShape::closed_line(
        shape_path(cubics, rect, rotation, tolerance),
        stroke,
    ))
}

/// Strokes the outline.
pub fn stroke_shape(
    painter: &Painter,
    cubics: &[Cubic],
    rect: Rect,
    rotation: f32,
    stroke: Stroke,
) {
    let tol = FillOptions::for_ppp(painter.ctx().pixels_per_point()).tolerance;
    painter.add(outline_shape(cubics, rect, rotation, tol, stroke));
}

/// Where to sample a texture from.
#[derive(Clone, Copy)]
struct TexMap {
    rect: Rect,
    uv: Rect,
}

impl TexMap {
    fn uv_at(&self, p: Pos2) -> Pos2 {
        let size = self.rect.size();
        let fx = if size.x > 0.0 {
            (p.x - self.rect.min.x) / size.x
        } else {
            0.0
        };
        let fy = if size.y > 0.0 {
            (p.y - self.rect.min.y) / size.y
        } else {
            0.0
        };
        pos2(
            self.uv.min.x + fx * self.uv.width(),
            self.uv.min.y + fy * self.uv.height(),
        )
    }
}

/// Builds a (feathered) triangle mesh filling the closed polygon `path`.
///
/// Uses an O(N) verified centroid triangle fan for star-convex polygons (all
/// standard MD3E shapes and their morph intermediates), falling back to
/// reflex-accelerated ear-clipping for arbitrary concave outlines.
fn build_mesh(
    mut pts: Vec<Pos2>,
    color: Color32,
    texture: Option<(TextureId, TexMap)>,
    feather: f32,
) -> Mesh {
    let mut mesh = match texture {
        Some((id, _)) => Mesh::with_texture(id),
        None => Mesh::default(),
    };

    // Dedupe consecutive points in-place so edge normals are well defined.
    let mut write = 0usize;
    for read in 0..pts.len() {
        let p = pts[read];
        if write == 0 || pts[write - 1].distance_sq(p) > 1e-10 {
            pts[write] = p;
            write += 1;
        }
    }
    pts.truncate(write);
    while pts.len() > 1 && pts[0].distance_sq(pts[pts.len() - 1]) <= 1e-10 {
        pts.pop();
    }
    let n = pts.len();
    if n < 3 {
        return mesh;
    }

    // Signed double area and area-weighted centroid in one O(N) pass.
    let (mut area2, mut cx_acc, mut cy_acc) = (0.0_f64, 0.0_f64, 0.0_f64);
    for i in 0..n {
        let a = pts[i];
        let b = pts[(i + 1) % n];
        let (ax, ay, bx, by) = (f64::from(a.x), f64::from(a.y), f64::from(b.x), f64::from(b.y));
        let cr = ax * by - bx * ay;
        area2 += cr;
        cx_acc += (ax + bx) * cr;
        cy_acc += (ay + by) * cr;
    }
    let sign = if area2 >= 0.0 { 1.0_f64 } else { -1.0_f64 };
    let center = if area2.abs() > 1e-9 {
        let inv = 1.0 / (3.0 * area2);
        Some(pos2((cx_acc * inv) as f32, (cy_acc * inv) as f32))
    } else {
        None
    };

    let uv_of = |p: Pos2| texture.map_or(WHITE_UV, |(_, t)| t.uv_at(p));
    let push = |mesh: &mut Mesh, pos: Pos2, color: Color32| {
        mesh.vertices.push(Vertex {
            pos,
            uv: uv_of(pos),
            color,
        });
    };

    if feather <= 0.0 {
        mesh.reserve_vertices(n + 1);
        for &p in &pts {
            push(&mut mesh, p, color);
        }
    } else {
        let outward = if area2 >= 0.0 { 1.0_f32 } else { -1.0_f32 };
        let edge_normal = |a: Pos2, b: Pos2| {
            let d = b - a;
            let len = d.length();
            if len > 0.0 {
                vec2(d.y, -d.x) / len * outward
            } else {
                Vec2::ZERO
            }
        };
        let half = feather * 0.5;
        mesh.reserve_vertices(n * 2 + 1);
        let p0 = pts[0];
        let mut prev_n = edge_normal(pts[n - 1], p0);
        for i in 0..n {
            let curr = pts[i];
            let next = if i + 1 < n { pts[i + 1] } else { p0 };
            let next_n = edge_normal(curr, next);
            let m = prev_n + next_n;
            prev_n = next_n;
            // Miter offset: moves both adjacent edges by 1 unit (length clamped for spikes).
            let offset = m * (2.0 / m.length_sq().max(0.25));
            push(&mut mesh, curr - offset * half, color);
            // Reuse `pts[i]` in-place for the outer fringe to avoid allocating a second Vec.
            pts[i] = curr + offset * half;
        }
        for &p in &pts {
            push(&mut mesh, p, Color32::TRANSPARENT);
        }
    }

    // Verify strict star-convexity on the actual inner ring `mesh.vertices[0..n]`.
    let star_center = center.filter(|c| {
        if !c.x.is_finite() || !c.y.is_finite() {
            return false;
        }
        let (cx, cy) = (f64::from(c.x), f64::from(c.y));
        (0..n).all(|i| {
            let a = mesh.vertices[i].pos;
            let b = mesh.vertices[(i + 1) % n].pos;
            let cr = (f64::from(a.x) - cx) * (f64::from(b.y) - cy)
                - (f64::from(a.y) - cy) * (f64::from(b.x) - cx);
            sign * cr > 1e-6
        })
    });

    if let Some(c) = star_center {
        let center_idx = mesh.vertices.len() as u32;
        push(&mut mesh, c, color);
        mesh.reserve_triangles(n + if feather > 0.0 { n * 2 } else { 0 });
        let n_u32 = n as u32;
        for i in 0..n_u32 {
            let j = (i + 1) % n_u32;
            mesh.add_triangle(center_idx, i, j);
        }
    } else {
        let raw: Vec<[f32; 2]> = mesh.vertices[..n].iter().map(|v| [v.pos.x, v.pos.y]).collect();
        let tris = triangulate(&raw);
        mesh.reserve_triangles(tris.len() + if feather > 0.0 { n * 2 } else { 0 });
        for [a, b, c] in tris {
            mesh.add_triangle(a, b, c);
        }
    }

    if feather > 0.0 {
        let n_u32 = n as u32;
        for i in 0..n_u32 {
            let j = (i + 1) % n_u32;
            mesh.add_triangle(i, j, n_u32 + j);
            mesh.add_triangle(i, n_u32 + j, n_u32 + i);
        }
    }
    mesh
}

/// Pre-flattened, pre-triangulated static [`MaterialShape`] outline in `[0, 1]^2`.
struct CachedShape {
    unit_pts: Vec<[f32; 2]>,
    indices: Vec<u32>,
    outward: f32,
}

fn unit_tolerance_bucket(rect: Rect, screen_tolerance: f32) -> (i32, f32) {
    let scale = rect.width().max(rect.height()).max(1.0);
    let unit_tol = (screen_tolerance.max(1e-3) / scale).clamp(1e-4, 0.05);
    let bucket = ((unit_tol * 1.15).log2().floor() as i32).clamp(-13, -4);
    (bucket, 2.0_f32.powi(bucket))
}

fn flatten_unit(cubics: &[Cubic], tolerance: f32) -> Vec<Pos2> {
    let tolerance = tolerance.max(1e-5);
    let mut out = Vec::with_capacity(cubics.len() * 4);
    for (i, c) in cubics.iter().enumerate() {
        let a0 = c.anchor0();
        let c0 = c.control0();
        let c1 = c.control1();
        let a1 = c.anchor1();
        let p = [pos2(a0.x, a0.y), pos2(c0.x, c0.y), pos2(c1.x, c1.y), pos2(a1.x, a1.y)];
        if i == 0 {
            out.push(p[0]);
        }
        flatten(p, tolerance, 0, &mut out);
    }
    if out.len() > 1 && out[0].distance(out[out.len() - 1]) < 1e-6 {
        out.pop();
    }
    out
}

/// Moves `polygon` so its centre of area sits at `(0.5, 0.5)` and scales it
/// uniformly to fit the circle inscribed in `[0, 1]^2`.
pub fn centre_polygon(polygon: &RoundedPolygon) -> RoundedPolygon {
    let pts: Vec<Point> = polygon
        .cubics()
        .iter()
        .flat_map(|c| (0..16).map(move |k| c.point_on_curve(k as f32 / 16.0)))
        .collect();
    let (mut area, mut cx, mut cy) = (0.0f32, 0.0f32, 0.0f32);
    for (i, a) in pts.iter().enumerate() {
        let b = pts[(i + 1) % pts.len()];
        let cross = a.x * b.y - b.x * a.y;
        area += cross;
        cx += (a.x + b.x) * cross;
        cy += (a.y + b.y) * cross;
    }
    if area.abs() < 1e-6 {
        return polygon.clone();
    }
    let (cx, cy) = (cx / (3.0 * area), cy / (3.0 * area));
    let reach = pts
        .iter()
        .map(|p| ((p.x - cx).powi(2) + (p.y - cy).powi(2)).sqrt())
        .fold(0.0f32, f32::max)
        .max(1e-3);
    let k = 0.5 / reach;
    polygon.transformed(|x, y| (0.5 + (x - cx) * k, 0.5 + (y - cy) * k))
}

/// Static centred outline for `shape` (see [`centre_polygon`]), built once.
pub fn centred_polygon(shape: MaterialShape) -> &'static RoundedPolygon {
    static CACHE: [OnceLock<RoundedPolygon>; MaterialShape::ALL.len()] =
        [const { OnceLock::new() }; MaterialShape::ALL.len()];
    CACHE[shape.index()].get_or_init(|| centre_polygon(shape.polygon()))
}

/// Static centred cubics for `shape`.
pub fn centred_cubics(shape: MaterialShape) -> &'static [Cubic] {
    centred_polygon(shape).cubics()
}

/// Static normalized rounded unit square (corner radius 0.1) used for paused covers.
pub fn cover_square_polygon() -> &'static RoundedPolygon {
    static POLY: OnceLock<RoundedPolygon> = OnceLock::new();
    POLY.get_or_init(|| {
        RoundedPolygon::rectangle(
            1.0,
            1.0,
            CornerRounding::new(0.1, 0.0),
            None,
            Point::new(0.5, 0.5),
        )
        .expect("unit square")
        .normalized()
    })
}

/// Static cubics for [`cover_square_polygon`].
pub fn cover_square_cubics() -> &'static [Cubic] {
    cover_square_polygon().cubics()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum CacheKind {
    Material(MaterialShape, bool),
    CoverSquare,
}

fn cached_shape(kind: CacheKind, bucket: i32, unit_tol: f32) -> Arc<CachedShape> {
    static CACHE: OnceLock<Mutex<HashMap<(CacheKind, i32), Arc<CachedShape>>>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    if let Some(hit) = cache
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&(kind, bucket))
    {
        return Arc::clone(hit);
    }

    let cubics = match kind {
        CacheKind::Material(shape, true) => centred_cubics(shape),
        CacheKind::Material(shape, false) => shape.polygon().cubics(),
        CacheKind::CoverSquare => cover_square_cubics(),
    };
    let raw_path = flatten_unit(cubics, unit_tol);
    let mut pts: Vec<Pos2> = Vec::with_capacity(raw_path.len());
    for p in raw_path {
        if pts.last().is_none_or(|l| l.distance_sq(p) > 1e-12) {
            pts.push(p);
        }
    }
    while pts.len() > 1 && pts[0].distance_sq(pts[pts.len() - 1]) <= 1e-12 {
        pts.pop();
    }
    let unit_pts: Vec<[f32; 2]> = pts.iter().map(|p| [p.x, p.y]).collect();
    let tris = triangulate(&unit_pts);
    let mut indices = Vec::with_capacity(tris.len() * 3);
    for [a, b, c] in tris {
        indices.extend_from_slice(&[a, b, c]);
    }
    let n = unit_pts.len();
    let area: f32 = (0..n)
        .map(|i| {
            let (a, b) = (unit_pts[i], unit_pts[(i + 1) % n]);
            a[0] * b[1] - b[0] * a[1]
        })
        .sum();
    let entry = Arc::new(CachedShape {
        unit_pts,
        indices,
        outward: if area >= 0.0 { 1.0 } else { -1.0 },
    });

    let mut guard = cache.lock().unwrap_or_else(|e| e.into_inner());
    Arc::clone(guard.entry((kind, bucket)).or_insert(entry))
}

fn cached_material_shape(
    shape: MaterialShape,
    centred: bool,
    bucket: i32,
    unit_tol: f32,
) -> Arc<CachedShape> {
    cached_shape(CacheKind::Material(shape, centred), bucket, unit_tol)
}

/// Recognizes slices that borrow directly from a static [`MaterialShape::polygon`]
/// or [`centred_polygon`] so callers passing static cubics automatically hit the
/// triangulated mesh cache.
fn material_shape_of(cubics: &[Cubic]) -> Option<(MaterialShape, bool)> {
    if cubics.is_empty() {
        return None;
    }
    static TABLE: OnceLock<Vec<(&'static [Cubic], MaterialShape, bool)>> = OnceLock::new();
    let table = TABLE.get_or_init(|| {
        let mut entries = Vec::with_capacity(MaterialShape::ALL.len() * 2);
        for &s in &MaterialShape::ALL {
            entries.push((s.polygon().cubics(), s, false));
            entries.push((centred_cubics(s), s, true));
        }
        entries
    });
    table
        .iter()
        .find(|(slice, _, _)| {
            slice.len() == cubics.len() && std::ptr::eq(slice.as_ptr(), cubics.as_ptr())
        })
        .map(|&(_, s, centred)| (s, centred))
}

fn mesh_from_cached(
    cached: &CachedShape,
    rect: Rect,
    rotation: f32,
    color: Color32,
    texture: Option<(TextureId, Rect)>,
    feather: f32,
) -> Mesh {
    let mut mesh = match texture {
        Some((id, _)) => Mesh::with_texture(id),
        None => Mesh::default(),
    };
    let n = cached.unit_pts.len();
    if n < 3 || rect.width() <= 0.0 || rect.height() <= 0.0 {
        return mesh;
    }

    let place = Placement::new(rect, rotation);
    let mut pts = Vec::with_capacity(n);
    for &[ux, uy] in &cached.unit_pts {
        pts.push(place.apply(Point::new(ux, uy)));
    }
    let tex_map = texture.map(|(_, uv)| TexMap {
        rect: cover_bounds(rect, &pts),
        uv,
    });
    let uv_of = |p: Pos2| tex_map.map_or(WHITE_UV, |t| t.uv_at(p));
    let push = |mesh: &mut Mesh, pos: Pos2, color: Color32| {
        mesh.vertices.push(Vertex {
            pos,
            uv: uv_of(pos),
            color,
        });
    };

    if feather <= 0.0 {
        mesh.reserve_vertices(n);
        for &p in &pts {
            push(&mut mesh, p, color);
        }
    } else {
        let outward = cached.outward;
        let edge_normal = |a: Pos2, b: Pos2| {
            let d = b - a;
            let len = d.length();
            if len > 0.0 {
                vec2(d.y, -d.x) / len * outward
            } else {
                Vec2::ZERO
            }
        };
        let half = feather * 0.5;
        mesh.reserve_vertices(n * 2);
        let mut outer = Vec::with_capacity(n);
        let mut prev_n = edge_normal(pts[n - 1], pts[0]);
        for i in 0..n {
            let next_n = edge_normal(pts[i], pts[(i + 1) % n]);
            let m = prev_n + next_n;
            prev_n = next_n;
            let offset = m * (2.0 / m.length_sq().max(0.25));
            push(&mut mesh, pts[i] - offset * half, color);
            outer.push(pts[i] + offset * half);
        }
        for p in outer {
            push(&mut mesh, p, Color32::TRANSPARENT);
        }
    }

    mesh.indices
        .reserve(cached.indices.len() + if feather > 0.0 { n * 6 } else { 0 });
    mesh.indices.extend_from_slice(&cached.indices);
    if feather > 0.0 {
        let n = n as u32;
        for i in 0..n {
            let j = (i + 1) % n;
            mesh.add_triangle(i, j, n + j);
            mesh.add_triangle(i, n + j, n + i);
        }
    }
    mesh
}

/// Cached flat-color mesh for a static [`MaterialShape`] (O(N) transform, zero ear-clipping per frame).
pub fn fill_material_mesh(
    shape: MaterialShape,
    rect: Rect,
    rotation: f32,
    color: Color32,
    options: &FillOptions,
) -> Mesh {
    let (bucket, unit_tol) = unit_tolerance_bucket(rect, options.tolerance);
    let cached = cached_material_shape(shape, false, bucket, unit_tol);
    mesh_from_cached(&cached, rect, rotation, color, None, options.feather)
}

/// Cached flat-color mesh for a centred static [`MaterialShape`] (see [`centred_polygon`]).
pub fn fill_material_mesh_centred(
    shape: MaterialShape,
    rect: Rect,
    rotation: f32,
    color: Color32,
    options: &FillOptions,
) -> Mesh {
    let (bucket, unit_tol) = unit_tolerance_bucket(rect, options.tolerance);
    let cached = cached_material_shape(shape, true, bucket, unit_tol);
    mesh_from_cached(&cached, rect, rotation, color, None, options.feather)
}

/// Cached textured mesh for a static [`MaterialShape`] (O(N) transform, zero ear-clipping per frame).
pub fn texture_material_mesh(
    shape: MaterialShape,
    rect: Rect,
    rotation: f32,
    texture_id: TextureId,
    uv: Rect,
    tint: Color32,
    options: &FillOptions,
) -> Mesh {
    let (bucket, unit_tol) = unit_tolerance_bucket(rect, options.tolerance);
    let cached = cached_material_shape(shape, false, bucket, unit_tol);
    mesh_from_cached(&cached, rect, rotation, tint, Some((texture_id, uv)), options.feather)
}

/// Cached textured mesh for a centred static [`MaterialShape`] (see [`centred_polygon`]).
pub fn texture_material_mesh_centred(
    shape: MaterialShape,
    rect: Rect,
    rotation: f32,
    texture_id: TextureId,
    uv: Rect,
    tint: Color32,
    options: &FillOptions,
) -> Mesh {
    let (bucket, unit_tol) = unit_tolerance_bucket(rect, options.tolerance);
    let cached = cached_material_shape(shape, true, bucket, unit_tol);
    mesh_from_cached(&cached, rect, rotation, tint, Some((texture_id, uv)), options.feather)
}

/// Cached flat-color mesh for the paused rounded cover square (zero ear-clipping per frame).
pub fn fill_cover_square_mesh(
    rect: Rect,
    rotation: f32,
    color: Color32,
    options: &FillOptions,
) -> Mesh {
    let (bucket, unit_tol) = unit_tolerance_bucket(rect, options.tolerance);
    let cached = cached_shape(CacheKind::CoverSquare, bucket, unit_tol);
    mesh_from_cached(&cached, rect, rotation, color, None, options.feather)
}

/// Cached textured mesh for the paused rounded cover square (zero ear-clipping per frame).
pub fn texture_cover_square_mesh(
    rect: Rect,
    rotation: f32,
    texture_id: TextureId,
    uv: Rect,
    tint: Color32,
    options: &FillOptions,
) -> Mesh {
    let (bucket, unit_tol) = unit_tolerance_bucket(rect, options.tolerance);
    let cached = cached_shape(CacheKind::CoverSquare, bucket, unit_tol);
    mesh_from_cached(&cached, rect, rotation, tint, Some((texture_id, uv)), options.feather)
}

/// Fills a static [`MaterialShape`] using its cached triangulation.
pub fn fill_material_shape(
    painter: &Painter,
    shape: MaterialShape,
    rect: Rect,
    rotation: f32,
    color: Color32,
) {
    let opts = FillOptions::for_ppp(painter.ctx().pixels_per_point());
    let mesh = fill_material_mesh(shape, rect, rotation, color, &opts);
    if !mesh.is_empty() {
        painter.add(Shape::mesh(mesh));
    }
}

/// Fills a centred static [`MaterialShape`] using its cached triangulation.
pub fn fill_material_shape_centred(
    painter: &Painter,
    shape: MaterialShape,
    rect: Rect,
    rotation: f32,
    color: Color32,
) {
    let opts = FillOptions::for_ppp(painter.ctx().pixels_per_point());
    let mesh = fill_material_mesh_centred(shape, rect, rotation, color, &opts);
    if !mesh.is_empty() {
        painter.add(Shape::mesh(mesh));
    }
}

/// Clips a texture to a static [`MaterialShape`] using its cached triangulation.
pub fn clip_material_texture(
    painter: &Painter,
    shape: MaterialShape,
    rect: Rect,
    rotation: f32,
    texture_id: TextureId,
    uv: Rect,
    tint: Color32,
) {
    let opts = FillOptions::for_ppp(painter.ctx().pixels_per_point());
    let mesh = texture_material_mesh(shape, rect, rotation, texture_id, uv, tint, &opts);
    if !mesh.is_empty() {
        painter.add(Shape::mesh(mesh));
    }
}

/// Clips a texture to a centred static [`MaterialShape`] using its cached triangulation.
pub fn clip_material_texture_centred(
    painter: &Painter,
    shape: MaterialShape,
    rect: Rect,
    rotation: f32,
    texture_id: TextureId,
    uv: Rect,
    tint: Color32,
) {
    let opts = FillOptions::for_ppp(painter.ctx().pixels_per_point());
    let mesh = texture_material_mesh_centred(shape, rect, rotation, texture_id, uv, tint, &opts);
    if !mesh.is_empty() {
        painter.add(Shape::mesh(mesh));
    }
}

/// Mesh filling the outline with a flat `color`.
pub fn fill_mesh(
    cubics: &[Cubic],
    rect: Rect,
    rotation: f32,
    color: Color32,
    options: &FillOptions,
) -> Mesh {
    if let Some((shape, centred)) = material_shape_of(cubics) {
        return if centred {
            fill_material_mesh_centred(shape, rect, rotation, color, options)
        } else {
            fill_material_mesh(shape, rect, rotation, color, options)
        };
    }
    let path = shape_path(cubics, rect, rotation, options.tolerance);
    build_mesh(path, color, None, options.feather)
}

/// Mesh filling the outline with a texture. The texture is mapped onto `rect` axis-aligned
/// (it does not rotate with `rotation`): `uv` is the texture region shown across `rect`.
/// If a rotated or non-circular outline extends beyond `rect`, the texture mapping scales
/// symmetrically around `rect.center()` just enough to cover the outline so edge texels
/// never smear under clamp-to-edge sampling.
pub fn texture_mesh(
    cubics: &[Cubic],
    rect: Rect,
    rotation: f32,
    texture_id: TextureId,
    uv: Rect,
    tint: Color32,
    options: &FillOptions,
) -> Mesh {
    if let Some((shape, centred)) = material_shape_of(cubics) {
        return if centred {
            texture_material_mesh_centred(shape, rect, rotation, texture_id, uv, tint, options)
        } else {
            texture_material_mesh(shape, rect, rotation, texture_id, uv, tint, options)
        };
    }
    let path = shape_path(cubics, rect, rotation, options.tolerance);
    let tex_rect = cover_bounds(rect, &path);
    build_mesh(
        path,
        tint,
        Some((texture_id, TexMap { rect: tex_rect, uv })),
        options.feather,
    )
}

/// Returns `rect` scaled uniformly around its center by the smallest factor `>= 1.0`
/// needed to enclose every point of `path`, keeping the mapped image upright and
/// preventing UV coordinates outside `[0, 1]`.
fn cover_bounds(rect: Rect, path: &[Pos2]) -> Rect {
    let half_w = rect.width() * 0.5;
    let half_h = rect.height() * 0.5;
    if half_w <= 0.0 || half_h <= 0.0 || path.is_empty() {
        return rect;
    }
    let c = rect.center();
    let mut scale = 1.0_f32;
    for p in path {
        let sx = (p.x - c.x).abs() / half_w;
        let sy = (p.y - c.y).abs() / half_h;
        scale = scale.max(sx).max(sy);
    }
    if scale <= 1.0 + 1e-4 {
        rect
    } else {
        Rect::from_center_size(c, rect.size() * scale)
    }
}

/// Fills the (possibly concave) outline with `color`, anti-aliased.
pub fn fill_shape(painter: &Painter, cubics: &[Cubic], rect: Rect, rotation: f32, color: Color32) {
    fill_shape_with(
        painter,
        cubics,
        rect,
        rotation,
        color,
        &FillOptions::for_ppp(painter.ctx().pixels_per_point()),
    );
}

/// [`fill_shape`] with explicit tessellation options.
pub fn fill_shape_with(
    painter: &Painter,
    cubics: &[Cubic],
    rect: Rect,
    rotation: f32,
    color: Color32,
    options: &FillOptions,
) {
    let mesh = fill_mesh(cubics, rect, rotation, color, options);
    if !mesh.is_empty() {
        painter.add(Shape::mesh(mesh));
    }
}

/// Draws `texture_id` (region `uv`, usually `[0,0]..[1,1]`) cropped to the outline, e.g. to
/// shape an album cover. The image stays axis-aligned and stretched over `rect`; `tint`
/// multiplies the texture colors (use [`Color32::WHITE`] for none).
pub fn clip_texture(
    painter: &Painter,
    cubics: &[Cubic],
    rect: Rect,
    rotation: f32,
    texture_id: TextureId,
    uv: Rect,
    tint: Color32,
) {
    let mesh = texture_mesh(
        cubics,
        rect,
        rotation,
        texture_id,
        uv,
        tint,
        &FillOptions::for_ppp(painter.ctx().pixels_per_point()),
    );
    if !mesh.is_empty() {
        painter.add(Shape::mesh(mesh));
    }
}

#[cfg(test)]
mod uv_tests {
    use super::*;
    use crate::MaterialShape;

    #[test]
    fn rotated_square_texture_mesh_keeps_all_uvs_in_unit_bounds() {
        let cubics = MaterialShape::Square.polygon().cubics().to_vec();
        let rect = Rect::from_min_size(pos2(10.0, 20.0), egui::vec2(200.0, 200.0));
        let uv = Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));
        let mesh = texture_mesh(
            &cubics,
            rect,
            std::f32::consts::FRAC_PI_4,
            TextureId::default(),
            uv,
            Color32::WHITE,
            &FillOptions { tolerance: 0.5, feather: 0.0 },
        );
        assert!(!mesh.vertices.is_empty());
        for v in &mesh.vertices {
            assert!(
                v.uv.x >= -1e-4 && v.uv.x <= 1.0 + 1e-4 && v.uv.y >= -1e-4 && v.uv.y <= 1.0 + 1e-4,
                "vertex UV outside [0,1]: {:?}",
                v.uv
            );
        }
    }

    #[test]
    fn cached_material_mesh_matches_bounds_and_keeps_uvs_valid() {
        let rect = Rect::from_min_size(pos2(24.0, 40.0), egui::vec2(172.0, 172.0));
        let uv = Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));
        let opts = FillOptions::for_ppp(3.0);
        assert!((opts.tolerance - MOBILE_TOLERANCE_PX / 3.0).abs() < 1e-6);
        for shape in [MaterialShape::Square, MaterialShape::Circle, MaterialShape::Cookie9Sided, MaterialShape::Clover4Leaf] {
            let fill = fill_material_mesh(shape, rect, 0.35, Color32::WHITE, &opts);
            assert!(!fill.vertices.is_empty() && !fill.indices.is_empty());
            let tex = texture_material_mesh(shape, rect, 0.35, TextureId::default(), uv, Color32::WHITE, &opts);
            assert_eq!(fill.indices.len(), tex.indices.len());
            for v in &tex.vertices {
                assert!(
                    v.uv.x >= -1e-3 && v.uv.x <= 1.0 + 1e-3 && v.uv.y >= -1e-3 && v.uv.y <= 1.0 + 1e-3,
                    "{shape:?} vertex UV outside [0,1]: {:?}",
                    v.uv
                );
            }
            // Static slice automatically routes through the cached path too.
            let auto = fill_mesh(shape.polygon().cubics(), rect, 0.35, Color32::WHITE, &opts);
            assert_eq!(auto.indices, fill.indices);
            // Centred material shapes route through the centred cache directly and via slice lookup.
            let fill_c = fill_material_mesh_centred(shape, rect, 0.35, Color32::WHITE, &opts);
            let auto_c = fill_mesh(centred_cubics(shape), rect, 0.35, Color32::WHITE, &opts);
            assert_eq!(auto_c.indices, fill_c.indices);
            let tex_c = texture_material_mesh_centred(shape, rect, 0.35, TextureId::default(), uv, Color32::WHITE, &opts);
            assert_eq!(fill_c.indices.len(), tex_c.indices.len());
            for v in &tex_c.vertices {
                assert!(
                    v.uv.x >= -1e-3 && v.uv.x <= 1.0 + 1e-3 && v.uv.y >= -1e-3 && v.uv.y <= 1.0 + 1e-3,
                    "centred {shape:?} vertex UV outside [0,1]: {:?}",
                    v.uv
                );
            }
        }
    }

    #[test]
    fn dynamic_morphed_meshes_match_polygon_area_without_flipped_triangles() {
        use crate::Morph;
        use crate::triangulate::signed_area2;
        let rect = Rect::from_min_size(pos2(0.0, 0.0), egui::vec2(200.0, 200.0));
        let opts = FillOptions { tolerance: 0.2, feather: 0.0 };
        for (a, b) in [
            (MaterialShape::Cookie9Sided, MaterialShape::Sunny),
            (MaterialShape::Clover8Leaf, MaterialShape::Burst),
            (MaterialShape::Heart, MaterialShape::Ghostish),
            (MaterialShape::Arch, MaterialShape::SemiCircle),
        ] {
            let morph = Morph::new(a.polygon(), b.polygon());
            for progress in [0.25_f32, 0.5, 0.75] {
                let cubics = morph.as_cubics(progress);
                let path = shape_path(&cubics, rect, 0.3, opts.tolerance);
                let raw: Vec<[f32; 2]> = path.iter().map(|p| [p.x, p.y]).collect();
                let want = signed_area2(&raw).abs() / 2.0;
                let mesh = fill_mesh(&cubics, rect, 0.3, Color32::WHITE, &opts);
                assert!(mesh.is_valid(), "{a:?}->{b:?}@{progress}");
                let mut got = 0.0_f64;
                let mut signed = 0.0_f64;
                for t in mesh.indices.chunks_exact(3) {
                    let [va, vb, vc] = [t[0], t[1], t[2]].map(|i| mesh.vertices[i as usize].pos);
                    let cr = f64::from((vb.x - va.x) * (vc.y - va.y) - (vb.y - va.y) * (vc.x - va.x)) / 2.0;
                    got += cr.abs();
                    signed += cr;
                }
                assert!((got - want).abs() / want.max(1.0) < 1e-3, "{a:?}->{b:?}@{progress}: {got} vs {want}");
                assert!((signed.abs() - got).abs() / want.max(1.0) < 1e-3, "{a:?}->{b:?}@{progress}: flipped");
            }
        }
    }
}
