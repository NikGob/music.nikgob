//! `nikgobd`: the player without a window (a Raspberry Pi, a server), for
//! `systemd --user`. The same runtime and engine as the app, driven over
//! the API.
//!
//! `nikgobd [--config <file>]` reads a TOML file (default
//! `$XDG_CONFIG_HOME/nikgob/nikgobd.toml`, see [`config::Config`]);
//! `NIKGOBD_*` variables override it. `--print-config` prints an example.
//! It logs to stderr (the journal under systemd) and appends panics to
//! `crash.log` in its data dir; SIGTERM or Ctrl+C stops it as the app
//! quits, its session and prefs saved. `--console` takes commands typed on
//! stdin (the duck, the output, play and pause) for trying it by hand.
//! `nikgobd token <name> [control|full|read] [owner|assistant|agent|guest]`
//! makes a token for the API while the player is stopped and prints it once.
//! `nikgobd pair <ticket>` joins the owner's devices with the ticket of
//! «Добавить устройство» (through the running player, or by itself when it
//! is stopped); `nikgobd pair-code` prints the code the running player
//! shows for «Подключить» on another device.

mod config;
mod console;
mod host;
mod lock;
mod wake;

use std::io::Write;
use std::path::PathBuf;

fn main() {
    let mut asked: Option<PathBuf> = None;
    let mut console = false;
    let mut token: Option<Vec<String>> = None;
    let mut pair: Option<Vec<String>> = None;
    let mut pair_code = false;
    let mut spotify_cmd: Option<(String, Vec<String>)> = None;
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        if let Some((_, words)) = spotify_cmd.as_mut() {
            if a == "--config" {
                match args.next() {
                    Some(p) => asked = Some(PathBuf::from(p)),
                    None => usage("--config needs a file"),
                }
            } else {
                words.push(a);
            }
            continue;
        }
        if let Some(words) = pair.as_mut() {
            if a == "--config" {
                match args.next() {
                    Some(p) => asked = Some(PathBuf::from(p)),
                    None => usage("--config needs a file"),
                }
            } else {
                words.push(a);
            }
            continue;
        }
        if let Some(words) = token.as_mut() {
            if a == "--config" {
                match args.next() {
                    Some(p) => asked = Some(PathBuf::from(p)),
                    None => usage("--config needs a file"),
                }
            } else {
                words.push(a);
            }
            continue;
        }
        match a.as_str() {
            "token" => token = Some(Vec::new()),
            "pair" => pair = Some(Vec::new()),
            "pair-code" => pair_code = true,
            "spotify-login" | "spotify-status" | "spotify-logout" | "spotify-import" => {
                spotify_cmd = Some((a, Vec::new()));
            }
            "--config" => match args.next() {
                Some(p) => asked = Some(PathBuf::from(p)),
                None => usage("--config needs a file"),
            },
            "--console" => console = true,
            "--print-config" => {
                print!("{}", config::EXAMPLE);
                return;
            }
            "--version" => {
                println!("nikgobd {}", env!("CARGO_PKG_VERSION"));
                return;
            }
            other => usage(&format!("unknown argument {other}")),
        }
    }
    let (cfg, from) = match config::load(asked.as_deref()) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("nikgobd: {e}");
            std::process::exit(2);
        }
    };
    if let Some(words) = token {
        make_token(&config::Paths::of(&cfg), &words);
        return;
    }
    if let Some(words) = pair {
        pair_with(&cfg, &words);
        return;
    }
    if pair_code {
        let paths = config::Paths::of(&cfg);
        match nikgob_mesh::read_pair_code(&paths.data) {
            Some(code) => println!("{code}"),
            None => {
                eprintln!("nikgobd: no code: the player is paired already, not running, or its mesh is off");
                std::process::exit(1);
            }
        }
        return;
    }
    if let Some((cmd, words)) = spotify_cmd {
        run_spotify_cmd(&cfg, &cmd, &words);
        return;
    }
    init_log(&cfg.log_filters());
    let paths = config::Paths::of(&cfg);
    log_panics(paths.crash_log.clone());
    log::info!("nikgobd {} starting", env!("CARGO_PKG_VERSION"));
    match &from {
        Some(p) => log::info!("config {}", p.display()),
        None => log::info!("no config file: the defaults"),
    }
    log::info!("data in {}", paths.data.display());

    let host = match host::Host::start(&cfg, paths) {
        Ok(h) => h,
        Err(e) => {
            log::error!("{e}");
            std::process::exit(1);
        }
    };

    let rt = match tokio::runtime::Builder::new_multi_thread().worker_threads(2).thread_name("nikgobd").enable_all().build() {
        Ok(rt) => rt,
        Err(e) => {
            log::error!("tokio: {e}");
            host.shutdown();
            std::process::exit(1);
        }
    };
    let api_wake = nikgob_api::Wake::new();
    {
        let w = api_wake.clone();
        host.wake.add(move || w.wake());
    }
    let api = match nikgob_api::start(nikgob_api::ApiContext {
        runtime: host.runtime.handle(),
        library: host.library.clone(),
        wake: api_wake.clone(),
        media_roots: Vec::new(),
    }) {
        Ok(a) => Some(a),
        Err(e) => {
            log::error!("the API did not start: {e}");
            None
        }
    };
    let mesh = if cfg.mesh {
        let ctx = nikgob_mesh::MeshContext {
            data_dir: host.paths.data.clone(),
            device_name: cfg.name.clone().unwrap_or_else(nikgob_mesh::default_name),
            kind: cfg.mesh_kind(),
            runtime: host.runtime.handle(),
            api: api.as_ref().map(nikgob_api::ApiHandle::local),
            wake: api_wake.clone(),
            version: env!("CARGO_PKG_VERSION").to_owned(),
            headless: true,
            library: Some(host.library.clone()),
        };
        match nikgob_mesh::start(ctx) {
            Ok(m) => Some(m),
            Err(e) => {
                log::error!("the mesh did not start: {e}");
                None
            }
        }
    } else {
        log::info!("mesh off (mesh = true in the config turns it on)");
        None
    };
    rt.block_on(async {
        if console {
            tokio::select! {
                () = stopped() => {}
                () = console::run(&host.runtime) => {}
            }
        } else {
            stopped().await;
        }
    });
    log::info!("stopping");
    // Before the player: the devices still being forgotten are revoked, on
    // disk, before the mesh stops.
    if let Some(m) = mesh {
        m.stop();
    }
    if let Some(a) = api {
        a.stop();
    }
    host.shutdown();
    // Nothing on it is waited for (a blocked read of stdin, a server's
    // last connections): the player has stopped and saved already.
    rt.shutdown_background();
    log::info!("stopped");
}

