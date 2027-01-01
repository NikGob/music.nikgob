//! Opt-in desktop URL protocol handlers (`nikgob://` and `spotify:`) and
//! launch-argument URL detection for opening music links directly in the player.
//!
//! On Windows, registrations live purely under `HKCU\Software\Classes` (no admin
//! privileges needed). Before registering `spotify:`, any pre-existing user-level
//! `HKCU\Software\Classes\spotify\shell\open\command` value is backed up under
//! `HKCU\Software\music.nikgob\PrevSpotifyCommand` and restored cleanly if the
//! user disables the toggle.

#[cfg(windows)]
use std::path::Path;

/// Prefix sent across `fastframe_instance::Slot` when a second launch forwards a URL.
pub const SLOT_OPEN_PREFIX: &str = "open:";
/// Explicit protocol-launch delimiter placed before `"%1"` in OS URL handler
/// registrations so crafted URLs cannot inject internal CLI flags.
pub const OPEN_URL_FLAG: &str = "--open-url";

/// Returns true when the process was launched through the `--open-url` protocol
/// handler (meaning every subsequent argument is strictly data, never an
/// internal mode flag).
pub fn is_open_url_invocation() -> bool {
    std::env::args().nth(1).as_deref() == Some(OPEN_URL_FLAG)
}

/// Returns the first positional CLI argument (or the argument immediately
/// following `--open-url`) that looks like a music URL or URI.
pub fn extract_launch_url() -> Option<String> {
    extract_launch_url_from(std::env::args().skip(1))
}

fn extract_launch_url_from(args: impl IntoIterator<Item = String>) -> Option<String> {
    let mut it = args.into_iter();
    let first = it.next()?;
    if first == OPEN_URL_FLAG {
        let url = it.next()?;
        let trimmed = url.trim();
        return (!trimmed.is_empty() && is_music_launch_url(trimmed)).then(|| trimmed.to_owned());
    }
    for arg in std::iter::once(first).chain(it) {
        let trimmed = arg.trim();
        if trimmed.is_empty() || trimmed.starts_with('-') {
            continue;
        }
        if is_music_launch_url(trimmed) {
            return Some(trimmed.to_owned());
        }
    }
    None
}

fn is_music_launch_url(s: &str) -> bool {
    let clean = s.trim().trim_matches(|c| c == '"' || c == '\'' || c == '<' || c == '>');
    let lower = clean.to_ascii_lowercase();
    if lower.starts_with("nikgob://") || lower.starts_with("spotify:") {
        return true;
    }
    let rest = if let Some(r) = lower.strip_prefix("https://") {
        r
    } else if let Some(r) = lower.strip_prefix("http://") {
        r
    } else {
        return false;
    };
    let (host_port, path_and_query) = match rest.find('/') {
        Some(idx) => (&rest[..idx], &rest[idx + 1..]),
        None => return false,
    };
    let host = host_port.split(':').next().unwrap_or(host_port);
    let path = path_and_query.split(['?', '#']).next().unwrap_or(path_and_query);
    match host {
        "open.spotify.com" | "play.spotify.com" | "music.youtube.com" | "youtu.be" | "www.deezer.com" | "deezer.com"
        | "soundcloud.com" | "www.soundcloud.com" | "m.soundcloud.com"
        | "music.nikgob.com" | "music-api.nikgob.com" => !path.is_empty(),
        "www.youtube.com" | "youtube.com" | "m.youtube.com" => {
            path == "watch"
                || path.starts_with("watch/")
                || path == "playlist"
                || path.starts_with("playlist/")
                || path.starts_with("channel/")
                || path.starts_with("browse/")
                || path.starts_with("shorts/")
        }
        _ => false,
    }
}

#[cfg(windows)]
fn command_for(exe: &Path) -> String {
    format!("\"{}\" {OPEN_URL_FLAG} \"%1\"", exe.display())
}

#[cfg(windows)]
fn legacy_command_for(exe: &Path) -> String {
    format!("\"{}\" \"%1\"", exe.display())
}

/// Returns true if a Windows registry `shell\open\command` string points to any
/// music.nikgob executable (`nikgob.exe` or portable `music.nikgob-<version>.exe`).
#[cfg(any(windows, test))]
fn is_nikgob_command(cmd: &str) -> bool {
    let trimmed = cmd.trim();
    let exe = if let Some(rest) = trimmed.strip_prefix('"') {
        rest.split('"').next().unwrap_or(rest)
    } else {
        trimmed.split_whitespace().next().unwrap_or(trimmed)
    };
    let name = exe
        .rsplit(['\\', '/'])
        .next()
        .unwrap_or(exe)
        .to_ascii_lowercase();
    name == "nikgob.exe" || (name.starts_with("music.nikgob-") && name.ends_with(".exe"))
}

