# rustypipe 0.11.4 (patched)

Copy of rustypipe 0.11.4 from crates.io (GPL-3.0, ThetaDev) with local patches:

1. `src/util/visitor_data.rs`:
   - `VisitorDataCache::new_visitor_data` propagates `self.fetch_visitor_data().await?` instead of
     calling `.unwrap()`. Upstream's `.unwrap()` panicked on every network or DNS error (for example
     when a device is offline), flooding panic hooks and logs even though `new_visitor_data` already
     returns `Result<String, Error>`.
   - `VisitorDataCache::get`'s background refresh task (`tokio::spawn`) logs any refresh error at
     `debug` level and exits cleanly instead of leaving an unobserved `Result`.
2. `src/client/music_playlist.rs`, `src/client/response/music_playlist.rs`, `src/client/response/music_item.rs`, `src/client/pagination.rs`:
   - Unwrap `musicEditablePlaylistDetailHeaderRenderer` (returned by YouTube Music for authenticated
     requests to the user's own playlists) into its inner `HeaderRenderer`, instead of silently
     dropping the header and falling into the album-playlist fallback that rejects mixed-album or
     video-containing playlists.
   - Tolerate optional/empty shelf `contents` and missing `musicPlaylistShelfRenderer` on empty
     playlists without mistaking a trailing Suggestions `musicShelfRenderer` for playlist tracks.
   - Default missing `GridRenderer.items` and `MusicCarouselShelf.contents` (`#[serde(default)]`)
     so empty or trailing `music_saved_playlists` grid continuations deserialize cleanly instead of
     failing with `missing field items`.
3. `src/client/music_search.rs`, `src/client/response/music_search.rs`, `src/client/response/music_item.rs`:
   - Parse `musicResponsiveListItemRenderer` and `musicShelfRenderer` entries inside `itemSectionRenderer`
     blocks returned by YouTube Music's updated main search layout (in addition to `showingResultsForRenderer`),
     strip the localized track/video type prefix on two-/three-part mixed search subtitles, and inherit the
     top artist card's `ArtistId` for artist-card sub-tracks that omit the artist in their subtitle.
4. `Cargo.toml` and `src/client/mod.rs`:
   - Replace `localzone 0.3.1` with `iana-time-zone 0.1` (eliminates duplicate `windows 0.54` stack).
   - Upgrade `reqwest` from `0.12` to `0.13` (`rustls-no-provider`) to unify HTTP/TLS across the workspace.

Wired in through `[patch.crates-io]` in the workspace Cargo.toml. Drop this copy once upstream
releases a fix.
