# librqbit 9.0.1 (patched)

Copy of librqbit 9.0.1 from crates.io (Apache-2.0, Igor Katson) with four changes:

1. `src/stream_connect.rs`: adds a session-wide `connect_semaphore` (`MAX_CONCURRENT_OUTGOING_CONNECTS = 16`)
   acquired in `StreamConnector::connect`, capping concurrent outgoing TCP/SOCKS/uTP dial attempts across
   all torrents so multi-torrent bursts cannot exhaust Windows ephemeral ports or flood VPN relays.
2. `src/torrent_state/live/mod.rs` (`TorrentStateLive::task_peer_adder`): enables passive seeding by
   skipping outgoing peer dials whenever `state.is_finished_and_no_active_streams()` (upstream only
   skipped when compiled with the `disable-upload` feature). Completed torrents continue to serve
   incoming peer connections without actively dialing the swarm.
3. `src/torrent_state/live/mod.rs` (`PeerHandler::on_pex_message`): only adds `msg.added_peers()`
   instead of `msg.dropped_peers().chain(msg.added_peers())` so recently dropped PEX peers are not
   dialed again.
4. `Cargo.toml`: switches `rust-tls` from `reqwest/rustls` to `reqwest/rustls-no-provider` so
   `reqwest 0.13` uses the workspace's `ring` rustls provider instead of pulling `aws-lc-rs`.

Wired in through `[patch.crates-io]` in the workspace `Cargo.toml`. Drop this copy once an upstream
`librqbit` release after 9.0.1 includes passive seeding, a global outgoing connect limit, and the PEX
`dropped_peers` fix.
