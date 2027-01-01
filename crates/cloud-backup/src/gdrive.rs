//! Google Drive v3. The appDataFolder scope isolates masters from shared
//! folders and other applications. No sharing permissions are requested.

use std::collections::{HashMap, HashSet};
use std::io::{Cursor, SeekFrom};
use std::net::Ipv4Addr;
use std::path::Path;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use bytes::Bytes;
use rand::RngCore;
use reqwest::{Body, Client, RequestBuilder, Response, StatusCode, header};
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::json;
use sha2::{Digest, Sha256};
use tokio::fs::File;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncSeek, AsyncSeekExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;
use tokio::sync::Mutex;
use tokio::time::{sleep, timeout};
use url::Url;

use crate::{
    CancellationToken, CloudConfig, CloudEntry, CloudError, CloudReplicaId, CloudTarget, Master, Progress, Result, UploadProgress,
    VerifiedReplica, cancellable, publish, read_metadata, staging, validate_hash,
};

const API: &str = "https://www.googleapis.com";
const TOKEN: &str = "https://oauth2.googleapis.com/token";
const SCOPE: &str = "https://www.googleapis.com/auth/drive.appdata";
const FOLDER: &str = "music.nikgob-masters";
const FOLDER_TYPE: &str = "application/vnd.google-apps.folder";
const FIELDS: &str = "id,name,size,sha256Checksum,appProperties";
const CHUNK: usize = 8 * 1024 * 1024;
const RETRIES: usize = 5;

#[derive(Clone)]
pub struct DesktopClient {
    pub client_id: String,
    /// The value supplied with the Google desktop client, when present.
    pub client_secret: Option<String>,
}

/// Single-use sign-in. Bind before opening the system browser.
pub struct SignIn {
    listener: TcpListener,
    client: DesktopClient,
    state: String,
    verifier: String,
    redirect: String,
}

fn nonce() -> String {
    let mut bytes = [0; 32];
    rand::rng().fill_bytes(&mut bytes);
    URL_SAFE_NO_PAD.encode(bytes)
}

impl SignIn {
    pub async fn begin(client: DesktopClient) -> Result<Self> {
        if client.client_id.trim().is_empty() {
            return Err(CloudError::Invalid("missing OAuth client ID"));
        }
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
        let redirect = format!("http://{}/", listener.local_addr()?);
        Ok(Self { listener, client, state: nonce(), verifier: nonce(), redirect })
    }

    pub fn authorization_url(&self) -> Url {
        let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(self.verifier.as_bytes()));
        let mut url = Url::parse("https://accounts.google.com/o/oauth2/v2/auth").expect("fixed OAuth URL");
        url.query_pairs_mut().extend_pairs([
            ("client_id", self.client.client_id.as_str()),
            ("redirect_uri", &self.redirect),
            ("response_type", "code"),
            ("scope", SCOPE),
            ("access_type", "offline"),
            ("prompt", "consent"),
            ("state", &self.state),
            ("code_challenge", &challenge),
            ("code_challenge_method", "S256"),
        ]);
        url
    }

    fn callback(&self, line: &str) -> Option<Result<String>> {
        let target = line.strip_prefix("GET /?")?.split_once(' ')?.0;
        let mut pairs = url::form_urlencoded::parse(target.as_bytes());
        let mut states = pairs.clone().filter(|(k, _)| k == "state");
        if states.next()?.1 != self.state.as_str() || states.next().is_some() {
            return None;
        }
        let code = pairs.find(|(k, v)| k == "code" && !v.is_empty()).map(|(_, v)| v.into_owned());
        Some(code.ok_or(CloudError::Auth("authorization declined")))
    }

    async fn receive(&self) -> Result<String> {
        loop {
            let (mut socket, _) = self.listener.accept().await?;
            let mut line = String::new();
            let read = timeout(Duration::from_secs(3), async { BufReader::new((&mut socket).take(8192)).read_line(&mut line).await }).await;
            if !matches!(read, Ok(Ok(_))) || !line.ends_with('\n') {
                continue;
            }
            let answer = self.callback(&line);
            let reply = if answer.is_some() {
                "HTTP/1.1 200 OK\r\nCache-Control: no-store\r\nConnection: close\r\n\r\nReturn to music.nikgob."
            } else {
                "HTTP/1.1 400 Bad Request\r\nConnection: close\r\n\r\n"
            };
            let _ = socket.write_all(reply.as_bytes()).await;
            if let Some(result) = answer {
                return result;
            }
        }
    }

    /// Store the returned target's refresh_token in the OS credential store.
    pub async fn finish(self, cancel: &CancellationToken) -> Result<GoogleDrive> {
        cancellable(cancel, async {
            let code = timeout(Duration::from_secs(600), self.receive()).await.map_err(|_| CloudError::Auth("sign-in timed out"))??;
            let http = http_client()?;
            let token = exchange(
                &http,
                TOKEN,
                &self.client,
                vec![
                    ("grant_type", "authorization_code"),
                    ("code", &code),
                    ("code_verifier", &self.verifier),
                    ("redirect_uri", &self.redirect),
                ],
            )
            .await?;
            GoogleDrive::from_token(http, self.client, token)
        })
        .await
    }
}

fn http_client() -> Result<Client> {
    let _ = rustls::crypto::ring::default_provider().install_default();
    Ok(Client::builder().connect_timeout(Duration::from_secs(20)).redirect(reqwest::redirect::Policy::none()).build()?)
}