#[cfg(windows)]
mod sys {
    use super::{command_for, is_nikgob_command, legacy_command_for};
    use std::path::Path;
    use windows_registry::CURRENT_USER;

    const BACKUP_ROOT: &str = r"Software\music.nikgob";
    const PREV_SPOTIFY: &str = "PrevSpotifyCommand";

    fn cmd_path(scheme: &str) -> String {
        format!(r"Software\Classes\{scheme}\shell\open\command")
    }

    fn root_path(scheme: &str) -> String {
        format!(r"Software\Classes\{scheme}")
    }

    fn current_cmd(scheme: &str) -> Option<String> {
        CURRENT_USER.open(cmd_path(scheme)).ok()?.get_string("").ok()
    }

    pub fn is_registered(scheme: &str, exe: &Path) -> bool {
        let want = command_for(exe);
        current_cmd(scheme).is_some_and(|cur| cur.eq_ignore_ascii_case(&want))
    }

    pub fn set_registered(scheme: &str, exe: &Path, on: bool) -> Result<(), String> {
        let want = command_for(exe);
        if on {
            // Back up any pre-existing non-nikgob user handler for `spotify:` before replacing it.
            // Refuse to overwrite if backup fails so disabling later can never delete an unbacked handler.
            if scheme.eq_ignore_ascii_case("spotify")
                && let Some(prev) = current_cmd(scheme)
                && !prev.eq_ignore_ascii_case(&want)
                && !is_nikgob_command(&prev)
            {
                let bk = CURRENT_USER
                    .create(BACKUP_ROOT)
                    .map_err(|e| format!("could not back up previous spotify handler: {e}"))?;
                bk.set_string(PREV_SPOTIFY, &prev)
                    .map_err(|e| format!("could not save previous spotify handler: {e}"))?;
            }
            let root = CURRENT_USER.create(root_path(scheme)).map_err(|e| e.to_string())?;
            root.set_string("", format!("URL:{scheme} Protocol"))
                .map_err(|e| e.to_string())?;
            root.set_string("URL Protocol", "").map_err(|e| e.to_string())?;
            let cmd = CURRENT_USER.create(cmd_path(scheme)).map_err(|e| e.to_string())?;
            cmd.set_string("", &want).map_err(|e| e.to_string())?;
            Ok(())
        } else {
            // Only modify or restore if our handler currently owns this scheme
            // (matching current exe, legacy `"%1"`, or a previous portable release exe).
            let legacy = legacy_command_for(exe);
            let is_ours = current_cmd(scheme).is_some_and(|cur| {
                cur.eq_ignore_ascii_case(&want)
                    || cur.eq_ignore_ascii_case(&legacy)
                    || is_nikgob_command(&cur)
            });
            if !is_ours {
                // Another application took over this scheme: do not clobber it;
                // clear any stale backup so we never restore an outdated command later.
                if scheme.eq_ignore_ascii_case("spotify")
                    && let Ok(bk) = CURRENT_USER.options().read().write().open(BACKUP_ROOT)
                {
                    let _ = bk.remove_value(PREV_SPOTIFY);
                }
                return Ok(());
            }
            if scheme.eq_ignore_ascii_case("spotify")
                && let Ok(bk) = CURRENT_USER.options().read().write().open(BACKUP_ROOT)
                && let Ok(prev) = bk.get_string(PREV_SPOTIFY)
            {
                let cmd = CURRENT_USER.create(cmd_path(scheme)).map_err(|e| e.to_string())?;
                cmd.set_string("", &prev).map_err(|e| e.to_string())?;
                let _ = bk.remove_value(PREV_SPOTIFY);
                return Ok(());
            }
            CURRENT_USER.remove_tree(root_path(scheme)).map_err(|e| e.to_string())?;
            Ok(())
        }
    }
}

#[cfg(not(windows))]
mod sys {
    use std::path::Path;

    pub fn is_registered(_scheme: &str, _exe: &Path) -> bool {
        false
    }

    pub fn set_registered(_scheme: &str, _exe: &Path, _on: bool) -> Result<(), String> {
        Err("URL protocol registration is only implemented on Windows".to_owned())
    }
}

/// Applies one opt-in protocol switch (`nikgob:` or `spotify:`) to the OS, once per change.
pub struct Keeper {
    scheme: &'static str,
    applied: Option<bool>,
    refused: Option<bool>,
}

impl Keeper {
    pub fn new(scheme: &'static str, enabled_in_os: Option<bool>) -> Self {
        Self {
            scheme,
            applied: enabled_in_os,
            refused: None,
        }
    }

    /// Reads current system state at startup (returns `None` on non-Windows or demo/beside runs).
    pub fn detect(scheme: &'static str, active: bool) -> Option<bool> {
        if !active || !cfg!(windows) {
            return None;
        }
        let exe = std::env::current_exe().ok()?;
        Some(sys::is_registered(scheme, &exe))
    }

