//! The log goes to `logs/nikgob.log` (under XDG state dir on Linux when
//! available, otherwise under the app's data dir; the demo's or developer
//! profile's own `logs/` dir in those modes): a windowed exe has no stderr,
//! and a log file is what the user can send when something is slow or broken.
//!
//! Default level `info` for the player's own crates and `warn` for every
//! other crate (symphonia's stream notes, librqbit's and librespot's
//! progress); lofty only at `error` (its warnings are about other people's
//! tags). The streaming code (Spotify, YouTube Music, the runtime's
//! streaming part, the app's stream bridge) logs at `debug`: every request
//! with its status and time, search stages, stream opening, cache hits. `RUST_LOG` overrides the filter. At [`MAX_BYTES`] the file is
//! renamed to `nikgob.log.1` (one old file is kept) and a new one starts.
//! Secrets never reach the log: tokens, cookies and keys are not logged.
//!
//! The log is made to be sent and posted, so nothing in it says whose it
//! is. Every record goes through [`scrub`]: the home dir becomes `~`, the
//! user's folder of any other path (`C:\Users\~\…`, `/home/~/…`) too, IP
//! addresses become `<ip>`, e-mail addresses `<email>`, and a long hex id
//! is cut to its first characters. Records of other crates that name the
//! account or the country are reworded or dropped ([`REWORDED`]), and the
//! player's own records never carry an account's name or id. `crash.log`
//! goes through the same [`scrub`], and the files an earlier version wrote
//! are scrubbed at the start.
//!
//! The certificate checker's records ([`ONCE`]) are written once per run
//! each, as warnings: it logs an ERROR for every certificate it refuses,
//! without the host, and a torrent tracker with a broken certificate (such
//! as opentracker.xyz, whose certificate is for another name) is asked by
//! librqbit again every few minutes while its torrent seeds. librqbit
//! itself says which tracker failed, at `debug`.

use std::borrow::Cow;
use std::collections::HashSet;
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock, PoisonError};

use nikgob_core::log_scrub::{ScrubOptions, home_spellings, scrub_cow};

pub const FILE: &str = "nikgob.log";
/// Subdirectory holding `nikgob.log`, `nikgob.log.1`, and `crash.log`.
pub const SUBDIR: &str = "logs";
/// The panics' file, next to the log.
pub const CRASH: &str = "crash.log";
/// Marker file recording that legacy log files in `log_dir` were already
/// scrubbed in place so startup does not re-read 10+ MB on every launch.
const SCRUB_MARKER: &str = ".scrubbed-v2";
/// Size at which the log starts over (the old one becomes `nikgob.log.1`).
const MAX_BYTES: u64 = 5 * 1024 * 1024;
/// Hard ceiling for total size of `logs/` on startup (active log excluded from deletion).
const MAX_LOG_DIR_BYTES: u64 = 30 * 1024 * 1024;
/// Maximum age (14 days) for archived/extra log files inside `logs/`.
const MAX_ARCHIVED_LOG_AGE_SECS: u64 = 14 * 24 * 60 * 60;
// Other crates' INFO was most of the log (symphonia alone 13 %): only their
// warnings and errors are kept. `nikgob` covers every crate of the player
// (a directive is a target prefix). RustyPipe's own records are its tracing
// spans at level ERROR (noise that reads like failures); the youtube crate
// logs every request and failure.
const FILTER: &str = "warn,nikgob=info,nikgob_spotify=debug,nikgob_youtube=debug,nikgob_runtime::streams=debug,nikgob::streams=debug,nikgob::audio=debug,rustypipe=off,lofty=error,netwatch::netmon::windows=error,netwatch::interfaces::windows=error,noq_proto::connection=error,symphonia_bundle_mp3::layer3=error,symphonia_metadata::id3v2=error";
/// Targets whose records repeat without telling more: each message once.
const ONCE: &[&str] = &["rustls_platform_verifier"];
/// Records that say whose account it is: target, how the text starts, and
/// the text logged instead (`None`: the record is dropped).
const REWORDED: &[(&str, &str, Option<&str>)] = &[
    ("librespot_core::session", "Authenticated as", Some("Authenticated")),
    ("librespot_core::session", "Country:", None),
    // What earlier versions wrote (the files of before are scrubbed too).
    ("nikgob_soulseek::client", "soulseek: logged in as", Some("soulseek: logged in")),
    ("nikgob_soundcloud", "soundcloud: signed in as", Some("soundcloud: signed in")),
    ("nikgob_soundcloud", "soundcloud: signed in again as", Some("soundcloud: signed in again")),
];

/// Picks `<state_dir>/logs` when the platform provides a dedicated state
/// directory (Linux `$XDG_STATE_HOME/music.nikgob/logs`), otherwise
/// `<data_dir>/logs` (Windows/macOS).
fn log_dir_for(state_dir: Option<&Path>, data_dir: &Path) -> PathBuf {
    state_dir.unwrap_or(data_dir).join(SUBDIR)
}

