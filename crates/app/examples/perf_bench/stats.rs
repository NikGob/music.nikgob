//! What every suite reports, in one shape: distributions (p50/p95/p99/max),
//! hitch counts, allocations, and the Markdown and JSON written from them,
//! including the before/after comparison.

use std::fmt::Write as _;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::alloc::Snapshot;

/// A frame over this misses a 120 Hz vblank.
pub const HITCH_120HZ_MS: f64 = 1000.0 / 120.0;
/// A frame over this misses a 60 Hz vblank.
pub const HITCH_60HZ_MS: f64 = 1000.0 / 60.0;
/// A p95 worse than this many percent is called a regression.
pub const REGRESSION_PCT: f64 = 5.0;

/// What the run was asked for (the command line).
#[derive(Clone, Debug)]
pub struct Config {
    /// Frames drawn before measuring (UI scenarios).
    pub warmup: usize,
    /// Frames measured (UI scenarios).
    pub frames: usize,
    /// Window size in points.
    pub viewport: [f32; 2],
    pub pixels_per_point: f32,
    pub seed: u64,
    /// Only the benchmarks whose name contains this.
    pub filter: Option<String>,
    /// A copy of a real `library.sqlite` for the library suite.
    pub db: Option<PathBuf>,
    /// The larger synthetic library (25k tracks instead of 5k).
    pub large: bool,
    /// A second pass over each UI scenario with `nikgob_md3e::prof` on, for
    /// where the time goes (the measured pass runs without it).
    pub prof_scopes: bool,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            warmup: 30,
            frames: 240,
            viewport: [1280.0, 800.0],
            pixels_per_point: 1.0,
            seed: 0x4E49_4B47_4F42,
            filter: None,
            db: None,
            large: false,
            prof_scopes: false,
        }
    }
}

impl Config {
    /// Whether the benchmark `name` runs under the filter.
    pub fn wants(&self, name: &str) -> bool {
        self.filter.as_deref().is_none_or(|f| name.contains(f))
    }
}

/// The distribution of a measured value.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct DistStats {
    pub n: usize,
    pub min: f64,
    pub mean: f64,
    pub p50: f64,
    pub p95: f64,
    pub p99: f64,
    pub max: f64,
    pub stddev: f64,
}

impl DistStats {
    /// The distribution of `samples` (empty: all zero).
    pub fn of(samples: &[f64]) -> Self {
        let mut v: Vec<f64> = samples.iter().copied().filter(|x| x.is_finite()).collect();
        if v.is_empty() {
            return Self::default();
        }
        v.sort_by(f64::total_cmp);
        let n = v.len();
        let mean = v.iter().sum::<f64>() / n as f64;
        let var = v.iter().map(|x| (x - mean).powi(2)).sum::<f64>() / n as f64;
        Self {
            n,
            min: v[0],
            mean,
            p50: percentile(&v, 0.50),
            p95: percentile(&v, 0.95),
            p99: percentile(&v, 0.99),
            max: v[n - 1],
            stddev: var.sqrt(),
        }
    }
}

/// The `q` quantile (0..=1) of sorted values, linearly interpolated.
pub fn percentile(sorted: &[f64], q: f64) -> f64 {
    match sorted.len() {
        0 => 0.0,
        1 => sorted[0],
        n => {
            let at = q.clamp(0.0, 1.0) * (n - 1) as f64;
            let (lo, hi) = (at.floor() as usize, at.ceil() as usize);
            sorted[lo] + (sorted[hi] - sorted[lo]) * (at - lo as f64)
        }
    }
}

/// How many of `samples` (ms) are over `bound` ms.
pub fn over(samples: &[f64], bound: f64) -> usize {
    samples.iter().filter(|x| **x > bound).count()
}

/// The machine and the build the numbers come from.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct RunMeta {
    pub timestamp_unix: u64,
    pub git_rev: String,
    pub git_dirty: bool,
    pub profile: String,
    pub os: String,
    pub arch: String,
    pub cpu_cores: usize,
    pub viewport: [f32; 2],
    pub pixels_per_point: f32,
    pub seed: u64,
    pub filter: Option<String>,
}

