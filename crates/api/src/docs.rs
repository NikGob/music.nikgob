//! `/openapi.json` (made from the routes themselves) and Swagger UI on
//! `/docs`, served from files built into the program: no token needed,
//! nothing fetched from the internet.

use axum::Router;
use utoipa::OpenApi;
use utoipa::openapi::security::{ApiKey, ApiKeyValue, Http, HttpAuthScheme, SecurityScheme};

#[derive(OpenApi)]
#[openapi(
    info(
        title = "music.nikgob",
        version = "1",
        description = "The player's local API. Every /v1 route needs a token: the `Authorization: Bearer nk_…` header (for /v1/events and /v1/media/… a `?token=nk_…` works too). The token is created in the player: Settings → Mesh → API and MCP → “New token”. Time is in milliseconds, volume is from 0 to 1. An error: `{\"error\", \"message\", \"details\"}`. Destructive requests (tags, the trash, deleting from a playlist, renaming and deleting a playlist) without a `confirm_token` change nothing and answer the plan and a one-time `confirm_token` (5 minutes, for the same arguments). MCP (Streamable HTTP) is `POST /mcp` with the same token."
    ),
    paths(
        crate::routes::state,
        crate::routes::play,
        crate::routes::pause,
        crate::routes::resume,
        crate::routes::toggle,
        crate::routes::next,
        crate::routes::previous,
        crate::routes::seek,
        crate::routes::mode,
        crate::routes::volume,
        crate::routes::duck,
        crate::routes::unduck,
        crate::mesh::set_speed,
        crate::routes::list_outputs,
        crate::routes::set_output,
        crate::mesh::status,
        crate::mesh::set_pins,
        crate::mesh::set_scope,
        crate::system::update_status,
        crate::system::update_action,
        crate::connect::snapshot,
        crate::connect::load,
        crate::routes::queue,
        crate::routes::queue_add,
        crate::routes::queue_play,
        crate::routes::queue_remove,
        crate::routes::queue_move,
        crate::routes::queue_clear,
        crate::events::events,
        crate::library::search,
        crate::library::tracks,
        crate::library::track,
        crate::library::albums,
        crate::library::album,
        crate::library::artists,
        crate::library::artist,
        crate::library::playlists,
        crate::library::playlist,
        crate::library::lyrics,
        crate::mesh::lyrics_search,
        crate::media::audio,
        crate::media::cover,
        crate::auth::whoami,
        crate::mutate::feedback,
        crate::mutate::create_playlist,
        crate::mutate::add_to_playlist,
        crate::mutate::rename_playlist,
        crate::mutate::remove_from_playlist,
        crate::mutate::delete_playlist,
        crate::mutate::retag,
        crate::mutate::trash,
        crate::stats::listening,
        crate::stats::forgotten,
        crate::stats::health,
        crate::stats::similar,
        crate::discover::search,
        crate::mesh::discover_identify,
        crate::discover::discography,
        crate::discover::share,
        crate::downloads::inspect,
        crate::downloads::sources,
        crate::downloads::enqueue,
    ),
    components(schemas(
        crate::error::ErrorBody,
        crate::error::ErrorDetails,
        crate::state::PlayerState,
        crate::state::StateAnswer,
        crate::state::NowTrack,
        crate::state::NextTrack,
        crate::state::OutputRef,
        crate::state::DuckState,
        crate::state::PlayStatus,
        crate::state::RepeatMode,
        crate::play::Kind,
        crate::play::Mode,
        crate::play::Matched,
        crate::routes::PlayBody,
        crate::routes::PlayAnswer,
        crate::routes::VolumeBody,
        crate::routes::DuckBody,
        crate::routes::DuckAnswer,
        crate::routes::SeekBody,
        crate::routes::ModeBody,
        crate::routes::OutputBody,
        crate::routes::QueueItem,
        crate::routes::QueueAnswer,
        crate::routes::QueueAdd,
        crate::routes::QueueMode,
        crate::routes::QueueMove,
        crate::outputs::Output,
        crate::outputs::OutputKind,
        crate::connect::PlayerSnapshot,
        crate::connect::LoadAnswer,
        crate::library::Track,
        crate::library::Album,
        crate::library::AlbumDetail,
        crate::library::Artist,
        crate::library::ArtistDetail,
        crate::library::Playlist,
        crate::library::PlaylistDetail,
        crate::library::SearchAnswer,
        crate::library::AlbumsPage,
        crate::library::ArtistsPage,
        crate::library::TracksPage,
        crate::library::Lyrics,
        crate::library::LyricsLine,
        crate::library::LyricsWord,
        crate::auth::TokenInfo,
        crate::confirm::PlanAnswer,
        crate::confirm::ApprovalAnswer,
        crate::mutate::FeedbackBody,
        crate::mutate::DoneAnswer,
        crate::mutate::PlaylistAddBody,
        crate::mutate::RenameBody,
        crate::mutate::RemoveBody,
        crate::mutate::RetagBody,
        crate::mutate::TrashBody,
        crate::mutate::Destructive,
        crate::stats::ListeningAnswer,
        crate::stats::StatTrackOut,
        crate::stats::NamedCount,
        crate::stats::KeyCount,
        crate::stats::ForgottenAnswer,
        crate::stats::HealthAnswer,
        crate::stats::FormatOut,
        crate::stats::FakeOut,
        crate::stats::SimilarAnswer,
        crate::stats::Similar,
        crate::discover::DiscoverAnswer,
        crate::discover::ServiceAnswer,
        crate::discover::FoundTrack,
        crate::discover::FoundAlbum,
        crate::discover::FoundArtist,
        crate::discover::FoundPlaylist,
        crate::discover::DiscographyAnswer,
        crate::discover::ShareAnswer,
        crate::downloads::DownloadsAnswer,
        crate::downloads::JobOut,
        crate::downloads::ConfirmOut,
        crate::downloads::WishOut,
        crate::downloads::StatusCount,
        crate::downloads::SourcesAnswer,
        crate::downloads::EnqueueBody,
        crate::downloads::EnqueueAnswer,
        crate::mesh::LyricsHit,
        crate::mesh::LyricsSearchAnswer,
        crate::mesh::IdentifyCandidate,
        crate::mesh::IdentifyServiceError,
        crate::mesh::IdentifyAnswer,
        crate::mesh::MeshStorageOut,
        crate::mesh::MeshCopyOut,
        crate::mesh::MeshTransferOut,
        crate::mesh::MeshPlayingOut,
        crate::mesh::MeshPinsOut,
        crate::mesh::MeshNodeOut,
        crate::mesh::MeshNearbyOut,
        crate::mesh::MeshStatusAnswer,
        crate::mesh::MeshPinsBody,
        crate::mesh::MeshScopeBody,
        crate::mesh::MeshScopeAnswer,
        crate::mesh::SpeedBody,
        crate::mesh::SpeedAnswer,
        crate::system::SystemUpdateAnswer,
        crate::system::SystemUpdateBody,
    )),
    modifiers(&Security),
    tags(
        (name = "player", description = "Now playing: play, pause, volume, muting, events"),
        (name = "queue", description = "The queue"),
        (name = "outputs", description = "Where the sound goes"),
        (name = "library", description = "Library search and reads"),
        (name = "media", description = "Track files and covers"),
        (name = "library-edit", description = "Likes, playlists, tags and the trash"),
        (name = "stats", description = "Listening stats and library analytics"),
        (name = "discover", description = "Service search, discography, the Share link"),
        (name = "downloads", description = "Downloads and the Confirm queue"),
        (name = "system", description = "Device updates for the owner with full access"),
    )
)]
pub struct ApiDoc;