/// Legacy directories where earlier versions wrote `nikgob.log` (directly
/// alongside `library.sqlite` or inside Roaming `<data_dir>/logs`), used to
/// migrate old logs once on startup.
fn legacy_dirs() -> Vec<PathBuf> {
    #[cfg(feature = "dev")]
    {
        if crate::profile::requested() {
            return vec![crate::profile::dir()];
        }
        if let Some(dir) = std::env::var_os("NIKGOB_DATA") {
            return vec![PathBuf::from(dir)];
        }
        if std::env::var_os("NIKGOB_DEMO").is_some() {
            return vec![std::env::temp_dir().join("nikgob-demo")];
        }
    }
    let Some(d) = directories::ProjectDirs::from("dev", "nikgob", "music.nikgob") else {
        return Vec::new();
    };
    let mut out = vec![d.data_dir().join(SUBDIR), d.data_dir().to_owned()];
    if d.data_local_dir() != d.data_dir() {
        out.push(d.data_local_dir().to_owned());
    }
    out
}

/// Where the log lives: a dedicated `logs/` folder (`$XDG_STATE_HOME/music.nikgob/logs`
/// on Linux, `<data_local_dir>/logs` on Windows/macOS, and `<dir>/logs` in demo or
/// developer profile mode).
pub fn dir() -> PathBuf {
    #[cfg(feature = "dev")]
    {
        if crate::profile::requested() {
            return crate::profile::dir().join(SUBDIR);
        }
        if let Some(dir) = std::env::var_os("NIKGOB_DATA") {
            return PathBuf::from(dir).join(SUBDIR);
        }
        if std::env::var_os("NIKGOB_DEMO").is_some() {
            return std::env::temp_dir().join("nikgob-demo").join(SUBDIR);
        }
    }
    directories::ProjectDirs::from("dev", "nikgob", "music.nikgob")
        .map_or_else(|| PathBuf::from(SUBDIR), |d| log_dir_for(d.state_dir(), d.data_local_dir()))
}

/// Returns `true` only when `a` and `b` are both regular files with byte-for-byte
/// identical contents; any I/O error returns `false` conservatively.
fn files_identical(a: &Path, b: &Path) -> bool {
    use std::io::Read;

    let (Ok(ma), Ok(mb)) = (std::fs::symlink_metadata(a), std::fs::symlink_metadata(b)) else {
        return false;
    };
    if !ma.is_file() || !mb.is_file() || ma.len() != mb.len() {
        return false;
    }
    let (Ok(mut fa), Ok(mut fb)) = (File::open(a), File::open(b)) else {
        return false;
    };
    let mut ba = [0u8; 16 * 1024];
    let mut bb = [0u8; 16 * 1024];
    loop {
        let Ok(na) = fa.read(&mut ba) else {
            return false;
        };
        if na == 0 {
            let Ok(nb) = fb.read(&mut bb[..1]) else {
                return false;
            };
            return nb == 0;
        }
        if fb.read_exact(&mut bb[..na]).is_err() || ba[..na] != bb[..na] {
            return false;
        }
    }
}

/// Moves pre-upgrade log files (core logs plus orphaned exported
/// `music-nikgob-log-*.log` archives) out of `legacy_dir` into `target_dir`
/// without overwriting any log already present in `target_dir`.
fn migrate_legacy_logs(legacy_dir: &Path, target_dir: &Path) {
    if legacy_dir == target_dir {
        return;
    }
    for name in [FILE.to_owned(), format!("{FILE}.1"), CRASH.to_owned()] {
        let src = legacy_dir.join(&name);
        let dst = target_dir.join(&name);
        if !src.is_file() || dst.exists() {
            continue;
        }
        if std::fs::create_dir_all(target_dir).is_err() {
            return;
        }
        if std::fs::rename(&src, &dst).is_err() && std::fs::copy(&src, &dst).is_ok() {
            let _ = std::fs::remove_file(&src);
        }
    }
    // Also migrate orphaned exported `music-nikgob-log-*.log` files left behind
    // in a legacy Roaming `logs/` directory so `prune_logs_budget` manages them.
    if let Ok(entries) = std::fs::read_dir(legacy_dir) {
        for entry in entries.flatten() {
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            if !kind.is_file() || kind.is_symlink() {
                continue;
            }
            let file_name = entry.file_name();
            let name = file_name.to_string_lossy();
            if !(name.starts_with("music-nikgob-log-") && name.ends_with(".log")) {
                continue;
            }
            let src = entry.path();
            let mut dst = target_dir.join(&file_name);
            if dst.exists() {
                if files_identical(&src, &dst) {
                    let _ = std::fs::remove_file(&src);
                    continue;
                }
                let Some(stem) = name.strip_suffix(".log") else {
                    continue;
                };
                let Some(unique) = (1u32..=16)
                    .map(|n| {
                        if n == 1 {
                            target_dir.join(format!("{stem}-legacy.log"))
                        } else {
                            target_dir.join(format!("{stem}-legacy-{n}.log"))
                        }
                    })
                    .find(|p| !p.exists())
                else {
                    continue;
                };
                dst = unique;
            }
            if std::fs::create_dir_all(target_dir).is_err() {
                return;
            }
            if std::fs::rename(&src, &dst).is_err() && std::fs::copy(&src, &dst).is_ok() {
                let _ = std::fs::remove_file(&src);
            }
        }
    }
    if legacy_dir.file_name().and_then(|n| n.to_str()) == Some(SUBDIR) {
        let _ = std::fs::remove_dir(legacy_dir);
    }
}

