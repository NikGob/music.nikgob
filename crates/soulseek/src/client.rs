//! The embedded client: the server session, the listener, peer connections
//! (direct and through the server), searches both ways and the distributed
//! network. Transfers are in [`crate::transfer`].

use std::collections::{HashMap, VecDeque};
use std::future::Future;
use std::net::{Ipv4Addr, SocketAddrV4};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use log::{debug, info, warn};
use parking_lot::{Mutex, RwLock};
use tokio::net::tcp::OwnedReadHalf;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{Notify, Semaphore, mpsc, oneshot, watch};
use tokio::time::timeout;
use tokio_util::sync::CancellationToken;

use crate::codec::{self, read_frame, split_u8, split_u32};
use crate::limit::Limiter;
use crate::msg::{ConnType, DirEntry, DistribMsg, FromServer, MAJOR_VERSION, MINOR_VERSION, PeerInit, PeerMsg, SearchReply, ToServer};
use crate::share::ShareIndex;
use crate::transfer::{Downloads, Uploads};
use crate::{Config, Connection, Error, SearchQuery, SearchResult, ShareSettings, Status};

use crate::transfer::Download;

/// Frames longer than these are refused (and the connection dropped).
const SERVER_FRAME_LIMIT: usize = 16 << 20;
/// Maximum wire size of a compressed list/search peer frame (codes 5, 9, 37).
pub(crate) const PEER_FRAME_LIMIT: usize = 16 << 20;
/// Maximum wire size of a `UserInfoResponse` peer frame (code 16).
const PEER_USER_INFO_FRAME_LIMIT: usize = 4 << 20;
/// Maximum wire size of all other peer control frames.
const PEER_CONTROL_FRAME_LIMIT: usize = 256 * 1024;
/// Aggregate in-flight memory budget shared across all concurrent peer readers.
const PEER_FRAME_BUDGET: usize = 32 << 20;
const INIT_FRAME_LIMIT: usize = 4096;
const DISTRIB_FRAME_LIMIT: usize = 1 << 20;
/// Results kept per search.
const RESULTS_PER_SEARCH: usize = 5000;
/// Files sent in one search answer.
const ANSWER_LIMIT: usize = 100;
/// Search answers being sent at once; more are dropped.
const ANSWERS_AT_ONCE: usize = 4;
/// Concurrent inbound TCP handshakes awaiting `PeerInit`.
const MAX_INBOUND_HANDSHAKES: usize = 32;
/// Maximum concurrently attached inbound peer connections (`P` and `F`).
const MAX_INBOUND_PEERS: usize = 64;
/// Concurrent outbound `ConnectToPeer` pierce dials.
const MAX_PIERCE_DIALS: usize = 16;
/// Distributed parent candidates tried per `PossibleParents` batch.
const MAX_PARENT_CANDIDATES: usize = 4;
/// Once a search has a lossless answer and this long has brought nothing
/// further, the search's wait ends early.
const SEARCH_QUIET: Duration = Duration::from_secs(3);
/// How often a search's wait looks whether answers still come.
const SEARCH_POLL: Duration = Duration::from_millis(250);
/// How long after a search's wait ended its answers are still counted, so
/// its log line can tell how many peers still sent theirs; they are
/// dropped, its token gone after.
const SEARCH_TAIL: Duration = Duration::from_secs(10);
const SERVER_PING: Duration = Duration::from_secs(120);
/// Bytes waiting to be sent to one peer at most: a peer that lets more pile
/// up (it asks and does not read) is cut off. An empty queue takes a message
/// of any size (our own browse answer can be big).
const PEER_QUEUE_BYTES: usize = 32 << 20;

/// Per-message-code wire limit on `P` connections: only compressed list/search
/// payloads (5, 9, 37) and `UserInfoResponse` (16) may exceed the control cap.
fn peer_frame_limit_for_code(code: u32) -> usize {
    match code {
        5 | 9 | 37 => PEER_FRAME_LIMIT,
        16 => PEER_USER_INFO_FRAME_LIMIT,
        _ => PEER_CONTROL_FRAME_LIMIT,
    }
}

type Waiters<T> = Mutex<HashMap<(String, u32), oneshot::Sender<T>>>;

/// A message on its way to a peer: its own bytes, or bytes shared by many
/// answers (the browse answer).
enum Out {
    Own(Vec<u8>),
    Shared(Arc<[u8]>),
}

impl Out {
    fn bytes(&self) -> &[u8] {
        match self {
            Self::Own(v) => v,
            Self::Shared(a) => a,
        }
    }
}

/// A connection to a peer for peer messages.
pub(crate) struct PeerHandle {
    id: u64,
    tx: mpsc::UnboundedSender<Out>,
    /// Bytes handed to the writer and not yet written.
    queued: Arc<AtomicUsize>,
    closed: CancellationToken,
}

impl PeerHandle {
    pub(crate) fn send(&self, m: &PeerMsg) -> bool {
        self.push(Out::Own(m.encode()))
    }

    fn send_raw(&self, bytes: Arc<[u8]>) -> bool {
        self.push(Out::Shared(bytes))
    }

    fn push(&self, out: Out) -> bool {
        let n = out.bytes().len();
        let before = self.queued.fetch_add(n, Ordering::AcqRel);
        if before > 0 && before + n > PEER_QUEUE_BYTES {
            self.queued.fetch_sub(n, Ordering::AcqRel);
            debug!("soulseek: a peer does not read what it asks for; closing the connection");
            self.closed.cancel();
            return false;
        }
        if self.tx.send(out).is_err() {
            self.queued.fetch_sub(n, Ordering::AcqRel);
            return false;
        }
        true
    }

    fn live(&self) -> bool {
        !self.closed.is_cancelled()
    }
}

pub(crate) struct SearchSink {
    results: Mutex<Vec<SearchResult>>,
    created: Instant,
    /// The text the search went out with, told in its log line.
    query: String,
    /// What the peers answered, also once the wait ended (`ended`): the
    /// log line.
    stats: Mutex<SearchStats>,
}

/// What one search got: the answers taken while its wait ran, and the
/// late ones counted after it ended (dropped, not taken).
#[derive(Default)]
struct SearchStats {
    /// The search's wait is over: answers past this go to the late count.
    ended: bool,
    /// Files taken into `results`.
    files: usize,
    /// A lossless file came (the wait may end early then).
    lossless: bool,
    /// The peers whose answers were taken.
    peers: Vec<String>,
    /// Files that arrived after the wait ended, dropped.
    late: usize,
    /// The peers still answering after the wait ended.
    late_peers: Vec<String>,
}

impl SearchSink {
    /// One peer's answer: taken into the results while the search's wait
    /// runs, counted as late (and dropped) once it ended.
    fn answer(&self, user: &str, reply: &SearchReply) {
        let mut res = self.results.lock();
        let mut s = self.stats.lock();
        if s.ended {
            s.late += reply.files.len();
            if !s.late_peers.iter().any(|p| p == user) {
                s.late_peers.push(user.to_owned());
            }
            return;
        }
        if !s.peers.iter().any(|p| p == user) {
            s.peers.push(user.to_owned());
        }
        for f in &reply.files {
            if res.len() >= RESULTS_PER_SEARCH {
                break;
            }
            let r = SearchResult::from_entry(user, f.name.clone(), f, reply.slot_free, reply.avg_speed, reply.queue_len);
            s.files += 1;
            s.lossless |= r.lossless;
            res.push(r);
        }
    }
}

#[derive(Default)]
struct Distrib {
    parent: Option<String>,
    parent_conn: Option<CancellationToken>,
    trying: bool,
    trying_batch: u64,
    trying_cancel: Option<CancellationToken>,
    /// We told the server we are a branch root.
    root: bool,
}

