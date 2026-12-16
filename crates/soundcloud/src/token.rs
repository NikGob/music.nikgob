//! The user's SoundCloud sign-in: the `oauth_token` cookie of
//! `.soundcloud.com`, sent as `Authorization: OAuth <token>`, and where it
//! is kept (the platform credential store: Windows Credential Manager, the
//! Secret Service on Linux, private files on Android).
//!
//! The token comes from the app's sign-in window (a Netscape cookies.txt)
//! or is pasted: cookies.txt, a `Cookie:` header, `OAuth <token>` or the
//! bare token all work ([`parse`]).
//!
//! Every native call runs on one thread of its own, in order, so a locked
//! store never holds the caller and a logout queued after a save always
//! wins.

use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

#[cfg(any(windows, target_os = "linux"))]
const SERVICE: &str = "nikgob-music";
/// The cookie that holds the token.
pub const COOKIE: &str = "oauth_token";
const TIMEOUT: Duration = Duration::from_secs(20);

/// The token in a pasted or windowed text, if there is one.
pub fn parse(text: &str) -> Option<String> {
    let text = text.trim();
    if text.is_empty() {
        return None;
    }
    // cookies.txt: 7 tab-separated fields, the name 6th, the value 7th.
    for line in text.lines() {
        let line = line.trim_start_matches("#HttpOnly_");
        let f: Vec<&str> = line.split('\t').collect();
        if f.len() == 7 && f[5].trim() == COOKIE {
            let domain = f[0].to_ascii_lowercase();
            if domain == "soundcloud.com" || domain.ends_with(".soundcloud.com") {
                return clean(f[6]);
            }
        }
    }
    // `Cookie: a=b; oauth_token=…` or a bare `a=b; …` list.
    let header = text.strip_prefix("Cookie:").or_else(|| text.strip_prefix("cookie:")).unwrap_or(text);
    if header.contains('=') {
        return header
            .split(';')
            .filter_map(|kv| kv.split_once('='))
            .find(|(k, _)| k.trim() == COOKIE)
            .and_then(|(_, v)| clean(v));
    }
    // `Authorization: OAuth …`, `OAuth …` or the token alone.
    let bare = text
        .strip_prefix("Authorization:")
        .map_or(text, str::trim)
        .trim_start_matches("OAuth ")
        .trim();
    clean(bare)
}

/// A token is one word of visible ASCII.
fn clean(v: &str) -> Option<String> {
    let v = v.trim().trim_matches('"');
    (!v.is_empty() && v.len() < 512 && v.bytes().all(|b| b.is_ascii_graphic())).then(|| v.to_owned())
}

/// A small non-cryptographic hash, so two data folders (a test profile,
/// the real one) keep separate tokens.
fn profile(dir: &Path) -> String {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in dir.to_string_lossy().bytes() {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    format!("{:08x}", h as u32)
}

/// The protected backend.
trait Backend: Send {
    fn read(&mut self, key: &str) -> Result<Option<String>, ()>;
    fn write(&mut self, key: &str, secret: &str) -> Result<(), ()>;
    fn delete(&mut self, key: &str);
}

/// What kind of native failure, for the log (provider texts may hold the
/// secret, so they are never logged).
#[cfg(any(windows, target_os = "linux"))]
fn log_native(op: &str, e: &keyring_core::Error) {
    use keyring_core::Error as E;
    let kind = match e {
        E::PlatformFailure(_) => "platform failure",
        E::NoStorageAccess(_) => "no storage access",
        E::NoEntry => "no entry",
        E::BadEncoding(_) => "bad encoding",
        E::TooLong(..) => "too long",
        E::Invalid(..) => "invalid parameter",
        E::Ambiguous(_) => "ambiguous entry",
        _ => "other",
    };
    log::warn!("soundcloud: credential store {op} failed: {kind}");
}

/// App-private storage on platforms without a keyring, and the Linux
/// fallback when the D-Bus Secret Service is unavailable.
#[cfg(any(not(windows), test))]
#[derive(Clone)]
struct FileFallback {
    dir: PathBuf,
}

#[cfg(any(not(windows), test))]
impl FileFallback {
    fn new(dir: PathBuf) -> Self {
        Self { dir }
    }

    fn path(&self, key: &str) -> PathBuf {
        let safe: String = key
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() || matches!(c, '-' | '_') { c } else { '_' })
            .collect();
        #[cfg(target_os = "linux")]
        return self.dir.join(format!("{safe}.token"));
        #[cfg(not(target_os = "linux"))]
        self.dir.join(format!("{safe}.json"))
    }
}

