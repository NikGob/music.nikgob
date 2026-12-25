# librqbit-sha1-wrapper 9.0.1 (patched)

Copy of `librqbit-sha1-wrapper` 9.0.1 from crates.io (Apache-2.0, Igor Katson) with one change:

1. `Cargo.toml` and `src/lib.rs`: switches the `sha1-ring` feature from `aws-lc-rs` back to
   `ring::digest` (`ring 0.17`), keeping hardware-accelerated SHA-1/SHA-256 without pulling
   `aws-lc-rs` / `aws-lc-sys` alongside the workspace's `ring` crypto provider.

Wired in through `[patch.crates-io]` in the workspace `Cargo.toml`.
