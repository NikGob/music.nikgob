use super::*;

const COVER_NAMES: &[&str] = &["cover", "folder", "front", "album", "albumart"];
pub(super) const COVER_FILE: &str = "cover.jpg";
const AMBIENT_FILE: &str = "ambient.png";

impl Importer {
    /// Embedded cover, a picture next to the file, the album folder's cover, then
    /// the Cover Art Archive / Deezer. `None` is fine.
    ///
    /// A picture that is a frame of a video (a file saved from YouTube
    /// embeds the clip's thumbnail) gives way to the album art online and to
    /// the art the target track's album already shows (the stream's); only
    /// when there is none it is kept, without its black bars.
    pub(super) async fn prepare_cover(
        &self,
        a: &Analyzed,
        id: &Identity,
        album_dir: &Path,
    ) -> Option<ProcessedCover> {
        let max = self.inner.cfg.cover_max_edge;
        let (embedded, src_dir, album_dir, lib, targets, lib_dir) = (
            a.tags.cover.clone(),
            a.master_path().parent().map(Path::to_path_buf),
            album_dir.to_path_buf(),
            self.inner.library.clone(),
            a.targets.clone(),
            self.inner.cfg.library_dir.clone(),
        );
        let local = blocking(move || {
            let mut sources: Vec<Vec<u8>> = Vec::new();
            sources.extend(embedded);
            if let Some(dir) = src_dir {
                sources.extend(find_cover_file(&dir));
            }
            if let Ok(b) = std::fs::read(long_path(&album_dir.join(COVER_FILE))) {
                sources.push(b);
            }
            sources.extend(target_local_covers(&lib, &targets, &lib_dir));
            let mut frame = None;
            for b in sources {
                let Ok(c) = process_cover(&b, max) else { continue };
                if !cover_frame::is_frame(c.width, c.height) {
                    return Ok((Some(c), None));
                }
                frame = frame.or(Some(c));
            }
            Ok((None, frame))
        })
        .await
        .unwrap_or((None, None));
        let (local, frame) = local;
        if local.is_some() {
            return local;
        }
        let (online, online_frame) = self.online_cover(a, id).await;
        match (online, frame.or(online_frame)) {
            (Some(c), _) => Some(c),
            (None, Some(f)) => blocking(move || Ok(cut_bars(f))).await.ok(),
            (None, None) => None,
        }
    }

    /// The album art online (the Cover Art Archive, the identity's cover
    /// url), else the web art the target track's album has.
    async fn online_cover(&self, a: &Analyzed, id: &Identity) -> (Option<ProcessedCover>, Option<ProcessedCover>) {
        let max = self.inner.cfg.cover_max_edge;
        let Some(meta) = self.inner.metadata.as_ref() else {
            return (None, None);
        };
        if !self.inner.cfg.fetch_cover_online {
            return (None, None);
        }
        let timeout = self.inner.cfg.online_timeout;
        let mut frame: Option<ProcessedCover> = None;
        if let Some(rel) = &id.release_mbid
            && let Some(bytes) = tokio::time::timeout(
                timeout,
                meta.cover_art
                    .fetch_front_with_fallback(rel, id.release_group_mbid.as_deref(), max),
            )
            .await
            .ok()
            .and_then(|r| r.ok())
            .flatten()
            .map(|c| c.bytes)
            && let Ok(c) = blocking(move || process_cover(&bytes, max)).await
        {
            if !cover_frame::is_frame(c.width, c.height) {
                return (Some(c), None);
            }
            frame = frame.or(Some(c));
        }
        let target_arts = {
            let (lib, targets) = (self.inner.library.clone(), a.targets.clone());
            blocking(move || Ok(target_web_covers(&lib, &targets))).await.unwrap_or_default()
        };
        for url in id.cover_url.iter().cloned().chain(target_arts) {
            let Some(bytes) = tokio::time::timeout(timeout, meta.cover_art.download(&large_web_cover(&url)))
                .await
                .ok()
                .and_then(|r| r.ok())
            else {
                continue;
            };
            let Ok(c) = blocking(move || process_cover(&bytes, max)).await else { continue };
            if !cover_frame::is_frame(c.width, c.height) {
                return (Some(c), None);
            }
            frame = frame.or(Some(c));
        }
        (None, frame)
    }
}

fn target_local_covers(lib: &Library, targets: &ImportTargets, library_dir: &Path) -> Vec<Vec<u8>> {
    let mut out = Vec::new();
    for t in &targets.tracks {
        let Some(release) = lib.get_track(*t).ok().flatten().and_then(|tr| tr.release_id) else {
            continue;
        };
        if let Some(cover_ref) = lib
            .get_release(release)
            .ok()
            .flatten()
            .and_then(|r| r.cover_ref)
            .filter(|c| !nikgob_library::is_web_ref(c))
        {
            let p = Path::new(&cover_ref);
            let path = if p.is_absolute() { p.to_path_buf() } else { library_dir.join(p) };
            if let Ok(b) = std::fs::read(long_path(&path)) {
                out.push(b);
            }
        }
        if let Ok(Some(p)) = lib.local_picture("release", &release.to_string())
            && let Ok(b) = std::fs::read(long_path(&p))
        {
            out.push(b);
        }
    }
    out
}