/// The token, in the header or (for the stream and the media) the query.
struct Security;

impl utoipa::Modify for Security {
    fn modify(&self, openapi: &mut utoipa::openapi::OpenApi) {
        let components = openapi.components.get_or_insert_with(Default::default);
        components.add_security_scheme("bearer", SecurityScheme::Http(Http::new(HttpAuthScheme::Bearer)));
        components.add_security_scheme("token", SecurityScheme::ApiKey(ApiKey::Query(ApiKeyValue::new("token"))));
    }
}

/// `/docs` and `/openapi.json`.
#[cfg(feature = "swagger-ui")]
pub fn swagger() -> Router {
    utoipa_swagger_ui::SwaggerUi::new("/docs").url("/openapi.json", ApiDoc::openapi()).into()
}

/// Lightweight offline `/docs` viewer + `/openapi.json` without the 16 MB
/// vendored Swagger UI JS bundle.
#[cfg(not(feature = "swagger-ui"))]
pub fn swagger() -> Router {
    use axum::response::Html;
    use axum::routing::get;

    async fn openapi_json() -> axum::Json<utoipa::openapi::OpenApi> {
        axum::Json(ApiDoc::openapi())
    }

    async fn docs_html() -> Html<&'static str> {
        Html(DOCS_HTML)
    }

    Router::new()
        .route("/openapi.json", get(openapi_json))
        .route("/docs", get(docs_html))
        .route("/docs/", get(docs_html))
}