pub(crate) struct Inner {
    pub(crate) cfg: Config,
    pub(crate) listen_port: u16,
    pub(crate) share_settings: Mutex<ShareSettings>,
    server_tx: Mutex<Option<mpsc::UnboundedSender<Vec<u8>>>>,
    conn_state: watch::Sender<Connection>,
    tokens: AtomicU32,
    conn_ids: AtomicU64,
    addr_waiters: Mutex<HashMap<String, Vec<oneshot::Sender<Option<SocketAddrV4>>>>>,
    /// Indirect connection requests waiting for a PierceFireWall (or None:
    /// the peer could not connect).
    pierce: Mutex<HashMap<u32, oneshot::Sender<Option<TcpStream>>>>,
    peers: Mutex<HashMap<String, Arc<PeerHandle>>>,
    connect_locks: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    searches: Mutex<HashMap<u32, Arc<SearchSink>>>,
    /// When the next search may be sent to the server: at most one every
    /// [`Config::search_pace`], across the whole client.
    search_pace: SearchPace,
    folder_waiters: Waiters<Vec<DirEntry>>,
    /// Answers to our transfer requests, by (user, token).
    pub(crate) transfer_responses: Waiters<(bool, Option<String>)>,
    pub(crate) downloads: Mutex<Downloads>,
    pub(crate) uploads: Mutex<Uploads>,
    pub(crate) share: RwLock<Arc<ShareIndex>>,
    excluded: RwLock<Vec<String>>,
    pub(crate) limiter: Limiter,
    distrib: Mutex<Distrib>,
    answer_slots: Arc<Semaphore>,
    inbound_slots: Arc<Semaphore>,
    inbound_peers: Arc<Semaphore>,
    pierce_slots: Arc<Semaphore>,
    peer_frame_budget: Arc<codec::FrameBudget>,
    answered: Mutex<VecDeque<(String, u32)>>,
    pub(crate) uploaded_bytes: AtomicU64,
    /// Our average upload speed, bytes per second (what search answers
    /// tell).
    pub(crate) avg_speed: AtomicU32,
    pub(crate) shutdown: CancellationToken,
    rescan: Notify,
}

/// The embedded Soulseek client. Cheap to clone; [`Client::shutdown`] stops
/// it.
#[derive(Clone)]
pub struct Client {
    pub(crate) inner: Arc<Inner>,
}

/// The search queue of [`Inner`]: when the next search may be sent to the
/// server, or `None` while none was.
type SearchPace = tokio::sync::Mutex<Option<tokio::time::Instant>>;

/// At most one search goes out at a time, `every` apart at least: a search
/// waits `pace`'s turn, and one that cancels while waiting sends nothing
/// (its turn stays where it was).
async fn paced<T>(pace: &SearchPace, every: Duration, send: impl Future<Output = Result<T, Error>>) -> Result<T, Error> {
    let mut next = pace.lock().await;
    if let Some(at) = *next {
        let now = tokio::time::Instant::now();
        if at > now {
            tokio::time::sleep(at - now).await;
        }
    }
    let sent = send.await?;
    *next = Some(tokio::time::Instant::now() + every);
    Ok(sent)
}

/// A running search; results keep coming while it is held.
pub struct SearchHandle {
    inner: Arc<Inner>,
    token: u32,
    sink: Arc<SearchSink>,
}

impl SearchHandle {
    pub fn token(&self) -> u32 {
        self.token
    }

    /// What came in so far.
    pub fn results(&self) -> Vec<SearchResult> {
        self.sink.results.lock().clone()
    }

    /// Waits at most `d`, then returns what came in. Once a lossless
    /// result has come and nothing further has for [`SEARCH_QUIET`], what
    /// is in is enough: the wait ends early.
    pub async fn wait(&self, d: Duration) -> Vec<SearchResult> {
        let end = tokio::time::Instant::now() + d;
        let mut files = self.sink.stats.lock().files;
        let mut quiet_since = tokio::time::Instant::now();
        loop {
            if tokio::time::Instant::now() >= end {
                break;
            }
            tokio::time::sleep(SEARCH_POLL).await;
            let (n, lossless) = {
                let s = self.sink.stats.lock();
                (s.files, s.lossless)
            };
            let now = tokio::time::Instant::now();
            if n != files {
                files = n;
                quiet_since = now;
            }
            if lossless && now - quiet_since >= SEARCH_QUIET {
                break;
            }
        }
        self.sink.stats.lock().ended = true;
        self.results()
    }
}

impl Drop for SearchHandle {
    fn drop(&mut self) {
        // Answers from here on are late: counted for a while longer, so
        // one line per search can tell what came in and what came too
        // late; then the token goes. Without a runtime there is nobody
        // to do the counting, so the token goes at once.
        self.sink.stats.lock().ended = true;
        // The results went with the caller (or nowhere): only the counts
        // stay for the line.
        self.sink.results.lock().clear();
        let sink = self.sink.clone();
        let token = self.token;
        if let Ok(h) = tokio::runtime::Handle::try_current() {
            let inner = self.inner.clone();
            h.spawn(async move {
                // A stopped client does not wait the tail out.
                tokio::select! {
                    () = tokio::time::sleep(SEARCH_TAIL) => {}
                    () = inner.shutdown.cancelled() => {}
                }
                inner.searches.lock().remove(&token);
                let s = sink.stats.lock();
                info!(
                    "soulseek: search {token} \"{}\": {} results from {} peers, {} from {} peers came after the wait ended and were dropped",
                    sink.query,
                    s.files,
                    s.peers.len(),
                    s.late,
                    s.late_peers.len()
                );
            });
        } else {
            self.inner.searches.lock().remove(&self.token);
        }
    }
}

async fn bind(port: u16) -> std::io::Result<TcpListener> {
    if port == 0 {
        return TcpListener::bind((Ipv4Addr::UNSPECIFIED, 0)).await;
    }
    let mut last = None;
    for p in port..port.saturating_add(10) {
        match TcpListener::bind((Ipv4Addr::UNSPECIFIED, p)).await {
            Ok(l) => return Ok(l),
            Err(e) => last = Some(e),
        }
    }
    Err(last.unwrap_or_else(|| std::io::Error::other("no port")))
}

/// Waits for the first of two attempts to succeed (the direct and the
/// indirect connection).
async fn first_ok<T>(
    a: impl Future<Output = Result<T, Error>>,
    b: impl Future<Output = Result<T, Error>>,
) -> Result<T, Error> {
    tokio::pin!(a, b);
    let mut a_err: Option<Error> = None;
    let mut b_err: Option<Error> = None;
    loop {
        tokio::select! {
            r = &mut a, if a_err.is_none() => match r {
                Ok(v) => return Ok(v),
                // An offline user will not answer the indirect request either.
                Err(e @ Error::Offline(_)) => return Err(e),
                Err(e) => a_err = Some(e),
            },
            r = &mut b, if b_err.is_none() => match r {
                Ok(v) => return Ok(v),
                Err(e) => b_err = Some(e),
            },
        }
        if a_err.is_some() && b_err.is_some() {
            return Err(b_err.or(a_err).expect("an error"));
        }
    }
}

/// Removes a pending indirect request when the attempt ends.
struct PierceGuard<'a>(&'a Inner, u32);

impl Drop for PierceGuard<'_> {
    fn drop(&mut self) {
        self.0.pierce.lock().remove(&self.1);
    }
}

/// The search in a message the server embeds, as sent, or (older servers)
/// with the body length in front.
fn embedded_search(code: u8, body: &[u8]) -> Option<(String, u32, String)> {
    if code != 3 {
        return None;
    }
    let parse = |b: &[u8]| match DistribMsg::decode(3, b) {
        Ok(DistribMsg::Search { user, token, query }) => Some((user, token, query)),
        _ => None,
    };
    parse(body).or_else(|| {
        let len = u32::from_le_bytes(body.get(..4)?.try_into().ok()?) as usize;
        (len == body.len() - 4).then(|| parse(&body[4..])).flatten()
    })
}