impl RunMeta {
    pub fn collect(cfg: &Config) -> Self {
        let git = |args: &[&str]| {
            std::process::Command::new("git")
                .args(args)
                .output()
                .ok()
                .filter(|o| o.status.success())
                .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned())
        };
        // `[profile.dev]` turns debug assertions off too: the target dir tells.
        let profile = std::env::current_exe()
            .ok()
            .map(|p| p.to_string_lossy().replace('\\', "/"))
            .map_or("unknown", |p| if p.contains("/release/") { "release" } else if p.contains("/debug/") { "dev" } else { "unknown" })
            .to_owned();
        Self {
            timestamp_unix: std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs()),
            git_rev: git(&["rev-parse", "--short=12", "HEAD"]).unwrap_or_else(|| "unknown".into()),
            git_dirty: git(&["status", "--porcelain", "--untracked-files=no"]).is_some_and(|s| !s.is_empty()),
            profile,
            os: std::env::consts::OS.into(),
            arch: std::env::consts::ARCH.into(),
            cpu_cores: std::thread::available_parallelism().map_or(1, std::num::NonZeroUsize::get),
            viewport: cfg.viewport,
            pixels_per_point: cfg.pixels_per_point,
            seed: cfg.seed,
            filter: cfg.filter.clone(),
        }
    }
}

/// One UI scenario: frames of the real interface, drawn headless.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct UiScenarioResult {
    pub name: String,
    pub warmup_frames: usize,
    pub measured_frames: usize,
    /// `Md3eUi::frame` and egui's layout (`Context::run_ui`).
    pub ui_ms: DistStats,
    /// `Context::tessellate`.
    pub tessellate_ms: DistStats,
    /// Both together: the CPU side of a frame before the GPU.
    pub total_ms: DistStats,
    pub hitches_8_33ms: usize,
    pub hitches_16_67ms: usize,
    pub avg_shapes: f64,
    pub avg_primitives: f64,
    pub avg_vertices: f64,
    pub avg_triangles: f64,
    pub avg_allocs_per_frame: f64,
    pub avg_kib_alloc_per_frame: f64,
    /// Texture uploads over the measured frames (a steady scene has none).
    pub texture_uploads: usize,
    pub font_atlas_px: [usize; 2],
    /// Mean ms per frame of the top `nikgob_md3e::prof` scopes (with
    /// `--prof-scopes` only).
    pub top_prof_scopes_ms: Vec<(String, f64)>,
    pub notes: String,
}

/// One frame of a UI scenario, as measured.
#[derive(Clone, Copy, Debug, Default)]
pub struct UiFrame {
    pub ui_ms: f64,
    pub tessellate_ms: f64,
    pub shapes: usize,
    pub primitives: usize,
    pub vertices: usize,
    pub triangles: usize,
    pub allocs: u64,
    pub alloc_bytes: u64,
    pub texture_uploads: usize,
}

impl UiScenarioResult {
    /// The result of the measured frames of scenario `name`.
    pub fn from_frames(name: &str, warmup: usize, frames: &[UiFrame], font_atlas_px: [usize; 2]) -> Self {
        let n = frames.len().max(1) as f64;
        let ui: Vec<f64> = frames.iter().map(|f| f.ui_ms).collect();
        let tess: Vec<f64> = frames.iter().map(|f| f.tessellate_ms).collect();
        let total: Vec<f64> = frames.iter().map(|f| f.ui_ms + f.tessellate_ms).collect();
        let avg = |f: fn(&UiFrame) -> f64| frames.iter().map(f).sum::<f64>() / n;
        Self {
            name: name.to_owned(),
            warmup_frames: warmup,
            measured_frames: frames.len(),
            ui_ms: DistStats::of(&ui),
            tessellate_ms: DistStats::of(&tess),
            total_ms: DistStats::of(&total),
            hitches_8_33ms: over(&total, HITCH_120HZ_MS),
            hitches_16_67ms: over(&total, HITCH_60HZ_MS),
            avg_shapes: avg(|f| f.shapes as f64),
            avg_primitives: avg(|f| f.primitives as f64),
            avg_vertices: avg(|f| f.vertices as f64),
            avg_triangles: avg(|f| f.triangles as f64),
            avg_allocs_per_frame: avg(|f| f.allocs as f64),
            avg_kib_alloc_per_frame: avg(|f| f.alloc_bytes as f64 / 1024.0),
            texture_uploads: frames.iter().map(|f| f.texture_uploads).sum(),
            font_atlas_px,
            top_prof_scopes_ms: Vec::new(),
            notes: String::new(),
        }
    }
}

