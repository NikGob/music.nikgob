# librqbit-dht 9.0.1 (patched)

Copy of librqbit-dht 9.0.1 from crates.io (Apache-2.0, Igor Katson) with two changes:

1. `src/dht.rs` (`RecursiveRequest`): reuses the `response` already fetched for the node instead of
   sending a duplicate `self.dht.request(self.request.clone(), addr).await` immediately after
   `on_request_end`.
2. `src/lib.rs`: raises `REQUERY_INTERVAL` from 60 s to 15 minutes (`15 * 60`) so active torrents do
   not re-query DHT nodes every minute.

Wired in through `[patch.crates-io]` in the workspace `Cargo.toml`. Drop this copy once a
`librqbit-dht` release after 9.0.1 ships both fixes.