    /// Reconciles an app-owned protocol (`nikgob://`) with the user's pref at startup:
    /// when `wanted` is `true`, ensures the registry points to the current executable
    /// (covering fresh installs and moved binaries) without overriding an explicit opt-out.
    pub fn reconcile(scheme: &'static str, wanted: bool, active: bool) -> Option<bool> {
        if !active || !cfg!(windows) {
            return None;
        }
        let exe = std::env::current_exe().ok()?;
        if wanted && !sys::is_registered(scheme, &exe) {
            if let Err(e) = sys::set_registered(scheme, &exe, true) {
                log::warn!("protocol {scheme} reconcile register: {e}");
            }
        }
        Some(sys::is_registered(scheme, &exe))
    }

    /// Syncs `wanted` with the OS. Returns `Some(actual)` only if the OS refused the change.
    pub fn sync(&mut self, wanted: bool) -> Option<bool> {
        let applied = self.applied.as_mut()?;
        if *applied == wanted {
            self.refused = None;
            return None;
        }
        if self.refused == Some(wanted) {
            return None;
        }
        let exe = match std::env::current_exe() {
            Ok(e) => e,
            Err(e) => {
                log::warn!("protocol {}: current_exe failed: {e}", self.scheme);
                self.refused = Some(wanted);
                return Some(*applied);
            }
        };
        match sys::set_registered(self.scheme, &exe, wanted) {
            Ok(()) => {
                *applied = wanted;
                None
            }
            Err(e) => {
                log::warn!("protocol {} {}: {e}", self.scheme, if wanted { "register" } else { "unregister" });
                self.refused = Some(wanted);
                Some(*applied)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_music_urls_and_ignores_flags() {
        let args = vec![
            "--autostart".into(),
            "spotify:track:4cOdK2wGLETKBW3PvgPWqT".into(),
        ];
        assert_eq!(
            extract_launch_url_from(args).as_deref(),
            Some("spotify:track:4cOdK2wGLETKBW3PvgPWqT")
        );
        assert_eq!(
            extract_launch_url_from(vec!["nikgob://open?url=https%3A%2F%2Fyoutu.be%2FdQw4w9WgXcQ".into()]).as_deref(),
            Some("nikgob://open?url=https%3A%2F%2Fyoutu.be%2FdQw4w9WgXcQ")
        );
        assert_eq!(extract_launch_url_from(vec!["--version".into(), "plain-word".into()]), None);
    }

    #[test]
    fn open_url_flag_takes_only_immediate_url_argument() {
        assert_eq!(
            extract_launch_url_from(vec![
                OPEN_URL_FLAG.into(),
                "nikgob://tv-pair?code=123456".into(),
                "--khinsider-page".into(),
            ])
            .as_deref(),
            Some("nikgob://tv-pair?code=123456")
        );
        assert_eq!(
            extract_launch_url_from(vec![
                OPEN_URL_FLAG.into(),
                "--youtube-login".into(),
                "nikgob://open?url=https://youtu.be/abc".into(),
            ]),
            None,
            "--open-url must inspect strictly the next argument"
        );
        assert_eq!(extract_launch_url_from(vec![OPEN_URL_FLAG.into()]), None);
    }

    #[test]
    fn launch_url_matches_extended_hosts_and_http() {
        for url in [
            "http://open.spotify.com/track/4cOdK2wGLETKBW3PvgPWqT",
            "https://play.spotify.com/album/1DFixLWuPkv3KT3TnV35m3",
            "https://m.youtube.com/watch?v=dQw4w9WgXcQ",
            "https://www.youtube.com/playlist?list=PL12345",
            "https://youtube.com/channel/UC12345",
            "https://youtube.com/shorts/dQw4w9WgXcQ",
            "http://m.soundcloud.com/daft-punk/get-lucky",
            "https://music.nikgob.com/nyan-mp3/digital-castle",
            "https://music.nikgob.com/s/sAfDzH0d",
        ] {
            assert!(is_music_launch_url(url), "expected launch URL to match: {url}");
        }
        assert!(!is_music_launch_url("https://youtube.com/about"));
        assert!(!is_music_launch_url("https://example.com/track/123"));
    }

    #[test]
    fn nikgob_command_matches_portable_release_binaries() {
        assert!(is_nikgob_command(r#""C:\Users\me\AppData\Local\nikgob\nikgob.exe" --open-url "%1""#));
        assert!(is_nikgob_command(r#""D:\Downloads\music.nikgob-0.2.8.exe" --open-url "%1""#));
        assert!(is_nikgob_command(r#""C:\Tools\MUSIC.NIKGOB-0.3.0-dev.EXE" "%1""#));
        assert!(!is_nikgob_command(r#""C:\Users\me\AppData\Roaming\Spotify\Spotify.exe" --uri="%1""#));
        assert!(!is_nikgob_command(r#""C:\Program Files\Other\player.exe" "%1""#));
    }
}