#[derive(Deserialize)]
struct Token {
    access_token: String,
    expires_in: u64,
    refresh_token: Option<String>,
}

async fn exchange<'a>(http: &Client, url: &str, client: &'a DesktopClient, mut form: Vec<(&'a str, &'a str)>) -> Result<Token> {
    form.push(("client_id", &client.client_id));
    if let Some(secret) = &client.client_secret {
        form.push(("client_secret", secret));
    }
    let response = retry(|| http.post(url).form(&form)).await?;
    if response.status().is_client_error() {
        return Err(CloudError::Auth("token exchange rejected"));
    }
    let token: Token = read_json(success(response)?).await?;
    if token.access_token.is_empty() || token.expires_in == 0 {
        return Err(CloudError::Auth("empty or expired access token"));
    }
    Ok(token)
}

struct Session {
    token: Token,
    received: Instant,
}

pub struct GoogleDrive {
    http: Client,
    client: DesktopClient,
    session: Mutex<Session>,
    api: String,
    token_url: String,
    folder_lock: Mutex<()>,
}

impl GoogleDrive {
    /// Resume a previous sign-in. The first request fetches an access token.
    pub fn new(client: DesktopClient, refresh_token: String) -> Result<Self> {
        Self::from_token(http_client()?, client, Token { access_token: String::new(), refresh_token: Some(refresh_token), expires_in: 0 })
    }

    fn from_token(http: Client, client: DesktopClient, token: Token) -> Result<Self> {
        if client.client_id.is_empty() || token.refresh_token.as_deref().is_none_or(str::is_empty) {
            return Err(CloudError::Auth("desktop client ID and offline grant required"));
        }
        Ok(Self {
            http,
            client,
            session: Mutex::new(Session { token, received: Instant::now() }),
            api: API.to_owned(),
            token_url: TOKEN.to_owned(),
            folder_lock: Mutex::new(()),
        })
    }

    /// Persist again after a job in case Google rotated the offline grant.
    pub async fn refresh_token(&self) -> String {
        self.session.lock().await.token.refresh_token.clone().expect("offline grant")
    }

    async fn access(&self, rejected: Option<&str>) -> Result<String> {
        let mut current = self.session.lock().await;
        if rejected == Some(current.token.access_token.as_str()) || current.received.elapsed().as_secs() + 60 >= current.token.expires_in {
            let refresh = current.token.refresh_token.as_deref().expect("offline grant");
            let mut token =
                exchange(&self.http, &self.token_url, &self.client, vec![("grant_type", "refresh_token"), ("refresh_token", refresh)])
                    .await?;
            if token.refresh_token.as_deref().is_none_or(str::is_empty) {
                token.refresh_token = Some(refresh.to_owned());
            }
            *current = Session { token, received: Instant::now() };
        }
        Ok(current.token.access_token.clone())
    }

    async fn request(&self, make: impl Fn() -> RequestBuilder) -> Result<Response> {
        let mut token = self.access(None).await?;
        let mut response = retry(|| make().bearer_auth(&token)).await?;
        if response.status() == StatusCode::UNAUTHORIZED {
            token = self.access(Some(&token)).await?;
            response = retry(|| make().bearer_auth(&token)).await?;
        }
        success(response)
    }

    pub async fn available_bytes(&self, cancel: &CancellationToken) -> Result<Option<u64>> {
        cancellable(cancel, async {
            #[derive(Deserialize)]
            struct About {
                #[serde(rename = "storageQuota")]
                quota: Quota,
            }
            #[derive(Deserialize)]
            struct Quota {
                limit: Option<String>,
                usage: String,
            }
            let response = self
                .request(|| self.http.get(format!("{}/drive/v3/about", self.api)).query(&[("fields", "storageQuota(limit,usage)")]))
                .await?;
            let about: About = read_json(response).await?;
            let used = number(&about.quota.usage)?;
            about.quota.limit.map(|limit| Ok(number(&limit)?.saturating_sub(used))).transpose()
        })
        .await
    }
}

fn number(value: &str) -> Result<u64> {
    value.parse().map_err(|_| CloudError::Protocol("invalid Drive size"))
}

fn success(response: Response) -> Result<Response> {
    match response.status() {
        s if s.is_success() => Ok(response),
        StatusCode::NOT_FOUND => Err(CloudError::Missing),
        s => Err(CloudError::Status(s)),
    }
}

fn transient(status: StatusCode) -> bool {
    status.is_server_error() || status == StatusCode::TOO_MANY_REQUESTS
}

async fn backoff(attempt: usize, response: Option<&Response>) {
    let seconds = response.and_then(|r| r.headers().get(header::RETRY_AFTER)).and_then(|v| v.to_str().ok()?.parse::<u64>().ok());
    sleep(seconds.map_or(Duration::from_millis(500 << attempt), |n| Duration::from_secs(n.min(300)))).await;
}

async fn retry(make: impl Fn() -> RequestBuilder) -> Result<Response> {
    for attempt in 0..=RETRIES {
        // Only bound the wait for headers here. A multi-GB restore can take
        // hours and must keep making progress, with no total time limit.
        let response =
            timeout(Duration::from_secs(120), make().send()).await.map_err(|_| CloudError::Protocol("Drive request timed out"))??;
        if attempt == RETRIES || !transient(response.status()) {
            return Ok(response);
        }
        backoff(attempt, Some(&response)).await;
    }
    unreachable!()
}