#[cfg(not(feature = "swagger-ui"))]
const DOCS_HTML: &str = r#"<!doctype html>
<html lang="en"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1">
<title>music.nikgob API</title>
<style>
:root{color-scheme:dark light;--bg:#111318;--fg:#e4e6eb;--muted:#9aa0ab;--card:#1a1d24;--bd:#2a2f3a;--get:#2b7a4b;--post:#2b5fa8;--put:#9a6b1f;--del:#a83232}
@media(prefers-color-scheme:light){:root{--bg:#f6f7f9;--fg:#181b20;--muted:#5a6270;--card:#fff;--bd:#dde1e8}}
body{margin:0;padding:24px;font:14px/1.5 system-ui,sans-serif;background:var(--bg);color:var(--fg);max-width:960px;margin-inline:auto}
h1{margin:0 0 8px;font-size:22px}p{color:var(--muted);margin:0 0 16px}a{color:#6ea8fe}
.tag{margin:20px 0 8px;font-size:15px;font-weight:600;border-bottom:1px solid var(--bd);padding-bottom:4px}
.ep{display:flex;gap:10px;align-items:baseline;padding:6px 10px;margin:4px 0;background:var(--card);border:1px solid var(--bd);border-radius:8px}
.m{font:700 11px/1 monospace;padding:3px 7px;border-radius:4px;color:#fff;text-transform:uppercase;min-width:48px;text-align:center}
.get{background:var(--get)}.post{background:var(--post)}.put{background:var(--put)}.delete{background:var(--del)}
.p{font-family:ui-monospace,monospace;font-weight:600}.s{color:var(--muted);margin-left:auto;text-align:right}
</style></head><body>
<h1>music.nikgob local API</h1>
<p id="desc">Loading <a href="/openapi.json">/openapi.json</a>…</p>
<div id="out"></div>
<script>
fetch('/openapi.json').then(r=>r.json()).then(spec=>{
  document.getElementById('desc').innerHTML=(spec.info?.description||'')+' · <a href="/openapi.json">openapi.json</a>';
  const byTag={};
  for(const [path,methods] of Object.entries(spec.paths||{})){
    for(const [m,op] of Object.entries(methods)){
      const t=(op.tags&&op.tags[0])||'other';
      (byTag[t]||(byTag[t]=[])).push({m,path,s:op.summary||''});
    }
  }
  const out=document.getElementById('out');
  for(const [t,eps] of Object.entries(byTag)){
    const h=document.createElement('div');h.className='tag';h.textContent=t;out.appendChild(h);
    for(const e of eps){
      const d=document.createElement('div');d.className='ep';
      const bm=document.createElement('span');bm.className='m '+e.m;bm.textContent=e.m;
      const bp=document.createElement('span');bp.className='p';bp.textContent=e.path;
      const bs=document.createElement('span');bs.className='s';bs.textContent=e.s;
      d.append(bm,bp,bs);out.appendChild(d);
    }
  }
}).catch(e=>{document.getElementById('desc').textContent='Failed to load /openapi.json: '+e;});
</script></body></html>"#;

#[cfg(test)]
mod tests {
    use super::*;

    /// Every route of the voice contract is in the document, with the
    /// token's schemes.
    #[test]
    fn the_document_has_the_routes() {
        let doc = serde_json::to_value(ApiDoc::openapi()).unwrap();
        let paths = doc["paths"].as_object().expect("paths");
        for p in [
            "/v1/state",
            "/v1/player/play",
            "/v1/player/pause",
            "/v1/player/resume",
            "/v1/player/toggle",
            "/v1/player/next",
            "/v1/player/previous",
            "/v1/player/volume",
            "/v1/player/duck",
            "/v1/events",
            "/v1/queue",
            "/v1/outputs",
            "/v1/player/output",
            "/v1/media/tracks/{id}/audio",
            "/v1/token",
            "/v1/library/feedback",
            "/v1/library/retag",
            "/v1/library/trash",
            "/v1/playlists/{id}/tracks",
            "/v1/playlists/{id}/remove",
            "/v1/stats/listening",
            "/v1/stats/forgotten",
            "/v1/stats/health",
            "/v1/stats/similar",
            "/v1/discover/search",
            "/v1/discover/artists/{id}/discography",
            "/v1/discover/share",
            "/v1/downloads",
            "/v1/downloads/sources",
            "/v1/player/snapshot",
            "/v1/player/load",
            "/v1/player/speed",
            "/v1/lyrics/search",
            "/v1/discover/identify",
            "/v1/mesh",
            "/v1/mesh/pins",
            "/v1/mesh/scope",
            "/v1/system/update",
        ] {
            assert!(paths.contains_key(p), "{p}");
        }
        assert!(doc["paths"]["/v1/system/update"]["get"].is_object());
        assert!(doc["paths"]["/v1/system/update"]["post"].is_object());
        assert!(doc["components"]["schemas"]["SystemUpdateAnswer"].is_object());
        assert!(doc["components"]["schemas"]["SystemUpdateBody"].is_object());
        assert!(!paths.contains_key("/v1/player/remote"), "between the devices only");
        assert!(doc["components"]["schemas"]["PlayerSnapshot"].is_object());
        assert!(doc["paths"]["/v1/playlists"]["post"].is_object());
        assert!(doc["paths"]["/v1/playlists/{id}"]["delete"].is_object());
        assert!(doc["paths"]["/v1/playlists/{id}"]["put"].is_object());
        assert!(doc["components"]["schemas"]["PlanAnswer"].is_object());
        assert!(doc["paths"]["/v1/player/duck"]["delete"].is_object());
        assert!(doc["components"]["securitySchemes"]["bearer"].is_object());
        assert!(doc["components"]["schemas"]["PlayerState"].is_object());
    }

    #[tokio::test]
    async fn docs_and_openapi_routes_serve_without_vendored_swagger() {
        use axum::body::Body;
        use axum::http::{Request, StatusCode};
        use tower::ServiceExt;

        let app = swagger();

        let res = app
            .clone()
            .oneshot(Request::builder().uri("/openapi.json").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK);

        let res = app
            .oneshot(Request::builder().uri("/docs").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert!(
            res.status() == StatusCode::OK || res.status().is_redirection(),
            "unexpected /docs status: {}",
            res.status()
        );
    }
}