impl Client {
    /// Starts the client: binds the listener, then logs in and shares in
    /// the background. Fails at once when there are no credentials or no
    /// port to listen on.
    pub async fn start(cfg: Config) -> Result<Self, Error> {
        if cfg.username.trim().is_empty() || cfg.password.is_empty() {
            return Err(Error::Config("the Soulseek username and password are empty".into()));
        }
        let listener = bind(cfg.listen_port).await?;
        let listen_port = listener.local_addr()?.port();
        let inner = Arc::new(Inner {
            limiter: Limiter::new(cfg.share.upload_limit_kbps),
            share_settings: Mutex::new(cfg.share),
            cfg,
            listen_port,
            server_tx: Mutex::new(None),
            conn_state: watch::Sender::new(Connection::Disconnected),
            tokens: AtomicU32::new(fastrand_seed()),
            conn_ids: AtomicU64::new(1),
            addr_waiters: Mutex::default(),
            pierce: Mutex::default(),
            peers: Mutex::default(),
            connect_locks: Mutex::default(),
            searches: Mutex::default(),
            search_pace: SearchPace::default(),
            folder_waiters: Mutex::default(),
            transfer_responses: Mutex::default(),
            downloads: Mutex::default(),
            uploads: Mutex::default(),
            share: RwLock::new(Arc::new(ShareIndex::empty())),
            excluded: RwLock::default(),
            distrib: Mutex::default(),
            answer_slots: Arc::new(Semaphore::new(ANSWERS_AT_ONCE)),
            inbound_slots: Arc::new(Semaphore::new(MAX_INBOUND_HANDSHAKES)),
            inbound_peers: Arc::new(Semaphore::new(MAX_INBOUND_PEERS)),
            pierce_slots: Arc::new(Semaphore::new(MAX_PIERCE_DIALS)),
            peer_frame_budget: Arc::new(codec::FrameBudget::new(PEER_FRAME_BUDGET)),
            answered: Mutex::default(),
            uploaded_bytes: AtomicU64::new(0),
            avg_speed: AtomicU32::new(0),
            shutdown: CancellationToken::new(),
            rescan: Notify::new(),
        });
        info!("soulseek: listening on port {listen_port}");
        tokio::spawn(inner.clone().accept_loop(listener));
        tokio::spawn(inner.clone().share_loop());
        tokio::spawn(inner.clone().server_loop());
        Ok(Self { inner })
    }

    pub fn status(&self) -> Status {
        self.inner.status()
    }

    /// Waits until logged in, or until the login fails for good.
    pub async fn wait_logged_in(&self, within: Duration) -> Result<(), Error> {
        let mut rx = self.inner.conn_state.subscribe();
        let wait = async {
            loop {
                match &*rx.borrow_and_update() {
                    Connection::LoggedIn => return Ok(()),
                    Connection::Failed { reason } => return Err(Error::Login(reason.clone())),
                    _ => {}
                }
                if rx.changed().await.is_err() {
                    return Err(Error::NotLoggedIn);
                }
            }
        };
        timeout(within, wait).await.map_err(|_| Error::Timeout)?
    }

    /// Sends a search to the network at once; results come in on the
    /// handle. [`Self::search`] paces this over the whole client.
    pub fn start_search(&self, query: &SearchQuery) -> Result<SearchHandle, Error> {
        let inner = &self.inner;
        let token = inner.token();
        let text = query.text.trim().to_owned();
        let sink = Arc::new(SearchSink {
            results: Mutex::default(),
            created: Instant::now(),
            query: text.clone(),
            stats: Mutex::default(),
        });
        {
            let mut s = inner.searches.lock();
            s.retain(|_, v| v.created.elapsed() < Duration::from_secs(600));
            s.insert(token, sink.clone());
        }
        // Sent before the handle exists: a search that cannot go out never
        // was one, so it leaves no tail task and no log line.
        if let Err(e) = inner.server_send(ToServer::FileSearch { token, query: text }) {
            inner.searches.lock().remove(&token);
            return Err(e);
        }
        Ok(SearchHandle { inner: inner.clone(), token, sink })
    }

    /// Sends the search and waits at most `wait` for the results. The
    /// searches go out one at a time, at least
    /// [`Config::search_pace`] apart: a search waits its turn, and one
    /// that cancels while waiting sends nothing.
    pub async fn search(&self, query: &SearchQuery, wait: Duration) -> Result<Vec<SearchResult>, Error> {
        let h = paced(&self.inner.search_pace, self.inner.cfg.search_pace, async { self.start_search(query) }).await?;
        Ok(h.wait(wait).await)
    }

    /// Every file in a sharer's folder and its subfolders.
    pub async fn folder(&self, user: &str, folder: &str) -> Result<Vec<SearchResult>, Error> {
        let inner = &self.inner;
        let token = inner.token();
        let (tx, rx) = oneshot::channel();
        inner.folder_waiters.lock().insert((user.to_owned(), token), tx);
        let res = async {
            let h = inner.peer(user).await?;
            h.send(&PeerMsg::FolderContentsRequest { token, folder: folder.to_owned() });
            timeout(inner.cfg.timeouts.transfer, rx).await.map_err(|_| Error::Timeout)?.map_err(|_| Error::Cancelled)
        }
        .await;
        inner.folder_waiters.lock().remove(&(user.to_owned(), token));
        let dirs = res?;
        let mut out = Vec::new();
        for d in dirs {
            for f in &d.files {
                let path = format!("{}\\{}", d.name.trim_end_matches('\\'), f.name);
                out.push(SearchResult::from_entry(user, path, f, false, 0, 0));
            }
        }
        Ok(out)
    }

    /// Downloads `result` into `<dir>/<the sharer's folder name>/`; a
    /// partial file there from before is resumed.
    pub fn download(&self, result: &SearchResult, dir: &Path) -> Download {
        crate::transfer::start_download(&self.inner, result, dir)
    }

    pub fn downloads(&self) -> Vec<crate::DownloadInfo> {
        self.inner.downloads.lock().list()
    }

    /// One download of [`Self::downloads`].
    pub fn download_info(&self, id: u64) -> Option<crate::DownloadInfo> {
        self.inner.downloads.lock().info(id)
    }

    /// Running and queued uploads, then the last finished ones.
    pub fn uploads(&self) -> Vec<crate::UploadInfo> {
        self.inner.uploads.lock().list()
    }

    /// A download started earlier, by id.
    pub fn download_by_id(&self, id: u64) -> Option<Download> {
        self.inner.downloads.lock().handle(id)
    }

    pub fn share_settings(&self) -> ShareSettings {
        *self.inner.share_settings.lock()
    }

    /// Changes sharing live: turning it off ends queued and running uploads
    /// and leaves the distributed network.
    pub fn set_share(&self, s: ShareSettings) {
        self.inner.set_share(s);
    }

    /// Lists the shared folders again (after an import, say).
    pub fn rescan_share(&self) {
        self.inner.rescan.notify_one();
    }

    /// Stops everything; partial downloads stay for a resume.
    pub fn shutdown(&self) {
        self.inner.shutdown.cancel();
        self.inner.server_tx.lock().take();
    }
}

fn fastrand_seed() -> u32 {
    // Tokens only need to differ between runs; the clock is enough.
    let n = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(1, |d| d.subsec_nanos());
    (n % 1_000_000) + 1000
}

impl Inner {
    pub(crate) fn token(&self) -> u32 {
        self.tokens.fetch_add(1, Ordering::Relaxed)
    }

    pub(crate) fn server_send(&self, m: ToServer) -> Result<(), Error> {
        let g = self.server_tx.lock();
        let tx = g.as_ref().ok_or(Error::NotLoggedIn)?;
        tx.send(m.encode()).map_err(|_| Error::NotLoggedIn)
    }

    fn status(&self) -> Status {
        let share = self.share.read().clone();
        let enabled = self.share_settings.lock().enabled;
        let (uploads_active, uploads_queued) = self.uploads.lock().counts();
        let d = self.distrib.lock();
        Status {
            connection: self.conn_state.borrow().clone(),
            username: self.cfg.username.clone(),
            listen_port: self.listen_port,
            shared_files: if enabled { share.file_count() } else { 0 },
            shared_dirs: if enabled { share.dir_count() } else { 0 },
            uploads_active,
            uploads_queued,
            uploaded_bytes: self.uploaded_bytes.load(Ordering::Relaxed),
            downloads_active: self.downloads.lock().active(),
            distributed: d.parent.is_some() || d.root,
        }
    }

    fn set_state(&self, c: Connection) {
        self.conn_state.send_replace(c);
    }

    // ---- the server session ----

    async fn server_loop(self: Arc<Self>) {
        let mut wait = self.cfg.timeouts.reconnect;
        loop {
            if self.shutdown.is_cancelled() {
                break;
            }
            self.set_state(Connection::Connecting);
            let started = Instant::now();
            let res = self.server_session().await;
            self.server_tx.lock().take();
            self.addr_waiters.lock().clear();
            self.drop_parent(false);
            match res {
                Ok(()) => break,
                Err(Error::Login(reason)) => {
                    warn!("soulseek: login refused: {reason}");
                    self.set_state(Connection::Failed { reason });
                    break;
                }
                Err(Error::Denied(reason)) => {
                    warn!("soulseek: {reason}");
                    self.set_state(Connection::Failed { reason });
                    break;
                }
                Err(e) => {
                    info!("soulseek: server connection ended: {e}");
                    self.set_state(Connection::Disconnected);
                }
            }
            if started.elapsed() > Duration::from_secs(600) {
                wait = self.cfg.timeouts.reconnect;
            }
            tokio::select! {
                _ = self.shutdown.cancelled() => break,
                _ = tokio::time::sleep(wait) => {}
            }
            wait = (wait * 2).min(Duration::from_secs(300));
        }
        if !matches!(*self.conn_state.borrow(), Connection::Failed { .. }) {
            self.set_state(Connection::Disconnected);
        }
    }

