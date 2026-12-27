//! `perf_bench`: the player's repeatable offline benchmarks, for numbers
//! before and after a change.
//!
//! ```text
//! cargo run -p nikgob --example perf_bench --release --features perf-bench -- \
//!     --suite all --json runs/before.json --md runs/before.md
//! cargo run -p nikgob --example perf_bench --release --features perf-bench -- \
//!     --compare runs/before.json runs/after.json --md runs/diff.md
//! ```
//!
//! Suites: `ui` (frames of the real interface drawn headless: CPU time,
//! hitches, tessellated geometry, allocations), `motion` (springs, shape
//! morphs and meshes), `runtime` (the view state's write lock and the UI's
//! waits for it), `audio` (the equalizer, crossfades, karaoke stems, the
//! position seqlock, the analyzer) and `library` (SQLite hot paths on a
//! synthetic library or a copy of a real one). Compare release builds only.

mod alloc;
mod audio;
mod library;
mod motion_shapes;
mod runtime;
mod stats;
mod ui;

use std::path::PathBuf;
use std::time::Instant;

use stats::{BenchReport, Config, RunMeta, SCHEMA_VERSION};

const USAGE: &str = "\
perf_bench: offline benchmarks of music.nikgob

USAGE:
  perf_bench [--suite all|ui|motion|runtime|audio|library[,..]] [OPTIONS]
  perf_bench --compare <before.json> <after.json> [--md <out.md>]

OPTIONS:
  --suite <list>         suites to run, comma-separated (default: all)
  --filter <text>        only benchmarks whose name contains <text>
  --warmup <n>           UI frames before measuring (default 30)
  --frames <n>           UI frames measured (default 240)
  --viewport <WxH[@ppp]> window size in points (default 1280x800@1)
  --seed <n>             fixture seed (default 0x4E494B474F42)
  --db <path>            a COPY of a library.sqlite for the library suite
  --large                larger synthetic library (25k tracks, not 5k)
  --prof-scopes          also attribute UI time to nikgob_md3e::prof scopes
  --json <path>          write the report as JSON (alias --out-json)
  --md <path>            write the report as Markdown (alias --out-md)
  --compare <a> <b>      compare two JSON reports
  -h, --help             this text
";

struct Args {
    cfg: Config,
    suites: Vec<String>,
    json: Option<PathBuf>,
    md: Option<PathBuf>,
    compare: Option<(PathBuf, PathBuf)>,
}

fn fail(msg: &str) -> ! {
    eprintln!("perf_bench: {msg}\n\n{USAGE}");
    std::process::exit(2);
}

fn parse_u64(s: &str) -> Option<u64> {
    match s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        Some(hex) => u64::from_str_radix(&hex.replace('_', ""), 16).ok(),
        None => s.replace('_', "").parse().ok(),
    }
}

fn parse_viewport(s: &str) -> Option<([f32; 2], f32)> {
    let (size, ppp) = match s.split_once('@') {
        Some((size, ppp)) => (size, ppp.parse().ok()?),
        None => (s, 1.0),
    };
    let (w, h) = size.split_once(['x', 'X'])?;
    Some(([w.parse().ok()?, h.parse().ok()?], ppp))
}

fn parse_args() -> Args {
    let mut cfg = Config::default();
    let mut suites = vec!["all".to_owned()];
    let (mut json, mut md, mut compare) = (None, None, None);
    let mut it = std::env::args().skip(1);
    let value = |it: &mut std::iter::Skip<std::env::Args>, flag: &str| it.next().unwrap_or_else(|| fail(&format!("{flag} needs a value")));
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "-h" | "--help" => {
                print!("{USAGE}");
                std::process::exit(0);
            }
            "--suite" => suites = value(&mut it, "--suite").split(',').map(|s| s.trim().to_lowercase()).collect(),
            "--filter" => cfg.filter = Some(value(&mut it, "--filter")),
            "--warmup" => cfg.warmup = value(&mut it, "--warmup").parse().unwrap_or_else(|_| fail("bad --warmup")),
            "--frames" => cfg.frames = value(&mut it, "--frames").parse::<usize>().unwrap_or_else(|_| fail("bad --frames")).max(1),
            "--viewport" => {
                let (size, ppp) = parse_viewport(&value(&mut it, "--viewport")).unwrap_or_else(|| fail("bad --viewport"));
                cfg.viewport = size;
                cfg.pixels_per_point = ppp;
            }
            "--seed" => cfg.seed = parse_u64(&value(&mut it, "--seed")).unwrap_or_else(|| fail("bad --seed")),
            "--db" => cfg.db = Some(PathBuf::from(value(&mut it, "--db"))),
            "--large" => cfg.large = true,
            "--prof-scopes" => cfg.prof_scopes = true,
            "--json" | "--out-json" => json = Some(PathBuf::from(value(&mut it, "--json"))),
            "--md" | "--out-md" => md = Some(PathBuf::from(value(&mut it, "--md"))),
            "--compare" => {
                let a = PathBuf::from(value(&mut it, "--compare"));
                let b = PathBuf::from(value(&mut it, "--compare"));
                compare = Some((a, b));
            }
            other => fail(&format!("unknown argument {other:?}")),
        }
    }
    Args { cfg, suites, json, md, compare }
}