/// Installs the logger, after migrating and one-time scrubbing any legacy log files.
/// Without a writable file the log goes to stderr.
pub fn init() {
    let mut builder =
        env_logger::Builder::from_env(env_logger::Env::default().default_filter_or(FILTER));
    builder.format_timestamp_millis();
    let log_dir = dir();
    for old in legacy_dirs() {
        migrate_legacy_logs(&old, &log_dir);
    }
    scrub_files_once(&log_dir, homes());
    prune_logs_budget(&log_dir);
    if let Some(w) = Rotating::open(&log_dir) {
        builder.target(env_logger::Target::Pipe(Box::new(w)));
    }
    let logger = Quiet::new(builder.build());
    let max = logger.inner.filter();
    if log::set_boxed_logger(Box::new(logger)).is_ok() {
        log::set_max_level(max);
    }
    log::info!(
        "music.nikgob {} started, log at {}",
        env!("CARGO_PKG_VERSION"),
        log_dir.join(FILE).display()
    );
}

/// Warnings and errors kept for a settings sweep while it asks
/// ([`capture_start`]): each shot says what went wrong during it.
static CAPTURED: Mutex<Option<Vec<String>>> = Mutex::new(None);
/// At most this many are kept between two takes.
const CAPTURE_MAX: usize = 200;

/// Starts keeping warnings and errors.
#[cfg(feature = "dev")]
pub fn capture_start() {
    *CAPTURED.lock().unwrap_or_else(PoisonError::into_inner) = Some(Vec::new());
}

/// The warnings and errors since the last take (and goes on keeping them).
#[cfg(feature = "dev")]
pub fn capture_take() -> Vec<String> {
    CAPTURED.lock().unwrap_or_else(PoisonError::into_inner).as_mut().map(std::mem::take).unwrap_or_default()
}

fn capture(level: log::Level, target: &str, text: &str) {
    if level > log::Level::Warn {
        return;
    }
    let mut kept = CAPTURED.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(list) = kept.as_mut()
        && list.len() < CAPTURE_MAX
    {
        list.push(format!("{level} {target}: {text}"));
    }
}

/// `text` without what says whose machine and network it is: the home dir
/// and any user's folder become `~`, IP addresses `<ip>`, e-mail addresses
/// `<email>`, secrets `<redacted>`, and long hex ids shortened. Borrowed when
/// nothing was found.
pub fn scrub(text: &str) -> Cow<'_, str> {
    scrub_cow(text, scrub_options())
}

/// The spellings of this user's home dir, taken once.
fn homes() -> &'static [String] {
    static HOMES: OnceLock<Vec<String>> = OnceLock::new();
    HOMES.get_or_init(|| {
        directories::BaseDirs::new()
            .map(|d| home_spellings(&d.home_dir().to_string_lossy()))
            .unwrap_or_default()
    })
}

fn scrub_options() -> &'static ScrubOptions {
    static OPTS: OnceLock<ScrubOptions> = OnceLock::new();
    OPTS.get_or_init(|| ScrubOptions::log_file(None).with_homes(homes().to_vec()))
}

/// [`scrub`] for the home dir of `homes` ([`home_spellings`]).
fn scrub_with<'a>(text: &'a str, homes: &[String]) -> Cow<'a, str> {
    let opts = ScrubOptions::log_file(None).with_homes(homes.to_vec());
    scrub_cow(text, &opts)
}

/// A record's text as it is logged ([`REWORDED`]); `None` drops the record.
fn reworded<'a>(target: &str, text: Cow<'a, str>) -> Option<Cow<'a, str>> {
    match REWORDED.iter().find(|(t, start, _)| target == *t && text.starts_with(*start)) {
        Some((_, _, to)) => to.map(Cow::Borrowed),
        None => Some(text),
    }
}

/// A line of a log file as [`reworded`] leaves its record.
fn reworded_line(line: &str) -> Option<Cow<'_, str>> {
    for (target, start, to) in REWORDED {
        let Some(at) = line.find(target) else {
            continue;
        };
        let Some(rest) = line[at + target.len()..].strip_prefix("] ") else {
            continue;
        };
        if rest.starts_with(start) {
            let head = &line[..line.len() - rest.len()];
            let end = if line.ends_with('\n') { "\n" } else { "" };
            return to.map(|to| Cow::Owned(format!("{head}{to}{end}")));
        }
    }
    Some(Cow::Borrowed(line))
}

