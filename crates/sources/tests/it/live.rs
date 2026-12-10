//! The real sites, by hand only (they are not asked by `cargo test`):
//! whether khinsider, the Qobuz-DL instance and the hifi-api instances
//! answer as the sources expect today.
//!
//! `cargo test -p nikgob-sources --test live -- --ignored --nocapture`

use std::sync::Arc;

use nikgob_core::source::{Fetched, Source, Want};
use nikgob_sources::select::{pick, rank};

use crate::common;

fn eve() -> Want {
    Want {
        artists: vec!["Eve".into()],
        title: Some("Underdog".into()),
        album: Some("Underdog".into()),
        duration_ms: Some(194_000),
        ..Want::default()
    }
}

#[tokio::test]
#[ignore = "asks downloads.khinsider.com"]
async fn khinsider_answers() {
    let kh = nikgob_sources::khinsider::Khinsider::new("");
    let want = Want {
        artists: vec!["Con Fetti Pesto".into()],
        title: Some("Area1-Action".into()),
        album: Some("Supraland Six Inches Under Original Soundtrack".into()),
        ..Want::default()
    };
    let offers = kh.search(&want).await.unwrap();
    println!("khinsider: {offers:#?}");
    assert!(!offers.is_empty());
    let dir = tempfile::tempdir().unwrap();
    let Fetched::Files(files) = kh.fetch(&offers[0], &want, dir.path(), Arc::new(|_, _| {})).await.unwrap() else { panic!() };
    println!("khinsider: {:?} {} bytes", files[0], std::fs::metadata(&files[0]).unwrap().len());
}

#[tokio::test]
#[ignore = "asks the public Qobuz-DL instance"]
async fn qobuz_answers() {
    let q = nikgob_sources::qobuz::Qobuz::new(&[]);
    let r = q.search(&eve()).await;
    match &r {
        Ok(offers) => {
            let ranked = rank(offers.clone(), &eve(), &[]);
            println!("qobuz: {} offers, {} match: {:?}", offers.len(), ranked.len(), ranked.first().map(|r| r.offer.detail()));
            // The file too: a search can work while downloads are refused.
            if let Some(best) = ranked.first() {
                let dir = tempfile::tempdir().unwrap();
                match q.fetch(&best.offer, &eve(), dir.path(), Arc::new(|_, _| {})).await {
                    Ok(Fetched::Files(files)) => println!("qobuz: fetched {:?}, {} bytes", files[0].file_name(), std::fs::metadata(&files[0]).unwrap().len()),
                    Ok(_) => println!("qobuz: not a file"),
                    Err(e) => println!("qobuz: fetching: {e}"),
                }
            }
        }
        Err(e) => println!("qobuz: {e}"),
    }
}

#[tokio::test]
#[ignore = "asks public hifi-api instances"]
async fn tidal_answers() {
    let t = nikgob_sources::tidal::Tidal::new(&[]);
    let r = t.search(&eve()).await;
    match &r {
        Ok(offers) => {
            let ranked = rank(offers.clone(), &eve(), &[]);
            println!("tidal: {} offers, {} match: {:?}", offers.len(), ranked.len(), ranked.first().map(|r| r.offer.detail()));
            // The file too: a search can work while downloads are refused.
            if let Some(best) = ranked.first() {
                let dir = tempfile::tempdir().unwrap();
                match t.fetch(&best.offer, &eve(), dir.path(), Arc::new(|_, _| {})).await {
                    Ok(Fetched::Files(files)) => println!("tidal: fetched {:?}, {} bytes", files[0].file_name(), std::fs::metadata(&files[0]).unwrap().len()),
                    Ok(_) => println!("tidal: not a file"),
                    Err(e) => println!("tidal: fetching: {e}"),
                }
            }
        }
        Err(e) => println!("tidal: {e}"),
    }
}

/// The wishes the torrents had nothing for, asked of the web sources as
/// they are today: what each gives, what the policy would take.
///
/// `cargo test -p nikgob-sources --test live failing_wishes_now -- --ignored --nocapture`
#[tokio::test]
#[ignore = "asks khinsider, Qobuz-DL and hifi-api for 42 wishes (several minutes)"]
async fn failing_wishes_now() {
    let sources: Vec<Arc<dyn Source>> = vec![
        Arc::new(nikgob_sources::khinsider::Khinsider::new("")),
        Arc::new(nikgob_sources::qobuz::Qobuz::new(&[])),
        Arc::new(nikgob_sources::tidal::Tidal::new(&[])),
    ];
    let mut found = 0;
    for w in common::WISHES {
        // The runtime asks with the credit's names apart.
        let mut want = common::want_of(w);
        want.artists = w.1.split(", ").filter(|a| !a.starts_with("и ещё")).map(str::to_owned).collect();
        let asks = sources.iter().map(|s| {
            let (s, want) = (s.clone(), &want);
            async move { (s.name().to_owned(), s.search(want).await) }
        });
        let mut offers = Vec::new();
        let mut line = Vec::new();
        for (name, r) in futures_util::future::join_all(asks).await {
            match r {
                Ok(o) => {
                    line.push(format!("{name} {}", o.len()));
                    offers.extend(o);
                }
                Err(e) => line.push(format!("{name}: {e}")),
            }
        }
        let ranked = rank(offers, &want, &[]);
        let verdict = match pick(&ranked, None) {
            Some(i) => {
                found += 1;
                format!("TAKE {} · {}", ranked[i].offer.detail(), ranked[i].offer.title)
            }
            None => match ranked.first() {
                Some(r) => format!("ASK {} · {}", r.offer.detail(), r.offer.title),
                None => "NOTHING".to_owned(),
            },
        };
        println!("{} — {} | {} | {verdict}", w.1, w.2, line.join(", "));
    }
    println!("taken by itself: {found} of {}", common::WISHES.len());
}