/// The unit a micro benchmark reports its per-operation time in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unit {
    Ns,
    Us,
    Ms,
}

impl Unit {
    pub fn label(self) -> &'static str {
        match self {
            Self::Ns => "ns/op",
            Self::Us => "us/op",
            Self::Ms => "ms/op",
        }
    }

    /// `d` in this unit.
    pub fn of(self, d: Duration) -> f64 {
        let s = d.as_secs_f64();
        match self {
            Self::Ns => s * 1e9,
            Self::Us => s * 1e6,
            Self::Ms => s * 1e3,
        }
    }
}

/// One micro benchmark (suites 2 to 5).
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct MicroBenchResult {
    /// `motion_shapes`, `runtime`, `audio` or `library`.
    pub suite: String,
    pub name: String,
    /// `ns/op`, `us/op`, `ms/op`, or another the suite chose (`us/buf`).
    pub unit: String,
    pub stats: DistStats,
    pub allocs_per_op: f64,
    pub bytes_per_op: f64,
    /// p95 as a percentage of a real-time budget (an audio callback's).
    pub budget_pct: Option<f64>,
    pub notes: String,
}

impl MicroBenchResult {
    /// p95 as a share of `budget` given in this result's unit.
    pub fn with_budget(mut self, budget: f64) -> Self {
        if budget > 0.0 {
            self.budget_pct = Some(self.stats.p95 / budget * 100.0);
        }
        self
    }

    pub fn with_unit(mut self, unit: &str) -> Self {
        unit.clone_into(&mut self.unit);
        self
    }

    pub fn with_notes(mut self, notes: impl Into<String>) -> Self {
        self.notes = notes.into();
        self
    }
}

/// Times `op` in `batches` batches of `inner` calls each (after
/// `warmup` batches not counted): each batch's time per call is one sample.
/// The allocations per call are counted over the measured batches.
pub fn micro(
    suite: &str,
    name: &str,
    unit: Unit,
    warmup: usize,
    batches: usize,
    inner: usize,
    mut op: impl FnMut(),
) -> MicroBenchResult {
    let inner = inner.max(1);
    for _ in 0..warmup {
        for _ in 0..inner {
            op();
        }
    }
    let mut samples = Vec::with_capacity(batches);
    let before = Snapshot::now();
    for _ in 0..batches.max(1) {
        let t = Instant::now();
        for _ in 0..inner {
            op();
        }
        samples.push(unit.of(t.elapsed()) / inner as f64);
    }
    let used = before.until(Snapshot::now());
    let calls = (batches.max(1) * inner) as f64;
    MicroBenchResult {
        suite: suite.to_owned(),
        name: name.to_owned(),
        unit: unit.label().to_owned(),
        stats: DistStats::of(&samples),
        allocs_per_op: used.allocs as f64 / calls,
        bytes_per_op: used.bytes as f64 / calls,
        budget_pct: None,
        notes: String::new(),
    }
}

/// A result from samples measured by the caller (one per operation), with
/// the allocations counted over them.
pub fn from_samples(suite: &str, name: &str, unit: &str, samples: &[f64], used: Snapshot) -> MicroBenchResult {
    let n = samples.len().max(1) as f64;
    MicroBenchResult {
        suite: suite.to_owned(),
        name: name.to_owned(),
        unit: unit.to_owned(),
        stats: DistStats::of(samples),
        allocs_per_op: used.allocs as f64 / n,
        bytes_per_op: used.bytes as f64 / n,
        budget_pct: None,
        notes: String::new(),
    }
}

/// Everything a run measured.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct BenchReport {
    pub schema_version: u32,
    pub meta: RunMeta,
    pub ui: Vec<UiScenarioResult>,
    pub micro: Vec<MicroBenchResult>,
}

pub const SCHEMA_VERSION: u32 = 1;

fn n(x: f64) -> String {
    if x.abs() >= 100.0 {
        format!("{x:.0}")
    } else if x.abs() >= 10.0 {
        format!("{x:.1}")
    } else if x.abs() >= 1.0 {
        format!("{x:.2}")
    } else {
        format!("{x:.3}")
    }
}

const SUITES: [(&str, &str); 4] = [
    ("motion_shapes", "Motion & shapes"),
    ("runtime", "Runtime: ViewState publish & lock"),
    ("audio", "Audio DSP & stems"),
    ("library", "SQLite / library"),
];