#[cfg(any(not(windows), test))]
impl Backend for FileFallback {
    fn read(&mut self, key: &str) -> Result<Option<String>, ()> {
        match std::fs::read_to_string(self.path(key)) {
            Ok(s) => {
                #[cfg(target_os = "linux")]
                let token = clean(&s);
                #[cfg(not(target_os = "linux"))]
                let token = serde_json::from_str::<String>(&s).ok().and_then(|v| clean(&v));
                Ok(token)
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => {
                log::warn!("soundcloud: fallback token read failed: {e}");
                Err(())
            }
        }
    }

    fn write(&mut self, key: &str, secret: &str) -> Result<(), ()> {
        use std::io::Write;
        if let Err(e) = std::fs::create_dir_all(&self.dir) {
            log::warn!("soundcloud: fallback token dir failed: {e}");
            return Err(());
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&self.dir, std::fs::Permissions::from_mode(0o700));
        }
        let target = self.path(key);
        let tmp = target.with_extension("token.part");
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut file = opts.open(&tmp).map_err(|e| {
            log::warn!("soundcloud: fallback token create failed: {e}");
        })?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600));
        }
        #[cfg(not(target_os = "linux"))]
        let secret = serde_json::to_string(secret).map_err(|_| ())?;
        if let Err(e) = file.write_all(secret.as_bytes()).and_then(|()| file.sync_all()) {
            drop(file);
            let _ = std::fs::remove_file(&tmp);
            log::warn!("soundcloud: fallback token write failed: {e}");
            return Err(());
        }
        drop(file);
        if let Err(e) = std::fs::rename(&tmp, &target) {
            let _ = std::fs::remove_file(&tmp);
            log::warn!("soundcloud: fallback token rename failed: {e}");
            return Err(());
        }
        Ok(())
    }

    fn delete(&mut self, key: &str) {
        let _ = std::fs::remove_file(self.path(key));
    }
}

#[cfg(any(windows, target_os = "linux"))]
struct Native {
    store: Option<Arc<keyring_core::api::CredentialStore>>,
    #[cfg(target_os = "linux")]
    fallback: FileFallback,
    #[cfg(target_os = "linux")]
    fallback_noted: bool,
}

#[cfg(any(windows, target_os = "linux"))]
impl Native {
    fn new(_dir: PathBuf) -> Self {
        Self {
            store: None,
            #[cfg(target_os = "linux")]
            fallback: FileFallback::new(_dir),
            #[cfg(target_os = "linux")]
            fallback_noted: false,
        }
    }

    #[cfg(target_os = "linux")]
    fn note_fallback(&mut self) {
        if !self.fallback_noted {
            self.fallback_noted = true;
            log::info!("soundcloud: Secret Service unavailable, using restricted-permissions file store");
        }
    }

    fn entry(&mut self, key: &str) -> Result<keyring_core::Entry, ()> {
        if self.store.is_none() {
            #[cfg(windows)]
            let store = windows_native_keyring_store::Store::new().map(|s| s as Arc<keyring_core::api::CredentialStore>);
            #[cfg(target_os = "linux")]
            let store =
                zbus_secret_service_keyring_store::Store::new().map(|s| s as Arc<keyring_core::api::CredentialStore>);
            match store {
                Ok(s) => self.store = Some(s),
                Err(e) => {
                    log_native("open", &e);
                    return Err(());
                }
            }
        }
        // As the Spotify grants: local persistence on Windows, a label the
        // keyring managers list on Linux.
        #[cfg(windows)]
        let modifiers = std::collections::HashMap::from([("persistence", "Local")]);
        #[cfg(target_os = "linux")]
        let label = format!("music.nikgob {key}");
        #[cfg(target_os = "linux")]
        let modifiers = std::collections::HashMap::from([("label", label.as_str())]);
        self.store
            .as_ref()
            .ok_or(())?
            .build(SERVICE, key, (!modifiers.is_empty()).then_some(&modifiers))
            .map_err(|e| log_native("entry", &e))
    }
}