    /// One session: connect, log in, then serve until it ends. `Ok` = shut
    /// down.
    async fn server_session(self: &Arc<Self>) -> Result<(), Error> {
        let stream = timeout(self.cfg.timeouts.connect, TcpStream::connect(&self.cfg.server))
            .await
            .map_err(|_| Error::Timeout)??;
        let _ = stream.set_nodelay(true);
        let ka = socket2::TcpKeepalive::new().with_time(Duration::from_secs(60)).with_interval(Duration::from_secs(20));
        let _ = socket2::SockRef::from(&stream).set_tcp_keepalive(&ka);
        let (mut rd, mut wr) = stream.into_split();
        let login = ToServer::Login {
            username: self.cfg.username.clone(),
            password: self.cfg.password.clone(),
            major: MAJOR_VERSION,
            minor: MINOR_VERSION,
        };
        codec::write_all(&mut wr, &login.encode()).await?;
        let frame = timeout(self.cfg.timeouts.indirect, read_frame(&mut rd, SERVER_FRAME_LIMIT))
            .await
            .map_err(|_| Error::Timeout)??;
        let (code, body) = split_u32(&frame)?;
        match FromServer::decode(code, body)? {
            FromServer::LoginOk { .. } => {}
            FromServer::LoginFailed { reason, detail } => {
                return Err(Error::Login(match detail {
                    Some(d) => format!("{reason}: {d}"),
                    None => reason,
                }));
            }
            _ => return Err(Error::Protocol("no login answer".into())),
        }
        info!("soulseek: logged in");
        let (tx, mut rx) = mpsc::unbounded_channel::<Vec<u8>>();
        *self.server_tx.lock() = Some(tx);
        let stop = self.shutdown.child_token();
        let writer_stop = stop.clone();
        let writer = tokio::spawn(async move {
            let mut ping = tokio::time::interval(SERVER_PING);
            ping.tick().await;
            loop {
                let bytes = tokio::select! {
                    _ = writer_stop.cancelled() => break,
                    _ = ping.tick() => ToServer::Ping.encode(),
                    m = rx.recv() => match m {
                        Some(b) => b,
                        None => break,
                    },
                };
                if codec::write_all(&mut wr, &bytes).await.is_err() {
                    break;
                }
            }
            writer_stop.cancel();
        });
        let share = *self.share_settings.lock();
        self.server_send(ToServer::SetWaitPort(u32::from(self.listen_port)))?;
        self.server_send(ToServer::SetStatus(2))?;
        self.announce_share();
        if share.enabled {
            self.server_send(ToServer::HaveNoParent(true))?;
        }
        self.server_send(ToServer::AcceptChildren(false))?;
        self.set_state(Connection::LoggedIn);
        let res = loop {
            let frame = tokio::select! {
                _ = stop.cancelled() => break if self.shutdown.is_cancelled() { Ok(()) } else { Err(Error::Protocol("server writer stopped".into())) },
                f = read_frame(&mut rd, SERVER_FRAME_LIMIT) => f,
            };
            let frame = match frame {
                Ok(f) => f,
                Err(e) => break Err(Error::Io(e)),
            };
            let Ok((code, body)) = split_u32(&frame) else { continue };
            match FromServer::decode(code, body) {
                Ok(FromServer::Relogged) => {
                    break Err(Error::Denied("logged in from somewhere else with this username".into()));
                }
                Ok(m) => self.on_server(m),
                Err(e) => debug!("soulseek: server message {code}: {e}"),
            }
        };
        stop.cancel();
        let _ = writer.await;
        res
    }

    fn on_server(self: &Arc<Self>, m: FromServer) {
        match m {
            FromServer::PeerAddress { user, ip, port } => {
                // No address: offline. Port 0: online but not listening, so
                // only the indirect way can work.
                let addr = (!ip.is_unspecified()).then(|| SocketAddrV4::new(ip, u16::try_from(port).unwrap_or(0)));
                for w in self.addr_waiters.lock().remove(&user).unwrap_or_default() {
                    let _ = w.send(addr);
                }
            }
            FromServer::ConnectToPeer { user, kind, ip, port, token, .. } => {
                // Port 0: nobody to reach through, as bad as a D
                // connection (we take no children); refuse it at once
                // rather than spend the whole connect timeout on it.
                if kind == ConnType::D || port == 0 || port > u32::from(u16::MAX) {
                    let _ = self.server_send(ToServer::CantConnectToPeer { token, user });
                    return;
                }
                let Ok(permit) = self.pierce_slots.clone().try_acquire_owned() else {
                    debug!("soulseek: too many outbound pierce dials; refusing {user}");
                    let _ = self.server_send(ToServer::CantConnectToPeer { token, user });
                    return;
                };
                let me = self.clone();
                tokio::spawn(async move {
                    let _permit = permit;
                    let addr = SocketAddrV4::new(ip, port as u16);
                    let pierce = async {
                        let mut s = timeout(me.cfg.timeouts.connect, TcpStream::connect(addr)).await.ok()?.ok()?;
                        codec::write_all(&mut s, &PeerInit::PierceFirewall(token).encode()).await.ok()?;
                        Some(s)
                    };
                    match pierce.await {
                        Some(s) => {
                            debug!("soulseek: indirect connect: reached {user} for its {} connection", kind.as_str());
                            me.dispatch(user, kind, s);
                        }
                        None => {
                            debug!("soulseek: cannot reach {user} for its {} connection", kind.as_str());
                            let _ = me.server_send(ToServer::CantConnectToPeer { token, user });
                        }
                    }
                });
            }
            FromServer::CantConnectToPeer { token } => {
                if let Some(w) = self.pierce.lock().remove(&token) {
                    let _ = w.send(None);
                }
            }
            FromServer::MessageUser { id, .. } => {
                let _ = self.server_send(ToServer::MessageAcked(id));
            }
            FromServer::FileSearch { user, token, query } => self.on_search(&user, token, &query),
            FromServer::EmbeddedMessage { code, body } => {
                if let Some((user, token, query)) = embedded_search(code, &body) {
                    self.became_root();
                    self.on_search(&user, token, &query);
                }
            }
            FromServer::PossibleParents(list) => self.try_parents(list),
            FromServer::ResetDistributed => self.drop_parent(true),
            FromServer::ExcludedSearchPhrases(v) => {
                *self.excluded.write() = v.into_iter().map(|p| p.to_lowercase()).collect();
            }
            _ => {}
        }
    }

    pub(crate) fn announce_share(&self) {
        let enabled = self.share_settings.lock().enabled;
        let share = self.share.read().clone();
        let (dirs, files) = if enabled { (share.dir_count(), share.file_count()) } else { (0, 0) };
        let _ = self.server_send(ToServer::SharedFoldersFiles { dirs, files });
    }

    fn set_share(self: &Arc<Self>, s: ShareSettings) {
        let was = std::mem::replace(&mut *self.share_settings.lock(), s);
        self.limiter.set_kbps(s.upload_limit_kbps);
        if was.enabled && !s.enabled {
            self.stop_uploads();
            self.drop_parent(false);
            self.distrib.lock().root = false;
            *self.share.write() = Arc::new(ShareIndex::empty());
            self.announce_share();
        } else if !was.enabled && s.enabled {
            self.rescan.notify_one();
            let _ = self.server_send(ToServer::HaveNoParent(true));
        }
        self.pump_uploads();
    }

