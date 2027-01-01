//! `nikgobd`: the player without a window (a Raspberry Pi, a server), for
//! `systemd --user`. The same runtime and engine as the app, driven over
//! the API.
//!
//! `nikgobd [--config <file>]` reads a TOML file (default
//! `$XDG_CONFIG_HOME/nikgob/nikgobd.toml`, see [`config::Config`]);
//! `NIKGOBD_*` variables override it. `--print-config` prints an example.
//! It logs to stderr (the journal under systemd) and appends panics to
//! `logs/crash.log` in its data dir; SIGTERM or Ctrl+C stops it as the app
//! quits, its session and prefs saved. `--console` takes commands typed on
//! stdin (the duck, the output, play and pause) for trying it by hand.
//! `nikgobd token <name> [control|full|read] [owner|assistant|agent|guest]`
//! makes a token for the API while the player is stopped and prints it once.
//! `nikgobd pair [--replace] <ticket>` joins the owner's devices with the ticket of
//! «Добавить устройство» (through the running player, or by itself when it
//! is stopped); `nikgobd leave` leaves the current mesh ring; `nikgobd admit
//! <nkj1> [owner|guest]` admits another device by its join ticket; `nikgobd
//! pair-code` prints the 6-digit code and `nikgobd join-ticket` prints the
//! `nkj1...` join ticket the running unpaired player exposes.

mod config;
mod console;
mod host;
mod lock;
mod updater;
mod wake;

use std::io::Write;
use std::path::{Path, PathBuf};

#[cfg(feature = "mimalloc")]
#[global_allocator]
static ALLOCATOR: mimalloc::MiMalloc = mimalloc::MiMalloc;

/// Maximum retained size of `logs/crash.log` (1 MiB).
const CRASH_LOG_MAX_BYTES: u64 = 1024 * 1024;

