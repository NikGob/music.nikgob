//! `nikgobd.toml`: where the headless player keeps its data and the music,
//! which output it plays on, whether the heavy background passes run, and
//! how much it logs. Every key is optional; `NIKGOBD_*` variables override
//! the file (a systemd unit's `Environment=`).

use std::path::{Path, PathBuf};

use serde::Deserialize;

/// The example file (`--print-config`), also shipped next to the binary.
pub const EXAMPLE: &str = include_str!("../../../packaging/linux/nikgobd.toml");

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    /// The library database, prefs, session, settings, the lock and `logs/crash.log`.
    /// Default: `$XDG_DATA_HOME/nikgobd`.
    pub data_dir: Option<PathBuf>,
    /// The music: this machine's own copy (`Music/` of the player), not a
    /// folder the desktop app uses. Default: `<data_dir>/Music`.
    pub library_dir: Option<PathBuf>,
    /// The lossless masters. Default: the prefs' (first start:
    /// `<library_dir>/.musiclib/masters`).
    pub masters_dir: Option<PathBuf>,
    /// The output: a device name as the player lists it or, on Linux, a
    /// PulseAudio sink name (`alsa_output.usb-…analog-stereo`). Set here,
    /// it is chosen at every start; unset, the last one chosen over the API
    /// stays (or the system default).
    pub output_device: Option<String>,
    /// The sound analysis and the file checks in the background. Off by
    /// default: a Raspberry Pi gets their results from the PC.
    pub background_compute: bool,
    /// Optional startup override for the automatic update switch saved in prefs.
    pub auto_update: Option<bool>,
    /// env_logger filters: `info`, `debug`, `info,nikgob_runtime=debug`.
    pub log: String,
    /// The local API (REST, `/docs`): on by default, it is how this player
    /// is driven. Written into `[api]` of the data dir's settings.toml at
    /// every start.
    pub api: bool,
    /// Listen on exactly this address (`192.168.0.157`); unset: this
    /// machine only (127.0.0.1), or what settings.toml says.
    pub api_address: Option<String>,
    /// The API's port; unset: settings.toml's (47210 by default).
    pub api_port: Option<u16>,
    /// The owner's devices: found on the home network, paired once
    /// (`nikgobd pair <ticket>`, or the code of `nikgobd pair-code`). On by
    /// default.
    pub mesh: bool,
    /// This device's name for the others; unset: the computer's name.
    pub name: Option<String>,
    /// What it is: `pi`, `server`, `pc`, `tv`, `phone`; unset: `pi` on a
    /// 64-bit ARM Linux, else `server`.
    pub kind: Option<String>,
    /// Optional Spotify personal app Client ID (written to settings.toml
    /// `[streaming]`). Can also be set via `NIKGOBD_SPOTIFY_CLIENT_ID` or
    /// `nikgobd spotify-login --client-id <ID>`.
    pub spotify_client_id: Option<String>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            data_dir: None,
            library_dir: None,
            masters_dir: None,
            output_device: None,
            background_compute: false,
            auto_update: None,
            log: "info".to_owned(),
            api: true,
            api_address: None,
            api_port: None,
            mesh: true,
            name: None,
            kind: None,
            spotify_client_id: None,
        }
    }
}

impl Config {
    /// Effective `env_logger` filter string: silences harmless third-party
    /// noise unless the caller configured those targets explicitly.
    pub fn log_filters(&self) -> String {
        let mut prefix = Vec::new();
        if !self.log.contains("netwatch") {
            prefix.push("netwatch::netmon::windows=error");
            prefix.push("netwatch::interfaces::windows=error");
        }
        if !self.log.contains("noq_proto") {
            prefix.push("noq_proto::connection=error");
        }
        if !self.log.contains("symphonia_bundle_mp3") {
            prefix.push("symphonia_bundle_mp3::layer3=error");
        }
        if !self.log.contains("symphonia_metadata") {
            prefix.push("symphonia_metadata::id3v2=error");
        }
        if !self.log.contains("iroh::socket::transports") && !self.log.contains("iroh=") {
            prefix.push("iroh=warn");
        }
        if !self.log.contains("tracing::span") && !self.log.contains("tracing=") {
            prefix.push("tracing::span=warn");
        }
        let trimmed = self.log.trim();
        if prefix.is_empty() {
            trimmed.to_owned()
        } else if trimmed.is_empty() {
            prefix.join(",")
        } else {
            format!("{},{trimmed}", prefix.join(","))
        }
    }

    /// The kind of device this is ([`Config::kind`], else by the machine).
    pub fn mesh_kind(&self) -> nikgob_view::MeshKind {
        self.kind.as_deref().and_then(nikgob_view::MeshKind::parse).unwrap_or(if cfg!(all(target_os = "linux", target_arch = "aarch64")) {
            nikgob_view::MeshKind::Pi
        } else {
            nikgob_view::MeshKind::Server
        })
    }

