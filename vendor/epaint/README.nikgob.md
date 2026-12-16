# epaint 0.36.1 (patched)

Copy of `crates/epaint` from `crmne/egui` (`ba6790fe7cf46e58e8d27ce1524cbfdee745e938`, MIT OR Apache-2.0) with standalone `Cargo.toml` dependencies and two text-rendering fixes:

1. `src/text/font.rs` (`FontCell::allocate_glyph_uncached`): pre-flattens glyph Bézier contours with `kurbo::flatten(..., 0.05, ...)` before handing them to `vello_cpu::RenderContext::fill_path`, overriding `vello_common`'s default `0.25 px` curve-flattening tolerance. This eliminates polygonal faceting on curved letters (especially large lyrics and headings) with zero font-atlas memory growth and zero per-frame overhead.
2. `src/texture_atlas.rs` & `src/text/fonts.rs` (`TextureAtlas::generation`, `Fonts::font_atlas_generation`, `FontsView::font_atlas_generation`): assigns a monotonic generation counter to each `TextureAtlas` instance so external galley caches reliably invalidate whenever the atlas is recreated.

Wired in through `[patch.crates-io]` in the workspace `Cargo.toml`. Drop this copy once upstream `epaint` includes tighter glyph curve flattening and atlas generation tracking.