fn target_web_covers(lib: &Library, targets: &ImportTargets) -> Vec<String> {
    let mut out = Vec::new();
    for t in &targets.tracks {
        if let Some(release) = lib.get_track(*t).ok().flatten().and_then(|tr| tr.release_id)
            && let Some(url) = lib
                .get_release(release)
                .ok()
                .flatten()
                .and_then(|r| r.cover_ref)
                .filter(|c| nikgob_library::is_web_ref(c))
            && !out.contains(&url)
        {
            out.push(url);
        }
        if let Ok(sources) = lib.sources_of_track(*t)
            && let Some(video) = sources
                .into_iter()
                .filter(|s| s.kind == SourceKind::Youtube && s.trashed_at.is_none())
                .max_by_key(|s| (s.available, s.quality_score))
                .map(|s| s.locator)
        {
            let url = format!("https://i.ytimg.com/vi/{video}/hqdefault.jpg");
            if !out.contains(&url) {
                out.push(url);
            }
        }
    }
    out
}

/// A YouTube Music cover url (`…=w544-h544-l90-rj`) asked at 1200 px; any
/// other url as it is.
pub(super) fn large_web_cover(url: &str) -> String {
    match url.rsplit_once('=') {
        Some((base, size)) if url.contains("googleusercontent.com") && size.starts_with('w') => {
            format!("{base}=w1200-h1200-l90-rj")
        }
        _ => url.to_owned(),
    }
}

/// A frame of a video without its black bars (the art of a song uploaded
/// with it), re-encoded; as it is when it has none or does not decode.
pub(super) fn cut_bars(c: ProcessedCover) -> ProcessedCover {
    let Ok(img) = image::load_from_memory(&c.jpeg) else { return c };
    let rgba = img.to_rgba8();
    let Some((x, y, w, h)) = cover_frame::content(rgba.width(), rgba.height(), rgba.as_raw()) else { return c };
    let cut = image::DynamicImage::ImageRgba8(rgba).crop_imm(x, y, w, h);
    let mut png = Vec::new();
    if cut.write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png).is_err() {
        return c;
    }
    process_cover(&png, w.max(h)).unwrap_or(c)
}

/// Writes `cover.jpg` and `ambient.png` when the album folder has none or a
/// smaller cover. Returns whether the cover changed.
pub(super) fn write_cover_files(dir: &Path, cover: &ProcessedCover) -> Result<bool> {
    let target = dir.join(COVER_FILE);
    let replace = match image::image_dimensions(long_path(&target)) {
        Ok((w, h)) => cover.width.max(cover.height) > w.max(h),
        Err(_) => true,
    };
    if !replace {
        return Ok(false);
    }
    let visuals = derive_visuals(&cover.jpeg)?;
    let tmp = dir.join(".cover.nikgob-tmp.jpg");
    std::fs::write(long_path(&tmp), &cover.jpeg).map_err(fsutil::io_err(&tmp))?;
    fsutil::move_file(&tmp, &target)?;
    let ambient = dir.join(AMBIENT_FILE);
    std::fs::write(long_path(&ambient), &visuals.ambient_png).map_err(fsutil::io_err(&ambient))?;
    Ok(true)
}

fn find_cover_file(dir: &Path) -> Option<Vec<u8>> {
    let rd = std::fs::read_dir(long_path(dir)).ok()?;
    let mut best: Option<(usize, PathBuf)> = None;
    for e in rd.flatten() {
        let path = e.path();
        let Some(stem) = path.file_stem().map(|s| s.to_string_lossy().to_lowercase()) else {
            continue;
        };
        let ext = path
            .extension()
            .map(|s| s.to_string_lossy().to_lowercase())
            .unwrap_or_default();
        if !matches!(ext.as_str(), "jpg" | "jpeg" | "png") {
            continue;
        }
        if let Some(rank) = COVER_NAMES.iter().position(|n| *n == stem)
            && best.as_ref().is_none_or(|(r, _)| rank < *r)
        {
            best = Some((rank, path));
        }
    }
    std::fs::read(long_path(&best?.1)).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use nikgob_core::model::{ArtistCredit, Codec, Release, Source, Track};

    #[test]
    fn target_web_covers_falls_back_to_youtube_thumbnail_for_albumless_track() {
        let lib = Library::open_in_memory().unwrap();
        let t = lib.upsert_track(&Track::new("Song", ArtistCredit::single("Artist", None))).unwrap();
        lib.add_source(&Source::new(t.id, SourceKind::Youtube, "HX6NAxBgfKM", Codec::Opus)).unwrap();
        let targets = ImportTargets { tracks: vec![t.id], ..Default::default() };
        assert_eq!(
            target_web_covers(&lib, &targets),
            vec!["https://i.ytimg.com/vi/HX6NAxBgfKM/hqdefault.jpg".to_owned()]
        );
    }

    #[test]
    fn target_local_covers_reads_synced_picture_when_album_file_missing() {
        let tmp = tempfile::tempdir().unwrap();
        let lib = Library::open_in_memory().unwrap();
        let mut r = Release::new("Album", ArtistCredit::single("Artist", None));
        r.cover_ref = Some("Artist/Album/cover.jpg".into());
        let r = lib.upsert_release(&r).unwrap();
        let mut t = Track::new("Song", ArtistCredit::single("Artist", None));
        t.release_id = Some(r.id);
        let t = lib.upsert_track(&t).unwrap();
        let synced = tmp.path().join("synced.jpg");
        std::fs::write(&synced, b"fake-jpeg").unwrap();
        lib.put_picture("release", &r.id.to_string(), "Artist/Album/cover.jpg", Some(("h1", synced.as_path())))
            .unwrap();
        let targets = ImportTargets { tracks: vec![t.id], ..Default::default() };
        assert_eq!(target_local_covers(&lib, &targets, tmp.path()), vec![b"fake-jpeg".to_vec()]);
    }
}
