use std::time::Duration;

use egui::vec2;

use super::*;

fn ctx() -> Context {
    let ctx = Context::default();
    install(&ctx);
    ctx
}

/// A thumbnail is handed to the app when it comes on screen, not at
/// every pass it stays drawn; the art found is drawn in its place.
#[test]
fn a_thumbnail_on_screen_is_handed_over_and_its_real_art_taken() {
    let ctx = ctx();
    let s = shared(&ctx).unwrap();
    let thumb = "https://i.ytimg.com/vi/a/hqdefault.jpg";
    s.thumbnail_drawn(thumb, 1);
    s.thumbnail_drawn(thumb, 1);
    s.thumbnail_drawn(thumb, 2);
    assert_eq!(take_thumbnails(&ctx), vec![thumb.to_owned()]);
    assert!(take_thumbnails(&ctx).is_empty());
    // Scrolled away and back.
    s.thumbnail_drawn(thumb, 9);
    assert_eq!(take_thumbnails(&ctx), vec![thumb.to_owned()]);
    assert_eq!(s.real_of(thumb), None);
    let real = Arc::new(HashMap::from([(thumb.to_owned(), "https://x.invalid/art.jpg".to_owned())]));
    set_real_covers(&ctx, &real);
    assert_eq!(s.real_of(thumb).as_deref(), Some("https://x.invalid/art.jpg"));
    assert!(is_thumbnail(thumb) && !is_thumbnail("https://x.invalid/art.jpg"));
}

#[test]
fn a_web_cover_is_seeded_by_its_pixels() {
    let ctx = ctx();
    let red = ColorImage::new([64, 64], vec![egui::Color32::from_rgb(200, 30, 30); 64 * 64]);
    shared(&ctx).expect("installed").seed_web("https://x.invalid/c.jpg#128", &red);
    assert!(web_seed(&ctx, "https://x.invalid/c.jpg").is_some());
    assert_eq!(web_seed(&ctx, "https://x.invalid/other.jpg"), None);
}

/// Seeds of covers browsed past do not pile up for the window's life;
/// the playing track's stays.
#[test]
fn web_seeds_of_covers_no_longer_loaded_go() {
    let ctx = ctx();
    let s = shared(&ctx).unwrap();
    {
        let mut seeds = lock(&s.web_seeds);
        for i in 0..MAX_SEEDS + 100 {
            seeds.insert(format!("https://x.invalid/{i}.jpg"), Some(i as u32));
        }
    }
    pin(&ctx, ["https://x.invalid/7.jpg"]);
    pass(&ctx, &[], 64.0);
    assert_eq!(lock(&s.web_seeds).len(), 1);
    assert_eq!(web_seed(&ctx, "https://x.invalid/7.jpg"), Some(7));
}

fn web(bytes: Vec<u8>) -> Source {
    Source::Web("https://x.invalid/a".into(), egui::load::Bytes::Shared(Arc::from(bytes)))
}

fn encoded(img: &image::DynamicImage, format: image::ImageFormat) -> Vec<u8> {
    let mut out = std::io::Cursor::new(Vec::new());
    img.write_to(&mut out, format).unwrap();
    out.into_inner()
}

fn crc32(data: &[u8]) -> u32 {
    let mut crc = !0u32;
    for &b in data {
        crc ^= u32::from(b);
        for _ in 0..8 {
            crc = if crc & 1 == 1 { (crc >> 1) ^ 0xEDB8_8320 } else { crc >> 1 };
        }
    }
    !crc
}

/// A small PNG whose header claims `w` × `h`.
fn png_claiming(w: u32, h: u32) -> Vec<u8> {
    let mut png = encoded(&image::DynamicImage::new_rgb8(1, 1), image::ImageFormat::Png);
    // Signature (8), IHDR length (4), "IHDR" (4), width, height.
    png[16..20].copy_from_slice(&w.to_be_bytes());
    png[20..24].copy_from_slice(&h.to_be_bytes());
    let crc = crc32(&png[12..29]);
    png[29..33].copy_from_slice(&crc.to_be_bytes());
    png
}

/// A small tile of a large PNG costs the decoded picture, not the
/// tile; a picture beyond the cap is refused before decoding.
#[test]
fn the_decode_cost_counts_the_source_picture() {
    let big = image::DynamicImage::new_rgb8(2048, 2048);
    let png = web(encoded(&big, image::ImageFormat::Png));
    let cost = source_cost(&png, Some(128)).unwrap();
    assert!(cost >= 2048 * 2048 * 4, "{cost}");
    assert!(cost > decode_cost(Some(128)) * 20);
    // A JPEG decodes scaled in the DCT: an eighth of the side for a
    // 128 px tile.
    let jpeg = web(encoded(&big, image::ImageFormat::Jpeg));
    let scaled = source_cost(&jpeg, Some(128)).unwrap();
    assert!(scaled < 2048 * 2048 * 4 / 16, "{scaled}");
    let err = source_cost(&web(png_claiming(20_000, 20_000)), Some(128)).unwrap_err();
    assert!(err.contains("too large"), "{err}");
    assert!(source_cost(&web(png_claiming(64, 64)), Some(128)).is_ok());
    // Not an image: left to the decode, which says why.
    assert_eq!(source_cost(&web(b"<html>".to_vec()), Some(128)).unwrap(), 6 + decode_cost(Some(128)));
}

