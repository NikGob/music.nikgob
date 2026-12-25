# librespot-core 0.8.0 (patched)

Copy of librespot-core 0.8.0 from crates.io (MIT, the librespot contributors) with two changes:

1. `src/http_client.rs`: the rate limiter names `NoOpMiddleware`'s instant type and its clock explicitly.
   Upstream leaves it to the default type parameter, which depends on governor's `quanta` feature;
   librqbit enables that feature, so the two crates cannot build together without this.
2. `Cargo.toml` and `src/http_client.rs`: drops `hyper-proxy2/rustls` and `hyper-proxy2/rustls-webpki`
   and uses `ProxyConnector::from_proxy_unsecured(https_connector, proxy)`, keeping HTTP `CONNECT`
   proxy support for HTTPS targets while eliminating the duplicate legacy `rustls 0.22` / `schannel`
   dependency stack.

Wired in through `[patch.crates-io]` in the workspace Cargo.toml. Drop this copy once upstream fixes both.
