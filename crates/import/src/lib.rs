//! Import pipeline.

pub mod analysis;
pub mod config;
pub mod cover;
pub mod cue;
mod cue_import;
pub mod decide;
pub mod decode;
pub mod encode;
pub mod error;
pub mod events;
mod album;
mod confirm;
mod folder;
pub mod fsutil;
pub mod identity;
pub mod importer;
pub mod layout;
pub mod master_files;
pub mod quality;
pub mod resample;
pub mod repair;
pub mod retag;
pub mod rebuild;
pub mod replaced;
pub mod same_audio;
pub mod sanitize;
pub mod spectrum;
pub mod spotify;
mod store;
pub mod tags;
pub mod trash;
pub mod watch;
pub mod wrong_file;

pub use album::{AlbumTrack, album_files, folder_has_album};
pub use config::{ImportConfig, normalize_masters_dir};
pub use cue_import::images_to_cut;
pub use decide::ImportTargets;
pub use encode::{EncodeOptions, EncodedInfo, Encoder, FfmpegEncoder, RopusEncoder};
pub use error::{ImportError, Result};
pub use events::{ConfirmItem, ConfirmOption, ImportEvent, ItemId, JobId, Stage};
pub use importer::{FileOutcome, ImportJob, Importer, RelocateReport, master_writes, relocate_masters};
pub use replaced::{Replacement, replaced_lyrics, undo_replacement};
pub use rebuild::{EditionGroup, RebuildReport, find_release_editions, fold_editions, merge_split_releases, rebuild_from_files};
pub use repair::{
    ArtistBack, IdentityRepair, Moved, TORRENT_ARTIST_REPAIR, TORRENT_IDENTITY_REPAIR, release_files, wished_release,
};
pub use retag::TagChanges;
pub use spectrum::{SpectrumReport, Verdict};
pub use spotify::{
    SpotifyAlbumEntry, SpotifyArtistEntry, SpotifyImportReport, SpotifyLibraryExport,
    SpotifyPlaylistEntry, SpotifyTrackEntry, import_followed_artists, import_saved_albums,
    import_spotify_account, import_spotify_export, parse_follow_json, parse_playlists_json,
    parse_spotify_uri, parse_your_library, read_spotify_export_dir,
};
pub use trash::{
    PurgeReport, RestoreReport, TRASH_DAYS, delete_track_to_trash, purge_deleted_tracks, purge_track,
    restore_track, trash_file, trash_purge, trash_touches,
};
pub use watch::InboxWatcher;
pub use wrong_file::{WrongFile, mark_wrong_file, undo_wrong_file};