/// A JPEG header: `app` bytes of metadata segments, then a frame of
/// `components` at 2048 × 2048.
fn jpeg_head(app: usize, components: u8) -> Vec<u8> {
    let mut j = vec![0xFF, 0xD8];
    let mut left = app;
    while left > 0 {
        let n = left.min(60_000);
        j.extend_from_slice(&[0xFF, 0xE1]);
        j.extend_from_slice(&(n as u16 + 2).to_be_bytes());
        j.extend(std::iter::repeat_n(0u8, n));
        left -= n;
    }
    let len = 8 + 3 * u16::from(components);
    j.extend_from_slice(&[0xFF, 0xC0]);
    j.extend_from_slice(&len.to_be_bytes());
    j.extend_from_slice(&[8, 0x08, 0x00, 0x08, 0x00, components]);
    for c in 0..components {
        j.extend_from_slice(&[c + 1, 0x11, 0]);
    }
    j.extend_from_slice(&[0xFF, 0xD9]);
    j
}

/// A CMYK JPEG is decoded whole (the DCT scaling does not take it), so
/// it is charged whole; metadata past the first 64 KB is skipped, not
/// read, to find the frame.
#[test]
fn a_jpeg_the_dct_cannot_scale_costs_its_full_picture() {
    let full = 2048 * 2048 * 4;
    let cmyk = source_cost(&web(jpeg_head(150_000, 4)), Some(128)).unwrap();
    assert!(cmyk >= full, "{cmyk}");
    let rgb = source_cost(&web(jpeg_head(150_000, 3)), Some(128)).unwrap();
    assert!(rgb < full / 16 + 150_100 + decode_cost(Some(128)), "{rgb}");
    assert_eq!(
        header_of(&mut std::io::Cursor::new(jpeg_head(150_000, 1))),
        Some(Header { width: 2048, height: 2048, scalable: true })
    );
    // From a file too.
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("cmyk.jpg");
    std::fs::write(&p, jpeg_head(70_000, 4)).unwrap();
    assert!(source_cost(&Source::File(p), Some(128)).unwrap() >= full);
}

/// `n` solid PNG covers of `side` pixels in a fresh temp folder.
fn covers(name: &str, n: usize, side: u32) -> (tempfile::TempDir, Vec<String>) {
    let dir = tempfile::Builder::new().prefix(&format!("md3e-covers-{name}-")).tempdir().unwrap();
    let uris = (0..n)
        .map(|i| {
            let p = dir.path().join(format!("{i}.png"));
            image::RgbImage::from_pixel(side, side, image::Rgb([i as u8, 0, 0])).save(&p).unwrap();
            nikgob_view::file_uri(&p)
        })
        .collect();
    (dir, uris)
}

/// One pass drawing `uris` into squares of `size` points.
fn pass(ctx: &Context, uris: &[String], size: f32) -> Vec<Option<SizedTexture>> {
    let mut got = Vec::new();
    ctx.run_ui(egui::RawInput::default(), |ui| {
        got = uris.iter().map(|u| texture(ui.ctx(), u, vec2(size, size), 1.0)).collect();
    })
    .drop_without_applying_deltas();
    got
}