/// `nikgobd token <name> [preset] [actor]`: a new API token in the data
/// dir's settings.toml (refused while the player runs), printed once.
fn make_token(paths: &config::Paths, words: &[String]) {
    use nikgob_core::settings::{ApiActor, ApiPreset};
    let Some(name) = words.first() else { usage("token needs a name") };
    let preset = match words.get(1).map(String::as_str) {
        None | Some("control") => ApiPreset::Control,
        Some("full") => ApiPreset::Full,
        Some("read") => ApiPreset::Read,
        Some(other) => usage(&format!("unknown preset {other}")),
    };
    let actor = match words.get(2).map(String::as_str) {
        None => match preset {
            ApiPreset::Control => ApiActor::Assistant,
            ApiPreset::Full => ApiActor::Agent,
            ApiPreset::Read => ApiActor::Owner,
        },
        Some("owner") => ApiActor::Owner,
        Some("assistant") => ApiActor::Assistant,
        Some("agent") => ApiActor::Agent,
        Some("guest") => ApiActor::Guest,
        Some(other) => usage(&format!("unknown actor {other}")),
    };
    if words.len() > 3 {
        usage("token takes a name, a preset and an actor");
    }
    if let Err(e) = std::fs::create_dir_all(&paths.data) {
        eprintln!("nikgobd: {}: {e}", paths.data.display());
        std::process::exit(1);
    }
    match nikgob_api::create_token(&paths.settings, &paths.lock, name, preset, actor) {
        Ok(secret) => println!("{secret}"),
        Err(e) => {
            eprintln!("nikgobd: {e}");
            std::process::exit(1);
        }
    }
}