/// The run as Markdown: one table per suite.
pub fn to_markdown(r: &BenchReport) -> String {
    let m = &r.meta;
    let mut out = String::new();
    let _ = writeln!(out, "# perf_bench");
    let _ = writeln!(
        out,
        "\n`{}{}` · {} · {} {} · {} cores · {}x{} @{}x · seed {:#x}{}\n",
        m.git_rev,
        if m.git_dirty { "+dirty" } else { "" },
        m.profile,
        m.os,
        m.arch,
        m.cpu_cores,
        m.viewport[0],
        m.viewport[1],
        m.pixels_per_point,
        m.seed,
        m.filter.as_deref().map(|f| format!(" · filter `{f}`")).unwrap_or_default(),
    );
    if m.profile != "release" {
        let _ = writeln!(out, "> **Not a release build**: compare release runs only.\n");
    }
    if !r.ui.is_empty() {
        let _ = writeln!(out, "## UI frames (headless egui, CPU side)\n");
        let _ = writeln!(
            out,
            "| Scenario | p50 ms | p95 ms | p99 ms | max ms | >8.33 | >16.67 | ui p95 | tess p95 | verts/f | shapes/f | allocs/f | KiB/f | tex up |"
        );
        let _ = writeln!(out, "|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|");
        for s in &r.ui {
            let t = s.total_ms;
            let _ = writeln!(
                out,
                "| `{}` | {} | {} | {} | {} | {} | {} | {} | {} | {:.0} | {:.0} | {:.0} | {:.1} | {} |",
                s.name,
                n(t.p50),
                n(t.p95),
                n(t.p99),
                n(t.max),
                s.hitches_8_33ms,
                s.hitches_16_67ms,
                n(s.ui_ms.p95),
                n(s.tessellate_ms.p95),
                s.avg_vertices,
                s.avg_shapes,
                s.avg_allocs_per_frame,
                s.avg_kib_alloc_per_frame,
                s.texture_uploads,
            );
        }
        let scoped: Vec<_> = r.ui.iter().filter(|s| !s.top_prof_scopes_ms.is_empty()).collect();
        if !scoped.is_empty() {
            let _ = writeln!(out, "\n### Where the UI time goes (`nikgob_md3e::prof`, mean ms/frame)\n");
            for s in scoped {
                let parts: Vec<String> = s.top_prof_scopes_ms.iter().map(|(k, v)| format!("{k} {}", n(*v))).collect();
                let _ = writeln!(out, "- `{}`: {}", s.name, parts.join(" · "));
            }
        }
        let _ = writeln!(out);
    }
    for (key, title) in SUITES {
        let rows: Vec<_> = r.micro.iter().filter(|b| b.suite == key).collect();
        if rows.is_empty() {
            continue;
        }
        let _ = writeln!(out, "## {title}\n");
        let _ = writeln!(out, "| Benchmark | unit | p50 | p95 | p99 | max | mean | allocs/op | B/op | budget | notes |");
        let _ = writeln!(out, "|---|---|---:|---:|---:|---:|---:|---:|---:|---:|---|");
        for b in rows {
            let s = b.stats;
            let _ = writeln!(
                out,
                "| `{}` | {} | {} | {} | {} | {} | {} | {} | {} | {} | {} |",
                b.name,
                b.unit,
                n(s.p50),
                n(s.p95),
                n(s.p99),
                n(s.max),
                n(s.mean),
                n(b.allocs_per_op),
                n(b.bytes_per_op),
                b.budget_pct.map(|p| format!("{p:.2}%")).unwrap_or_default(),
                b.notes,
            );
        }
        let _ = writeln!(out);
    }
    out
}

fn pct(before: f64, after: f64) -> f64 {
    if before.abs() < f64::EPSILON { 0.0 } else { (after - before) / before * 100.0 }
}

fn delta(before: f64, after: f64) -> String {
    let d = pct(before, after);
    let mark = if d > REGRESSION_PCT { " **REGRESSION**" } else if d < -REGRESSION_PCT { " ✓" } else { "" };
    format!("{d:+.1}%{mark}")
}