    async fn share_loop(self: Arc<Self>) {
        loop {
            let enabled = self.share_settings.lock().enabled;
            if enabled && !self.cfg.share_folders.is_empty() {
                let folders = self.cfg.share_folders.clone();
                let cache = self.cfg.state_dir.as_ref().map(|d| d.join("share.cache"));
                let opts = self.cfg.scan;
                let started = Instant::now();
                let index = tokio::task::spawn_blocking(move || {
                    let _ = thread_priority::set_current_thread_priority(thread_priority::ThreadPriority::Min);
                    ShareIndex::scan(&folders, cache.as_deref(), opts)
                })
                .await;
                if let Ok(index) = index
                    && self.share_settings.lock().enabled
                {
                    info!(
                        "soulseek: sharing {} files in {} folders (listed in {:.1} s)",
                        index.file_count(),
                        index.dir_count(),
                        started.elapsed().as_secs_f64()
                    );
                    *self.share.write() = Arc::new(index);
                    self.announce_share();
                }
            }
            let every = self.cfg.rescan_every.unwrap_or(Duration::from_secs(u64::from(u32::MAX)));
            tokio::select! {
                _ = self.shutdown.cancelled() => break,
                _ = self.rescan.notified() => {}
                _ = tokio::time::sleep(every) => {}
            }
        }
    }

    // ---- peer connections ----

    async fn accept_loop(self: Arc<Self>, listener: TcpListener) {
        loop {
            let (s, _) = tokio::select! {
                _ = self.shutdown.cancelled() => break,
                r = listener.accept() => match r {
                    Ok(v) => v,
                    Err(e) => {
                        debug!("soulseek: accept: {e}");
                        tokio::time::sleep(Duration::from_millis(100)).await;
                        continue;
                    }
                },
            };
            let Ok(permit) = self.inbound_slots.clone().try_acquire_owned() else {
                debug!("soulseek: too many inbound handshakes; dropping connection");
                drop(s);
                continue;
            };
            let me = self.clone();
            tokio::spawn(async move {
                let _permit = permit;
                me.inbound(s).await;
            });
        }
    }

    async fn inbound(self: Arc<Self>, mut s: TcpStream) {
        let Ok(Ok(frame)) = timeout(self.cfg.timeouts.indirect, read_frame(&mut s, INIT_FRAME_LIMIT)).await else {
            return;
        };
        let Ok((code, body)) = split_u8(&frame) else { return };
        match PeerInit::decode(code, body) {
            Ok(PeerInit::PierceFirewall(token)) => {
                if let Some(w) = self.pierce.lock().remove(&token) {
                    let _ = w.send(Some(s));
                }
            }
            Ok(PeerInit::Init { user, kind, .. }) => {
                debug!("soulseek: {user} connected to us for its {} connection", kind.as_str());
                self.dispatch(user, kind, s);
            }
            Err(e) => debug!("soulseek: peer init: {e}"),
        }
    }

    /// A connection a peer opened (directly, or by our answer to its
    /// indirect request).
    fn dispatch(self: &Arc<Self>, user: String, kind: ConnType, s: TcpStream) {
        match kind {
            ConnType::P => {
                let Ok(permit) = self.inbound_peers.clone().try_acquire_owned() else {
                    debug!("soulseek: too many attached inbound peers; dropping {user}");
                    return;
                };
                self.attach_peer_with_permit(&user, s, Some(permit));
            }
            // A file connection is always opened by the side that uploads.
            ConnType::F => {
                let Ok(permit) = self.inbound_peers.clone().try_acquire_owned() else {
                    debug!("soulseek: too many inbound connections; dropping F from {user}");
                    return;
                };
                let me = self.clone();
                tokio::spawn(async move {
                    let _permit = permit;
                    crate::transfer::incoming_file(me, user, s).await;
                });
            }
            // We take no children in the distributed network.
            ConnType::D => {}
        }
    }

    async fn peer_address(&self, user: &str) -> Result<Option<SocketAddrV4>, Error> {
        let (tx, rx) = oneshot::channel();
        let first = {
            let mut w = self.addr_waiters.lock();
            let v = w.entry(user.to_owned()).or_default();
            v.retain(|s| !s.is_closed());
            v.push(tx);
            v.len() == 1
        };
        if first {
            self.server_send(ToServer::GetPeerAddress(user.to_owned()))?;
        }
        match timeout(self.cfg.timeouts.indirect, rx).await {
            Ok(Ok(a)) => Ok(a),
            Ok(Err(_)) => Err(Error::NotLoggedIn),
            Err(_) => Err(Error::Timeout),
        }
    }

    /// Opens a connection of `kind` to `user`: directly to the address the
    /// server gives, and at the same time asks the server to have the peer
    /// connect to us; the first that works is used.
    pub(crate) async fn connect(self: &Arc<Self>, user: &str, kind: ConnType) -> Result<TcpStream, Error> {
        let token = self.token();
        let (tx, rx) = oneshot::channel();
        self.pierce.lock().insert(token, tx);
        let _guard = PierceGuard(self, token);
        self.server_send(ToServer::ConnectToPeer { token, user: user.to_owned(), kind })?;
        let direct = async {
            let addr = self.peer_address(user).await?.ok_or_else(|| Error::Offline(user.to_owned()))?;
            if addr.port() == 0 {
                return Err(Error::Unreachable(user.to_owned()));
            }
            let mut s = timeout(self.cfg.timeouts.connect, TcpStream::connect(addr))
                .await
                .map_err(|_| Error::Unreachable(user.to_owned()))??;
            let init = PeerInit::Init { user: self.cfg.username.clone(), kind, token: 0 };
            codec::write_all(&mut s, &init.encode()).await?;
            Ok(s)
        };
        let indirect = async {
            match timeout(self.cfg.timeouts.indirect, rx).await {
                Ok(Ok(Some(s))) => Ok(s),
                _ => Err(Error::Unreachable(user.to_owned())),
            }
        };
        let s = first_ok(direct, indirect).await?;
        let _ = s.set_nodelay(true);
        Ok(s)
    }

    /// Opens an indirect connection of `kind` to `user` via `ConnectToPeer`
    /// and `PierceFirewall` only, without re-dialing TCP directly.
    async fn connect_indirect(self: &Arc<Self>, user: &str, kind: ConnType) -> Result<TcpStream, Error> {
        let token = self.token();
        let (tx, rx) = oneshot::channel();
        self.pierce.lock().insert(token, tx);
        let _guard = PierceGuard(self, token);
        self.server_send(ToServer::ConnectToPeer { token, user: user.to_owned(), kind })?;
        let s = match timeout(self.cfg.timeouts.indirect, rx).await {
            Ok(Ok(Some(s))) => s,
            _ => return Err(Error::Unreachable(user.to_owned())),
        };
        let _ = s.set_nodelay(true);
        Ok(s)
    }

    /// The open `P` connection to `user`, if any.
    pub(crate) fn live_peer(&self, user: &str) -> Option<Arc<PeerHandle>> {
        self.peers.lock().get(user).filter(|h| h.live()).cloned()
    }

    /// The `P` connection to `user`, opened if there is none.
    pub(crate) async fn peer(self: &Arc<Self>, user: &str) -> Result<Arc<PeerHandle>, Error> {
        if let Some(h) = self.live_peer(user) {
            return Ok(h);
        }
        let _permit = lock_connect(&self.connect_locks, user).await;
        if let Some(h) = self.live_peer(user) {
            return Ok(h);
        }
        let s = self.connect(user, ConnType::P).await?;
        Ok(self.attach_peer(user, s))
    }

    fn attach_peer(self: &Arc<Self>, user: &str, s: TcpStream) -> Arc<PeerHandle> {
        self.attach_peer_with_permit(user, s, None)
    }