#[tokio::test]
#[ignore = "asks live ARCOD, Loudl, Rhythmax, Monochrome, Zophar, JioSaavn"]
async fn wave1_sources_now() {
    use nikgob_core::source::{SourceKey, WantScope};
    use nikgob_sources::junkyard::{Junkyard, Sites};

    let album_want = Want {
        artists: vec!["nyan.mp3".into()],
        album: Some("digital.castle".into()),
        scope: WantScope::Album,
        album_tracks: 7,
        ..Want::default()
    };

    // 0. Default Junkyard (exact production defaults) searching digital.castle
    let default_jy = Junkyard::new(&Sites {
        arcod: nikgob_sources::junkyard::DEFAULT_ARCOD.iter().map(|s| (*s).to_owned()).collect(),
        loudl: nikgob_sources::junkyard::DEFAULT_LOUDL.iter().map(|s| (*s).to_owned()).collect(),
        rhythmax: nikgob_sources::junkyard::DEFAULT_RHYTHMAX.iter().map(|s| (*s).to_owned()).collect(),
        ..Sites::default()
    });
    let def_offers = default_jy.search(&album_want).await.expect("default junkyard search");
    let def_ranked = rank(def_offers, &album_want, &[SourceKey::Junkyard]);
    println!(
        "default junkyard album ranked: {} best={:?}",
        def_ranked.len(),
        def_ranked.first().map(|r| (&r.offer.provider, &r.offer.title, r.offer.detail(), r.verdict.sure))
    );
    assert!(!def_ranked.is_empty(), "default junkyard must find digital.castle");

    // 1. ARCOD via Junkyard (album search + 1 track download)
    let arcod_only = Junkyard::new(&Sites {
        arcod: vec!["https://arcod.xyz".into()],
        ..Sites::default()
    });
    let arcod_offers = arcod_only.search(&album_want).await.expect("arcod search");
    let arcod_ranked = rank(arcod_offers, &album_want, &[SourceKey::Junkyard]);
    println!("arcod album ranked: {} best={:?}", arcod_ranked.len(), arcod_ranked.first().map(|r| (&r.offer.title, r.offer.detail(), r.verdict.sure)));
    assert!(!arcod_ranked.is_empty(), "arcod must find digital.castle");

    // Fetch a single real track from ARCOD to verify real fLaC bytes
    let track_want = Want {
        artists: vec!["nyan.mp3".into()],
        album: Some("digital.castle".into()),
        title: Some("бездомный король".into()),
        duration_ms: Some(107_000),
        scope: WantScope::Track,
        ..Want::default()
    };
    let arcod_track_offers = arcod_only.search(&track_want).await.expect("arcod track search");
    let arcod_track_ranked = rank(arcod_track_offers, &track_want, &[SourceKey::Junkyard]);
    println!("arcod track ranked: {} best={:?}", arcod_track_ranked.len(), arcod_track_ranked.first().map(|r| (&r.offer.title, r.offer.detail(), r.verdict.sure)));
    let best = arcod_track_ranked.first().expect("arcod must match track");
    let dir = tempfile::tempdir().unwrap();
    let Fetched::Files(files) = arcod_only.fetch(&best.offer, &track_want, dir.path(), Arc::new(|_, _| {})).await.expect("arcod fetch") else {
        panic!("arcod did not return files");
    };
    let bytes = std::fs::read(&files[0]).unwrap();
    println!("arcod fetched {:?} ({} bytes, magic={:?})", files[0].file_name(), bytes.len(), &bytes[..4.min(bytes.len())]);
    assert!(bytes.starts_with(b"fLaC"), "expected FLAC magic");

    // 2. Loudl via Junkyard (album search + single track DASH FLAC remux)
    let loudl_only = Junkyard::new(&Sites {
        loudl: vec!["https://loudl.top".into()],
        ..Sites::default()
    });
    let loudl_offers = loudl_only.search(&album_want).await.expect("loudl album search");
    let loudl_ranked = rank(loudl_offers, &album_want, &[SourceKey::Junkyard]);
    println!("loudl album ranked: {} best={:?}", loudl_ranked.len(), loudl_ranked.first().map(|r| (&r.offer.title, r.offer.detail(), r.verdict.sure)));
    assert!(!loudl_ranked.is_empty(), "loudl must find digital.castle");

    let loudl_track_offers = loudl_only.search(&track_want).await.expect("loudl track search");
    let loudl_track_ranked = rank(loudl_track_offers, &track_want, &[SourceKey::Junkyard]);
    println!("loudl track ranked: {} best={:?}", loudl_track_ranked.len(), loudl_track_ranked.first().map(|r| (&r.offer.title, r.offer.detail(), r.verdict.sure)));
    let best = loudl_track_ranked.first().expect("loudl must match track");
    let dir = tempfile::tempdir().unwrap();
    let Fetched::Files(files) = loudl_only.fetch(&best.offer, &track_want, dir.path(), Arc::new(|_, _| {})).await.expect("loudl fetch") else {
        panic!("loudl did not return files");
    };
    let bytes = std::fs::read(&files[0]).unwrap();
    println!("loudl fetched {:?} ({} bytes, magic={:?})", files[0].file_name(), bytes.len(), &bytes[..4.min(bytes.len())]);
    assert!(bytes.starts_with(b"fLaC"), "expected remuxed FLAC magic");

    // 3. Monochrome (search + check fetch with bounded timeout)
    let mono = nikgob_sources::monochrome::Monochrome::new(&[]);
    let mono_want = Want {
        artists: vec!["nyan.mp3".into()],
        title: Some("У батарей".into()),
        scope: WantScope::Track,
        ..Want::default()
    };
    let mono_offers = mono.search(&mono_want).await;
    println!("monochrome search: {:?}", mono_offers.as_ref().map(|v| (v.len(), v.first().map(|o| (&o.title, o.detail())))));
    if let Ok(ref list) = mono_offers
        && let Some(first) = list.first()
    {
        let dir = tempfile::tempdir().unwrap();
        match tokio::time::timeout(std::time::Duration::from_secs(20), mono.fetch(first, &mono_want, dir.path(), Arc::new(|_, _| {}))).await {
            Ok(Ok(Fetched::Files(files))) => {
                let bytes = std::fs::read(&files[0]).unwrap();
                println!("monochrome fetched {:?} ({} bytes, magic={:?})", files[0].file_name(), bytes.len(), &bytes[..4.min(bytes.len())]);
            }
            Ok(other) => println!("monochrome fetch: {other:?}"),
            Err(_) => println!("monochrome fetch: timed out after 20s"),
        }
    }

    // 4. Zophar's Domain (VGM OST search + fetch 1 track)
    let zophar = nikgob_sources::zophar::Zophar::new("");
    let vgm_want = Want {
        artists: vec!["Koji Kondo".into()],
        album: Some("Super Mario 64 Original Soundtrack".into()),
        title: Some("Title Theme".into()),
        scope: WantScope::Track,
        ..Want::default()
    };
    let z_offers = zophar.search(&vgm_want).await.expect("zophar search");
    println!("zophar search: {} first={:?}", z_offers.len(), z_offers.first().map(|o| (&o.title, o.detail())));
    assert!(!z_offers.is_empty(), "zophar must find Super Mario 64 track");
    {
        let dir = tempfile::tempdir().unwrap();
        let Fetched::Files(files) = zophar.fetch(&z_offers[0], &vgm_want, dir.path(), Arc::new(|_, _| {})).await.expect("zophar fetch") else {
            panic!("zophar did not return files");
        };
        let bytes = std::fs::read(&files[0]).unwrap();
        println!("zophar fetched {:?} ({} bytes)", files[0].file_name(), bytes.len());
        assert!(bytes.len() > 50_000, "expected real audio from zophar");
    }

    // 5. JioSaavn (search + decrypt + download)
    let saavn = nikgob_sources::jiosaavn::JioSaavn::new("");
    let js_want = Want {
        artists: vec!["Arijit Singh".into()],
        title: Some("Kesariya".into()),
        scope: WantScope::Track,
        ..Want::default()
    };
    let js_offers = saavn.search(&js_want).await.expect("jiosaavn search");
    let js_ranked = rank(js_offers, &js_want, &[SourceKey::JioSaavn]);
    println!("jiosaavn ranked: {} best={:?}", js_ranked.len(), js_ranked.first().map(|r| (&r.offer.title, r.offer.detail(), r.verdict.sure)));
    let best = js_ranked.first().expect("jiosaavn must match Kesariya");
    {
        let dir = tempfile::tempdir().unwrap();
        let Fetched::Files(files) = saavn.fetch(&best.offer, &js_want, dir.path(), Arc::new(|_, _| {})).await.expect("jiosaavn fetch") else {
            panic!("jiosaavn did not return files");
        };
        let bytes = std::fs::read(&files[0]).unwrap();
        println!("jiosaavn fetched {:?} ({} bytes, magic={:?})", files[0].file_name(), bytes.len(), &bytes[4..8.min(bytes.len())]);
        assert!(bytes.len() > 100_000, "expected real audio payload");
    }
}
