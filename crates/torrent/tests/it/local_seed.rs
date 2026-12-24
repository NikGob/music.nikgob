//! Offline integration tests: build a torrent from local files, then let the
//! client adopt the existing data (no network: DHT, listeners, LSD all off).

use std::path::Path;
use std::time::{Duration, Instant};

use librqbit::spawn_utils::BlockingSpawner;
use librqbit::{CreateTorrentOptions, create_torrent};
use nikgob_torrent::{
    NetOptions, TorrentClient, TorrentConfig, TorrentFile, TorrentPayload, TorrentState,
    TorrentStatus,
};

const OFFLINE: NetOptions = NetOptions {
    dht: false,
    listen: false,
    upnp: false,
    local_discovery: false,
};

fn config(root: &Path) -> TorrentConfig {
    TorrentConfig {
        downloads_dir: root.join("downloads"),
        state_dir: root.join("state"),
        no_seed: false,
        seed_ratio: 0.0,
        seed_days: 0,
        seed_limit_gb: 0,
        max_active_seeds: 0,
        download_limit_kbps: 0,
        upload_limit_kbps: 0,
    }
}

fn payload_bytes(len: usize, seed: u8) -> Vec<u8> {
    (0..len)
        .map(|i| (i as u8).wrapping_mul(31).wrapping_add(seed))
        .collect()
}

async fn make_torrent(path: &Path) -> Vec<u8> {
    let opts = CreateTorrentOptions {
        piece_length: Some(16384 * 2),
        ..Default::default()
    };
    let t = create_torrent(path, opts, &BlockingSpawner::new(1))
        .await
        .unwrap();
    t.as_bytes().unwrap().to_vec()
}