/// `nikgobd pair <ticket>`: through the running player (it holds the data
/// dir's lock), or by itself while it is stopped.
fn pair_with(cfg: &config::Config, words: &[String]) {
    let ticket = match words {
        [t] => t.as_str(),
        [] => usage("pair needs the ticket from \"Add device\""),
        _ => usage("pair takes one ticket"),
    };
    let paths = config::Paths::of(cfg);
    if let Err(e) = std::fs::create_dir_all(&paths.data) {
        eprintln!("nikgobd: {}: {e}", paths.data.display());
        std::process::exit(1);
    }
    let out = match lock::DataLock::acquire(&paths.lock) {
        // Not running: paired here, taken at the next start.
        Ok(_lock) => {
            let name = cfg.name.clone().unwrap_or_else(nikgob_mesh::default_name);
            nikgob_mesh::pair_offline(&paths.data, &name, cfg.mesh_kind(), ticket)
        }
        Err(_) => nikgob_mesh::pair_through_running(&paths.data, ticket, std::time::Duration::from_secs(45)),
    };
    match out {
        Ok(holder) => println!("paired with {holder}"),
        Err(why) => {
            eprintln!("nikgobd: {why}");
            std::process::exit(1);
        }
    }
}

fn usage(problem: &str) -> ! {
    eprintln!("nikgobd: {problem}\nusage: nikgobd [--config <file>] [--console] | token <name> [control|full|read] [owner|assistant|agent|guest] [--config <file>] | pair <ticket> [--config <file>] | pair-code [--config <file>] | spotify-login [--client-id <id>] [--playback] [--config <file>] | spotify-status [--verify] [--audio] [--config <file>] | spotify-import [--config <file>] | spotify-logout [--config <file>] | --print-config | --version");
    std::process::exit(2);
}