    /// Whether this headless daemon supports interactive MCP approval dialogs.
    /// Always `false`: clients must use a token created via `nikgobd token`
    /// and passed in `NIKGOB_TOKEN`.
    pub const fn interactive_pairing(&self) -> bool {
        false
    }
}

/// `$XDG_CONFIG_HOME/nikgob/nikgobd.toml` (`~/.config/nikgob/nikgobd.toml`).
pub fn default_path() -> Option<PathBuf> {
    directories::BaseDirs::new().map(|d| d.config_dir().join("nikgob").join("nikgobd.toml"))
}

/// `$XDG_DATA_HOME/nikgobd` (`~/.local/share/nikgobd`).
pub fn default_data_dir() -> PathBuf {
    directories::BaseDirs::new().map_or_else(|| PathBuf::from("nikgobd-data"), |d| d.data_dir().join("nikgobd"))
}

/// Reads the config: `asked` (`--config`) must exist; the default file may
/// be missing (everything default then). The environment goes over it.
/// Returns the config and the file it came from, if any.
pub fn load(asked: Option<&Path>) -> Result<(Config, Option<PathBuf>), String> {
    let (path, must) = match asked {
        Some(p) => (Some(p.to_owned()), true),
        None => (default_path(), false),
    };
    let mut cfg = Config::default();
    let mut from = None;
    if let Some(path) = path {
        match std::fs::read_to_string(&path) {
            Ok(text) => {
                cfg = parse(&text).map_err(|e| format!("{}: {e}", path.display()))?;
                from = Some(path);
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound && !must => {}
            Err(e) => return Err(format!("{}: {e} (an example: nikgobd --print-config)", path.display())),
        }
    }
    apply_env(&mut cfg, |k| std::env::var(k).ok());
    Ok((cfg, from))
}

/// The config in a file's text, its paths with `~` expanded.
pub fn parse(text: &str) -> Result<Config, String> {
    let mut cfg: Config = toml::from_str(text).map_err(|e| e.to_string())?;
    let home = directories::BaseDirs::new().map(|d| d.home_dir().to_owned());
    for p in [&mut cfg.data_dir, &mut cfg.library_dir, &mut cfg.masters_dir].into_iter().flatten() {
        *p = expand_home(p, home.as_deref());
    }
    cfg.output_device = cfg.output_device.map(|d| d.trim().to_owned()).filter(|d| !d.is_empty());
    cfg.name = cfg.name.map(|n| n.trim().to_owned()).filter(|n| !n.is_empty());
    cfg.spotify_client_id = cfg
        .spotify_client_id
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty());
    if let Some(k) = &cfg.kind
        && nikgob_view::MeshKind::parse(k).is_none()
    {
        return Err(format!("kind = \"{k}\": one of pi, server, pc, tv, phone"));
    }
    Ok(cfg)
}

/// `NIKGOBD_DATA_DIR`, `NIKGOBD_LIBRARY_DIR`, `NIKGOBD_MASTERS_DIR`,
/// `NIKGOBD_OUTPUT_DEVICE`, `NIKGOBD_BACKGROUND_COMPUTE` (`1`/`0`,
/// `true`/`false`), `NIKGOBD_AUTO_UPDATE`, `NIKGOBD_LOG`, `NIKGOBD_NAME` and `NIKGOBD_MESH` over
/// the file; an empty value is none.
pub fn apply_env(cfg: &mut Config, var: impl Fn(&str) -> Option<String>) {
    let var = |k: &str| var(k).map(|v| v.trim().to_owned()).filter(|v| !v.is_empty());
    if let Some(v) = var("NIKGOBD_DATA_DIR") {
        cfg.data_dir = Some(PathBuf::from(v));
    }
    if let Some(v) = var("NIKGOBD_LIBRARY_DIR") {
        cfg.library_dir = Some(PathBuf::from(v));
    }
    if let Some(v) = var("NIKGOBD_MASTERS_DIR") {
        cfg.masters_dir = Some(PathBuf::from(v));
    }
    if let Some(v) = var("NIKGOBD_OUTPUT_DEVICE") {
        cfg.output_device = Some(v);
    }
    if let Some(v) = var("NIKGOBD_BACKGROUND_COMPUTE") {
        match v.to_ascii_lowercase().as_str() {
            "1" | "true" | "yes" | "on" => cfg.background_compute = true,
            "0" | "false" | "no" | "off" => cfg.background_compute = false,
            other => eprintln!("NIKGOBD_BACKGROUND_COMPUTE={other}: not a yes or no, left as it was"),
        }
    }
    if let Some(v) = var("NIKGOBD_AUTO_UPDATE") {
        match v.to_ascii_lowercase().as_str() {
            "1" | "true" | "yes" | "on" => cfg.auto_update = Some(true),
            "0" | "false" | "no" | "off" => cfg.auto_update = Some(false),
            other => eprintln!("NIKGOBD_AUTO_UPDATE={other}: not a yes or no, left as it was"),
        }
    }
    if let Some(v) = var("NIKGOBD_LOG") {
        cfg.log = v;
    }
    if let Some(v) = var("NIKGOBD_NAME") {
        cfg.name = Some(v);
    }
    if let Some(v) = var("NIKGOBD_MESH") {
        match v.to_ascii_lowercase().as_str() {
            "1" | "true" | "yes" | "on" => cfg.mesh = true,
            "0" | "false" | "no" | "off" => cfg.mesh = false,
            other => eprintln!("NIKGOBD_MESH={other}: not a yes or no, left as it was"),
        }
    }
    if let Some(v) = var("NIKGOBD_SPOTIFY_CLIENT_ID") {
        cfg.spotify_client_id = Some(v);
    }
}