/// Passes until every cover in `uris` is drawn.
fn show(ctx: &Context, uris: &[String], size: f32) -> Vec<SizedTexture> {
    for _ in 0..5000 {
        let got = pass(ctx, uris, size);
        if got.iter().all(Option::is_some) {
            return got.into_iter().flatten().collect();
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    panic!("covers did not load");
}

fn textures(ctx: &Context) -> usize {
    ctx.loaders().texture.lock().iter().map(|l| l.byte_size()).sum()
}

fn decoded(ctx: &Context) -> usize {
    let l = ctx.loaders();
    let images: usize = l.image.lock().iter().map(|l| l.byte_size()).sum();
    let bytes: usize = l.bytes.lock().iter().map(|l| l.byte_size()).sum();
    images + bytes
}

fn loaded(ctx: &Context) -> Vec<String> {
    let s = shared(ctx).unwrap();
    let lru = lock(&s.lru);
    lru.used.iter().filter(|(_, u)| u.bytes > 0).map(|(k, _)| k.clone()).collect()
}

#[test]
fn held_covers_stay_loaded_while_another_page_fills_the_budget() {
    let ctx = ctx();
    let (_home_dir, home) = covers("held", 2, 300);
    let (_other_dir, other) = covers("held-other", 6, 300);
    let small = texture_bytes(&ctx, vec2(128.0, 128.0));
    set_budget(&ctx, 3 * small);
    hold(&ctx, home.iter().map(String::as_str));
    show(&ctx, &home, 72.0);
    // Another page, more than the budget on its own.
    show(&ctx, &other, 72.0);
    pass(&ctx, &other, 72.0);
    pass(&ctx, &other, 72.0);
    let has = |uris: &[String]| {
        let now = loaded(&ctx);
        uris.iter().all(|u| now.iter().any(|l| base(l) == u))
    };
    assert!(has(&home), "the held covers were forgotten");
    assert!(has(&other), "the visible ones stay too");
    // A large copy (> HELD_TIER) of a held cover is not held.
    show(&ctx, &home[..1], 600.0);
    pass(&ctx, &other, 72.0);
    pass(&ctx, &other, 72.0);
    let now = loaded(&ctx);
    assert!(!now.iter().any(|l| l.ends_with("#1024")), "{now:?}");
    assert!(has(&home));
    // Held no longer: they go like any cover off screen.
    hold(&ctx, std::iter::empty());
    pass(&ctx, &other, 72.0);
    pass(&ctx, &other, 72.0);
    let now = loaded(&ctx);
    assert!(home.iter().all(|u| !now.iter().any(|l| base(l) == u)), "{now:?}");
}

#[test]
fn uris_parse_with_and_without_a_tier() {
    let (p, t) = parse("file:///x/a/cover.jpg#256").unwrap();
    assert!(matches!(p, Parsed::File(p) if p.ends_with("x/a/cover.jpg")));
    assert_eq!(t, Some(256));
    assert_eq!(parse("file:///x/a/cover.PNG").unwrap().1, None);
    assert!(parse("file:///x/a/icon.svg").is_none());
    assert!(parse("bytes://cover.jpg").is_none());
    let (w, t) = parse("https://i.scdn.co/image/ab67#128").unwrap();
    assert!(matches!(w, Parsed::Web(u) if u == "https://i.scdn.co/image/ab67"));
    assert_eq!(t, Some(128));
    assert_eq!(base("file:///x/a#b/cover.jpg"), "file:///x/a#b/cover.jpg");
    assert_eq!(base("file:///x/cover.jpg#512"), "file:///x/cover.jpg");
}

#[test]
fn covers_decode_at_the_drawn_size() {
    let ctx = ctx();
    let (_dir, uris) = covers("size", 1, 600);
    // Smaller tiers stand in while the next one decodes: wait until
    // nothing is left in the loader.
    let settled = |size: f32| {
        for _ in 0..5000 {
            let t = pass(&ctx, &uris, size)[0];
            if let Some(t) = t
                && lock(&shared(&ctx).unwrap().slots).is_empty()
            {
                return t.size;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        panic!("cover did not settle");
    };
    assert_eq!(settled(48.0), vec2(128.0, 128.0));
    assert_eq!(settled(200.0), vec2(256.0, 256.0));
    assert_eq!(settled(400.0), vec2(512.0, 512.0));
    assert_eq!(settled(560.0), vec2(600.0, 600.0));
    // Only textures remain: no file bytes, no decoded copies.
    assert_eq!(decoded(&ctx), 0);
}

#[test]
fn the_art_in_a_pillarboxed_frame_decodes_without_its_bars() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("frame.png");
    let img = image::RgbImage::from_fn(640, 360, |x, _| if (140..500).contains(&x) { image::Rgb([200, 40, 40]) } else { image::Rgb([0, 0, 0]) });
    img.save(&path).unwrap();
    let decoded = decode(&Source::File(path), Some(512)).unwrap();
    assert_eq!(decoded.size, [288, 288], "640 × 360 drawn at 512 is 512 × 288 with its bars");
    assert!(decoded.pixels.iter().all(|p| p.r() > 150));
}

#[test]
fn large_jpegs_decode_scaled_to_the_same_picture() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("big.jpg");
    let img = image::RgbImage::from_fn(3000, 2400, |x, y| {
        image::Rgb([(x * 255 / 3000) as u8, (y * 255 / 2400) as u8, ((x + y) % 256) as u8 / 4 + 100])
    });
    img.save(&path).unwrap();
    let source = Source::File(path.clone());
    for side in [128, 256, 512, 1024] {
        let got = decode(&source, Some(side)).unwrap();
        let full = image::open(&path).unwrap().thumbnail(side, side).to_rgba8();
        assert_eq!(got.size, [full.width() as usize, full.height() as usize]);
        let diff: u64 = got
            .pixels
            .iter()
            .zip(full.pixels())
            .map(|(a, b)| (0..3).map(|i| u64::from(a.to_array()[i].abs_diff(b.0[i]))).sum::<u64>())
            .sum();
        let mean = diff as f64 / (got.pixels.len() * 3) as f64;
        assert!(mean < 2.0, "{side}: mean difference {mean}");
    }
    // Larger than the tier (3000 > 2048): IDCT scales it; at or below the
    // image's own side (3000 <= 3000): decoded whole.
    let raw = std::fs::read(&path).unwrap();
    assert!(scaled_jpeg(&raw, 2048).is_some());
    assert!(scaled_jpeg(&raw, 3000).is_none());
}

#[test]
fn the_next_cover_loads_at_the_sizes_the_current_one_is_drawn_at() {
    let ctx = ctx();
    let (_dir, uris) = covers("next", 2, 600);
    let (current, next) = (&uris[0], &uris[1]);
    // The current cover at two sizes (the bar and Now Playing).
    for _ in 0..5000 {
        let mut done = false;
        ctx.run_ui(egui::RawInput::default(), |ui| {
            let small = texture(ui.ctx(), current, vec2(48.0, 48.0), 1.0);
            let big = texture(ui.ctx(), current, vec2(400.0, 400.0), 1.0);
            prefetch_like(ui.ctx(), current, next);
            let l = loaded(ui.ctx());
            done = small.is_some_and(|t| t.size == vec2(128.0, 128.0))
                && big.is_some_and(|t| t.size == vec2(512.0, 512.0))
                && l.contains(&format!("{next}#128"))
                && l.contains(&format!("{next}#512"));
        })
        .drop_without_applying_deltas();
        if done {
            // Drawn at once when its track starts, at either size.
            let got = pass(&ctx, &[next.clone()], 400.0);
            assert_eq!(got[0].map(|t| t.size), Some(vec2(512.0, 512.0)));
            return;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    panic!("the next cover was not loaded ahead");
}

/// A stream track's cover is a video thumbnail whose real art the app
/// found: the next one's art is loaded at the sizes the current one's
/// art is drawn at.
#[test]
fn the_next_real_art_of_a_thumbnail_loads_ahead() {
    let ctx = ctx();
    let (_dir, art) = covers("next-real", 2, 600);
    let (current, next) = ("https://i.ytimg.com/vi/cur/hqdefault.jpg", "https://i.ytimg.com/vi/nxt/hqdefault.jpg");
    let real = Arc::new(HashMap::from([(current.to_owned(), art[0].clone()), (next.to_owned(), art[1].clone())]));
    set_real_covers(&ctx, &real);
    for _ in 0..5000 {
        let mut done = false;
        ctx.run_ui(egui::RawInput::default(), |ui| {
            let small = texture(ui.ctx(), current, vec2(48.0, 48.0), 1.0);
            let big = texture(ui.ctx(), current, vec2(400.0, 400.0), 1.0);
            prefetch_like(ui.ctx(), current, next);
            let l = loaded(ui.ctx());
            done = small.is_some() && big.is_some() && l.contains(&format!("{}#128", art[1])) && l.contains(&format!("{}#512", art[1]));
        })
        .drop_without_applying_deltas();
        if done {
            return;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    panic!("the next real art was not loaded ahead");
}

/// The next cover's thumbnail without art is handed over before it is
/// drawn; one with art is not.
#[test]
fn the_next_thumbnail_is_handed_over_ahead() {
    let ctx = ctx();
    let (bare, found) = ("https://i.ytimg.com/vi/a/hqdefault.jpg", "https://i.ytimg.com/vi/b/hqdefault.jpg");
    set_real_covers(&ctx, &Arc::new(HashMap::from([(found.to_owned(), "https://x.invalid/art.jpg".to_owned())])));
    want_real_cover(&ctx, bare);
    want_real_cover(&ctx, found);
    want_real_cover(&ctx, "https://x.invalid/album.jpg");
    assert_eq!(take_thumbnails(&ctx), vec![bare.to_owned()]);
}

/// The path of a cover URI made by [`covers`].
fn path_of(uri: &str) -> PathBuf {
    match parse(uri) {
        Some((Parsed::File(p), _)) => p,
        _ => panic!("not a file cover: {uri}"),
    }
}

/// Passes drawing `uri` into `size` points until it is drawn at `want`.
fn settles_at(ctx: &Context, uri: &str, size: f32, want: Vec2) -> bool {
    let uris = [uri.to_owned()];
    for _ in 0..5000 {
        if pass(ctx, &uris, size)[0].is_some_and(|t| t.size == want) {
            return true;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    false
}

#[test]
fn a_size_read_before_the_file_changed_is_read_again() {
    let ctx = ctx();
    let (_dir, uris) = covers("changed", 1, 600);
    let uri = &uris[0];
    pin(&ctx, [uri.as_str()]);
    assert!(settles_at(&ctx, uri, 48.0, vec2(128.0, 128.0)));
    // An import puts a larger, wider picture in its place.
    image::RgbImage::from_pixel(1200, 600, image::Rgb([0, 200, 0])).save(path_of(uri)).unwrap();
    // The big size is read from the new file...
    assert!(settles_at(&ctx, uri, 400.0, vec2(512.0, 256.0)));
    // ...and the small one, pinned and loaded before, follows it.
    assert!(settles_at(&ctx, uri, 48.0, vec2(128.0, 64.0)), "the small size kept the old picture");
}

/// A cover file that was not there when it was first drawn (a photo
/// downloaded again to its old path) is read again a while later while
/// it stays on screen; before that its failure stands.
#[test]
fn a_cover_file_that_failed_is_read_again_after_a_while() {
    let ctx = ctx();
    let (_dir, uris) = covers("failed", 1, 300);
    let path = path_of(&uris[0]);
    std::fs::remove_file(&path).unwrap();
    let s = shared(&ctx).unwrap();
    let failed = || lock(&s.slots).values().any(|slot| matches!(slot, Slot::Failed(..)));
    for _ in 0..5000 {
        pass(&ctx, &uris, 72.0);
        if failed() {
            break;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    assert!(failed(), "the missing file did not fail");
    image::RgbImage::from_pixel(300, 300, image::Rgb([0, 200, 0])).save(&path).unwrap();
    for _ in 0..20 {
        assert!(pass(&ctx, &uris, 72.0)[0].is_none(), "read again at once");
    }
    assert!(failed());
    for slot in lock(&s.slots).values_mut() {
        if let Slot::Failed(_, at) = slot {
            *at = Instant::now().checked_sub(FAILED_RETRY).unwrap_or(*at);
        }
    }
    assert!(settles_at(&ctx, &uris[0], 72.0, vec2(128.0, 128.0)), "the file was not read again");
}

#[test]
fn refresh_reads_again_the_covers_whose_files_changed() {
    let ctx = ctx();
    let (_dir, uris) = covers("refresh", 2, 600);
    pin(&ctx, uris.iter().map(String::as_str));
    assert_eq!(show(&ctx, &uris, 48.0).iter().map(|t| t.size).collect::<Vec<_>>(), vec![vec2(128.0, 128.0); 2]);
    image::RgbImage::from_pixel(600, 300, image::Rgb([0, 200, 0])).save(path_of(&uris[0])).unwrap();
    refresh(&ctx);
    assert!(settles_at(&ctx, &uris[0], 48.0, vec2(128.0, 64.0)), "the changed cover was not read again");
    // The other file did not change: its size stays as it was.
    assert!(loaded(&ctx).contains(&format!("{}#128", uris[1])));
    assert!(lock(&shared(&ctx).unwrap().stamps).contains_key(&uris[1]));
}

#[test]
fn a_growing_cover_shows_a_loaded_tier_while_decoding() {
    let ctx = ctx();
    let (_dir, uris) = covers("grow", 1, 600);
    show(&ctx, &uris, 48.0);
    let first = pass(&ctx, &uris, 400.0);
    assert_eq!(first[0].map(|t| t.size), Some(vec2(128.0, 128.0)));
}

/// The bytes of web "covers": PNGs of the size their url says
/// (`https://x/a=w226`, 640 px without one), ready at once unless the url
/// ends in `slow`. Keeps what it handed out until it is forgotten, and
/// counts what was forgotten.
#[derive(Default)]
struct WebStub {
    held: Mutex<HashMap<String, usize>>,
    forgotten: Mutex<Vec<String>>,
}

impl egui::load::BytesLoader for WebStub {
    fn id(&self) -> &str {
        "web-stub"
    }
    fn load(&self, _: &Context, uri: &str) -> egui::load::BytesLoadResult {
        if !is_web(uri) {
            return Err(LoadError::NotSupported);
        }
        if uri.ends_with("slow") {
            return Ok(BytesPoll::Pending { size: None });
        }
        let side: u32 = uri.rsplit_once("=w").and_then(|(_, n)| n.parse().ok()).unwrap_or(640);
        let mut png = std::io::Cursor::new(Vec::new());
        image::RgbImage::from_pixel(side, side, image::Rgb([200, 0, 0]))
            .write_to(&mut png, image::ImageFormat::Png)
            .unwrap();
        let png = png.into_inner();
        lock(&self.held).insert(uri.to_owned(), png.len());
        Ok(BytesPoll::Ready { size: None, bytes: egui::load::Bytes::Shared(png.into()), mime: None })
    }
    fn forget(&self, uri: &str) {
        lock(&self.held).remove(uri);
        lock(&self.forgotten).push(uri.to_owned());
    }
    fn forget_all(&self) {}
    fn byte_size(&self) -> usize {
        lock(&self.held).values().sum()
    }
}

#[test]
fn web_covers_decode_at_the_drawn_size_and_are_forgotten_off_screen() {
    let ctx = ctx();
    let stub = Arc::new(WebStub::default());
    ctx.add_bytes_loader(stub.clone());
    // Resizable urls end in `=w…`; `slow` ones never arrive.
    set_web_sizer(&ctx, |url, tier| {
        let (b, _) = url.rsplit_once("=w")?;
        Some(match tier {
            Some(t) if t <= 256 => format!("{b}=w226"),
            _ => format!("{b}=w1200slow"),
        })
    });
    let yt = vec!["https://g/a=w544".to_owned()];
    // Asked at 226 px, decoded down to the 128 px tier.
    assert_eq!(show(&ctx, &yt, 48.0)[0].size, vec2(128.0, 128.0));
    // Bigger: the full size is pending, the small one stands in.
    let got = pass(&ctx, &yt, 700.0);
    assert_eq!(got[0].map(|t| t.size), Some(vec2(128.0, 128.0)));
    // A url the sizer leaves alone is asked as it is and decoded at the
    // tier too: a 640 px cover on a card is not a 640 px texture.
    let sp = vec!["https://spotify/abc".to_owned()];
    assert_eq!(show(&ctx, &sp, 48.0)[0].size, vec2(128.0, 128.0));
    let mut big = None;
    for _ in 0..5000 {
        big = pass(&ctx, &sp, 200.0)[0].map(|t| t.size);
        if big == Some(vec2(256.0, 256.0)) && lock(&shared(&ctx).unwrap().slots).is_empty() {
            break;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(big, Some(vec2(256.0, 256.0)));
    // Once decoded, no decoded image copy stays in CoverLoader (the bytes
    // loader keeps fetched bytes in its own LRU until off-screen eviction).
    let image_bytes: usize = ctx.loaders().image.lock().iter().map(|l| l.byte_size()).sum();
    assert_eq!(image_bytes, 0);
    // The pending full size scrolled away meanwhile: its url is
    // forgotten too (it leaves the download queue).
    assert!(lock(&stub.forgotten).iter().any(|u| u == "https://g/a=w1200slow"));
    // Once the Spotify cover itself scrolls off screen and is evicted, its
    // bytes are forgotten too.
    set_budget(&ctx, 0);
    pass(&ctx, &[], 48.0);
    pass(&ctx, &[], 48.0);
    assert!(lock(&stub.forgotten).iter().any(|u| u == "https://spotify/abc"));
    assert_eq!(decoded(&ctx), 0);
}

#[test]
fn scrolling_a_long_library_keeps_textures_bounded() {
    let ctx = ctx();
    let one = texture_bytes(&ctx, vec2(128.0, 128.0));
    set_budget(&ctx, 10 * one);
    let (_dir, uris) = covers("scroll", 80, 300);
    pin(&ctx, [uris[0].as_str()]);
    show(&ctx, &uris[..1], 64.0);
    for start in 1..uris.len() - 4 {
        show(&ctx, &uris[start..start + 4], 64.0);
        assert!(loaded(&ctx).len() <= 10, "{} covers loaded", loaded(&ctx).len());
        assert!(textures(&ctx) <= 10 * 128 * 128 * 4);
    }
    let kept = loaded(&ctx);
    // The pinned cover and the visible ones stay.
    for u in std::iter::once(&uris[0]).chain(&uris[uris.len() - 5..uris.len() - 1]) {
        assert!(kept.contains(&format!("{u}#128")), "{u} was forgotten");
    }
    assert_eq!(decoded(&ctx), 0);
}

/// Hidden in the tray, only the playing track's cover stays; shown
/// again, the others are read again.
#[test]
fn trimming_keeps_only_the_playing_cover() {
    let ctx = ctx();
    let (_dir, uris) = covers("trim", 3, 300);
    pin(&ctx, [uris[0].as_str(), uris[1].as_str()]);
    show(&ctx, &uris, 64.0);
    assert_eq!(loaded(&ctx).len(), 3);
    trim_to_current(&ctx);
    assert_eq!(loaded(&ctx), vec![format!("{}#128", uris[0])]);
    assert_eq!(show(&ctx, &uris, 64.0).len(), 3);
}

/// A frame egui runs twice (its first pass discarded) is one frame: a
/// cover drawn in the frame before is not forgotten in it, however
/// small the budget, and is drawn with the same texture after it.
#[test]
fn a_discarded_pass_forgets_nothing() {
    let ctx = ctx();
    set_budget(&ctx, 0);
    let (_dir, uris) = covers("discard", 1, 300);
    let first = show(&ctx, &uris, 64.0)[0].id;
    let mut passes = 0;
    ctx.run_ui(egui::RawInput::default(), |ui| {
        if passes == 0 {
            ui.ctx().request_discard("test");
        }
        passes += 1;
    })
    .drop_without_applying_deltas();
    assert_eq!(passes, 2);
    assert!(loaded(&ctx).contains(&format!("{}#128", uris[0])), "forgotten in a discarded pass");
    assert_eq!(pass(&ctx, &uris, 64.0)[0].map(|t| t.id), Some(first));
    // Two frames without it: gone.
    pass(&ctx, &[], 64.0);
    pass(&ctx, &[], 64.0);
    assert!(loaded(&ctx).is_empty());
}

/// A burst of covers enqueued in one frame is decoded by several threads:
/// one parked worker is not enough for the twenty a screen of tiles asks
/// for, and it has not left `idle` yet when the next one arrives.
#[test]
fn a_burst_of_covers_starts_more_than_one_worker() {
    let cost = decode_cost(Some(128));
    let parked = Jobs { workers: 1, idle: 1, ..Jobs::default() };
    assert!(!parked.needs_worker(WORKERS, cost), "one cover: the parked worker takes it");
    let mut burst = Jobs { workers: 1, idle: 1, ..Jobs::default() };
    for _ in 0..20 {
        burst.queue.push(Job { uri: String::new(), source: Source::File(PathBuf::new()), tier: Some(128), cost: None });
    }
    assert!(burst.needs_worker(WORKERS, cost), "twenty covers, one parked worker");
    // No room for another thread, or no room in the budget: none.
    let full = Jobs { workers: WORKERS, ..burst };
    assert!(!full.needs_worker(WORKERS, cost));
    let busy = Jobs { in_flight: DECODE_BUDGET, workers: 1, idle: 0, ..Jobs::default() };
    assert!(!busy.needs_worker(WORKERS, cost));
    // Nothing parked and nothing waiting: no thread for nothing.
    assert!(!Jobs::default().needs_worker(WORKERS, cost));
}

/// A cover asked anew, forgotten or all of them forgotten fades in again
/// when it comes back: no timestamp of an earlier load is kept.
#[test]
fn a_cover_read_again_fades_in_again() {
    let ctx = ctx();
    let s = shared(&ctx).unwrap();
    let url = "https://x.invalid/fade.jpg";
    let loader = CoverLoader(Arc::clone(&s));
    lock(&s.ready_at).insert(url.to_owned(), 1.0);
    refetch(&ctx, url);
    assert!(lock(&s.ready_at).get(url).is_none(), "asked anew");
    lock(&s.ready_at).insert(url.to_owned(), 1.0);
    loader.forget(&format!("{url}#128"));
    assert!(lock(&s.ready_at).get(url).is_none(), "forgotten");
    lock(&s.ready_at).insert(url.to_owned(), 1.0);
    loader.forget_all();
    assert!(lock(&s.ready_at).is_empty(), "all forgotten");
}

#[test]
fn decodes_stay_within_their_budget_and_give_it_back() {
    assert!(decode_cost(Some(1024)) * 3 <= DECODE_BUDGET, "three middle sizes at once");
    assert!(decode_cost(None) > DECODE_BUDGET, "a full size decodes alone");
    let busy = Jobs { in_flight: decode_cost(Some(2048)), ..Jobs::default() };
    assert!(busy.fits(decode_cost(Some(512))));
    assert!(!busy.fits(decode_cost(None)));
    assert!(Jobs::default().fits(decode_cost(None)), "one decode runs whatever it costs");
    let ctx = ctx();
    let (_dir, uris) = covers("budget", 6, 300);
    show(&ctx, &uris, 64.0);
    let s = shared(&ctx).unwrap();
    for _ in 0..5000 {
        if lock(&s.jobs).workers == 0 {
            break;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    let jobs = lock(&s.jobs);
    assert_eq!((jobs.workers, jobs.in_flight), (0, 0));
}

#[test]
fn upload_budget_throttles_bursts_while_scrolling_and_pinned_bypasses() {
    let ctx = ctx();
    let (_dir, uris) = covers("upload-budget", 5, 160);
    // Pin the last cover so it bypasses the scroll upload budget.
    pin(&ctx, [uris[4].as_str()]);
    // Seed all five decoded images directly in Ready slots so they compete
    // for GPU upload on the very same frame.
    let s = shared(&ctx).unwrap();
    let img = Arc::new(ColorImage::new([64, 64], vec![egui::Color32::RED; 64 * 64]));
    {
        let mut slots = lock(&s.slots);
        for u in &uris {
            slots.insert(format!("{u}#128"), Slot::Ready(Arc::clone(&img)));
        }
    }
    // Frame while scrolling (primary pointer down): at most UPLOAD_BUDGET_SCROLL
    // non-pinned covers plus the pinned cover upload.
    let mut input = egui::RawInput::default();
    input.events.push(egui::Event::PointerMoved(egui::pos2(20.0, 20.0)));
    input.events.push(egui::Event::PointerButton {
        pos: egui::pos2(20.0, 20.0),
        button: egui::PointerButton::Primary,
        pressed: true,
        modifiers: egui::Modifiers::NONE,
    });
    let mut got = Vec::new();
    ctx.run_ui(input, |ui| {
        got = uris.iter().map(|u| texture(ui.ctx(), u, vec2(64.0, 64.0), 1.0)).collect();
    })
    .drop_without_applying_deltas();
    assert!(got[4].is_some(), "pinned cover must bypass scroll upload budget");
    let non_pinned_ready = got[..4].iter().filter(|t| t.is_some()).count();
    assert_eq!(non_pinned_ready, UPLOAD_BUDGET_SCROLL);
    // Next frame drains the remaining two non-pinned covers.
    let got2 = pass(&ctx, &uris, 64.0);
    assert!(got2.iter().all(Option::is_some));
}

#[test]
fn cover_fade_alpha_eases_and_respects_reduced_motion() {
    let ctx = ctx();
    crate::Theme::new(crate::ColorScheme::baseline(true), true).install(&ctx);
    let (_dir, uris) = covers("fade", 1, 160);
    let s = shared(&ctx).unwrap();
    let img = Arc::new(ColorImage::new([64, 64], vec![egui::Color32::BLUE; 64 * 64]));
    lock(&s.slots).insert(format!("{}#128", uris[0]), Slot::Ready(img));

    let mut a0 = 1.0;
    let mut raw = egui::RawInput { time: Some(1.0), ..Default::default() };
    ctx.run_ui(raw.clone(), |ui| {
        assert!(texture(ui.ctx(), &uris[0], vec2(64.0, 64.0), 1.0).is_some());
        a0 = fade_alpha(ui.ctx(), &uris[0]);
    })
    .drop_without_applying_deltas();
    assert!(a0 < 0.05, "expected fade start near 0, got {a0}");

    raw.time = Some(1.09);
    let mut a_mid = 0.0;
    ctx.run_ui(raw.clone(), |ui| {
        a_mid = fade_alpha(ui.ctx(), &uris[0]);
    })
    .drop_without_applying_deltas();
    assert!(a_mid > 0.5 && a_mid < 0.98, "expected eased mid-fade, got {a_mid}");

    // Reduced motion skips the fade immediately.
    let mut rm = crate::Theme::get(&ctx);
    rm.reduced_motion = true;
    rm.install(&ctx);
    let mut a_rm = 0.0;
    ctx.run_ui(raw.clone(), |ui| {
        a_rm = fade_alpha(ui.ctx(), &uris[0]);
    })
    .drop_without_applying_deltas();
    assert_eq!(a_rm, 1.0);

    let mut normal = crate::Theme::get(&ctx);
    normal.reduced_motion = false;
    normal.install(&ctx);
    raw.time = Some(1.25);
    let mut a_done = 0.0;
    ctx.run_ui(raw, |ui| {
        a_done = fade_alpha(ui.ctx(), &uris[0]);
    })
    .drop_without_applying_deltas();
    assert_eq!(a_done, 1.0);
}

#[test]
fn phone_3x_dpi_card_stays_in_512_tier() {
    let ctx = ctx();
    crate::set_phone(&ctx, true);
    let (_dir, uris) = covers("phone-tier", 1, 900);
    // 172 dp at 3× density = 516 px: should stay in #512 instead of #1024.
    for _ in 0..5000 {
        let mut got = None;
        let mut raw = egui::RawInput::default();
        raw.viewports.entry(egui::ViewportId::ROOT).or_default().native_pixels_per_point = Some(3.0);
        ctx.run_ui(raw, |ui| {
            got = texture(ui.ctx(), &uris[0], vec2(172.0, 172.0), 1.0);
        })
        .drop_without_applying_deltas();
        if let Some(t) = got {
            assert_eq!(t.size, vec2(512.0, 512.0));
            return;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    panic!("phone cover did not load");
}

#[test]
fn phone_tiers_cap_cards_and_pick_192_for_rows() {
    let ctx = ctx();
    crate::set_phone(&ctx, true);
    let mut raw = egui::RawInput::default();
    raw.viewports.entry(egui::ViewportId::ROOT).or_default().native_pixels_per_point = Some(3.5);
    let mut tiers = (None, None, None);
    ctx.run_ui(raw, |ui| {
        tiers = (
            pick_tier(ui.ctx(), vec2(52.0, 52.0), 1.0),
            pick_tier(ui.ctx(), vec2(172.0, 172.0), 1.0),
            pick_tier(ui.ctx(), vec2(320.0, 320.0), 1.0),
        );
    })
    .drop_without_applying_deltas();
    assert_eq!(tiers, (Some(192), Some(512), Some(1024)));
}

#[test]
fn prefetch_decodes_in_background_without_uploading_texture() {
    let ctx = ctx();
    let (_dir, uris) = covers("prefetch", 1, 300);
    let wanted = format!("{}#128", uris[0]);
    for _ in 0..5000 {
        ctx.run_ui(egui::RawInput::default(), |ui| {
            prefetch(ui.ctx(), &uris[0], vec2(48.0, 48.0));
        })
        .drop_without_applying_deltas();
        let s = shared(&ctx).unwrap();
        if matches!(lock(&s.slots).get(&wanted), Some(Slot::Ready(_))) {
            // Zero GPU textures uploaded yet.
            assert_eq!(textures(&ctx), 0);
            // Drawing it now returns immediately on the very next pass.
            let got = pass(&ctx, &uris, 48.0);
            assert_eq!(got[0].map(|t| t.size), Some(vec2(128.0, 128.0)));
            return;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    panic!("prefetched cover did not become ready");
}