fn read_report(path: &PathBuf) -> BenchReport {
    let bytes = std::fs::read(path).unwrap_or_else(|e| fail(&format!("cannot read {}: {e}", path.display())));
    let report: BenchReport = serde_json::from_slice(&bytes).unwrap_or_else(|e| fail(&format!("{} is not a perf_bench report: {e}", path.display())));
    if report.schema_version != SCHEMA_VERSION {
        eprintln!("perf_bench: {} has schema {} (this build writes {SCHEMA_VERSION})", path.display(), report.schema_version);
    }
    report
}

fn write(path: &PathBuf, text: &str) {
    if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
        let _ = std::fs::create_dir_all(dir);
    }
    match std::fs::write(path, text) {
        Ok(()) => eprintln!("perf_bench: wrote {}", path.display()),
        Err(e) => {
            eprintln!("perf_bench: cannot write {}: {e}", path.display());
            std::process::exit(1);
        }
    }
}

fn main() {
    let args = parse_args();
    if let Some((before, after)) = &args.compare {
        let md = stats::compare_markdown(&read_report(before), &read_report(after));
        match &args.md {
            Some(path) => write(path, &md),
            None => print!("{md}"),
        }
        return;
    }
    let cfg = &args.cfg;
    let all = args.suites.iter().any(|s| s == "all");
    let wants = |name: &str| all || args.suites.iter().any(|s| s == name);
    for s in &args.suites {
        if !["all", "ui", "motion", "runtime", "audio", "library"].contains(&s.as_str()) {
            fail(&format!("unknown suite {s:?}"));
        }
    }
    let mut report = BenchReport { schema_version: SCHEMA_VERSION, meta: RunMeta::collect(cfg), ui: Vec::new(), micro: Vec::new() };
    if report.meta.profile != "release" {
        eprintln!("perf_bench: warning: not a release build ({}); numbers are not comparable with release runs", report.meta.profile);
    }
    let started = Instant::now();
    let suite = |name: &str| {
        eprintln!("perf_bench: suite {name}…");
        Instant::now()
    };
    if wants("ui") {
        let t = suite("ui");
        report.ui.extend(ui::run(cfg));
        eprintln!("perf_bench: ui done in {:.1} s", t.elapsed().as_secs_f64());
    }
    if wants("motion") {
        let t = suite("motion");
        report.micro.extend(motion_shapes::run(cfg));
        eprintln!("perf_bench: motion done in {:.1} s", t.elapsed().as_secs_f64());
    }
    if wants("runtime") {
        let t = suite("runtime");
        report.micro.extend(runtime::run(cfg));
        eprintln!("perf_bench: runtime done in {:.1} s", t.elapsed().as_secs_f64());
    }
    if wants("audio") {
        let t = suite("audio");
        report.micro.extend(audio::run(cfg));
        eprintln!("perf_bench: audio done in {:.1} s", t.elapsed().as_secs_f64());
    }
    if wants("library") {
        let t = suite("library");
        report.micro.extend(library::run(cfg));
        eprintln!("perf_bench: library done in {:.1} s", t.elapsed().as_secs_f64());
    }
    eprintln!("perf_bench: all done in {:.1} s", started.elapsed().as_secs_f64());
    let md = stats::to_markdown(&report);
    if let Some(path) = &args.json {
        let json = serde_json::to_string_pretty(&report).unwrap_or_else(|e| fail(&format!("cannot serialize the report: {e}")));
        write(path, &json);
    }
    match &args.md {
        Some(path) => write(path, &md),
        None => print!("{md}"),
    }
}
