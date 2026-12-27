//! Ear-clipping triangulation for simple (possibly concave) polygons.

/// A 2D point in `f64`, used internally for robust predicates.
type P = [f64; 2];

#[inline]
fn cross(a: P, b: P, c: P) -> f64 {
    (b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0])
}

#[inline]
fn same(a: P, b: P) -> bool {
    let dx = a[0] - b[0];
    let dy = a[1] - b[1];
    dx * dx + dy * dy < 1e-18
}

/// Twice the signed area (positive for counter-clockwise in a y-up frame).
pub fn signed_area2(points: &[[f32; 2]]) -> f64 {
    let n = points.len();
    let mut s = 0.0f64;
    for i in 0..n {
        let a = points[i];
        let b = points[(i + 1) % n];
        s += f64::from(a[0]) * f64::from(b[1]) - f64::from(b[0]) * f64::from(a[1]);
    }
    s
}

/// Triangulates the simple polygon `points` (either winding), returning triangles as
/// index triples into `points`.
///
/// Consecutive duplicate points are skipped. If the input is not simple, the clipper falls
/// back to cutting the most convex vertex, so it always terminates with `n - 2` triangles
/// (but self-intersecting input may overlap).
pub fn triangulate(points: &[[f32; 2]]) -> Vec<[u32; 3]> {
    let pts: Vec<P> = points
        .iter()
        .map(|p| [f64::from(p[0]), f64::from(p[1])])
        .collect();

    // Drop consecutive duplicates (including closing duplicate).
    let mut idx: Vec<usize> = Vec::with_capacity(pts.len());
    for i in 0..pts.len() {
        if idx.last().is_none_or(|&l| !same(pts[l], pts[i])) {
            idx.push(i);
        }
    }
    while idx.len() > 1 && same(pts[idx[0]], pts[idx[idx.len() - 1]]) {
        idx.pop();
    }
    if idx.len() < 3 {
        return Vec::new();
    }

    // Make counter-clockwise (positive area) for the convexity test.
    let area: f64 = (0..idx.len())
        .map(|i| {
            let a = pts[idx[i]];
            let b = pts[idx[(i + 1) % idx.len()]];
            a[0] * b[1] - b[0] * a[1]
        })
        .sum();
    if area < 0.0 {
        idx.reverse();
    }

    let m = idx.len();
    let mut prev: Vec<usize> = (0..m).map(|k| if k == 0 { m - 1 } else { k - 1 }).collect();
    let mut next: Vec<usize> = (0..m).map(|k| if k + 1 == m { 0 } else { k + 1 }).collect();
    let mut alive = vec![true; m];

    // Only reflex vertices can lie inside a candidate convex ear of a simple
    // polygon, cutting ear checks from O(N) to O(R) (typically 4-12 vertices).
    let mut reflex: Vec<usize> = (0..m)
        .filter(|&k| cross(pts[idx[prev[k]]], pts[idx[k]], pts[idx[next[k]]]) <= 1e-14)
        .collect();

    let mut tris: Vec<[u32; 3]> = Vec::with_capacity(m.saturating_sub(2));
    let mut cur = 0usize;
    let mut remaining = m;
    while remaining > 3 {
        let mut found = None;
        let mut node = cur;
        for _ in 0..remaining {
            if is_ear_linked(&pts, &idx, &prev, &next, &alive, &reflex, node) {
                found = Some(node);
                break;
            }
            node = next[node];
        }
        let k = found.unwrap_or_else(|| most_convex_linked(&pts, &idx, &prev, &next, cur, remaining));
        let p = prev[k];
        let n = next[k];
        tris.push([idx[p] as u32, idx[k] as u32, idx[n] as u32]);
        alive[k] = false;
        next[p] = n;
        prev[n] = p;
        remaining -= 1;
        cur = p;
        // Periodically prune dead/now-convex entries if reflex list is large.
        if reflex.len() > 24 && remaining % 16 == 0 {
            reflex.retain(|&r| {
                alive[r] && cross(pts[idx[prev[r]]], pts[idx[r]], pts[idx[next[r]]]) <= 1e-14
            });
        }
    }
    let p = prev[cur];
    let n = next[cur];
    tris.push([idx[p] as u32, idx[cur] as u32, idx[n] as u32]);
    tris
}

fn is_ear_linked(
    pts: &[P],
    idx: &[usize],
    prev: &[usize],
    next: &[usize],
    alive: &[bool],
    reflex: &[usize],
    k: usize,
) -> bool {
    let (p_node, n_node) = (prev[k], next[k]);
    let (ia, ib, ic) = (idx[p_node], idx[k], idx[n_node]);
    let (a, b, c) = (pts[ia], pts[ib], pts[ic]);
    if cross(a, b, c) <= 1e-14 {
        return false;
    }
    let min_x = a[0].min(b[0]).min(c[0]);
    let max_x = a[0].max(b[0]).max(c[0]);
    let min_y = a[1].min(b[1]).min(c[1]);
    let max_y = a[1].max(b[1]).max(c[1]);
    for &r in reflex {
        if !alive[r] || r == p_node || r == k || r == n_node {
            continue;
        }
        let j = idx[r];
        if j == ia || j == ib || j == ic {
            continue;
        }
        let p = pts[j];
        if p[0] < min_x || p[0] > max_x || p[1] < min_y || p[1] > max_y {
            continue;
        }
        if same(p, a) || same(p, b) || same(p, c) {
            continue;
        }
        if cross(a, b, p) >= 0.0 && cross(b, c, p) >= 0.0 && cross(c, a, p) >= 0.0 {
            return false;
        }
    }
    true
}

fn most_convex_linked(
    pts: &[P],
    idx: &[usize],
    prev: &[usize],
    next: &[usize],
    start: usize,
    remaining: usize,
) -> usize {
    let mut best = start;
    let mut best_cross = f64::NEG_INFINITY;
    let mut node = start;
    for _ in 0..remaining {
        let c = cross(pts[idx[prev[node]]], pts[idx[node]], pts[idx[next[node]]]);
        if c > best_cross {
            best_cross = c;
            best = node;
        }
        node = next[node];
    }
    best
}
