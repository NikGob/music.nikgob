# librqbit-dht 9.0.1 (patched)

Copy of librqbit-dht 9.0.1 from crates.io (Apache-2.0, Igor Katson) with changes:

1. `src/dht.rs` (`RecursiveRequest`): reuses the `response` already fetched for the node instead of
   sending a duplicate `self.dht.request(self.request.clone(), addr).await` immediately after
   `on_request_end`.
2. `src/lib.rs`: raises `REQUERY_INTERVAL` from 60 s to 15 minutes (`15 * 60`) so active torrents do
   not re-query DHT nodes every minute.
3. `src/dht.rs` (`make_rate_limiter`, `RequestPeersStream::new`, `DhtWorker::pinger`): lowers the
   default DHT query rate from 250 qps to 20 qps (still overridable via `DHT_QUERIES_PER_SECOND`),
   caps `GetPeers` recursion to `max_depth: 3` / `useful_nodes_limit: 64`, and spaces routing-table
   pinger maintenance to `INACTIVITY_TIMEOUT` (15 min) with a 16-node cap per tick to avoid UDP
   bursts on weak routers/VPNs.

Wired in through `[patch.crates-io]` in the workspace `Cargo.toml`. Drop this copy once a
`librqbit-dht` release after 9.0.1 ships these fixes.