/// Enforces a hard age/size ceiling on archived log files in `dir` on startup
/// (never deletes the active `nikgob.log` or the scrub marker).
fn prune_logs_budget(dir: &Path) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let now = std::time::SystemTime::now();
    let max_age = std::time::Duration::from_secs(MAX_ARCHIVED_LOG_AGE_SECS);
    let mut active_bytes = 0u64;
    let mut archived: Vec<(PathBuf, u64, std::time::SystemTime)> = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(meta) = entry.metadata() else { continue };
        if !meta.is_file() {
            continue;
        }
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name == SCRUB_MARKER {
            continue;
        }
        if name == FILE {
            active_bytes = active_bytes.saturating_add(meta.len());
            continue;
        }
        let modified = meta.modified().unwrap_or(std::time::UNIX_EPOCH);
        if now.duration_since(modified).is_ok_and(|age| age > max_age) {
            let _ = std::fs::remove_file(&path);
        } else {
            archived.push((path, meta.len(), modified));
        }
    }
    let mut total = active_bytes.saturating_add(archived.iter().map(|(_, len, _)| *len).sum());
    if total <= MAX_LOG_DIR_BYTES {
        return;
    }
    // Remove oldest archived log files first until within the total directory budget.
    archived.sort_by_key(|(_, _, modified)| *modified);
    for (path, len, _) in archived {
        if total <= MAX_LOG_DIR_BYTES {
            break;
        }
        if std::fs::remove_file(&path).is_ok() {
            total = total.saturating_sub(len);
        }
    }
}

/// Scrubs legacy log files in `dir` at most once per scrubber version so normal
/// startups skip re-reading 10+ MB of already-scrubbed logs.
fn scrub_files_once(dir: &Path, homes: &[String]) {
    let marker = dir.join(SCRUB_MARKER);
    if marker.is_file() {
        return;
    }
    scrub_files(dir, homes);
    if std::fs::create_dir_all(dir).is_ok() {
        let _ = std::fs::write(&marker, b"v2\n");
    }
}

/// Scrubs the log files and `crash.log` already in `dir`: an earlier
/// version wrote them as they came. A file that does not read or write is
/// left as it is.
fn scrub_files(dir: &Path, homes: &[String]) {
    for name in [FILE.to_owned(), format!("{FILE}.1"), CRASH.to_owned()] {
        let _ = scrub_file(&dir.join(name), homes);
    }
}

/// Scrubs one file in place (written beside it, then renamed over it);
/// true when it changed.
fn scrub_file(path: &Path, homes: &[String]) -> std::io::Result<bool> {
    let bytes = std::fs::read(path)?;
    let text = String::from_utf8_lossy(&bytes);
    let mut out = String::with_capacity(text.len());
    let mut changed = false;
    for line in text.split_inclusive('\n') {
        let Some(line) = reworded_line(line) else {
            changed = true;
            continue;
        };
        let clean = scrub_with(&line, homes);
        changed |= matches!(&line, Cow::Owned(_)) || matches!(&clean, Cow::Owned(_));
        out.push_str(&clean);
    }
    if !changed {
        return Ok(false);
    }
    let mut name = path.file_name().unwrap_or_default().to_owned();
    name.push(".tmp");
    let temp = path.with_file_name(name);
    let done = std::fs::write(&temp, out).and_then(|()| std::fs::rename(&temp, path));
    if done.is_err() {
        let _ = std::fs::remove_file(&temp);
    }
    done.map(|()| true)
}

/// The logger: every record scrubbed ([`scrub`], [`REWORDED`]), the
/// records of [`ONCE`] written once per message.
struct Quiet {
    inner: env_logger::Logger,
    seen: Mutex<HashSet<String>>,
}

impl Quiet {
    fn new(inner: env_logger::Logger) -> Self {
        Self { inner, seen: Mutex::new(HashSet::new()) }
    }
}

impl log::Log for Quiet {
    fn enabled(&self, metadata: &log::Metadata<'_>) -> bool {
        self.inner.enabled(metadata)
    }

    fn log(&self, record: &log::Record<'_>) {
        if !self.inner.matches(record) {
            return;
        }
        let text = match record.args().as_str() {
            Some(s) => Cow::Borrowed(s),
            None => Cow::Owned(record.args().to_string()),
        };
        let Some(text) = reworded(record.target(), text) else {
            return;
        };
        let text = scrub(&text);
        capture(record.level(), record.target(), &text);
        let once = ONCE.iter().any(|t| record.target().starts_with(t));
        if once && !self.seen.lock().unwrap_or_else(PoisonError::into_inner).insert(text.to_string()) {
            return;
        }
        let (level, note) = if once {
            (record.level().max(log::Level::Warn), " (once; repeats are not logged)")
        } else {
            (record.level(), "")
        };
        self.inner.log(
            &log::Record::builder()
                .args(format_args!("{text}{note}"))
                .level(level)
                .target(record.target())
                .module_path(record.module_path())
                .file(record.file())
                .line(record.line())
                .build(),
        );
    }

    fn flush(&self) {
        self.inner.flush();
    }
}

/// A log file that starts over at [`MAX_BYTES`], keeping one old file.
struct Rotating {
    path: PathBuf,
    file: File,
    written: u64,
}

impl Rotating {
    fn open(dir: &Path) -> Option<Self> {
        std::fs::create_dir_all(dir).ok()?;
        let path = dir.join(FILE);
        let file = OpenOptions::new().create(true).append(true).open(&path).ok()?;
        let written = file.metadata().map_or(0, |m| m.len());
        let mut me = Self { path, file, written };
        if me.written >= MAX_BYTES {
            me.rotate();
        }
        Some(me)
    }