/// `~/x` under the home dir; anything else as it is.
fn expand_home(p: &Path, home: Option<&Path>) -> PathBuf {
    match (p.strip_prefix("~"), home) {
        (Ok(rest), Some(home)) => home.join(rest),
        _ => p.to_owned(),
    }
}

/// Where everything of one data dir lives.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Paths {
    pub data: PathBuf,
    pub library_dir: PathBuf,
    pub masters_dir: Option<PathBuf>,
    pub db: PathBuf,
    pub prefs: PathBuf,
    pub settings: PathBuf,
    pub crash_log: PathBuf,
    pub lock: PathBuf,
}

impl Paths {
    pub fn of(cfg: &Config) -> Self {
        let data = cfg.data_dir.clone().unwrap_or_else(default_data_dir);
        Self {
            library_dir: cfg.library_dir.clone().unwrap_or_else(|| data.join("Music")),
            masters_dir: cfg.masters_dir.clone(),
            db: data.join("library.sqlite"),
            prefs: data.join("prefs.json"),
            settings: data.join("settings.toml"),
            crash_log: data.join("logs").join("crash.log"),
            lock: data.join("nikgobd.lock"),
            data,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;

    #[test]
    fn the_example_file_parses_to_the_pi_setup() {
        let cfg = parse(EXAMPLE).expect("the example is valid");
        assert_eq!(cfg.output_device, None, "no sound choice comes with the example: a fresh device plays on its default output");
        assert!(!cfg.background_compute);
        assert_eq!(cfg.log, "info");
        assert!(cfg.mesh);
        assert!(!cfg.interactive_pairing());
        assert!(!Config::default().interactive_pairing());
        assert_eq!(cfg.name.as_deref(), Some("Raspberry Pi"));
        assert_eq!(cfg.mesh_kind(), nikgob_view::MeshKind::Pi);
    }

    #[test]
    fn automatic_updates_use_saved_prefs_unless_overridden() {
        assert_eq!(parse(EXAMPLE).unwrap().auto_update, None);
        for enabled in [true, false] {
            let mut cfg = parse(&format!("auto_update = {enabled}")).unwrap();
            assert_eq!(cfg.auto_update, Some(enabled));
            for value in ["maybe", "", "  "] {
                apply_env(&mut cfg, |k| (k == "NIKGOBD_AUTO_UPDATE").then(|| value.to_owned()));
                assert_eq!(cfg.auto_update, Some(enabled));
            }
            for (value, want) in [
                ("1", true), ("0", false), ("TRUE", true), ("false", false),
                (" yes ", true), ("no", false), ("On", true), ("off", false),
            ] {
                apply_env(&mut cfg, |k| (k == "NIKGOBD_AUTO_UPDATE").then(|| value.to_owned()));
                assert_eq!(cfg.auto_update, Some(want));
            }
        }
    }

    #[test]
    fn the_mesh_keys() {
        let cfg = parse("mesh = false\nname = \"  Кухня \"\nkind = \"server\"\n").unwrap();
        assert!(!cfg.mesh);
        assert_eq!(cfg.name.as_deref(), Some("Кухня"));
        assert_eq!(cfg.mesh_kind(), nikgob_view::MeshKind::Server);
        assert!(parse("kind = \"fridge\"").is_err());
        assert_eq!(parse("name = \" \"").unwrap().name, None);
        let mut cfg = Config::default();
        apply_env(&mut cfg, |k| match k {
            "NIKGOBD_NAME" => Some("Второй".to_owned()),
            "NIKGOBD_MESH" => Some("off".to_owned()),
            _ => None,
        });
        assert_eq!(cfg.name.as_deref(), Some("Второй"));
        assert!(!cfg.mesh);
    }

    #[test]
    fn an_empty_file_is_all_defaults() {
        let cfg = parse("").unwrap();
        assert_eq!(cfg, Config::default());
        assert!(!cfg.background_compute, "off unless asked");
        let paths = Paths::of(&Config { data_dir: Some(PathBuf::from("/d")), ..Config::default() });
        assert_eq!(paths.library_dir, PathBuf::from("/d").join("Music"));
        assert_eq!(paths.db, PathBuf::from("/d").join("library.sqlite"));
        assert_eq!(paths.prefs, PathBuf::from("/d").join("prefs.json"));
        assert_eq!(paths.crash_log, PathBuf::from("/d").join("logs").join("crash.log"));
        assert_eq!(paths.lock, PathBuf::from("/d").join("nikgobd.lock"));
        assert_eq!(paths.masters_dir, None);
    }

    #[test]
    fn a_key_it_does_not_know_is_an_error() {
        assert!(parse("output = \"x\"").is_err());
        assert!(parse("background_compute = \"maybe\"").is_err());
    }

    #[test]
    fn the_environment_goes_over_the_file() {
        let mut cfg = parse("library_dir = \"/srv/music\"\noutput_device = \"a\"\nbackground_compute = true\n").unwrap();
        let env: HashMap<&str, &str> = [
            ("NIKGOBD_OUTPUT_DEVICE", "alsa_output.usb-x.analog-stereo"),
            ("NIKGOBD_BACKGROUND_COMPUTE", "0"),
            ("NIKGOBD_LOG", "debug"),
            ("NIKGOBD_DATA_DIR", ""),
        ]
        .into_iter()
        .collect();
        apply_env(&mut cfg, |k| env.get(k).map(|v| (*v).to_owned()));
        assert_eq!(cfg.output_device.as_deref(), Some("alsa_output.usb-x.analog-stereo"));
        assert!(!cfg.background_compute);
        assert_eq!(cfg.log, "debug");
        assert_eq!(cfg.data_dir, None, "an empty value is none");
        assert_eq!(cfg.library_dir, Some(PathBuf::from("/srv/music")), "untouched");
        // A word that is no yes or no leaves the switch.
        apply_env(&mut cfg, |k| (k == "NIKGOBD_BACKGROUND_COMPUTE").then(|| "perhaps".to_owned()));
        assert!(!cfg.background_compute);
        apply_env(&mut cfg, |k| (k == "NIKGOBD_BACKGROUND_COMPUTE").then(|| "On".to_owned()));
        assert!(cfg.background_compute);
    }

    #[test]
    fn a_tilde_is_the_home_dir() {
        let home = Path::new("/home/nik");
        assert_eq!(expand_home(Path::new("~/music"), Some(home)), PathBuf::from("/home/nik/music"));
        assert_eq!(expand_home(Path::new("/mnt/ssd"), Some(home)), PathBuf::from("/mnt/ssd"));
        assert_eq!(expand_home(Path::new("~/music"), None), PathBuf::from("~/music"));
        // A blank device is no device.
        assert_eq!(parse("output_device = \"  \"").unwrap().output_device, None);
    }

    #[test]
    fn log_filters_silence_netwatch_windows_warnings_unless_overridden() {
        let cfg = Config::default();
        assert_eq!(
            cfg.log_filters(),
            "netwatch::netmon::windows=error,netwatch::interfaces::windows=error,noq_proto::connection=error,symphonia_bundle_mp3::layer3=error,symphonia_metadata::id3v2=error,iroh=warn,tracing::span=warn,info"
        );
        let custom = Config { log: "debug,netwatch::netmon::windows=warn".into(), ..Config::default() };
        assert_eq!(
            custom.log_filters(),
            "noq_proto::connection=error,symphonia_bundle_mp3::layer3=error,symphonia_metadata::id3v2=error,iroh=warn,tracing::span=warn,debug,netwatch::netmon::windows=warn"
        );
        let all = Config {
            log: "debug,netwatch::netmon::windows=warn,noq_proto=warn,symphonia_bundle_mp3=warn,symphonia_metadata=warn,iroh=debug,tracing::span=debug".into(),
            ..Config::default()
        };
        assert_eq!(
            all.log_filters(),
            "debug,netwatch::netmon::windows=warn,noq_proto=warn,symphonia_bundle_mp3=warn,symphonia_metadata=warn,iroh=debug,tracing::span=debug"
        );
    }

    #[test]
    fn spotify_client_id_parses_and_env_overrides() {
        let mut cfg = parse("spotify_client_id = \"  abc123  \"\n").unwrap();
        assert_eq!(cfg.spotify_client_id.as_deref(), Some("abc123"));
        apply_env(&mut cfg, |k| {
            (k == "NIKGOBD_SPOTIFY_CLIENT_ID").then(|| "env-id".to_owned())
        });
        assert_eq!(cfg.spotify_client_id.as_deref(), Some("env-id"));
    }
}