#[cfg(any(windows, target_os = "linux"))]
impl Backend for Native {
    fn read(&mut self, key: &str) -> Result<Option<String>, ()> {
        match self.entry(key) {
            Ok(entry) => match entry.get_secret() {
                Ok(s) => Ok(String::from_utf8(s).ok()),
                Err(keyring_core::Error::NoEntry) => {
                    #[cfg(target_os = "linux")]
                    if let Ok(Some(s)) = self.fallback.read(key) {
                        return Ok(Some(s));
                    }
                    Ok(None)
                }
                Err(e) => {
                    log_native("read", &e);
                    #[cfg(target_os = "linux")]
                    {
                        self.note_fallback();
                        return self.fallback.read(key);
                    }
                    #[cfg(not(target_os = "linux"))]
                    Err(())
                }
            },
            Err(()) => {
                #[cfg(target_os = "linux")]
                {
                    self.note_fallback();
                    return self.fallback.read(key);
                }
                #[cfg(not(target_os = "linux"))]
                Err(())
            }
        }
    }

    fn write(&mut self, key: &str, secret: &str) -> Result<(), ()> {
        match self.entry(key) {
            Ok(entry) => match entry.set_secret(secret.as_bytes()) {
                Ok(()) => {
                    #[cfg(target_os = "linux")]
                    self.fallback.delete(key);
                    Ok(())
                }
                Err(e) => {
                    log_native("write", &e);
                    #[cfg(target_os = "linux")]
                    {
                        self.note_fallback();
                        return self.fallback.write(key, secret);
                    }
                    #[cfg(not(target_os = "linux"))]
                    Err(())
                }
            },
            Err(()) => {
                #[cfg(target_os = "linux")]
                {
                    self.note_fallback();
                    return self.fallback.write(key, secret);
                }
                #[cfg(not(target_os = "linux"))]
                Err(())
            }
        }
    }

    fn delete(&mut self, key: &str) {
        if let Ok(entry) = self.entry(key) {
            match entry.delete_credential() {
                Ok(()) | Err(keyring_core::Error::NoEntry) => {}
                Err(e) => log_native("delete", &e),
            }
        }
        #[cfg(target_os = "linux")]
        self.fallback.delete(key);
    }
}

/// Secrets in memory (tests, and a store that cannot open).
#[derive(Default)]
struct Memory(std::collections::HashMap<String, String>);

impl Backend for Memory {
    fn read(&mut self, key: &str) -> Result<Option<String>, ()> {
        Ok(self.0.get(key).cloned())
    }
    fn write(&mut self, key: &str, secret: &str) -> Result<(), ()> {
        self.0.insert(key.into(), secret.into());
        Ok(())
    }
    fn delete(&mut self, key: &str) {
        self.0.remove(key);
    }
}

type Job = Box<dyn FnOnce(&mut dyn Backend) + Send>;

/// Handle to the store thread. Cheap to clone.
#[derive(Clone)]
pub struct Store {
    jobs: Arc<Mutex<mpsc::Sender<Job>>>,
    key: String,
}

impl Store {
    /// The platform's store, for the app data in `dir`.
    pub fn native(dir: &Path) -> Self {
        #[cfg(any(windows, target_os = "linux"))]
        let backend = Native::new(dir.to_path_buf());
        #[cfg(not(any(windows, target_os = "linux")))]
        let backend = FileFallback::new(dir.to_path_buf());
        Self::with_backend(dir, Box::new(backend))
    }

    /// Secrets kept in memory only.
    pub fn memory(dir: &Path) -> Self {
        Self::with_backend(dir, Box::new(Memory::default()))
    }

    fn with_backend(dir: &Path, mut backend: Box<dyn Backend>) -> Self {
        let (tx, rx) = mpsc::channel::<Job>();
        let spawned = std::thread::Builder::new().name("soundcloud-credentials".into()).spawn(move || {
            for job in rx {
                job(backend.as_mut());
            }
        });
        if let Err(e) = spawned {
            log::error!("soundcloud: credential thread: {e}");
        }
        Self {
            jobs: Arc::new(Mutex::new(tx)),
            key: format!("soundcloud-{}-oauth", profile(dir)),
        }
    }