    fn rotate(&mut self) {
        let old = self.path.with_file_name(format!("{FILE}.1"));
        let _ = std::fs::remove_file(&old);
        let _ = std::fs::rename(&self.path, &old);
        if let Ok(f) = OpenOptions::new().create(true).append(true).open(&self.path) {
            self.file = f;
            self.written = 0;
        }
    }
}

impl Write for Rotating {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        if self.written >= MAX_BYTES {
            self.rotate();
        }
        let n = self.file.write(buf)?;
        self.written += n as u64;
        Ok(n)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.file.flush()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn starts_over_at_the_limit_and_keeps_one_old_file() {
        let dir = std::env::temp_dir().join(format!("nikgob-log-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut w = Rotating::open(&dir).unwrap();
        let line = vec![b'x'; 1024 * 1024];
        for _ in 0..6 {
            w.write_all(&line).unwrap();
        }
        w.flush().unwrap();
        let old = std::fs::metadata(dir.join(format!("{FILE}.1"))).unwrap().len();
        let new = std::fs::metadata(dir.join(FILE)).unwrap().len();
        assert_eq!(old, MAX_BYTES);
        assert_eq!(new, 1024 * 1024);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A writer the test reads back.
    #[derive(Clone, Default)]
    struct Shared(std::sync::Arc<Mutex<Vec<u8>>>);

    impl Write for Shared {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn a_refused_certificate_is_logged_once_as_a_warning() {
        use log::Log;
        let out = Shared::default();
        let logger = Quiet::new(
            env_logger::Builder::new()
                .parse_filters(FILTER)
                .target(env_logger::Target::Pipe(Box::new(out.clone())))
                .build(),
        );
        let say = |level: log::Level, target: &str, msg: &str| {
            logger.log(&log::Record::builder().args(format_args!("{msg}")).level(level).target(target).build());
        };
        let verifier = "rustls_platform_verifier::verification::windows";
        for _ in 0..3 {
            say(log::Level::Error, verifier, "failed to verify TLS certificate: invalid peer certificate: NotValidForName");
        }
        say(log::Level::Error, verifier, "failed to verify TLS certificate: invalid peer certificate: UnknownIssuer");
        for _ in 0..2 {
            say(log::Level::Warn, "nikgob_runtime::search", "prowlarr check: indexer is unreachable");
        }
        let text = String::from_utf8(out.0.lock().unwrap().clone()).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 4, "{text}");
        assert!(lines[0].contains("WARN") && lines[0].contains("NotValidForName (once; repeats are not logged)"), "{text}");
        assert!(lines[1].contains("WARN") && lines[1].contains("UnknownIssuer"), "{text}");
        assert!(!text.contains("ERROR"), "{text}");
        assert!(lines[2..].iter().all(|l| l.ends_with("indexer is unreachable")), "the app's own records stay as they are");
    }

    #[test]
    fn the_account_and_the_ids_of_other_crates_stay_out_of_the_log() {
        use log::Log;
        let out = Shared::default();
        // Their INFO is off by default; `RUST_LOG` can turn it on.
        let logger = Quiet::new(
            env_logger::Builder::new()
                .parse_filters(&format!("{FILTER},librespot_core=info,librqbit_dht=info"))
                .target(env_logger::Target::Pipe(Box::new(out.clone())))
                .build(),
        );
        let say = |target: &str, msg: &str| {
            logger.log(&log::Record::builder().args(format_args!("{msg}")).level(log::Level::Info).target(target).build());
        };
        say("librespot_core::session", "Authenticated as 'iri5cuexample'");
        say("librespot_core::session", "Country: \"IL\"");
        say("librespot_core::session", "Session closed");
        say("librqbit_dht::dht", &format!("starting up DHT with peer id 2d7251{}", "0a".repeat(17)));
        say("nikgob_runtime::streams", "Authenticated as 'someone' is another target's text");
        let text = String::from_utf8(out.0.lock().unwrap().clone()).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 4, "{text}");
        assert!(lines[0].ends_with("librespot_core::session] Authenticated"), "{text}");
        assert!(lines[1].ends_with("Session closed"), "{text}");
        assert!(lines[2].ends_with("peer id 2d7251..."), "{text}");
        assert!(lines[3].ends_with("another target's text"), "{text}");
        assert!(!text.contains("iri5cu") && !text.contains("Country"), "{text}");
    }

    #[test]
    fn other_crates_log_warnings_only_and_ours_keep_their_level() {
        use log::Log;
        let out = Shared::default();
        let logger = Quiet::new(
            env_logger::Builder::new()
                .parse_filters(FILTER)
                .target(env_logger::Target::Pipe(Box::new(out.clone())))
                .build(),
        );
        let say = |level: log::Level, target: &str, msg: &str| {
            logger.log(&log::Record::builder().args(format_args!("{msg}")).level(level).target(target).build());
        };
        say(log::Level::Info, "symphonia_bundle_mp3::demuxer", "using xing header");
        say(log::Level::Info, "librqbit::session", "added torrent");
        say(log::Level::Warn, "lofty::id3::v2::read", "unknown frame");
        say(log::Level::Warn, "netwatch::netmon::windows", "Full(..)");
        say(log::Level::Warn, "netwatch::interfaces::windows", "NoRoute");
        say(log::Level::Warn, "noq_proto::connection", "failed closing path err=LastOpenPath");
        say(log::Level::Warn, "symphonia_bundle_mp3::layer3", "invalid main_data_begin");
        say(log::Level::Warn, "symphonia_metadata::id3v2", "fatal error reading id3v2 frame");
        say(log::Level::Warn, "librqbit::session", "a torrent warning");
        say(log::Level::Info, "nikgob_runtime::lyrics", "our info");
        say(log::Level::Info, "nikgob::player", "the app's info");
        say(log::Level::Debug, "nikgob_youtube", "youtube debug");
        say(log::Level::Debug, "nikgob_library", "library debug");
        let text = String::from_utf8(out.0.lock().unwrap().clone()).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 4, "{text}");
        assert!(lines[0].ends_with("a torrent warning"), "{text}");
        assert!(lines[1].ends_with("our info"), "{text}");
        assert!(lines[2].ends_with("the app's info"), "{text}");
        assert!(lines[3].ends_with("youtube debug"), "{text}");
    }

    fn home() -> Vec<String> {
        home_spellings(r"C:\Users\Rafael")
    }

    fn clean(text: &str) -> String {
        scrub_with(text, &home()).into_owned()
    }

    #[test]
    fn the_home_dir_becomes_a_tilde_in_every_spelling() {
        assert_eq!(
            clean(r"log at C:\Users\Rafael\AppData\Roaming\nikgob\nikgob.log"),
            r"log at ~\AppData\Roaming\nikgob\nikgob.log"
        );
        assert_eq!(
            clean(r#"opened filename="C:\\Users\\Rafael\\AppData\\Roaming\\nikgob\\session.json""#),
            r#"opened filename="~\\AppData\\Roaming\\nikgob\\session.json""#
        );
        assert_eq!(clean("C:/Users/Rafael/Music/a.flac"), "~/Music/a.flac");
        assert_eq!(clean(r"cannot open C:\Users\Rafael: denied"), "cannot open ~: denied");
        // Another user's folder that starts the same is not the home.
        assert_eq!(clean(r"C:\Users\Rafaela\x"), r"C:\Users\~\x");
        assert_eq!(scrub_with("/home/nik/.config/nikgob", &home_spellings("/home/nik")), "~/.config/nikgob");
        assert!(home_spellings("/").is_empty() && home_spellings(r"C:\").is_empty());
    }

    #[test]
    fn any_users_folder_loses_its_name() {
        assert_eq!(
            clean(r"   at C:\Users\PC\.cargo\registry\src\index.crates.io-1949cf8c6b5b557f\tokio-1.40.0\src\runtime\task\mod.rs:12"),
            r"   at C:\Users\~\.cargo\registry\src\index.crates.io-1949cf8c6b5b557f\tokio-1.40.0\src\runtime\task\mod.rs:12"
        );
        assert_eq!(
            clean(r#"librqbit: filename="C:\\Users\\PC\\AppData\\Roaming\\nikgob\\session.json""#),
            r#"librqbit: filename="C:\\Users\\~\\AppData\\Roaming\\nikgob\\session.json""#
        );
        assert_eq!(clean(r"c:\users\someone\x"), r"c:\users\~\x");
        assert_eq!(clean("/home/builder/.cargo/registry/src"), "/home/~/.cargo/registry/src");
        assert_eq!(clean("/Users/anna/Library/Caches"), "/Users/~/Library/Caches");
        assert_eq!(clean(r"C:\Users\~\AppData"), r"C:\Users\~\AppData");
        assert_eq!(clean(r"log at C:\Users\John Smith\AppData\Roaming\nikgob"), r"log at C:\Users\~\AppData\Roaming\nikgob");
        assert_eq!(clean("/home/bob and /home/al/x"), "/home/~ and /home/~/x");
        assert_eq!(clean(r"C:\Users\PC took 5 ms at D:\x"), r"C:\Users\~ took 5 ms at D:\x");
        for same in ["three users/guests were here", "the users of home pages", r"D:\Music\Users.flac", "/home"] {
            assert_eq!(clean(same), same);
        }
    }

    #[test]
    fn ip_addresses_are_hidden_and_versions_stay() {
        assert_eq!(clean("peer 203.0.113.7:51413 refused"), "peer <ip>:51413 refused");
        assert_eq!(clean("listening on 0.0.0.0:55122"), "listening on <ip>:55122");
        assert_eq!(clean("connected to 198.51.100.20."), "connected to <ip>.");
        for same in ["ONNX Runtime 1.24.4 loaded", "took 0.25 s", "build 1.2.3.4.5", "tag v1.2.3.4", "size 1000.2.3.4"] {
            assert_eq!(clean(same), same);
        }
    }

    #[test]
    fn ipv6_addresses_are_hidden_and_times_and_paths_stay() {
        assert_eq!(clean("peer [2a01:4f8:c17:6a3::2]:6881"), "peer [<ip>]:6881");
        assert_eq!(clean("from 2001:db8::1 now"), "from <ip> now");
        assert_eq!(clean("peer 2001:db8:0:0:0:0:0:1: refused"), "peer <ip>: refused");
        for same in [
            "bound to [::]:55122",
            "at 14:40:15 it stopped",
            "[2026-11-10T14:40:15.123Z INFO  nikgob_runtime::streams::resolve] a::b and face::cafe",
            "librespot_core::session] added: 3 of 12",
        ] {
            assert_eq!(clean(same), same);
        }
    }

    #[test]
    fn email_addresses_are_hidden() {
        assert_eq!(clean("account some.one+tag@mail.example.com is gone"), "account <email> is gone");
        for same in ["tokio@1.40.0", "someone@localhost", "48 kHz @ 24 bit", "see example.com"] {
            assert_eq!(clean(same), same);
        }
    }

    #[test]
    fn a_long_hex_id_is_cut_and_a_track_id_stays() {
        let id = format!("2d7251{}", "0a".repeat(17));
        assert_eq!(clean(&format!("starting up DHT with peer id {id}")), "starting up DHT with peer id 2d7251...");
        assert_eq!(clean(&"AB".repeat(16)), "ABABAB...");
        let short = "a".repeat(31);
        let named = format!("{}g", "ab".repeat(16));
        for same in ["track 3f2b8c1e-7a4d-4e9b-9c1a-5d6e7f8a9b0c", short.as_str(), named.as_str()] {
            assert_eq!(clean(same), same);
        }
    }

    #[test]
    fn mesh_tickets_and_upload_keys_are_redacted() {
        let invite = "nkm1abcdefghijklmnopqrstuvwxyz234567";
        let join = "nkj1ahlvvgabqkyqvn6vjp7nhslea45a5yls6pnkmizfv4bbu2hxa5irumbrgiztiniaaab3wlgd3aaacbgavaasvodublijvumd2gc5bporr4";
        let upper_join = join.to_ascii_uppercase();
        let key = "nklg_0123456789abcdef_secret";
        let scrubbed = clean(&format!("url=nikgob://pair?t={invite} join={join} upper={upper_join} key={key}"));
        assert_eq!(
            scrubbed,
            "url=nikgob://pair?t=nkm1<redacted> join=nkj1<redacted> upper=nkj1<redacted> key=nklg_<redacted>"
        );
        assert_eq!(clean(&scrubbed), scrubbed, "idempotent");
        assert_eq!(clean("short nkj1abc234 stays"), "short nkj1abc234 stays");
        assert_eq!(
            clean(&format!("open?url=https%3A%2F%2Fmusic.nikgob.com%2Fpair%23{invite}")),
            "open?url=https%3A%2F%2Fmusic.nikgob.com%2Fpair%23nkm1<redacted>"
        );
        assert_eq!(clean("mesh: pairing code 042917"), "mesh: pairing code <redacted>");
        assert_eq!(clean("Authorization: Bearer secret-tok"), "Authorization: Bearer <redacted>");
    }

    #[test]
    fn a_plain_record_is_not_copied() {
        for same in ["prowlarr check: indexer is unreachable", "analysis: 12 tracks done in 3.5 s", ""] {
            assert!(matches!(scrub_with(same, &home()), Cow::Borrowed(_)), "{same}");
        }
        assert!(matches!(scrub_with("peer 203.0.113.7", &home()), Cow::Owned(_)));
    }

    #[test]
    fn the_files_of_an_earlier_version_are_scrubbed_in_place() {
        let dir = std::env::temp_dir().join(format!("nikgob-scrub-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let old = concat!(
            "[2026-11-01T10:00:00.000Z INFO  nikgob] music.nikgob 0.0.9 started, log at C:\\Users\\Rafael\\AppData\\Roaming\\nikgob\\nikgob.log\n",
            "[2026-11-01T10:00:01.000Z INFO  librespot_core::session] Authenticated as 'iri5cuexample'\n",
            "[2026-11-01T10:00:01.001Z INFO  librespot_core::session] Country: \"IL\"\n",
            "[2026-11-01T10:00:02.000Z INFO  nikgob_soulseek::client] soulseek: listening on port 2234\n",
        );
        let plain = "[2026-10-30T09:00:00.000Z WARN  nikgob_runtime::search] prowlarr check: indexer is unreachable\n";
        let crash = "--- panic at unix 1 in thread 'main'\n   at C:\\Users\\PC\\.cargo\\registry\\src\\lib.rs:10\n";
        std::fs::write(dir.join(FILE), old).unwrap();
        std::fs::write(dir.join(format!("{FILE}.1")), plain).unwrap();
        std::fs::write(dir.join(CRASH), crash).unwrap();
        scrub_files(&dir, &home());
        assert_eq!(
            std::fs::read_to_string(dir.join(FILE)).unwrap(),
            concat!(
                "[2026-11-01T10:00:00.000Z INFO  nikgob] music.nikgob 0.0.9 started, log at ~\\AppData\\Roaming\\nikgob\\nikgob.log\n",
                "[2026-11-01T10:00:01.000Z INFO  librespot_core::session] Authenticated\n",
                "[2026-11-01T10:00:02.000Z INFO  nikgob_soulseek::client] soulseek: listening on port 2234\n",
            )
        );
        assert_eq!(std::fs::read_to_string(dir.join(format!("{FILE}.1"))).unwrap(), plain);
        assert_eq!(
            std::fs::read_to_string(dir.join(CRASH)).unwrap(),
            "--- panic at unix 1 in thread 'main'\n   at C:\\Users\\~\\.cargo\\registry\\src\\lib.rs:10\n"
        );
        assert!(!scrub_file(&dir.join(FILE), &home()).unwrap(), "a scrubbed file is not written again");
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 3, "nothing is left beside the files");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn log_dir_uses_dedicated_logs_subdir_and_prefers_state_dir() {
        let data = Path::new("/home/user/.local/share/music.nikgob");
        let state = Path::new("/home/user/.local/state/music.nikgob");
        assert_eq!(log_dir_for(Some(state), data), state.join(SUBDIR));
        assert_eq!(log_dir_for(None, data), data.join(SUBDIR));
        assert_eq!(dir().file_name().and_then(|n| n.to_str()), Some(SUBDIR));
    }

    #[test]
    fn legacy_logs_migrate_into_logs_folder_without_overwriting() {
        let root = tempfile::tempdir().unwrap();
        let legacy = root.path().join("data").join(SUBDIR);
        let target = root.path().join("state").join(SUBDIR);
        std::fs::create_dir_all(&legacy).unwrap();
        std::fs::write(legacy.join(FILE), "old main log").unwrap();
        std::fs::write(legacy.join(format!("{FILE}.1")), "old rotated log").unwrap();
        std::fs::write(legacy.join(CRASH), "old crash log").unwrap();
        std::fs::write(legacy.join("music-nikgob-log-20261224-005648.log"), "orphaned export").unwrap();
        // Pre-populate rotated log in target to ensure migration never clobbers it.
        std::fs::create_dir_all(&target).unwrap();
        std::fs::write(target.join(format!("{FILE}.1")), "existing rotated log").unwrap();

        migrate_legacy_logs(&legacy, &target);

        assert!(!legacy.join(FILE).exists());
        assert!(!legacy.join(CRASH).exists());
        assert!(!legacy.join("music-nikgob-log-20261224-005648.log").exists());
        assert_eq!(std::fs::read_to_string(target.join(FILE)).unwrap(), "old main log");
        assert_eq!(std::fs::read_to_string(target.join(CRASH)).unwrap(), "old crash log");
        assert_eq!(
            std::fs::read_to_string(target.join("music-nikgob-log-20261224-005648.log")).unwrap(),
            "orphaned export"
        );
        assert_eq!(std::fs::read_to_string(target.join(format!("{FILE}.1"))).unwrap(), "existing rotated log");

        // A legacy `logs/` dir containing an identical collision, a distinct
        // collision, and a fresh export deduplicates identical files, renames
        // distinct collisions uniquely, and removes the emptied legacy dir.
        let empty_legacy = root.path().join("roaming").join(SUBDIR);
        std::fs::create_dir_all(&empty_legacy).unwrap();
        std::fs::write(empty_legacy.join("music-nikgob-log-20261225-010203.log"), "second export").unwrap();
        std::fs::write(empty_legacy.join("music-nikgob-log-20261224-005648.log"), "orphaned export").unwrap();
        std::fs::write(target.join("music-nikgob-log-20261226-collision.log"), "target export").unwrap();
        std::fs::write(empty_legacy.join("music-nikgob-log-20261226-collision.log"), "legacy distinct export").unwrap();
        migrate_legacy_logs(&empty_legacy, &target);
        assert!(!empty_legacy.exists(), "emptied legacy logs/ directory must be removed");
        assert_eq!(
            std::fs::read_to_string(target.join("music-nikgob-log-20261225-010203.log")).unwrap(),
            "second export"
        );
        assert_eq!(
            std::fs::read_to_string(target.join("music-nikgob-log-20261224-005648.log")).unwrap(),
            "orphaned export"
        );
        assert!(
            !target.join("music-nikgob-log-20261224-005648-legacy.log").exists(),
            "identical collision must deduplicate without creating a -legacy copy"
        );
        assert_eq!(
            std::fs::read_to_string(target.join("music-nikgob-log-20261226-collision.log")).unwrap(),
            "target export"
        );
        assert_eq!(
            std::fs::read_to_string(target.join("music-nikgob-log-20261226-collision-legacy.log")).unwrap(),
            "legacy distinct export"
        );
    }

    #[test]
    fn scrub_files_once_writes_marker_and_skips_repeat_passes() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join(FILE);
        std::fs::write(&file, "peer 203.0.113.7\n").unwrap();
        scrub_files_once(dir.path(), &home());
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "peer <ip>\n");
        assert!(dir.path().join(SCRUB_MARKER).is_file());

        // Overwrite with a sentinel to prove a second startup skips re-reading the log.
        std::fs::write(&file, "peer 198.51.100.1\n").unwrap();
        scrub_files_once(dir.path(), &home());
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "peer 198.51.100.1\n");
    }
}