    fn attach_peer_with_permit(
        self: &Arc<Self>,
        user: &str,
        s: TcpStream,
        inbound_permit: Option<tokio::sync::OwnedSemaphorePermit>,
    ) -> Arc<PeerHandle> {
        let (rd, mut wr) = s.into_split();
        let (tx, mut rx) = mpsc::unbounded_channel::<Out>();
        let closed = self.shutdown.child_token();
        let queued = Arc::new(AtomicUsize::new(0));
        let h = Arc::new(PeerHandle {
            id: self.conn_ids.fetch_add(1, Ordering::Relaxed),
            tx,
            queued: queued.clone(),
            closed: closed.clone(),
        });
        if let Some(old) = self.peers.lock().insert(user.to_owned(), h.clone()) {
            old.closed.cancel();
        }
        // A peer that stops reading stalls a write; past this it is let go.
        let write_limit = self.cfg.timeouts.peer_idle;
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = closed.cancelled() => break,
                    m = rx.recv() => match m {
                        Some(b) => {
                            let written = timeout(write_limit, codec::write_all(&mut wr, b.bytes())).await;
                            queued.fetch_sub(b.bytes().len(), Ordering::AcqRel);
                            if !matches!(written, Ok(Ok(()))) {
                                break;
                            }
                        }
                        None => break,
                    },
                }
            }
            closed.cancel();
        });
        tokio::spawn(self.clone().peer_reader(user.to_owned(), rd, h.clone(), inbound_permit));
        h
    }

    async fn peer_reader(
        self: Arc<Self>,
        user: String,
        mut rd: OwnedReadHalf,
        h: Arc<PeerHandle>,
        inbound_permit: Option<tokio::sync::OwnedSemaphorePermit>,
    ) {
        let _inbound_permit = inbound_permit;
        loop {
            let frame = tokio::select! {
                _ = h.closed.cancelled() => break,
                r = timeout(
                    self.cfg.timeouts.peer_idle,
                    codec::read_peer_frame(
                        &mut rd,
                        PEER_FRAME_LIMIT,
                        &self.peer_frame_budget,
                        peer_frame_limit_for_code,
                    ),
                ) => r,
            };
            let Ok(Ok(frame)) = frame else { break };
            let Ok((code, body)) = split_u32(&frame) else { break };
            match PeerMsg::decode(code, body) {
                Ok(m) => self.on_peer(&user, m, &h),
                Err(e) => debug!("soulseek: peer message {code} from {user}: {e}"),
            }
        }
        h.closed.cancel();
        let mut peers = self.peers.lock();
        if peers.get(&user).is_some_and(|p| p.id == h.id) {
            peers.remove(&user);
        }
    }

    fn on_peer(self: &Arc<Self>, user: &str, m: PeerMsg, h: &Arc<PeerHandle>) {
        let sharing = self.share_settings.lock().enabled;
        match m {
            PeerMsg::SharedFileListRequest => {
                if sharing {
                    let share = self.share.read().clone();
                    h.send_raw(share.browse_message());
                } else {
                    h.send(&PeerMsg::SharedFileListResponse(Vec::new()));
                }
            }
            PeerMsg::FileSearchResponse(reply) => {
                let Some(sink) = self.searches.lock().get(&reply.token).cloned() else { return };
                sink.answer(user, &reply);
            }
            PeerMsg::UserInfoRequest => {
                let s = *self.share_settings.lock();
                let (active, queued) = self.uploads.lock().counts();
                h.send(&PeerMsg::UserInfoResponse {
                    description: String::new(),
                    total_uploads: s.upload_slots,
                    queue_size: queued,
                    slots_free: s.enabled && active < s.upload_slots.max(1),
                });
            }
            PeerMsg::FolderContentsRequest { token, folder } => {
                let dirs = if sharing { self.share.read().folder(&folder) } else { Vec::new() };
                h.send(&PeerMsg::FolderContentsResponse { token, folder, dirs });
            }
            PeerMsg::FolderContentsResponse { token, dirs, .. } => {
                if let Some(w) = self.folder_waiters.lock().remove(&(user.to_owned(), token)) {
                    let _ = w.send(dirs);
                }
            }
            other => self.on_transfer_msg(user, other, h),
        }
    }

    // ---- searches from others ----

    fn on_search(self: &Arc<Self>, user: &str, token: u32, query: &str) {
        if user == self.cfg.username || !self.share_settings.lock().enabled {
            return;
        }
        {
            let mut seen = self.answered.lock();
            if seen.iter().any(|(u, t)| u == user && *t == token) {
                return;
            }
            if seen.len() >= 512 {
                seen.pop_front();
            }
            seen.push_back((user.to_owned(), token));
        }
        let files = {
            let excluded = self.excluded.read();
            self.share.read().search(query, &excluded, ANSWER_LIMIT)
        };
        if files.is_empty() {
            return;
        }
        let Ok(permit) = self.answer_slots.clone().try_acquire_owned() else {
            debug!("soulseek: busy, a search answer is dropped");
            return;
        };
        let me = self.clone();
        let user = user.to_owned();
        tokio::spawn(async move {
            let s = *me.share_settings.lock();
            let (active, queued) = me.uploads.lock().counts();
            let reply = crate::msg::SearchReply {
                user: me.cfg.username.clone(),
                token,
                files,
                slot_free: active < s.upload_slots.max(1),
                avg_speed: me.avg_speed.load(Ordering::Relaxed),
                queue_len: queued,
                private: Vec::new(),
            };
            match me.peer(&user).await {
                Ok(h) => {
                    h.send(&PeerMsg::FileSearchResponse(reply));
                }
                Err(e) => debug!("soulseek: cannot answer {user}'s search: {e}"),
            }
            drop(permit);
        });
    }

    // ---- the distributed network ----

    fn became_root(&self) {
        if !self.share_settings.lock().enabled {
            return;
        }
        let mut d = self.distrib.lock();
        if d.root || d.parent.is_some() {
            return;
        }
        d.root = true;
        drop(d);
        let _ = self.server_send(ToServer::BranchLevel(0));
        let _ = self.server_send(ToServer::BranchRoot(self.cfg.username.clone()));
    }

    fn drop_parent(&self, ask_again: bool) {
        let mut d = self.distrib.lock();
        d.parent = None;
        if let Some(c) = d.parent_conn.take() {
            c.cancel();
        }
        if let Some(c) = d.trying_cancel.take() {
            c.cancel();
        }
        d.trying = false;
        drop(d);
        if ask_again && self.share_settings.lock().enabled {
            let _ = self.server_send(ToServer::HaveNoParent(true));
        }
    }

    fn try_parents(self: &Arc<Self>, list: Vec<(String, Ipv4Addr, u32)>) {
        if !self.share_settings.lock().enabled {
            return;
        }
        let batch_cancel = self.shutdown.child_token();
        let batch_id = {
            let mut d = self.distrib.lock();
            if d.parent.is_some() || d.trying {
                return;
            }
            d.trying = true;
            d.trying_batch = d.trying_batch.wrapping_add(1);
            d.trying_cancel = Some(batch_cancel.clone());
            d.trying_batch
        };
        let me = self.clone();
        tokio::spawn(async move {
            let mut set = tokio::task::JoinSet::new();
            for (user, ip, port) in list
                .into_iter()
                .filter(|(user, _, port)| user != &me.cfg.username && *port > 0 && *port <= u32::from(u16::MAX))
                .take(MAX_PARENT_CANDIDATES)
            {
                let me = me.clone();
                let cancel = batch_cancel.clone();
                set.spawn(async move {
                    let addr = SocketAddrV4::new(ip, port as u16);
                    let direct = async {
                        let mut s = timeout(me.cfg.timeouts.connect, TcpStream::connect(addr))
                            .await
                            .map_err(|_| Error::Timeout)??;
                        let init = PeerInit::Init { user: me.cfg.username.clone(), kind: ConnType::D, token: 0 };
                        codec::write_all(&mut s, &init.encode()).await?;
                        let _ = s.set_nodelay(true);
                        Ok::<_, Error>(s)
                    };
                    let direct_res = tokio::select! {
                        _ = cancel.cancelled() => return Ok(()),
                        r = direct => r,
                    };
                    let s = match direct_res {
                        Ok(s) => s,
                        Err(_) => {
                            if cancel.is_cancelled() {
                                return Ok(());
                            }
                            tokio::select! {
                                _ = cancel.cancelled() => return Ok(()),
                                r = me.connect_indirect(&user, ConnType::D) => r?,
                            }
                        }
                    };
                    me.parent_conn(user, s, cancel).await;
                    Ok::<_, Error>(())
                });
            }
            loop {
                tokio::select! {
                    _ = batch_cancel.cancelled() => break,
                    next = set.join_next() => {
                        if next.is_none() {
                            break;
                        }
                    }
                }
            }
            batch_cancel.cancel();
            set.detach_all();
            let mut d = me.distrib.lock();
            if d.trying_batch == batch_id {
                d.trying_cancel = None;
                if d.parent.is_none() {
                    d.trying = false;
                }
            }
        });
    }

    /// Reads a (would-be) parent's connection; the first that sends its
    /// branch level and a search becomes the parent and cancels all losing
    /// candidates in the batch via `batch_cancel`.
    async fn parent_conn(self: &Arc<Self>, user: String, s: TcpStream, batch_cancel: CancellationToken) {
        let (mut rd, _wr) = s.into_split();
        let stop = self.shutdown.child_token();
        let mut level: Option<i32> = None;
        let mut root: Option<String> = None;
        let mut adopted = false;
        loop {
            let frame = if adopted {
                tokio::select! {
                    _ = stop.cancelled() => break,
                    r = timeout(Duration::from_secs(300), read_frame(&mut rd, DISTRIB_FRAME_LIMIT)) => r,
                }
            } else {
                tokio::select! {
                    _ = stop.cancelled() => break,
                    _ = batch_cancel.cancelled() => break,
                    r = timeout(Duration::from_secs(300), read_frame(&mut rd, DISTRIB_FRAME_LIMIT)) => r,
                }
            };
            let Ok(Ok(frame)) = frame else { break };
            let Ok((code, body)) = split_u8(&frame) else { break };
            let search = match DistribMsg::decode(code, body) {
                Ok(DistribMsg::BranchLevel(l)) => {
                    level = Some(l);
                    if l == 0 {
                        root.get_or_insert_with(|| user.clone());
                    }
                    None
                }
                Ok(DistribMsg::BranchRoot(r)) => {
                    root = Some(r);
                    None
                }
                Ok(DistribMsg::Search { user, token, query }) => Some((user, token, query)),
                Ok(DistribMsg::Embedded { code, body }) => embedded_search(code, &body),
                _ => None,
            };
            let Some((from, token, query)) = search else { continue };
            if !adopted {
                let Some(l) = level else { continue };
                if !self.share_settings.lock().enabled {
                    break;
                }
                let mut d = self.distrib.lock();
                if d.parent.is_some() {
                    break;
                }
                d.parent = Some(user.clone());
                d.parent_conn = Some(stop.clone());
                d.root = false;
                d.trying = false;
                d.trying_cancel = None;
                drop(d);
                adopted = true;
                // Cancel all losing candidates; the adopted winner stays live on `stop`.
                batch_cancel.cancel();
                let next_level = l.saturating_add(1);
                info!("soulseek: distributed parent {user} (branch level {next_level})");
                let _ = self.server_send(ToServer::HaveNoParent(false));
                let _ = self.server_send(ToServer::BranchLevel(next_level.max(1) as u32));
                let _ = self.server_send(ToServer::BranchRoot(root.clone().unwrap_or_else(|| user.clone())));
            }
            self.on_search(&from, token, &query);
        }
        if adopted {
            let mut d = self.distrib.lock();
            if d.parent.as_deref() == Some(user.as_str()) {
                d.parent = None;
                d.parent_conn = None;
                drop(d);
                if !self.shutdown.is_cancelled() && self.share_settings.lock().enabled {
                    let _ = self.server_send(ToServer::HaveNoParent(true));
                }
            }
        }
    }
}