fn run_spotify_cmd(cfg: &config::Config, cmd: &str, words: &[String]) {
    use nikgob_core::settings::Settings;
    use nikgob_core::streaming::{Account, LoginInput, StreamService};

    init_log(&cfg.log_filters());
    let paths = config::Paths::of(cfg);
    if let Err(e) = std::fs::create_dir_all(&paths.data) {
        eprintln!("nikgobd: {}: {e}", paths.data.display());
        std::process::exit(1);
    }
    let mut settings = Settings::load(&paths.settings).unwrap_or_default();
    let configured_id = cfg
        .spotify_client_id
        .clone()
        .or_else(|| settings.streaming.spotify_client_id.clone());

    let rt = match tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .thread_name("nikgobd-spotify")
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(e) => {
            eprintln!("nikgobd: tokio: {e}");
            std::process::exit(1);
        }
    };

    rt.block_on(async {
        let spotify = host::build_spotify(&paths.data, configured_id.clone());
        spotify.wait_ready().await;
        match cmd {
            "spotify-login" => {
                let mut client_id: Option<String> = None;
                let mut playback = false;
                let mut i = 0;
                while i < words.len() {
                    match words[i].as_str() {
                        "--playback" => playback = true,
                        "--client-id" => {
                            i += 1;
                            match words.get(i) {
                                Some(v) => client_id = Some(v.trim().to_owned()),
                                None => usage("--client-id needs a 32-character Spotify Client ID"),
                            }
                        }
                        other => usage(&format!("unknown spotify-login option {other}")),
                    }
                    i += 1;
                }
                let input = if playback {
                    LoginInput::Playback
                } else if let Some(id) = client_id.or(configured_id) {
                    LoginInput::PersonalApp { client_id: id }
                } else {
                    eprintln!("nikgobd: pass --client-id <32-char-id> or set NIKGOBD_SPOTIFY_CLIENT_ID");
                    std::process::exit(2);
                };
                let (tx, rx) = tokio::sync::oneshot::channel::<String>();
                std::thread::spawn(move || {
                    let mut line = String::new();
                    if std::io::stdin().read_line(&mut line).is_ok() && !line.trim().is_empty() {
                        let _ = tx.send(line);
                    }
                });
                let port = if playback {
                    nikgob_spotify::PLAYBACK_REDIRECT_PORT
                } else {
                    nikgob_spotify::WEB_REDIRECT_PORT
                };
                let result = spotify
                    .login_headless(
                        input.clone(),
                        |url| {
                            println!("Open this URL in a browser to authorize Spotify:\n\n  {url}\n");
                            println!("Option A (SSH port forward): ssh -L {port}:127.0.0.1:{port} <host>");
                            println!("Option B (no tunnel): after approving, paste the full http://127.0.0.1:{port}/login?code=... URL here and press Enter:");
                            let _ = std::io::stdout().flush();
                        },
                        Some(rx),
                    )
                    .await;
                match result {
                    Ok(()) => {
                        if let LoginInput::PersonalApp { client_id } = input {
                            settings.streaming.spotify_client_id = Some(client_id);
                            let _ = settings.save(&paths.settings);
                        }
                        println!("Spotify sign-in succeeded: {:?}", spotify.account());
                        if !playback {
                            println!("Next step for native audio: run `nikgobd spotify-login --playback`");
                        }
                    }
                    Err(e) => {
                        eprintln!("nikgobd: spotify-login failed: {e}");
                        std::process::exit(1);
                    }
                }
            }
            "spotify-status" => {
                let verify = words.iter().any(|w| w == "--verify");
                let audio = words.iter().any(|w| w == "--audio");
                for w in words {
                    if w != "--verify" && w != "--audio" {
                        usage(&format!("unknown spotify-status option {w}"));
                    }
                }
                let acc = spotify.account();
                match &acc {
                    Account::LoggedIn { name, premium, audio: has_audio } => {
                        println!(
                            "account: logged in as \"{name}\" (premium={premium:?}, audio={has_audio}, client_id_set={})",
                            spotify.personal_client_id().is_some()
                        );
                    }
                    other => {
                        println!(
                            "account: {other:?} (client_id_set={}, playback_grant={})",
                            spotify.personal_client_id().is_some(),
                            spotify.has_playback_grant(),
                        );
                    }
                }
                if verify || audio {
                    if !acc.is_logged_in() && spotify.has_playback_grant() {
                        let pb = spotify.verify_playback_live().await;
                        println!("  playback_user:     {:?}", pb.username);
                        println!("  country:           {:?}", pb.country);
                        println!("  premium:           {:?}", pb.premium);
                        println!("  track_meta:        {:?}", pb.track_meta);
                        println!("  artist_albums:     {:?}", pb.artist_albums);
                        println!("  artist_top:        {:?}", pb.artist_top_tracks);
                        println!("  audio_key_refused: {}", pb.audio_key_refused);
                        println!("  audio_silent:      {:?}", pb.audio);
                        if !pb.ok() {
                            std::process::exit(1);
                        }
                    } else {
                        let check = spotify.verify_live(audio).await;
                        println!("  search:           {:?}", check.search_tracks);
                        println!("  liked_total:      {:?}", check.liked_total);
                        println!("  playlists:        {:?}", check.playlists);
                        println!("  saved_albums:     {:?}", check.saved_albums);
                        println!("  followed_artists: {:?}", check.followed_artists);
                        if let Some(a) = &check.audio {
                            println!("  audio_silent:     {a:?}");
                        }
                        if !check.ok() {
                            std::process::exit(1);
                        }
                    }
                }
            }
            "spotify-import" => {
                if !words.is_empty() {
                    usage("spotify-import takes no extra arguments");
                }
                let _lock = match lock::DataLock::acquire(&paths.lock) {
                    Ok(l) => l,
                    Err(e) => {
                        eprintln!("nikgobd: {e} (stop nikgobd before running spotify-import)");
                        std::process::exit(1);
                    }
                };
                if !spotify.account().is_logged_in() {
                    eprintln!("nikgobd: not logged in to Spotify (run `nikgobd spotify-login` first)");
                    std::process::exit(1);
                }
                let lib = match nikgob_library::Library::open(&paths.db) {
                    Ok(l) => l,
                    Err(e) => {
                        eprintln!("nikgobd: cannot open {}: {e}", paths.db.display());
                        std::process::exit(1);
                    }
                };
                let liked = spotify.liked().await.unwrap_or_else(|e| {
                    eprintln!("nikgobd: liked tracks failed: {e}");
                    Vec::new()
                });
                let mut playlists = Vec::new();
                if let Ok(list) = spotify.my_playlists().await {
                    for p in list {
                        if let Ok(full) = spotify.playlist(&p.id.id).await {
                            playlists.push(full);
                        }
                    }
                }
                let albums = spotify.saved_albums().await.unwrap_or_default();
                let artists = spotify.followed_artists().await.unwrap_or_default();
                match nikgob_import::import_spotify_account(&lib, &liked, &playlists, &albums, &artists) {
                    Ok(r) => {
                        println!(
                            "Spotify import complete: {} tracks ({} new likes), {} albums ({} new), {} followed artists ({} new), {} playlists ({} new)",
                            r.tracks,
                            r.new_tracks_liked,
                            r.albums,
                            r.new_albums_liked,
                            r.artists,
                            r.new_artists_followed,
                            r.playlists,
                            r.new_playlists,
                        );
                    }
                    Err(e) => {
                        eprintln!("nikgobd: import failed: {e}");
                        std::process::exit(1);
                    }
                }
            }
            "spotify-logout" => {
                if !words.is_empty() {
                    usage("spotify-logout takes no extra arguments");
                }
                spotify.logout();
                tokio::time::sleep(std::time::Duration::from_millis(250)).await;
                println!("Spotify signed out.");
            }
            _ => unreachable!(),
        }
    });
}