async fn read_json<T: DeserializeOwned>(response: Response) -> Result<T> {
    Ok(timeout(Duration::from_secs(120), response.json()).await.map_err(|_| CloudError::Protocol("Drive response timed out"))??)
}

async fn next_chunk(response: &mut Response) -> Result<Option<Bytes>> {
    Ok(timeout(Duration::from_secs(120), response.chunk()).await.map_err(|_| CloudError::Protocol("Drive download stalled"))??)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct DriveFile {
    id: String,
    name: String,
    size: Option<String>,
    sha256_checksum: Option<String>,
    #[serde(default)]
    app_properties: HashMap<String, String>,
}

impl DriveFile {
    fn size(&self) -> Result<u64> {
        number(self.size.as_deref().ok_or(CloudError::Protocol("missing Drive size"))?)
    }

    fn check(&self, name: &str, hash: &str, size: u64, sha: &str) -> Result<()> {
        if self.name != name
            || self.size()? != size
            || self.sha256_checksum.as_deref() != Some(sha)
            || self.app_properties.get("nikgob_blake3").map(String::as_str) != Some(hash)
        {
            return Err(CloudError::Integrity);
        }
        Ok(())
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Page {
    files: Vec<DriveFile>,
    next_page_token: Option<String>,
    #[serde(default)]
    incomplete_search: bool,
}

/// Selects one deterministic canonical Drive object when concurrent devices
/// create duplicate names in `appDataFolder` (Google Drive allows duplicate
/// filenames inside the same parent).
fn canonical(mut files: Vec<DriveFile>) -> Option<DriveFile> {
    if files.len() > 1 {
        files.sort_by(|a, b| a.id.cmp(&b.id));
    }
    files.into_iter().next()
}

impl GoogleDrive {
    async fn search(&self, parent: &str, condition: &str) -> Result<Vec<DriveFile>> {
        let q = format!("'{parent}' in parents and trashed = false and {condition}");
        let mut files = Vec::new();
        let mut pages = HashSet::new();
        let mut next = None::<String>;
        loop {
            let response = self
                .request(|| {
                    let request = self.http.get(format!("{}/drive/v3/files", self.api)).query(&[
                        ("spaces", "appDataFolder"),
                        ("q", q.as_str()),
                        ("pageSize", "1000"),
                        ("fields", &format!("nextPageToken,incompleteSearch,files({FIELDS})")),
                    ]);
                    if let Some(token) = &next { request.query(&[("pageToken", token)]) } else { request }
                })
                .await?;
            let page: Page = read_json(response).await?;
            if page.incomplete_search {
                return Err(CloudError::Protocol("incomplete Drive listing"));
            }
            files.extend(page.files);
            let Some(token) = page.next_page_token else { break };
            if !pages.insert(token.clone()) {
                return Err(CloudError::Protocol("repeated page token"));
            }
            next = Some(token);
        }
        Ok(files)
    }

    async fn folders(&self) -> Result<Vec<String>> {
        let _guard = self.folder_lock.lock().await;
        let mut found = self
            .search("appDataFolder", &format!("name = '{FOLDER}' and mimeType = '{FOLDER_TYPE}'"))
            .await?;
        found.sort_by(|a, b| a.id.cmp(&b.id));
        Ok(found.into_iter().map(|f| f.id).collect())
    }

    async fn folder(&self, create: bool) -> Result<Option<String>> {
        let _guard = self.folder_lock.lock().await;
        let found = self.search("appDataFolder", &format!("name = '{FOLDER}' and mimeType = '{FOLDER_TYPE}'")).await?;
        if let Some(folder) = canonical(found) {
            return Ok(Some(folder.id));
        }
        if !create {
            return Ok(None);
        }
        let response = self
            .request(|| {
                self.http
                    .post(format!("{}/drive/v3/files", self.api))
                    .query(&[("fields", "id,name")])
                    .json(&json!({"name":FOLDER,"mimeType":FOLDER_TYPE,"parents":["appDataFolder"]}))
            })
            .await?;
        let folder: DriveFile = read_json(response).await?;
        Ok(Some(folder.id))
    }

    async fn find_all(&self, parent: &str, name: &str) -> Result<Vec<DriveFile>> {
        let mut files = self
            .search(parent, &format!("name = '{name}' and mimeType != '{FOLDER_TYPE}'"))
            .await?;
        files.sort_by(|a, b| a.id.cmp(&b.id));
        Ok(files)
    }

    async fn find(&self, parent: &str, name: &str) -> Result<Option<DriveFile>> {
        Ok(canonical(self.find_all(parent, name).await?))
    }

    async fn lookup(&self, hash: &str, ext: &str) -> Result<Option<DriveFile>> {
        validate_hash(hash)?;
        let folders = self.folders().await?;
        if folders.is_empty() {
            return Ok(None);
        }
        let name = format!("{hash}.{ext}");
        let mut matches = Vec::new();
        for folder in &folders {
            matches.extend(self.find_all(folder, &name).await?);
        }
        Ok(canonical(matches))
    }

    async fn media(&self, file: &DriveFile) -> Result<Response> {
        self.request(|| self.http.get(format!("{}/drive/v3/files/{}", self.api, file.id)).query(&[("alt", "media")])).await
    }

    async fn put<R: AsyncRead + AsyncSeek + Send + Unpin>(
        &self,
        parent: &str,
        object: Object<'_>,
        mut input: R,
        rate: u64,
        progress: &Progress<'_>,
    ) -> Result<()> {
        let name = object.name;
        let old = self.find(parent, name).await?;
        let url = format!("{}/upload/drive/v3/files", self.api);
        let mut meta = json!({"name":name,"appProperties":{"nikgob_blake3":object.hash}});
        if old.is_none() {
            meta["parents"] = json!([parent]);
        }
        let response = self
            .request(|| {
                let req = match &old {
                    Some(file) => self.http.patch(format!("{url}/{}", file.id)),
                    None => self.http.post(&url),
                };
                req.query(&[("uploadType", "resumable"), ("fields", FIELDS)])
                    .header("X-Upload-Content-Type", object.mime)
                    .header("X-Upload-Content-Length", object.size)
                    .json(&meta)
            })
            .await?;
        let location = response
            .headers()
            .get(header::LOCATION)
            .and_then(|v| v.to_str().ok())
            .and_then(|s| Url::parse(s).ok())
            .filter(|u| u.origin() == response.url().origin())
            .ok_or(CloudError::Protocol("missing or untrusted upload session URL"))?;
        let file = self.transfer(&location, &object, &mut input, rate, progress).await?;
        file.check(name, object.hash, object.size, object.sha)
    }

    async fn transfer<R: AsyncRead + AsyncSeek + Send + Unpin>(
        &self,
        url: &Url,
        object: &Object<'_>,
        input: &mut R,
        rate: u64,
        progress: &Progress<'_>,
    ) -> Result<DriveFile> {
        let total = object.size;
        let mut offset = 0;
        let mut probe = false;
        let mut failures = 0;
        let mut rejected = false;
        loop {
            let token = self.access(None).await?;
            let mut request = self.http.put(url.clone()).bearer_auth(&token);
            let mut end = offset;
            if probe {
                request = request.header(header::CONTENT_RANGE, format!("bytes */{total}")).header(header::CONTENT_LENGTH, 0u64);
            } else {
                let length = (total - offset).min(CHUNK as u64) as usize;
                input.seek(SeekFrom::Start(offset)).await?;
                let mut chunk = vec![0; length];
                input.read_exact(&mut chunk).await?;
                end += length as u64;
                request = request
                    .header(header::CONTENT_TYPE, object.mime)
                    .header(header::CONTENT_LENGTH, length as u64)
                    .header(header::CONTENT_RANGE, format!("bytes {offset}-{}/{total}", end - 1))
                    .body(paced_body(chunk, rate));
            }
            let pacing = (end - offset).checked_div(rate).unwrap_or_default();
            let response = request.timeout(Duration::from_secs(300 + pacing + pacing / 5)).send().await;
            let response = match response {
                Ok(r) if transient(r.status()) && failures < RETRIES => {
                    backoff(failures, Some(&r)).await;
                    failures += 1;
                    probe = true;
                    continue;
                }
                Err(e) if failures < RETRIES && (e.is_timeout() || e.is_connect() || e.is_request()) => {
                    backoff(failures, None).await;
                    failures += 1;
                    probe = true;
                    continue;
                }
                other => other?,
            };
            if response.status() == StatusCode::UNAUTHORIZED && !rejected {
                self.access(Some(&token)).await?;
                rejected = true;
                probe = true;
                continue;
            }
            if response.status() != StatusCode::PERMANENT_REDIRECT {
                let file: DriveFile = read_json(success(response)?).await?;
                progress(UploadProgress { bytes_sent: total, total_bytes: total });
                return Ok(file);
            }

            // 308 reports the inclusive committed prefix, even after an
            // ambiguous timeout. Resume only from the server's offset.
            let next = match response.headers().get(header::RANGE) {
                None => 0,
                Some(range) => range
                    .to_str()
                    .ok()
                    .and_then(|s| s.strip_prefix("bytes=0-"))
                    .and_then(|s| s.parse::<u64>().ok())
                    .and_then(|n| n.checked_add(1))
                    .ok_or(CloudError::Protocol("invalid upload Range"))?,
            };
            if next < offset || next >= total || (!probe && next > end) {
                return Err(CloudError::Protocol("inconsistent upload offset"));
            }
            if next > offset {
                failures = 0;
                rejected = false;
                offset = next;
                progress(UploadProgress { bytes_sent: offset, total_bytes: total });
            } else if !probe {
                if failures >= RETRIES {
                    return Err(CloudError::Protocol("stalled upload"));
                }
                backoff(failures, None).await;
                failures += 1;
            }
            probe = false;
        }
    }
}

struct Object<'a> {
    name: &'a str,
    mime: &'static str,
    hash: &'a str,
    size: u64,
    sha: &'a str,
}

fn paced_body(chunk: Vec<u8>, rate: u64) -> Body {
    if rate == 0 {
        return Body::from(chunk);
    }
    let step = (rate / 10).clamp(1, 64 * 1024) as usize;
    let start = tokio::time::Instant::now();
    let total = chunk.len();
    let stream = futures_util::stream::unfold(Bytes::from(chunk), move |mut bytes| async move {
        if bytes.is_empty() {
            return None;
        }
        let piece = bytes.split_to(step.min(bytes.len()));
        tokio::time::sleep_until(start + Duration::from_secs_f64((total - bytes.len()) as f64 / rate as f64)).await;
        Some((Ok::<_, std::io::Error>(piece), bytes))
    });
    Body::wrap_stream(stream)
}

#[async_trait]
impl CloudTarget for GoogleDrive {
    fn id(&self) -> CloudReplicaId {
        CloudReplicaId::GDrive
    }

    async fn list(&self, cancel: &CancellationToken) -> Result<Vec<CloudEntry>> {
        cancellable(cancel, async {
            let folders = self.folders().await?;
            if folders.is_empty() {
                return Ok(Vec::new());
            }
            let mut files = Vec::new();
            for folder in &folders {
                files.extend(self.search(folder, &format!("mimeType != '{FOLDER_TYPE}'")).await?);
            }
            files.sort_by(|a, b| a.id.cmp(&b.id));
            let mut by_hash = std::collections::BTreeMap::new();
            for file in files {
                if let Some(mut entry) = CloudEntry::from_name(&file.name, 0) {
                    entry.size_bytes = file.size()?;
                    by_hash.entry(entry.hash.clone()).or_insert(entry);
                }
            }
            Ok(by_hash.into_values().collect())
        })
        .await
    }

    async fn stat(&self, hash: &str, cancel: &CancellationToken) -> Result<Option<CloudEntry>> {
        cancellable(cancel, async {
            self.lookup(hash, "flac").await?.map(|f| Ok(CloudEntry { hash: hash.to_owned(), size_bytes: f.size()? })).transpose()
        })
        .await
    }

    async fn metadata(&self, hash: &str, cancel: &CancellationToken) -> Result<Master> {
        cancellable(cancel, async {
            let file = self.lookup(hash, "json").await?.ok_or(CloudError::Missing)?;
            if file.size()? > 32 * 1024 {
                return Err(CloudError::Protocol("oversized sidecar"));
            }
            let mut response = self.media(&file).await?;
            let mut data = Vec::new();
            while let Some(bytes) = next_chunk(&mut response).await? {
                if bytes.len() > 32768 - data.len() {
                    return Err(CloudError::Protocol("oversized sidecar"));
                }
                data.extend_from_slice(&bytes);
            }
            file.check(&format!("{hash}.json"), hash, data.len() as u64, &format!("{:x}", Sha256::digest(&data)))?;
            read_metadata(&data, hash)
        })
        .await
    }

    async fn upload(
        &self,
        root: &Path,
        master: &Master,
        config: CloudConfig,
        progress: &Progress<'_>,
        cancel: &CancellationToken,
    ) -> Result<VerifiedReplica> {
        cancellable(cancel, async {
            let source = master.source(root).await?;
            let folder = self.folder(true).await?.ok_or(CloudError::Missing)?;
            let hash = &master.hash;
            let rate = config.bytes_per_second();
            // Commit metadata first so an interrupted new backup cannot
            // leave an apparently complete FLAC without a restore path.
            let sidecar = serde_json::to_vec(master)?;
            let meta = Object {
                name: &format!("{hash}.json"),
                mime: "application/json",
                hash,
                size: sidecar.len() as u64,
                sha: &format!("{:x}", Sha256::digest(&sidecar)),
            };
            self.put(&folder, meta, Cursor::new(sidecar), rate, &|_| {}).await?;
            let audio = Object { name: &format!("{hash}.flac"), mime: "audio/flac", hash, size: master.size_bytes, sha: &source.sha256 };
            self.put(&folder, audio, File::open(&source.path).await?, rate, progress).await?;
            source.verify_unchanged().await?;
            self.id().receipt(master)
        })
        .await
    }

    async fn verify(&self, root: &Path, master: &Master, cancel: &CancellationToken) -> Result<VerifiedReplica> {
        cancellable(cancel, async {
            let source = master.source(root).await?;
            let hash = &master.hash;
            let file = self.lookup(hash, "flac").await?.ok_or(CloudError::Missing)?;
            file.check(&format!("{hash}.flac"), hash, master.size_bytes, &source.sha256)?;
            self.id().receipt(master)
        })
        .await
    }

    async fn download(&self, hash: &str, destination: &Path, cancel: &CancellationToken) -> Result<()> {
        cancellable(cancel, async {
            let file = self.lookup(hash, "flac").await?.ok_or(CloudError::Missing)?;
            let entry = CloudEntry { hash: hash.to_owned(), size_bytes: file.size()? };
            let tmp = staging(destination)?;
            let mut out = File::create(&tmp).await?;
            let mut response = self.media(&file).await?;
            let mut remaining = entry.size_bytes;
            while let Some(bytes) = next_chunk(&mut response).await? {
                remaining = remaining.checked_sub(bytes.len() as u64).ok_or(CloudError::Integrity)?;
                out.write_all(&bytes).await?;
            }
            out.flush().await?;
            drop(out);
            publish(tmp, destination, &entry).await
        })
        .await
    }

    async fn delete(&self, hash: &str, cancel: &CancellationToken) -> Result<()> {
        cancellable(cancel, async {
            validate_hash(hash)?;
            for folder in self.folders().await? {
                for ext in ["flac", "json"] {
                    for file in self.find_all(&folder, &format!("{hash}.{ext}")).await? {
                        self.request(|| self.http.delete(format!("{}/drive/v3/files/{}", self.api, file.id))).await?;
                    }
                }
            }
            Ok(())
        })
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex as StdMutex;
    use wiremock::matchers::{body_string_contains, header, method, path, query_param, query_param_contains};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    fn client() -> DesktopClient {
        DesktopClient { client_id: "desktop".into(), client_secret: None }
    }

    fn drive(server: &MockServer) -> GoogleDrive {
        let _ = rustls::crypto::ring::default_provider().install_default();
        let mut drive = GoogleDrive::from_token(
            Client::builder().no_proxy().redirect(reqwest::redirect::Policy::none()).build().unwrap(),
            client(),
            Token { access_token: "access".into(), expires_in: 3600, refresh_token: Some("offline".into()) },
        )
        .unwrap();
        drive.api = server.uri();
        drive.token_url = format!("{}/token", server.uri());
        drive
    }

    async fn folder(server: &MockServer) {
        Mock::given(method("GET"))
            .and(path("/drive/v3/files"))
            .and(query_param("spaces", "appDataFolder"))
            .and(query_param_contains("q", "'appDataFolder' in parents"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"files":[{"id":"folder","name":FOLDER}]})))
            .mount(server)
            .await;
    }

    #[tokio::test]
    async fn loopback_state_and_pkce() {
        let sign_in = SignIn::begin(client()).await.unwrap();
        let url = sign_in.authorization_url();
        let params: HashMap<_, _> = url.query_pairs().into_owned().collect();
        assert_eq!(params["scope"], SCOPE);
        assert_eq!(params["code_challenge_method"], "S256");
        assert_eq!(params["code_challenge"], URL_SAFE_NO_PAD.encode(Sha256::digest(sign_in.verifier.as_bytes())));
        assert!(sign_in.callback("GET /?code=bad&state=wrong HTTP/1.1").is_none());
        let send = async {
            let mut socket = tokio::net::TcpStream::connect(sign_in.listener.local_addr().unwrap()).await.unwrap();
            socket
                .write_all(format!("GET /?state={}&code=abc%2B1 HTTP/1.1\r\nHost: localhost\r\n\r\n", params["state"]).as_bytes())
                .await
                .unwrap();
        };
        let (_, code) = tokio::join!(send, timeout(Duration::from_secs(5), sign_in.receive()));
        assert_eq!(code.unwrap().unwrap(), "abc+1");
    }

    #[tokio::test]
    async fn refreshes_on_expiry_and_unauthorized_preserving_offline_grant() {
        let server = MockServer::start().await;
        let drive = drive(&server);
        drive.session.lock().await.token.expires_in = 0;
        Mock::given(method("POST"))
            .and(path("/token"))
            .and(body_string_contains("refresh_token=offline"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"access_token":"new","expires_in":3600})))
            .expect(2)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/drive/v3/about"))
            .respond_with(ResponseTemplate::new(401))
            .with_priority(1)
            .up_to_n_times(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/drive/v3/about"))
            .and(header("Authorization", "Bearer new"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"storageQuota":{"limit":"8000000000","usage":"500"}})))
            .mount(&server)
            .await;
        assert_eq!(drive.available_bytes(&CancellationToken::new()).await.unwrap(), Some(7_999_999_500));
        assert_eq!(drive.refresh_token().await, "offline");
    }

    fn object(name: &str, hash: &str, bytes: &[u8]) -> serde_json::Value {
        json!({"id":"object","name":name,"size":bytes.len().to_string(),
            "sha256Checksum":format!("{:x}",Sha256::digest(bytes)),"appProperties":{"nikgob_blake3":hash}})
    }

    #[tokio::test]
    async fn creates_private_folder_and_resumes_after_partial_commit() {
        let server = MockServer::start().await;
        let drive = drive(&server);
        let dir = tempfile::tempdir().unwrap();
        let data = vec![42; CHUNK + 3];
        let hash = blake3::hash(&data).to_hex().to_string();
        let master = Master { hash: hash.clone(), rel_path: "master.flac".into(), size_bytes: data.len() as u64 };
        std::fs::write(dir.path().join(&master.rel_path), &data).unwrap();
        Mock::given(method("GET"))
            .and(path("/drive/v3/files"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"files":[]})))
            .expect(3)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/drive/v3/files"))
            .and(body_string_contains("appDataFolder"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"id":"folder","name":FOLDER})))
            .expect(1)
            .mount(&server)
            .await;
        for ext in ["json", "flac"] {
            Mock::given(method("POST"))
                .and(path("/upload/drive/v3/files"))
                .and(query_param("uploadType", "resumable"))
                .and(body_string_contains(format!("{hash}.{ext}")))
                .and(body_string_contains("nikgob_blake3"))
                .respond_with(ResponseTemplate::new(200).insert_header("Location", format!("{}/{ext}", server.uri())))
                .expect(1)
                .mount(&server)
                .await;
        }
        let sidecar = serde_json::to_vec(&master).unwrap();
        Mock::given(method("PUT"))
            .and(path("/json"))
            .and(wiremock::matchers::body_bytes(sidecar.clone()))
            .respond_with(ResponseTemplate::new(200).set_body_json(object(&format!("{hash}.json"), &hash, &sidecar)))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("PUT"))
            .and(path("/flac"))
            .and(header("Content-Range", "bytes 0-8388607/8388611"))
            .respond_with(ResponseTemplate::new(503).insert_header("Retry-After", "0"))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("PUT"))
            .and(path("/flac"))
            .and(header("Content-Range", "bytes */8388611"))
            .respond_with(ResponseTemplate::new(429).insert_header("Retry-After", "0"))
            .with_priority(1)
            .up_to_n_times(1)
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("PUT"))
            .and(path("/flac"))
            .and(header("Content-Range", "bytes */8388611"))
            .respond_with(ResponseTemplate::new(308).insert_header("Range", "bytes=0-8388607"))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("PUT"))
            .and(path("/flac"))
            .and(header("Content-Range", "bytes 8388608-8388610/8388611"))
            .and(wiremock::matchers::body_bytes(vec![42u8; 3]))
            .respond_with(ResponseTemplate::new(200).set_body_json(object(&format!("{hash}.flac"), &hash, &data)))
            .expect(1)
            .mount(&server)
            .await;
        let events = StdMutex::new(Vec::new());
        let report = |p: UploadProgress| events.lock().unwrap().push(p.bytes_sent);
        let receipt =
            timeout(Duration::from_secs(45), drive.upload(dir.path(), &master, CloudConfig::default(), &report, &CancellationToken::new()))
                .await
                .unwrap()
                .unwrap();
        assert_eq!(receipt.node_id, "cloud:gdrive");
        assert_eq!(receipt.file_hash, hash);
        assert_eq!(*events.lock().unwrap(), [CHUNK as u64, data.len() as u64]);
    }

    #[tokio::test]
    async fn paginated_listing_and_cancellation() {
        let server = MockServer::start().await;
        let drive = drive(&server);
        folder(&server).await;
        let hash = "b".repeat(64);
        Mock::given(method("GET"))
            .and(path("/drive/v3/files"))
            .and(query_param_contains("q", "'folder' in parents"))
            .and(wiremock::matchers::query_param_is_missing("pageToken"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"files":[{"name":"other","id":"other"}],"nextPageToken":"more"})))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/drive/v3/files"))
            .and(query_param("pageToken", "more"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(json!({"files":[{"name":format!("{hash}.flac"),"id":"audio","size":"42"}]})),
            )
            .expect(1)
            .mount(&server)
            .await;
        let cancel = CancellationToken::new();
        assert_eq!(drive.list(&cancel).await.unwrap(), [CloudEntry { hash, size_bytes: 42 }]);
        cancel.cancel();
        assert!(matches!(drive.list(&cancel).await, Err(CloudError::Cancelled)));
    }

    #[tokio::test]
    async fn restore_metadata_validates_the_requested_hash_and_path() {
        let server = MockServer::start().await;
        let drive = drive(&server);
        folder(&server).await;
        let hash = "c".repeat(64);
        let master = Master { hash: hash.clone(), rel_path: "Album/Track.flac".into(), size_bytes: 5_000_000_000 };
        let data = serde_json::to_vec(&master).unwrap();
        let file = object(&format!("{hash}.json"), &hash, &data);
        Mock::given(method("GET"))
            .and(path("/drive/v3/files"))
            .and(query_param_contains("q", format!("{hash}.json")))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"files":[file]})))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/drive/v3/files/object"))
            .and(query_param("alt", "media"))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(data.clone()))
            .expect(1)
            .mount(&server)
            .await;
        assert_eq!(drive.metadata(&hash, &CancellationToken::new()).await.unwrap(), master);
        assert!(matches!(read_metadata(&data, &"d".repeat(64)), Err(CloudError::Integrity)));
        let bad = Master { rel_path: "../track.flac".into(), ..master };
        assert!(read_metadata(&serde_json::to_vec(&bad).unwrap(), &hash).is_err());
    }

    #[tokio::test]
    async fn cancellation_interrupts_retry_wait() {
        let server = MockServer::start().await;
        let drive = drive(&server);
        let cancel = CancellationToken::new();
        let signal = cancel.clone();
        Mock::given(method("GET"))
            .and(path("/drive/v3/files"))
            .respond_with(move |_: &wiremock::Request| {
                signal.cancel();
                ResponseTemplate::new(429).insert_header("Retry-After", "60")
            })
            .expect(1)
            .mount(&server)
            .await;
        let result = timeout(Duration::from_secs(10), drive.list(&cancel)).await.unwrap();
        assert!(matches!(result, Err(CloudError::Cancelled)));
    }

    #[tokio::test]
    async fn detects_same_size_corruption_and_never_clobbers_restore() {
        let server = MockServer::start().await;
        let drive = drive(&server);
        folder(&server).await;
        let dir = tempfile::tempdir().unwrap();
        let hash = blake3::hash(b"good").to_hex().to_string();
        let master = Master { hash: hash.clone(), rel_path: "master.flac".into(), size_bytes: 4 };
        let destination = dir.path().join(&master.rel_path);
        std::fs::write(&destination, b"good").unwrap();
        let bad = object(&format!("{hash}.flac"), &hash, b"evil");
        Mock::given(method("GET"))
            .and(path("/drive/v3/files"))
            .and(query_param_contains("q", format!("{hash}.flac")))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"files":[bad]})))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/drive/v3/files"))
            .and(query_param_contains("q", format!("{hash}.json")))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"files":[]})))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/drive/v3/files/object"))
            .and(query_param("alt", "media"))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(b"evil".to_vec()))
            .with_priority(1)
            .up_to_n_times(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/drive/v3/files/object"))
            .and(query_param("alt", "media"))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(b"good".to_vec()))
            .mount(&server)
            .await;
        Mock::given(method("DELETE"))
            .and(path("/drive/v3/files/object"))
            .respond_with(ResponseTemplate::new(204))
            .expect(1)
            .mount(&server)
            .await;
        let cancel = CancellationToken::new();
        assert!(matches!(drive.verify(dir.path(), &master, &cancel).await, Err(CloudError::Integrity)));
        let copy = dir.path().join("restored.flac");
        assert!(matches!(drive.download(&hash, &copy, &cancel).await, Err(CloudError::Integrity)));
        assert!(!copy.exists());
        drive.download(&hash, &copy, &cancel).await.unwrap();
        assert_eq!(std::fs::read(&copy).unwrap(), b"good");
        std::fs::write(&copy, b"existing").unwrap();
        assert!(drive.download(&hash, &copy, &cancel).await.is_err());
        assert_eq!(std::fs::read(&copy).unwrap(), b"existing");
        drive.delete(&hash, &cancel).await.unwrap();
    }

    #[tokio::test]
    async fn duplicate_drive_folders_and_files_resolve_canonically_and_delete_all() {
        let server = MockServer::start().await;
        let drive = drive(&server);
        let dir = tempfile::tempdir().unwrap();
        let hash = blake3::hash(b"dup").to_hex().to_string();
        let hash2 = blake3::hash(b"only-in-b").to_hex().to_string();
        // Two concurrently created folders in appDataFolder: canonical picks lowest id ("folder-a"),
        // while list/lookup/download/delete still span both folders so backups in "folder-b" stay reachable.
        Mock::given(method("GET"))
            .and(path("/drive/v3/files"))
            .and(query_param("spaces", "appDataFolder"))
            .and(query_param_contains("q", "'appDataFolder' in parents"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "files": [
                    {"id": "folder-b", "name": FOLDER},
                    {"id": "folder-a", "name": FOLDER}
                ]
            })))
            .mount(&server)
            .await;

        let mut obj_b = object(&format!("{hash}.flac"), &hash, b"dup");
        obj_b["id"] = json!("obj-b");
        let mut obj_a = object(&format!("{hash}.flac"), &hash, b"dup");
        obj_a["id"] = json!("obj-a");
        let mut obj_only_b = object(&format!("{hash2}.flac"), &hash2, b"only-in-b");
        obj_only_b["id"] = json!("obj-only-b");

        // Folder listings for `list()`.
        Mock::given(method("GET"))
            .and(path("/drive/v3/files"))
            .and(query_param("q", format!("'folder-a' in parents and trashed = false and mimeType != '{FOLDER_TYPE}'")))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"files": [obj_b.clone(), obj_a.clone()]})))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/drive/v3/files"))
            .and(query_param("q", format!("'folder-b' in parents and trashed = false and mimeType != '{FOLDER_TYPE}'")))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"files": [obj_only_b.clone()]})))
            .mount(&server)
            .await;

        // Per-file lookups across both folders.
        Mock::given(method("GET"))
            .and(path("/drive/v3/files"))
            .and(query_param("q", format!("'folder-a' in parents and trashed = false and name = '{hash}.flac' and mimeType != '{FOLDER_TYPE}'")))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"files": [obj_b, obj_a]})))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/drive/v3/files"))
            .and(query_param("q", format!("'folder-b' in parents and trashed = false and name = '{hash}.flac' and mimeType != '{FOLDER_TYPE}'")))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"files": []})))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/drive/v3/files"))
            .and(query_param("q", format!("'folder-a' in parents and trashed = false and name = '{hash2}.flac' and mimeType != '{FOLDER_TYPE}'")))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"files": []})))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/drive/v3/files"))
            .and(query_param("q", format!("'folder-b' in parents and trashed = false and name = '{hash2}.flac' and mimeType != '{FOLDER_TYPE}'")))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"files": [obj_only_b]})))
            .mount(&server)
            .await;
        for f in ["folder-a", "folder-b"] {
            for h in [&hash, &hash2] {
                Mock::given(method("GET"))
                    .and(path("/drive/v3/files"))
                    .and(query_param("q", format!("'{f}' in parents and trashed = false and name = '{h}.json' and mimeType != '{FOLDER_TYPE}'")))
                    .respond_with(ResponseTemplate::new(200).set_body_json(json!({"files": []})))
                    .mount(&server)
                    .await;
            }
        }
        Mock::given(method("GET"))
            .and(path("/drive/v3/files/obj-only-b"))
            .and(query_param("alt", "media"))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(b"only-in-b".to_vec()))
            .expect(1)
            .mount(&server)
            .await;
        for id in ["obj-a", "obj-b", "obj-only-b"] {
            Mock::given(method("DELETE"))
                .and(path(format!("/drive/v3/files/{id}")))
                .respond_with(ResponseTemplate::new(204))
                .expect(1)
                .mount(&server)
                .await;
        }

        let cancel = CancellationToken::new();
        let listed = drive.list(&cancel).await.unwrap();
        assert_eq!(listed.len(), 2, "both folders listed and duplicate hash deduplicated");
        assert!(listed.iter().any(|e| e.hash == hash && e.size_bytes == 3));
        assert!(listed.iter().any(|e| e.hash == hash2 && e.size_bytes == 9));

        let entry = drive.stat(&hash, &cancel).await.unwrap().expect("canonical stat succeeds");
        assert_eq!((entry.hash.as_str(), entry.size_bytes), (hash.as_str(), 3));
        let entry2 = drive.stat(&hash2, &cancel).await.unwrap().expect("second-folder backup visible");
        assert_eq!((entry2.hash.as_str(), entry2.size_bytes), (hash2.as_str(), 9));

        let dest = dir.path().join("restored-b.flac");
        drive.download(&hash2, &dest, &cancel).await.unwrap();
        assert_eq!(std::fs::read(&dest).unwrap(), b"only-in-b");

        drive.delete(&hash, &cancel).await.unwrap();
        drive.delete(&hash2, &cancel).await.unwrap();
    }
}
