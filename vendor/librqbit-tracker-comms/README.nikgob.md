# librqbit-tracker-comms 9.0.1 (patched)

Copy of librqbit-tracker-comms 9.0.1 from crates.io (Apache-2.0, Igor Katson) with changes in
`src/tracker_comms.rs`:

1. Enforces a 300 s minimum announce interval on both HTTP and UDP trackers (when
   `force_tracker_interval` is not set) and honors `force_tracker_interval` on UDP trackers as well as
   HTTP.
2. Tightens retry backoff on failing trackers: HTTP retry backoff is `30s..1800s` (up from `10s..600s`),
   UDP DNS resolve retry backoff is `15s..600s`, and failed UDP announce calls back off exponentially
   from 60 s up to 1800 s (reset on success) instead of retrying every 60 s forever.
3. Tracks `sent_started` and `sent_completed` on the UDP tracker loop so `EVENT_STARTED` and
   `EVENT_COMPLETED` are each sent once instead of repeating `EVENT_COMPLETED` on every announce while
   seeding.

Wired in through `[patch.crates-io]` in the workspace `Cargo.toml`. Drop this copy once a
`librqbit-tracker-comms` release after 9.0.1 ships these fixes.