/// Logs to stderr at the config's level; under systemd, whose journal
/// stamps each line itself, without a time of its own.
fn init_log(filters: &str) {
    let mut b = env_logger::Builder::new();
    b.parse_filters(filters);
    if std::env::var_os("JOURNAL_STREAM").is_some() {
        b.format_timestamp(None);
    }
    b.init();
}

/// Panics (thread, message, place, backtrace) are appended to `crash.log`
/// in the data dir, then logged and handled as usual.
fn log_panics(file: PathBuf) {
    let default = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let at = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        let thread = std::thread::current();
        let report = format!(
            "--- panic at unix {at} in thread '{}'\n{info}\n{}\n",
            thread.name().unwrap_or("?"),
            std::backtrace::Backtrace::force_capture(),
        );
        if let Some(dir) = file.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&file) {
            let _ = f.write_all(report.as_bytes());
        }
        log::error!("{info}");
        default(info);
    }));
}

/// Until SIGTERM (systemd's stop) or Ctrl+C.
async fn stopped() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        match signal(SignalKind::terminate()) {
            Ok(mut term) => {
                tokio::select! {
                    _ = tokio::signal::ctrl_c() => log::info!("interrupted"),
                    _ = term.recv() => log::info!("asked to stop (SIGTERM)"),
                }
            }
            Err(e) => {
                log::warn!("cannot hear SIGTERM: {e}");
                let _ = tokio::signal::ctrl_c().await;
            }
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
        log::info!("interrupted");
    }
}
