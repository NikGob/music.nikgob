# rustypipe 0.11.4 (patched)

Copy of rustypipe 0.11.4 from crates.io (GPL-3.0, ThetaDev) with two changes in
`src/util/visitor_data.rs`:

1. `VisitorDataCache::new_visitor_data` propagates `self.fetch_visitor_data().await?` instead of
   calling `.unwrap()`. Upstream's `.unwrap()` panicked on every network or DNS error (for example
   when a device is offline), flooding panic hooks and logs even though `new_visitor_data` already
   returns `Result<String, Error>`.
2. `VisitorDataCache::get`'s background refresh task (`tokio::spawn`) logs any refresh error at
   `debug` level and exits cleanly instead of leaving an unobserved `Result`.

Wired in through `[patch.crates-io]` in the workspace Cargo.toml. Drop this copy once upstream
releases a fix.