async fn wait_for(
    client: &TorrentClient,
    what: &str,
    pred: impl Fn(&TorrentStatus) -> bool,
) -> TorrentStatus {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        if let Some(s) = client.list().into_iter().find(|s| pred(s)) {
            return s;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for {what}: {:?}",
            client.list()
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn single_file_existing_data_seeds_and_policy_removes_it() {
    let root = tempfile::tempdir().unwrap();
    let cfg = config(root.path());
    std::fs::create_dir_all(&cfg.downloads_dir).unwrap();
    let file = cfg.downloads_dir.join("album.flac");
    std::fs::write(&file, payload_bytes(200_000, 1)).unwrap();
    let torrent = make_torrent(&file).await;

    let client = TorrentClient::start_with(cfg.clone(), OFFLINE)
        .await
        .unwrap();
    let meta = client
        .inspect(TorrentPayload::TorrentFile(torrent.clone()))
        .await
        .unwrap();
    assert_eq!(meta.name, "album.flac");
    assert_eq!(meta.info_hash.len(), 40);
    assert_eq!(
        meta.files,
        vec![TorrentFile {
            index: 0,
            path: "album.flac".into(),
            size: 200_000
        }]
    );
    assert!(client.list().is_empty(), "inspect must not add the torrent");

    let id = client
        .add(TorrentPayload::TorrentFile(torrent.clone()), None)
        .await
        .unwrap();
    // Adding the same hash again returns the same id.
    assert_eq!(
        client
            .add(TorrentPayload::TorrentFile(torrent), None)
            .await
            .unwrap(),
        id
    );

    let st = wait_for(&client, "Seeding", |s| s.state == TorrentState::Seeding).await;
    assert_eq!(st.id, id);
    assert_eq!(st.info_hash, meta.info_hash);
    assert_eq!(st.total, 200_000);
    assert_eq!(st.downloaded, 200_000);
    assert!((st.progress - 1.0).abs() < f32::EPSILON);
    assert!(st.completed_at.is_some());
    assert_eq!(st.selected_files, vec![file.clone()]);

    // pause / resume round trip
    client.pause(id).await.unwrap();
    wait_for(&client, "Paused", |s| s.state == TorrentState::Paused).await;
    client.resume(id).await.unwrap();
    wait_for(&client, "Seeding again", |s| {
        s.state == TorrentState::Seeding
    })
    .await;

    // Nothing to stop with the default policy.
    assert!(client.enforce_seed_policy().await.is_empty());

    // "no_seed": removed from the session, files kept.
    client.set_config(TorrentConfig {
        no_seed: true,
        ..cfg
    });
    let stopped = client.enforce_seed_policy().await;
    assert_eq!(stopped.len(), 1);
    assert_eq!(stopped[0].id, id);
    assert_eq!(stopped[0].selected_files, vec![file.clone()]);
    assert!(client.list().is_empty());
    assert!(file.exists());

    client.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn multi_file_partial_selection_and_restart() {
    let root = tempfile::tempdir().unwrap();
    let cfg = config(root.path());
    let album = cfg.downloads_dir.join("Album");
    std::fs::create_dir_all(&album).unwrap();
    std::fs::write(album.join("01 One.flac"), payload_bytes(100_000, 2)).unwrap();
    std::fs::write(album.join("02 Two.flac"), payload_bytes(150_000, 3)).unwrap();
    let torrent = make_torrent(&album).await;

    let client = TorrentClient::start_with(cfg.clone(), OFFLINE)
        .await
        .unwrap();
    let meta = client
        .inspect(TorrentPayload::TorrentFile(torrent.clone()))
        .await
        .unwrap();
    assert_eq!(meta.name, "Album");
    let two = meta
        .files
        .iter()
        .find(|f| f.path == "02 Two.flac")
        .expect("file listed");
    assert_eq!(two.size, 150_000);

    let id = client
        .add(
            TorrentPayload::TorrentFile(torrent.clone()),
            Some(vec![two.index]),
        )
        .await
        .unwrap();
    let st = wait_for(&client, "Seeding", |s| s.state == TorrentState::Seeding).await;
    assert_eq!(st.total, 150_000, "total counts selected bytes only");
    assert_eq!(st.selected_files, vec![album.join("02 Two.flac")]);
    let completed_at = st.completed_at.unwrap();

    // Widening the selection keeps the id and grows the total.
    assert_eq!(
        client
            .add(TorrentPayload::TorrentFile(torrent), None)
            .await
            .unwrap(),
        id
    );
    let st = wait_for(&client, "full selection", |s| s.total == 250_000).await;
    assert_eq!(st.selected_files.len(), 2);

    client.shutdown().await;
    drop(client);

    // Restart: the torrent and its id come back from persistence.
    let client = TorrentClient::start_with(cfg, OFFLINE).await.unwrap();
    let st = wait_for(&client, "restored Seeding", |s| {
        s.state == TorrentState::Seeding
    })
    .await;
    assert_eq!(st.id, id);
    assert_eq!(st.total, 250_000);
    assert!(st.completed_at.is_some());
    assert!(st.completed_at.unwrap() >= completed_at);

    client.remove(id, false).await.unwrap();
    assert!(client.list().is_empty());
    assert!(album.join("01 One.flac").exists());
    client.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn unknown_id_is_not_found() {
    let root = tempfile::tempdir().unwrap();
    let client = TorrentClient::start_with(config(root.path()), OFFLINE)
        .await
        .unwrap();
    assert!(matches!(
        client.pause(99).await,
        Err(nikgob_torrent::TorrentError::NotFound(99))
    ));
    assert!(
        client
            .add(TorrentPayload::Magnet(String::new()), Some(vec![]))
            .await
            .is_err()
    );
    client.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn active_seed_cap_pauses_rotates_and_respects_user_pause() {
    let root = tempfile::tempdir().unwrap();
    let cfg = TorrentConfig {
        max_active_seeds: 2,
        ..config(root.path())
    };
    std::fs::create_dir_all(&cfg.downloads_dir).unwrap();

    let mut payloads = Vec::new();
    for (idx, name) in ["a.flac", "b.flac", "c.flac", "d.flac"].into_iter().enumerate() {
        let path = cfg.downloads_dir.join(name);
        std::fs::write(&path, payload_bytes(64_000, idx as u8 + 1)).unwrap();
        payloads.push(make_torrent(&path).await);
    }

    let client = TorrentClient::start_with(cfg.clone(), OFFLINE)
        .await
        .unwrap();
    let mut ids = Vec::new();
    for p in payloads {
        let id = client
            .add(TorrentPayload::TorrentFile(p), None)
            .await
            .unwrap();
        ids.push(id);
    }
    for &id in &ids {
        wait_for(&client, "initial Seeding", |s| {
            s.id == id && s.state == TorrentState::Seeding
        })
        .await;
    }

    // Policy caps active seeds to 2 and auto-pauses the other 2.
    assert!(client.enforce_seed_policy().await.is_empty());
    let list = client.list();
    let seeding: Vec<u64> = list
        .iter()
        .filter(|s| s.state == TorrentState::Seeding)
        .map(|s| s.id)
        .collect();
    let paused: Vec<u64> = list
        .iter()
        .filter(|s| s.state == TorrentState::Paused)
        .map(|s| s.id)
        .collect();
    assert_eq!(seeding.len(), 2, "expected 2 active seeds: {list:?}");
    assert_eq!(paused.len(), 2, "expected 2 auto-paused seeds: {list:?}");

    // User pauses one active seed: an auto-paused seed rotates in, while the
    // user-paused seed must stay paused.
    let user_paused = seeding[0];
    client.pause(user_paused).await.unwrap();
    assert!(client.enforce_seed_policy().await.is_empty());
    let list = client.list();
    let active_after_user_pause: Vec<u64> = list
        .iter()
        .filter(|s| s.state == TorrentState::Seeding)
        .map(|s| s.id)
        .collect();
    assert_eq!(active_after_user_pause.len(), 2, "{list:?}");
    assert_eq!(
        list.iter().find(|s| s.id == user_paused).unwrap().state,
        TorrentState::Paused
    );

    // Remove one active seed: the remaining auto-paused seed rotates in; the
    // user-paused one still stays paused.
    client
        .remove(active_after_user_pause[0], false)
        .await
        .unwrap();
    assert!(client.enforce_seed_policy().await.is_empty());
    let list = client.list();
    assert_eq!(
        list.iter()
            .filter(|s| s.state == TorrentState::Seeding)
            .count(),
        2,
        "{list:?}"
    );
    assert_eq!(
        list.iter().find(|s| s.id == user_paused).unwrap().state,
        TorrentState::Paused
    );

    // Restart with a tighter cap (1): startup enforces the cap without waking
    // the user-paused seed.
    client.shutdown().await;
    drop(client);

    let tighter = TorrentConfig {
        max_active_seeds: 1,
        ..cfg
    };
    let client = TorrentClient::start_with(tighter, OFFLINE).await.unwrap();
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let list = client.list();
        if list.len() == 3 && !list.iter().any(|s| s.state == TorrentState::Initializing) {
            break;
        }
        assert!(Instant::now() < deadline, "timed out after restart: {list:?}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(client.enforce_seed_policy().await.is_empty());
    let list = client.list();
    assert_eq!(
        list.iter()
            .filter(|s| s.state == TorrentState::Seeding)
            .count(),
        1,
        "{list:?}"
    );
    assert_eq!(
        list.iter().find(|s| s.id == user_paused).unwrap().state,
        TorrentState::Paused
    );

    // Explicitly pausing an already auto-paused seed converts it into a
    // user-paused seed so it will not auto-resume even when all slots free up.
    let active_id = list
        .iter()
        .find(|s| s.state == TorrentState::Seeding)
        .unwrap()
        .id;
    let auto_paused_id = list
        .iter()
        .find(|s| s.state == TorrentState::Paused && s.id != user_paused)
        .unwrap()
        .id;
    client.pause(auto_paused_id).await.unwrap();
    client.remove(active_id, false).await.unwrap();
    assert!(client.enforce_seed_policy().await.is_empty());
    let list = client.list();
    assert_eq!(list.len(), 2, "{list:?}");
    assert!(
        list.iter().all(|s| s.state == TorrentState::Paused),
        "user-paused seeds must not auto-resume: {list:?}"
    );

    client.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn widening_paused_or_auto_paused_torrent_unpauses_and_adopts_new_file() {
    let root = tempfile::tempdir().unwrap();
    let cfg = TorrentConfig {
        max_active_seeds: 1,
        ..config(root.path())
    };
    // Align every file size to `make_torrent`'s 32 KiB piece length so missing
    // files never corrupt boundary pieces of present files.
    const PIECE: usize = 16384 * 2;
    let one_len = PIECE * 3;
    let two_len = PIECE * 4;
    let three_len = PIECE * 3;

    let src_album = root.path().join("src").join("Album");
    std::fs::create_dir_all(&src_album).unwrap();
    let one_bytes = payload_bytes(one_len, 11);
    let two_bytes = payload_bytes(two_len, 22);
    let three_bytes = payload_bytes(three_len, 33);
    std::fs::write(src_album.join("01 One.flac"), &one_bytes).unwrap();
    std::fs::write(src_album.join("02 Two.flac"), &two_bytes).unwrap();
    std::fs::write(src_album.join("03 Three.flac"), &three_bytes).unwrap();
    let album_torrent = make_torrent(&src_album).await;

    // Seed `downloads_dir/Album` with files 1 and 2 on disk; leave file 3 absent
    // so widening to file 3 requires downloading instead of instant completion.
    let album_dl = cfg.downloads_dir.join("Album");
    std::fs::create_dir_all(&album_dl).unwrap();
    std::fs::write(album_dl.join("01 One.flac"), &one_bytes).unwrap();
    std::fs::write(album_dl.join("02 Two.flac"), &two_bytes).unwrap();

    let other_path = cfg.downloads_dir.join("other.flac");
    std::fs::write(&other_path, payload_bytes(PIECE * 2, 44)).unwrap();
    let other_torrent = make_torrent(&other_path).await;

    let client = TorrentClient::start_with(cfg, OFFLINE).await.unwrap();
    let meta = client
        .inspect(TorrentPayload::TorrentFile(album_torrent.clone()))
        .await
        .unwrap();
    let idx_of = |name: &str| {
        meta.files
            .iter()
            .find(|f| f.path == name)
            .expect("file in torrent")
            .index
    };
    let one = idx_of("01 One.flac");
    let two = idx_of("02 Two.flac");
    let three = idx_of("03 Three.flac");

    let album_id = client
        .add(TorrentPayload::TorrentFile(album_torrent.clone()), Some(vec![one]))
        .await
        .unwrap();
    let st = wait_for(&client, "initial partial Seeding", |s| {
        s.id == album_id && s.state == TorrentState::Seeding
    })
    .await;
    assert_eq!(st.total, one_len as u64);
    assert_eq!(st.downloaded, one_len as u64);

    // 1. User-paused torrent widened to an on-disk file unpauses and adopts it.
    client.pause(album_id).await.unwrap();
    wait_for(&client, "user Paused", |s| {
        s.id == album_id && s.state == TorrentState::Paused
    })
    .await;
    assert_eq!(
        client
            .add(TorrentPayload::TorrentFile(album_torrent.clone()), Some(vec![two]))
            .await
            .unwrap(),
        album_id
    );
    let st = wait_for(&client, "unpaused and adopted second file", |s| {
        s.id == album_id
            && s.state == TorrentState::Seeding
            && s.total == (one_len + two_len) as u64
            && s.downloaded == (one_len + two_len) as u64
    })
    .await;
    assert_eq!(st.selected_files.len(), 2);

    // 2. Auto-paused torrent (by `max_active_seeds = 1`) widened to a missing
    // file clears `auto_paused`, unpauses into `Downloading`, and stays active
    // across `enforce_seed_policy`.
    tokio::time::sleep(Duration::from_millis(1100)).await;
    let other_id = client
        .add(TorrentPayload::TorrentFile(other_torrent), None)
        .await
        .unwrap();
    wait_for(&client, "other Seeding", |s| {
        s.id == other_id && s.state == TorrentState::Seeding
    })
    .await;
    assert!(client.enforce_seed_policy().await.is_empty());
    let list = client.list();
    assert_eq!(
        list.iter().find(|s| s.id == album_id).unwrap().state,
        TorrentState::Paused,
        "older album seed should be auto-paused by max_active_seeds=1: {list:?}"
    );
    assert_eq!(
        list.iter().find(|s| s.id == other_id).unwrap().state,
        TorrentState::Seeding
    );

    assert_eq!(
        client
            .add(TorrentPayload::TorrentFile(album_torrent), Some(vec![three]))
            .await
            .unwrap(),
        album_id
    );
    let st = wait_for(&client, "auto-paused torrent unpaused to Downloading", |s| {
        s.id == album_id
            && s.state == TorrentState::Downloading
            && s.total == (one_len + two_len + three_len) as u64
    })
    .await;
    assert_eq!(st.selected_files.len(), 3);
    assert_eq!(st.downloaded, (one_len + two_len) as u64);
    assert!(st.completed_at.is_none());

    // Policy must not re-pause an actively downloading torrent.
    assert!(client.enforce_seed_policy().await.is_empty());
    let list = client.list();
    assert_eq!(
        list.iter().find(|s| s.id == album_id).unwrap().state,
        TorrentState::Downloading
    );
    assert_eq!(
        list.iter().find(|s| s.id == other_id).unwrap().state,
        TorrentState::Seeding
    );

    client.shutdown().await;
}