/// BEFORE against AFTER as Markdown.
pub fn compare_markdown(before: &BenchReport, after: &BenchReport) -> String {
    let mut out = String::new();
    let (b, a) = (&before.meta, &after.meta);
    let _ = writeln!(out, "# perf_bench: before → after\n");
    let _ = writeln!(out, "- before: `{}{}` ({})", b.git_rev, if b.git_dirty { "+dirty" } else { "" }, b.profile);
    let _ = writeln!(out, "- after: `{}{}` ({})\n", a.git_rev, if a.git_dirty { "+dirty" } else { "" }, a.profile);
    if b.profile != a.profile || b.os != a.os || b.cpu_cores != a.cpu_cores || b.viewport != a.viewport {
        let _ = writeln!(out, "> **Warning**: the runs differ in profile, machine or viewport; the deltas are not comparable.\n");
    }
    if !after.ui.is_empty() {
        let _ = writeln!(out, "## UI frames\n");
        let _ = writeln!(out, "| Scenario | p50 ms | p95 ms | p99 ms | max ms | p95 Δ | >8.33 | >16.67 | allocs/f |");
        let _ = writeln!(out, "|---|---:|---:|---:|---:|---|---:|---:|---:|");
        for s in &after.ui {
            let Some(o) = before.ui.iter().find(|o| o.name == s.name) else {
                let _ = writeln!(out, "| `{}` | {} | {} | {} | {} | new | {} | {} | {:.0} |", s.name, n(s.total_ms.p50), n(s.total_ms.p95), n(s.total_ms.p99), n(s.total_ms.max), s.hitches_8_33ms, s.hitches_16_67ms, s.avg_allocs_per_frame);
                continue;
            };
            let (x, y) = (o.total_ms, s.total_ms);
            let _ = writeln!(
                out,
                "| `{}` | {} → {} | {} → {} | {} → {} | {} → {} | {} | {} → {} | {} → {} | {:.0} → {:.0} |",
                s.name,
                n(x.p50),
                n(y.p50),
                n(x.p95),
                n(y.p95),
                n(x.p99),
                n(y.p99),
                n(x.max),
                n(y.max),
                delta(x.p95, y.p95),
                o.hitches_8_33ms,
                s.hitches_8_33ms,
                o.hitches_16_67ms,
                s.hitches_16_67ms,
                o.avg_allocs_per_frame,
                s.avg_allocs_per_frame,
            );
        }
        let _ = writeln!(out);
    }
    for (key, title) in SUITES {
        let rows: Vec<_> = after.micro.iter().filter(|m| m.suite == key).collect();
        if rows.is_empty() {
            continue;
        }
        let _ = writeln!(out, "## {title}\n");
        let _ = writeln!(out, "| Benchmark | unit | p50 | p95 | max | p95 Δ | allocs/op |");
        let _ = writeln!(out, "|---|---|---:|---:|---:|---|---:|");
        for m in rows {
            match before.micro.iter().find(|o| o.suite == m.suite && o.name == m.name) {
                Some(o) => {
                    let _ = writeln!(
                        out,
                        "| `{}` | {} | {} → {} | {} → {} | {} → {} | {} | {} → {} |",
                        m.name,
                        m.unit,
                        n(o.stats.p50),
                        n(m.stats.p50),
                        n(o.stats.p95),
                        n(m.stats.p95),
                        n(o.stats.max),
                        n(m.stats.max),
                        delta(o.stats.p95, m.stats.p95),
                        n(o.allocs_per_op),
                        n(m.allocs_per_op),
                    );
                }
                None => {
                    let _ = writeln!(out, "| `{}` | {} | {} | {} | {} | new | {} |", m.name, m.unit, n(m.stats.p50), n(m.stats.p95), n(m.stats.max), n(m.allocs_per_op));
                }
            }
        }
        let _ = writeln!(out);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn percentiles_and_hitches() {
        let v: Vec<f64> = (1..=100).map(f64::from).collect();
        let s = DistStats::of(&v);
        assert_eq!((s.n, s.min, s.max), (100, 1.0, 100.0));
        assert!((s.p50 - 50.5).abs() < 1e-9);
        assert!((s.p95 - 95.05).abs() < 1e-9);
        assert_eq!(over(&[8.0, 8.4, 17.0], HITCH_120HZ_MS), 2);
        assert_eq!(over(&[8.0, 8.4, 17.0], HITCH_60HZ_MS), 1);
        assert_eq!(DistStats::of(&[]), DistStats::default());
    }
}