fn main() {
    let allocator_tuned = nikgob_runtime::tune_allocator();
    let raw_args: Vec<std::ffi::OsString> = std::env::args_os().skip(1).collect();
    let initial_exe = std::env::current_exe().ok();
    let _ = rustls::crypto::ring::default_provider().install_default();
    let mut asked: Option<PathBuf> = None;
    let mut console = false;
    let mut token: Option<Vec<String>> = None;
    let mut pair: Option<Vec<String>> = None;
    let mut admit: Option<Vec<String>> = None;
    let mut leave = false;
    let mut pair_code = false;
    let mut join_ticket = false;
    let mut spotify_cmd: Option<(String, Vec<String>)> = None;
    let mut args = raw_args.iter().map(|arg| arg.to_string_lossy().into_owned());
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
        if let Some(words) = admit.as_mut() {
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
            "admit" => admit = Some(Vec::new()),
            "leave" => leave = true,
            "pair-code" => pair_code = true,
            "join-ticket" => join_ticket = true,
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
    if let Some(words) = admit {
        admit_with(&cfg, &words);
        return;
    }
    if leave {
        leave_ring(&cfg);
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
    if join_ticket {
        let paths = config::Paths::of(&cfg);
        match nikgob_mesh::read_join_ticket(&paths.data) {
            Some(ticket) => println!("{ticket}"),
            None => {
                eprintln!("nikgobd: no join ticket: the player is paired already, not running, or has no LAN address");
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
    migrate_legacy_crash_log(&paths.data, &paths.crash_log);
    log_panics(paths.crash_log.clone());
    log::info!("nikgobd {} starting", env!("CARGO_PKG_VERSION"));
    if allocator_tuned {
        log::debug!("allocator: mimalloc tuned for low-RSS headless operation");
    }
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

    if let Some(exe) = &initial_exe {
        updater::cleanup_old_binaries(exe);
    }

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
    let api = match nikgob_api::start_with_options(
        nikgob_api::ApiContext {
            runtime: host.runtime.handle(),
            library: host.library.clone(),
            wake: api_wake.clone(),
            media_roots: Vec::new(),
        },
        nikgob_api::ApiOptions { interactive_pairing: cfg.interactive_pairing() },
    ) {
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
    let stop_seen = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let (stop_tx, mut stop_rx) = tokio::sync::watch::channel(false);
    {
        let seen = stop_seen.clone();
        rt.spawn(async move {
            stopped().await;
            seen.store(true, std::sync::atomic::Ordering::Release);
            let _ = stop_tx.send(true);
        });
    }
    let mut wake_rx = api_wake.subscribe();
    // Include a request published while the API and Mesh were starting.
    wake_rx.mark_changed();
    let restart_exe = rt.block_on(async {
        let stop = async {
            let _ = stop_rx.wait_for(|c| *c).await;
        };
        let input = console::run(&host.runtime);
        tokio::pin!(stop, input);
        let trim_every = std::time::Duration::from_secs(600);
        let mut mem_trim = tokio::time::interval_at(tokio::time::Instant::now() + trim_every, trim_every);
        mem_trim.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut last_install_id = 0;
        loop {
            tokio::select! {
                biased;
                () = &mut stop => break None,
                () = &mut input, if console => break None,
                _ = mem_trim.tick() => {
                    let lib = host.library.clone();
                    let _ = tokio::task::spawn_blocking(move || {
                        lib.release_memory();
                        nikgob_runtime::release_thread_memory();
                    })
                    .await;
                    nikgob_runtime::release_thread_memory();
                    continue;
                }
                wake = wake_rx.changed() => if wake.is_err() { break None },
            }
            let request = {
                let state = host.runtime.state();
                state.install_update.as_ref().filter(|req| req.id != last_install_id).cloned()
            };
            let Some(req) = request else { continue };
            last_install_id = req.id;
            let version = req.version.clone();
            let target = initial_exe.clone();
            // Once the swap starts, finish it before releasing the data lock,
            // while still observing SIGTERM/SIGINT so a stop request exits
            // cleanly after the swap instead of calling reexec_self.
            let mut task = tokio::task::spawn_blocking(move || {
                let exe = target.ok_or_else(|| "cannot locate the running executable".to_owned())?;
                updater::apply_daemon_update(&req, &exe)
            });
            let mut stop_requested = false;
            let result = tokio::select! {
                biased;
                () = &mut stop => {
                    stop_requested = true;
                    task.await
                }
                res = &mut task => res,
            }
            .unwrap_or_else(|e| Err(format!("installer task failed: {e}")));
            match result {
                Ok(exe) => {
                    if stop_requested {
                        log::info!("nikgobd: updated to v{version}, stopping on signal instead of restarting");
                        break None;
                    }
                    log::info!("nikgobd: updated to v{version}, restarting...");
                    tokio::select! {
                        biased;
                        () = &mut stop => {
                            log::info!("nikgobd: stop signal received before restart; exiting cleanly");
                            break None;
                        }
                        () = tokio::time::sleep(std::time::Duration::from_millis(300)) => break Some(exe),
                    }
                }
                Err(reason) => {
                    log::error!("nikgobd: update failed: {reason}");
                    if stop_requested {
                        break None;
                    }
                    host.runtime.send(nikgob_view::Command::UpdateInstallFailed(reason));
                }
            }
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
    if let Some(exe) = restart_exe {
        rt.shutdown_timeout(std::time::Duration::from_secs(2));
        if stop_seen.load(std::sync::atomic::Ordering::Acquire) {
            log::info!("nikgobd: stop signal received during shutdown; exiting without restart");
            log::info!("stopped");
            return;
        }
        updater::reexec_self(&exe, &raw_args);
    }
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

fn parse_pair_args(words: &[String]) -> Result<(&str, bool, bool), &'static str> {
    let mut replace = false;
    let mut merge = false;
    let mut ticket: Option<&str> = None;
    for w in words {
        if w == "--replace" {
            replace = true;
        } else if w == "--merge" {
            merge = true;
        } else if w.starts_with("--") {
            return Err("unknown pair option (expected --replace or --merge)");
        } else if ticket.is_none() {
            ticket = Some(w.as_str());
        } else {
            return Err("pair takes one ticket");
        }
    }
    match ticket {
        Some(t) if !(replace && merge) => Ok((t, replace, merge)),
        Some(_) => Err("pair options --replace and --merge cannot be combined"),
        None => Err("pair needs the ticket from \"Add device\""),
    }
}

fn parse_admit_args(words: &[String]) -> Result<(&str, nikgob_view::MeshScope), &'static str> {
    let Some(ticket) = words.first().map(String::as_str) else {
        return Err("admit needs a join ticket (nkj1...)");
    };
    let scope = match words.get(1).map(String::as_str) {
        None | Some("owner") => nikgob_view::MeshScope::Owner,
        Some("guest") => nikgob_view::MeshScope::Guest,
        Some(_) => return Err("admit scope must be owner or guest"),
    };
    if words.len() > 2 {
        return Err("admit takes a join ticket and an optional scope (owner|guest)");
    }
    Ok((ticket, scope))
}

/// `nikgobd pair [--replace] <ticket>`: through the running player (it holds
/// the data dir's lock), or by itself while it is stopped.
fn pair_with(cfg: &config::Config, words: &[String]) {
    let (ticket, replace, merge) = match parse_pair_args(words) {
        Ok(v) => v,
        Err(why) => usage(why),
    };
    let paths = config::Paths::of(cfg);
    if let Err(e) = std::fs::create_dir_all(&paths.data) {
        eprintln!("nikgobd: {}: {e}", paths.data.display());
        std::process::exit(1);
    }
    let out = match lock::DataLock::acquire(&paths.lock) {
        // Not running: paired here, taken at the next start.
        Ok(_lock) if merge => {
            let name = cfg.name.clone().unwrap_or_else(nikgob_mesh::default_name);
            nikgob_mesh::pair_offline_merging(&paths.data, &name, cfg.mesh_kind(), ticket)
        }
        Ok(_lock) => {
            let name = cfg.name.clone().unwrap_or_else(nikgob_mesh::default_name);
            nikgob_mesh::pair_offline_replacing(&paths.data, &name, cfg.mesh_kind(), ticket, replace)
        }
        Err(_) if merge => nikgob_mesh::pair_through_running_merging(
            &paths.data,
            ticket,
            std::time::Duration::from_secs(45),
        ),
        Err(_) => nikgob_mesh::pair_through_running_replacing(
            &paths.data,
            ticket,
            replace,
            std::time::Duration::from_secs(45),
        ),
    };
    match out {
        Ok(holder) => println!("paired with {holder}"),
        Err(why) => {
            eprintln!("nikgobd: {why}");
            std::process::exit(1);
        }
    }
}

/// `nikgobd leave`: leaves the current mesh ring (through the running daemon
/// or offline while stopped).
fn leave_ring(cfg: &config::Config) {
    let paths = config::Paths::of(cfg);
    if let Err(e) = std::fs::create_dir_all(&paths.data) {
        eprintln!("nikgobd: {}: {e}", paths.data.display());
        std::process::exit(1);
    }
    let out = match lock::DataLock::acquire(&paths.lock) {
        Ok(_lock) => nikgob_mesh::leave_offline(&paths.data)
            .map(|had| if had { "left".to_owned() } else { "not paired".to_owned() }),
        Err(_) => nikgob_mesh::leave_through_running(&paths.data, std::time::Duration::from_secs(15)),
    };
    match out {
        Ok(msg) => println!("{msg}"),
        Err(why) => {
            eprintln!("nikgobd: {why}");
            std::process::exit(1);
        }
    }
}

/// `nikgobd admit <nkj1> [owner|guest]`: admits another device by its join
/// ticket (through the running daemon or offline while stopped).
fn admit_with(cfg: &config::Config, words: &[String]) {
    let (ticket, scope) = match parse_admit_args(words) {
        Ok(v) => v,
        Err(why) => usage(why),
    };
    let paths = config::Paths::of(cfg);
    if let Err(e) = std::fs::create_dir_all(&paths.data) {
        eprintln!("nikgobd: {}: {e}", paths.data.display());
        std::process::exit(1);
    }
    let out = match lock::DataLock::acquire(&paths.lock) {
        Ok(_lock) => {
            let name = cfg.name.clone().unwrap_or_else(nikgob_mesh::default_name);
            nikgob_mesh::admit_offline(&paths.data, &name, cfg.mesh_kind(), ticket, scope)
        }
        Err(_) => nikgob_mesh::admit_through_running(
            &paths.data,
            ticket,
            scope,
            std::time::Duration::from_secs(45),
        ),
    };
    match out {
        Ok(peer) => println!("admitted {peer}"),
        Err(why) => {
            eprintln!("nikgobd: {why}");
            std::process::exit(1);
        }
    }
}

fn usage(problem: &str) -> ! {
    eprintln!("nikgobd: {problem}\nusage: nikgobd [--config <file>] [--console] | token <name> [control|full|read] [owner|assistant|agent|guest] [--config <file>] | pair [--replace|--merge] <ticket> [--config <file>] | leave [--config <file>] | admit <nkj1> [owner|guest] [--config <file>] | pair-code [--config <file>] | join-ticket [--config <file>] | spotify-login [--client-id <id>] [--playback] [--config <file>] | spotify-status [--verify] [--audio] [--config <file>] | spotify-import [--config <file>] | spotify-logout [--config <file>] | --print-config | --version");
    std::process::exit(2);
}

/// Reloads `settings.toml` while holding `DataLock`, updates only
/// `[streaming].spotify_client_id`, and saves it back atomically.
/// Never falls back to `Settings::default()` on read/parse error so existing
/// API tokens and secrets are never wiped or clobbered.
fn save_spotify_client_id_locked(
    _lock: &lock::DataLock,
    settings_path: &Path,
    client_id: &str,
) -> Result<(), String> {
    let mut settings = nikgob_core::settings::Settings::load(settings_path).map_err(|e| {
        format!(
            "cannot load {}: {e} (refusing to overwrite so existing tokens and secrets are preserved)",
            settings_path.display()
        )
    })?;
    settings.streaming.spotify_client_id = Some(client_id.to_owned());
    settings
        .save(settings_path)
        .map_err(|e| format!("cannot save {}: {e}", settings_path.display()))
}

#[cfg(test)]
fn save_spotify_client_id(settings_path: &Path, lock_path: &Path, client_id: &str) -> Result<(), String> {
    let lock = lock::DataLock::acquire(lock_path)?;
    save_spotify_client_id_locked(&lock, settings_path, client_id)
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

    // `spotify-login` and `spotify-logout` mutate Spotify session state (and
    // `settings.toml` on login): take `DataLock` up front so they cannot race
    // a running daemon or clobber tokens.
    let login_lock = if matches!(cmd, "spotify-login" | "spotify-logout") {
        match lock::DataLock::acquire(&paths.lock) {
            Ok(l) => Some(l),
            Err(e) => {
                eprintln!("nikgobd: {e} (stop nikgobd before running {cmd})");
                std::process::exit(1);
            }
        }
    } else {
        None
    };

    let loaded_settings = match Settings::load(&paths.settings) {
        Ok(s) => Some(s),
        Err(e) => {
            if cmd == "spotify-login" {
                eprintln!(
                    "nikgobd: cannot load {}: {e} (fix the file before running spotify-login; existing tokens and secrets were preserved)",
                    paths.settings.display()
                );
                std::process::exit(1);
            }
            log::warn!("cannot load {}: {e}", paths.settings.display());
            None
        }
    };
    let configured_id = cfg
        .spotify_client_id
        .clone()
        .or_else(|| loaded_settings.and_then(|s| s.streaming.spotify_client_id));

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
                            let guard = login_lock.as_ref().expect("spotify-login holds DataLock");
                            if let Err(e) = save_spotify_client_id_locked(guard, &paths.settings, &client_id) {
                                eprintln!("nikgobd: {e}");
                                std::process::exit(1);
                            }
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

/// Moves a pre-upgrade `<data>/crash.log` into `<data>/logs/crash.log` without
/// overwriting an existing file at the new location.
fn migrate_legacy_crash_log(data_dir: &Path, target: &Path) {
    let legacy = data_dir.join("crash.log");
    if legacy == target || !legacy.is_file() || target.exists() {
        return;
    }
    if let Some(dir) = target.parent()
        && std::fs::create_dir_all(dir).is_err()
    {
        return;
    }
    if std::fs::rename(&legacy, target).is_err() && std::fs::copy(&legacy, target).is_ok() {
        let _ = std::fs::remove_file(&legacy);
    }
}

/// Appends `report` to `file`, keeping the file capped at `max_bytes` (retaining
/// the newest lines on clean UTF-8 / line boundaries when truncation is needed).
fn append_crash_report(file: &Path, report: &[u8], max_bytes: u64) {
    use std::io::{Read, Seek, SeekFrom};

    let max_len = usize::try_from(max_bytes).unwrap_or(usize::MAX);
    if max_len == 0 {
        return;
    }
    if let Some(dir) = file.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let existing_len = std::fs::metadata(file).map_or(0, |m| m.len());
    let report_len = report.len() as u64;
    if existing_len.saturating_add(report_len) <= max_bytes {
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(file) {
            let _ = f.write_all(report);
        }
        return;
    }
    let mut buf = Vec::with_capacity(max_len);
    if report.len() >= max_len {
        let mut start = report.len() - max_len;
        while start < report.len() && (report[start] & 0b1100_0000) == 0b1000_0000 {
            start += 1;
        }
        buf.extend_from_slice(&report[start..]);
    } else {
        let keep = max_len - report.len();
        if existing_len > 0
            && keep > 0
            && let Ok(mut f) = std::fs::File::open(file)
        {
            let offset = existing_len.saturating_sub(keep as u64);
            if f.seek(SeekFrom::Start(offset)).is_ok() {
                let mut tail = Vec::with_capacity(keep);
                if f.take(keep as u64).read_to_end(&mut tail).is_ok() {
                    let mut start = 0;
                    if offset > 0 {
                        if let Some(nl) = tail.iter().position(|&b| b == b'\n') {
                            start = nl + 1;
                        } else {
                            while start < tail.len() && (tail[start] & 0b1100_0000) == 0b1000_0000 {
                                start += 1;
                            }
                        }
                    }
                    buf.extend_from_slice(&tail[start..]);
                }
            }
        }
        buf.extend_from_slice(report);
    }
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).write(true).truncate(true).open(file) {
        let _ = f.write_all(&buf);
    }
}

/// Panics (thread, message, place, backtrace) are appended to `logs/crash.log`
/// (capped to [`CRASH_LOG_MAX_BYTES`]), then logged and handled as usual.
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
        append_crash_report(&file, report.as_bytes(), CRASH_LOG_MAX_BYTES);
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

#[cfg(test)]
mod tests {
    use nikgob_core::settings::{ApiActor, ApiPreset, ApiTokenRecord, Settings};

    use super::*;

    #[test]
    fn save_spotify_client_id_refuses_while_daemon_holds_lock() {
        let dir = tempfile::tempdir().unwrap();
        let settings_path = dir.path().join("settings.toml");
        let lock_path = dir.path().join("nikgobd.lock");

        let mut initial = Settings::default();
        initial.streaming.spotify_client_id = Some("old-id".into());
        initial.save(&settings_path).unwrap();

        let daemon_lock = lock::DataLock::acquire(&lock_path).unwrap();
        let err = save_spotify_client_id(&settings_path, &lock_path, "new-id")
            .expect_err("must refuse when daemon holds DataLock");
        assert!(err.contains("another nikgobd"), "{err}");
        assert_eq!(
            Settings::load(&settings_path).unwrap().streaming.spotify_client_id.as_deref(),
            Some("old-id")
        );
        drop(daemon_lock);

        save_spotify_client_id(&settings_path, &lock_path, "new-id").unwrap();
        assert_eq!(
            Settings::load(&settings_path).unwrap().streaming.spotify_client_id.as_deref(),
            Some("new-id")
        );
    }

    #[test]
    fn save_spotify_client_id_reloads_fresh_settings_preserving_tokens_and_rejects_corrupt_toml() {
        let dir = tempfile::tempdir().unwrap();
        let settings_path = dir.path().join("settings.toml");
        let lock_path = dir.path().join("nikgobd.lock");

        let mut on_disk = Settings::default();
        on_disk.api.enabled = true;
        on_disk.api.tokens.push(ApiTokenRecord {
            id: "tok-concurrent".into(),
            name: "Living Room TV".into(),
            preset: ApiPreset::Full,
            actor: ApiActor::Guest,
            hash: "a".repeat(64),
            created_ms: 1_700_000_000_000,
            last_used_ms: None,
            revoked_ms: None,
        });
        on_disk.save(&settings_path).unwrap();

        save_spotify_client_id(&settings_path, &lock_path, "fresh-spotify-id").unwrap();
        let reloaded = Settings::load(&settings_path).unwrap();
        assert_eq!(reloaded.streaming.spotify_client_id.as_deref(), Some("fresh-spotify-id"));
        assert!(reloaded.api.enabled);
        assert_eq!(reloaded.api.tokens.len(), 1);
        assert_eq!(reloaded.api.tokens[0].id, "tok-concurrent");

        // Corrupt settings.toml must fail loudly and remain untouched on disk.
        let corrupt = "[api]\n[[api.tokens]]\nid = \"keep\"\nuh_oh = [\n";
        std::fs::write(&settings_path, corrupt).unwrap();
        let err = save_spotify_client_id(&settings_path, &lock_path, "another-id")
            .expect_err("must refuse to overwrite corrupt settings.toml");
        assert!(err.contains("refusing to overwrite"), "{err}");
        assert_eq!(std::fs::read_to_string(&settings_path).unwrap(), corrupt);
    }

    #[test]
    fn parse_pair_and_admit_cli_arguments() {
        let s = |v: &[&str]| v.iter().map(|x| (*x).to_owned()).collect::<Vec<_>>();
        assert_eq!(parse_pair_args(&s(&["nkm1abc"])), Ok(("nkm1abc", false, false)));
        assert_eq!(parse_pair_args(&s(&["--replace", "nkm1abc"])), Ok(("nkm1abc", true, false)));
        assert_eq!(parse_pair_args(&s(&["nkm1abc", "--replace"])), Ok(("nkm1abc", true, false)));
        assert_eq!(parse_pair_args(&s(&["--merge", "nkm1abc"])), Ok(("nkm1abc", false, true)));
        assert_eq!(parse_pair_args(&s(&["nkm1abc", "--merge"])), Ok(("nkm1abc", false, true)));
        assert!(parse_pair_args(&s(&[])).is_err());
        assert!(parse_pair_args(&s(&["--unknown", "nkm1abc"])).is_err());
        assert!(parse_pair_args(&s(&["nkm1a", "nkm1b"])).is_err());

        assert_eq!(parse_admit_args(&s(&["nkj1abc"])), Ok(("nkj1abc", nikgob_view::MeshScope::Owner)));
        assert_eq!(parse_admit_args(&s(&["nkj1abc", "owner"])), Ok(("nkj1abc", nikgob_view::MeshScope::Owner)));
        assert_eq!(parse_admit_args(&s(&["nkj1abc", "guest"])), Ok(("nkj1abc", nikgob_view::MeshScope::Guest)));
        assert!(parse_admit_args(&s(&[])).is_err());
        assert!(parse_admit_args(&s(&["nkj1abc", "admin"])).is_err());
        assert!(parse_admit_args(&s(&["nkj1abc", "guest", "extra"])).is_err());
    }

    #[test]
    fn crash_log_caps_at_limit_preserving_latest_report_and_utf8() {
        let dir = tempfile::tempdir().unwrap();
        let crash = dir.path().join("logs").join("crash.log");

        append_crash_report(&crash, b"first line\nsecond line\n", 128);
        assert_eq!(std::fs::read_to_string(&crash).unwrap(), "first line\nsecond line\n");

        // Exceed cap repeatedly with multibyte UTF-8 text: must never exceed cap
        // and must always keep valid UTF-8 and the newest report.
        for i in 0..8 {
            let msg = format!("--- panic #{i} ошибка\n");
            append_crash_report(&crash, msg.as_bytes(), 64);
            let bytes = std::fs::read(&crash).unwrap();
            assert!(bytes.len() <= 64, "crash log grew to {} bytes", bytes.len());
            let text = std::str::from_utf8(&bytes).expect("crash log must remain valid UTF-8");
            assert!(text.ends_with(&msg), "latest report missing: {text:?}");
        }

        // A single report larger than cap is trimmed cleanly on a UTF-8 boundary.
        let huge = "ж".repeat(50); // 100 bytes
        append_crash_report(&crash, huge.as_bytes(), 33);
        let bytes = std::fs::read(&crash).unwrap();
        assert!(bytes.len() <= 33);
        assert!(std::str::from_utf8(&bytes).is_ok());
    }

    #[test]
    fn crash_log_migrates_legacy_file_into_logs_dir() {
        let dir = tempfile::tempdir().unwrap();
        let legacy = dir.path().join("crash.log");
        let target = dir.path().join("logs").join("crash.log");
        std::fs::write(&legacy, b"old panic\n").unwrap();

        migrate_legacy_crash_log(dir.path(), &target);
        assert!(!legacy.exists());
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "old panic\n");
    }
}