    fn send(&self, job: Job) -> bool {
        self.jobs.lock().unwrap_or_else(PoisonError::into_inner).send(job).is_ok()
    }

    /// The saved token, if any.
    pub async fn load(&self) -> Option<String> {
        let (tx, rx) = tokio::sync::oneshot::channel();
        let key = self.key.clone();
        if !self.send(Box::new(move |b| {
            let _ = tx.send(b.read(&key).ok().flatten());
        })) {
            return None;
        }
        tokio::time::timeout(TIMEOUT, rx).await.ok()?.ok()?.and_then(|t| clean(&t))
    }

    /// Saves the token (does not wait).
    pub fn save(&self, token: &str) {
        let (key, token) = (self.key.clone(), token.to_owned());
        self.send(Box::new(move |b| {
            if b.write(&key, &token).is_err() {
                log::warn!("soundcloud: the sign-in is not kept for the next start");
            }
        }));
    }

    /// Forgets the token (does not wait).
    pub fn clear(&self) {
        let key = self.key.clone();
        self.send(Box::new(move |b| b.delete(&key)));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_way_of_pasting_gives_the_token() {
        let t = "2-312345-987654321-AbCdEfGhIjKl";
        let jar = format!(
            "# Netscape HTTP Cookie File\n.soundcloud.com\tTRUE\t/\tTRUE\t1900000000\tsc_anonymous_id\tx\n#HttpOnly_.soundcloud.com\tTRUE\t/\tTRUE\t1900000000\toauth_token\t{t}\n"
        );
        assert_eq!(parse(&jar).as_deref(), Some(t));
        assert_eq!(parse(&format!("Cookie: a=1; oauth_token={t}; b=2")).as_deref(), Some(t));
        assert_eq!(parse(&format!("a=1; oauth_token={t}")).as_deref(), Some(t));
        assert_eq!(parse(&format!("OAuth {t}")).as_deref(), Some(t));
        assert_eq!(parse(&format!("Authorization: OAuth {t}")).as_deref(), Some(t));
        assert_eq!(parse(&format!("  {t}\n")).as_deref(), Some(t));
        assert_eq!(parse(""), None);
        assert_eq!(parse("a=1; b=2"), None);
        assert_eq!(parse("two words"), None);
        assert_eq!(parse("not_oauth_token=value"), None);
        assert_eq!(parse("oauth_token=; other=x"), None);
        assert_eq!(parse("oauth_token=abc\r\nInjected: secret"), None);
        assert_eq!(parse(&jar.replace(".soundcloud.com", ".soundcloud.com.example")), None);
        assert_eq!(parse(&jar.replace(".soundcloud.com", ".notsoundcloud.com")), None);
    }

    #[test]
    fn profiles_differ_by_folder() {
        assert_ne!(profile(Path::new("/a")), profile(Path::new("/b")));
        assert_eq!(profile(Path::new("/a")).len(), 8);
    }

    #[tokio::test]
    async fn memory_store_round_trip() {
        let s = Store::memory(Path::new("/x"));
        assert_eq!(s.load().await, None);
        s.save("2-1-2-abc");
        assert_eq!(s.load().await.as_deref(), Some("2-1-2-abc"));
        s.clear();
        assert_eq!(s.load().await, None);
    }

    #[tokio::test]
    async fn file_fallback_round_trip_and_clear() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("soundcloud");
        let open = || Store::with_backend(&dir, Box::new(FileFallback::new(dir.clone())));
        let s = open();
        assert_eq!(s.load().await, None);
        s.save("2-99-100-xyz");
        assert_eq!(s.load().await.as_deref(), Some("2-99-100-xyz"));
        drop(s);
        let s = open();
        assert_eq!(s.load().await.as_deref(), Some("2-99-100-xyz"));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(dir.metadata().unwrap().permissions().mode() & 0o777, 0o700);
            let file = FileFallback::new(dir.clone()).path(&s.key);
            let mode = std::fs::metadata(file).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }
        s.clear();
        assert_eq!(s.load().await, None);
        assert_eq!(open().load().await, None);
    }
}