struct ConnectLockCleanup<'a> {
    locks: &'a Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    user: String,
    lock: Arc<tokio::sync::Mutex<()>>,
}

impl Drop for ConnectLockCleanup<'_> {
    fn drop(&mut self) {
        let mut map = self.locks.lock();
        // Remove the entry only if it is still this lock and nobody else holds
        // a reference (only `map` and `self.lock` remain).
        if map.get(&self.user).is_some_and(|cur| Arc::ptr_eq(cur, &self.lock))
            && Arc::strong_count(&self.lock) == 2
        {
            map.remove(&self.user);
        }
    }
}

struct ConnectLockPermit<'a> {
    _guard: Option<tokio::sync::OwnedMutexGuard<()>>,
    _cleanup: ConnectLockCleanup<'a>,
}

impl Drop for ConnectLockPermit<'_> {
    fn drop(&mut self) {
        // Release the per-user mutex before `_cleanup` inspects the refcount
        // and removes the map entry.
        drop(self._guard.take());
    }
}

async fn lock_connect<'a>(
    locks: &'a Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    user: &str,
) -> ConnectLockPermit<'a> {
    let lock = locks.lock().entry(user.to_owned()).or_default().clone();
    let cleanup = ConnectLockCleanup {
        locks,
        user: user.to_owned(),
        lock: Arc::clone(&lock),
    };
    let guard = lock.lock_owned().await;
    ConnectLockPermit {
        _guard: Some(guard),
        _cleanup: cleanup,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_peer_that_does_not_read_is_cut_off() {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let h = PeerHandle { id: 1, tx, queued: Arc::new(AtomicUsize::new(0)), closed: CancellationToken::new() };
        // An answer bigger than the limit still goes into an empty queue.
        let big: Arc<[u8]> = vec![0u8; PEER_QUEUE_BYTES + 1].into();
        assert!(h.send_raw(big.clone()));
        // A peer asking again and again without reading: no second copy
        // piles up, and the connection is closed.
        assert!(!h.send_raw(big.clone()));
        assert!(h.closed.is_cancelled());
        assert_eq!(h.queued.load(Ordering::Relaxed), PEER_QUEUE_BYTES + 1);
        let first = rx.try_recv().unwrap();
        assert!(matches!(&first, Out::Shared(a) if Arc::ptr_eq(a, &big)), "the bytes are shared, not copied");
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn small_messages_fill_the_queue_up_to_the_limit() {
        let (tx, _rx) = mpsc::unbounded_channel();
        let h = PeerHandle { id: 1, tx, queued: Arc::new(AtomicUsize::new(0)), closed: CancellationToken::new() };
        let chunk: Arc<[u8]> = vec![0u8; 1 << 20].into();
        let mut sent = 0;
        while h.send_raw(chunk.clone()) {
            sent += 1;
            assert!(sent <= 64, "the queue never filled");
        }
        assert_eq!(sent, PEER_QUEUE_BYTES >> 20);
        assert!(h.closed.is_cancelled());
    }

    #[test]
    fn embedded_search_reads_both_layouts() {
        let body = DistribMsg::search_body("bob", 7, "aimer");
        assert_eq!(embedded_search(3, &body), Some(("bob".into(), 7, "aimer".into())));
        let mut prefixed = (body.len() as u32).to_le_bytes().to_vec();
        prefixed.extend_from_slice(&body);
        assert_eq!(embedded_search(3, &prefixed), Some(("bob".into(), 7, "aimer".into())));
        assert_eq!(embedded_search(4, &body), None);
    }

    /// The search queue: the first search goes out at once, the next waits
    /// its pace after it, and one that cancels while waiting its turn
    /// leaves the turn where it was for the next.
    #[tokio::test(start_paused = true)]
    async fn searches_go_out_one_every_pace() {
        let pace = std::sync::Arc::new(SearchPace::default());
        let every = Duration::from_secs(7);
        let start = tokio::time::Instant::now();
        paced(&pace, every, async { Ok::<(), Error>(()) }).await.unwrap();
        assert_eq!(tokio::time::Instant::now(), start);
        paced(&pace, every, async { Ok::<(), Error>(()) }).await.unwrap();
        assert_eq!(tokio::time::Instant::now() - start, every);
        let gone = {
            let pace = pace.clone();
            tokio::spawn(async move { paced(&pace, every, async { Ok::<(), Error>(()) }).await })
        };
        tokio::time::sleep(Duration::from_millis(100)).await;
        gone.abort();
        paced(&pace, every, async { Ok::<(), Error>(()) }).await.unwrap();
        assert_eq!(tokio::time::Instant::now() - start, 2 * every);
    }

    #[tokio::test]
    async fn connect_locks_clean_up_without_removing_held_entry() {
        let locks: Arc<Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>> = Arc::default();

        // Single acquire + early return cleans up immediately.
        {
            let _permit = lock_connect(&locks, "alice").await;
            assert!(locks.lock().contains_key("alice"));
        }
        assert!(locks.lock().is_empty());

        // Holder stays in map while a second waiter is queued and cancelled.
        let holder = lock_connect(&locks, "bob").await;
        let first_ptr = Arc::clone(locks.lock().get("bob").unwrap());

        let locks_waiter = Arc::clone(&locks);
        let waiter = tokio::spawn(async move {
            let _p = lock_connect(&locks_waiter, "bob").await;
        });
        // Give the waiter task time to park on the per-user mutex.
        for _ in 0..10 {
            if Arc::strong_count(&first_ptr) > 3 {
                break;
            }
            tokio::task::yield_now().await;
        }
        assert!(Arc::strong_count(&first_ptr) > 3, "waiter should share the held mutex");

        // Cancelling the waiter must not remove the entry held by `holder`.
        waiter.abort();
        let _ = waiter.await;
        assert!(
            locks.lock().get("bob").is_some_and(|cur| Arc::ptr_eq(cur, &first_ptr)),
            "held lock must stay in the map after waiter cancellation"
        );

        // A second waiter that stays queued runs after `holder` drops and then
        // removes the map entry when it finishes.
        let locks_second = Arc::clone(&locks);
        let second = tokio::spawn(async move {
            let _p = lock_connect(&locks_second, "bob").await;
            assert!(locks_second.lock().contains_key("bob"));
        });
        for _ in 0..10 {
            if Arc::strong_count(&first_ptr) > 3 {
                break;
            }
            tokio::task::yield_now().await;
        }
        drop(first_ptr);
        drop(holder);
        second.await.unwrap();
        assert!(locks.lock().is_empty());
    }

    fn test_inner(share_enabled: bool) -> Arc<Inner> {
        test_inner_with_inbound_cap(share_enabled, MAX_INBOUND_PEERS)
    }

    fn test_inner_with_inbound_cap(share_enabled: bool, max_inbound: usize) -> Arc<Inner> {
        let mut cfg = Config::default();
        cfg.username = "alice".into();
        cfg.password = "pw".into();
        cfg.share.enabled = share_enabled;
        Arc::new(Inner {
            limiter: Limiter::new(0),
            share_settings: Mutex::new(cfg.share),
            cfg,
            listen_port: 0,
            server_tx: Mutex::new(None),
            conn_state: watch::Sender::new(Connection::LoggedIn),
            tokens: AtomicU32::new(1),
            conn_ids: AtomicU64::new(1),
            addr_waiters: Mutex::default(),
            pierce: Mutex::default(),
            peers: Mutex::default(),
            connect_locks: Mutex::default(),
            searches: Mutex::default(),
            search_pace: SearchPace::default(),
            folder_waiters: Mutex::default(),
            transfer_responses: Mutex::default(),
            downloads: Mutex::default(),
            uploads: Mutex::default(),
            share: RwLock::new(Arc::new(ShareIndex::empty())),
            excluded: RwLock::default(),
            distrib: Mutex::default(),
            answer_slots: Arc::new(Semaphore::new(ANSWERS_AT_ONCE)),
            inbound_slots: Arc::new(Semaphore::new(MAX_INBOUND_HANDSHAKES)),
            inbound_peers: Arc::new(Semaphore::new(max_inbound)),
            pierce_slots: Arc::new(Semaphore::new(MAX_PIERCE_DIALS)),
            peer_frame_budget: Arc::new(codec::FrameBudget::new(PEER_FRAME_BUDGET)),
            answered: Mutex::default(),
            uploaded_bytes: AtomicU64::new(0),
            avg_speed: AtomicU32::new(0),
            shutdown: CancellationToken::new(),
            rescan: Notify::new(),
        })
    }

    #[test]
    fn became_root_ignores_when_sharing_disabled() {
        let inner = test_inner(false);
        inner.became_root();
        assert!(!inner.distrib.lock().root);

        inner.share_settings.lock().enabled = true;
        inner.became_root();
        assert!(inner.distrib.lock().root);
    }

    #[tokio::test]
    async fn attach_peer_cancels_replaced_handle() {
        let inner = test_inner(false);
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let addr = listener.local_addr().unwrap();

        let (c1, _s1) = tokio::join!(TcpStream::connect(addr), listener.accept());
        let h1 = inner.attach_peer("bob", c1.unwrap());
        assert!(!h1.closed.is_cancelled());

        let (c2, _s2) = tokio::join!(TcpStream::connect(addr), listener.accept());
        let h2 = inner.attach_peer("bob", c2.unwrap());
        assert!(h1.closed.is_cancelled(), "replaced peer handle must be cancelled immediately");
        assert!(!h2.closed.is_cancelled());

        inner.shutdown.cancel();
    }

    #[tokio::test]
    async fn try_parents_caps_candidates_and_cancels_losers_on_adoption() {
        use tokio::io::AsyncReadExt as _;

        let inner = test_inner(true);
        let mut listeners = Vec::new();
        let mut candidates = Vec::new();
        for i in 0..6u32 {
            let l = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
            let port = u32::from(l.local_addr().unwrap().port());
            candidates.push((format!("parent{i}"), Ipv4Addr::LOCALHOST, port));
            listeners.push(l);
        }

        // Candidate 0 adopts immediately; candidates 1..4 stay quiet after accept;
        // candidates 4..6 must never be dialed because MAX_PARENT_CANDIDATES == 4.
        let l0 = listeners.remove(0);
        let winner_task = tokio::spawn(async move {
            let (mut s, _) = l0.accept().await.unwrap();
            let _ = read_frame(&mut s, INIT_FRAME_LIMIT).await.unwrap();
            codec::write_all(&mut s, &DistribMsg::BranchLevel(0).encode()).await.unwrap();
            codec::write_all(&mut s, &DistribMsg::BranchRoot("root0".into()).encode()).await.unwrap();
            codec::write_all(
                &mut s,
                &DistribMsg::Search { user: "carol".into(), token: 1, query: "test".into() }.encode(),
            )
            .await
            .unwrap();
            // Keep socket open to prove the adopted winner is not cancelled.
            let mut buf = [0u8; 1];
            let res = timeout(Duration::from_millis(400), s.read(&mut buf)).await;
            assert!(res.is_err(), "adopted winner connection should stay open, got {res:?}");
        });

        let mut loser_tasks = Vec::new();
        for _ in 0..3 {
            let l = listeners.remove(0);
            loser_tasks.push(tokio::spawn(async move {
                if let Ok(Ok((mut s, _))) = timeout(Duration::from_secs(2), l.accept()).await {
                    let _ = read_frame(&mut s, INIT_FRAME_LIMIT).await;
                    // Expect EOF / reset promptly once candidate 0 is adopted and cancels the batch.
                    let mut buf = [0u8; 1];
                    let closed = timeout(Duration::from_secs(2), s.read(&mut buf)).await;
                    assert!(
                        matches!(closed, Ok(Ok(0) | Err(_))),
                        "losing candidate socket must close promptly: {closed:?}"
                    );
                }
            }));
        }

        let extra_listeners = listeners;
        inner.try_parents(candidates);

        let deadline = Instant::now() + Duration::from_secs(5);
        while inner.distrib.lock().parent.as_deref() != Some("parent0") {
            assert!(Instant::now() < deadline, "timed out waiting for parent0 adoption");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }

        for t in loser_tasks {
            t.await.unwrap();
        }
        winner_task.await.unwrap();
        assert_eq!(inner.distrib.lock().parent.as_deref(), Some("parent0"));

        for l in extra_listeners {
            assert!(
                timeout(Duration::from_millis(100), l.accept()).await.is_err(),
                "candidates past MAX_PARENT_CANDIDATES must not be dialed"
            );
        }
        inner.shutdown.cancel();
    }

    #[tokio::test]
    async fn inbound_peers_are_globally_capped_and_release_slots_on_close() {
        let inner = test_inner_with_inbound_cap(false, 2);
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let addr = listener.local_addr().unwrap();

        let (c1, s1) = tokio::join!(TcpStream::connect(addr), listener.accept());
        let (c2, s2) = tokio::join!(TcpStream::connect(addr), listener.accept());
        let (c3, _s3) = tokio::join!(TcpStream::connect(addr), listener.accept());

        inner.dispatch("peer1".into(), ConnType::P, c1.unwrap());
        inner.dispatch("peer2".into(), ConnType::P, c2.unwrap());
        inner.dispatch("peer3".into(), ConnType::P, c3.unwrap());

        {
            let peers = inner.peers.lock();
            assert_eq!(peers.len(), 2, "global inbound peer cap must reject 3rd peer");
            assert!(peers.contains_key("peer1"));
            assert!(peers.contains_key("peer2"));
            assert!(!peers.contains_key("peer3"));
        }
        assert_eq!(inner.inbound_peers.available_permits(), 0);

        // Close remote end of peer1; its reader exits and frees one inbound slot.
        drop(s1);
        let deadline = Instant::now() + Duration::from_secs(5);
        while inner.inbound_peers.available_permits() == 0 || inner.peers.lock().contains_key("peer1") {
            assert!(Instant::now() < deadline, "timed out waiting for closed inbound peer slot release");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }

        let (c4, _s4) = tokio::join!(TcpStream::connect(addr), listener.accept());
        inner.dispatch("peer4".into(), ConnType::P, c4.unwrap());
        assert!(inner.peers.lock().contains_key("peer4"), "released slot should admit next inbound peer");

        drop(s2);
        inner.shutdown.cancel();
    }
}
