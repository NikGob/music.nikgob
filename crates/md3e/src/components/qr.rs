//! Mesh invitation links and the shared Material QR plate.

use std::{ops::Range, sync::Arc};

use egui::{Color32, Mesh, Pos2, Rect, Shape, Stroke, Vec2, pos2, vec2};

use super::{Radii, paint, text_line};
use crate::{Theme, TypeRole};

const NIKGOB_MARK: egui::ImageSource<'static> =
    egui::include_image!("../../../../assets/brand/nikgob-mark.svg");
const QUIET: usize = 4;
const INK: Color32 = Color32::from_rgb(0x1a, 0x11, 0x13);

/// Keep the invitation in the fragment so it stays out of HTTP requests.
pub fn pair_url(ticket: &str) -> String {
    nikgob_core::mesh_ticket::pair_url(ticket)
}

/// Offline app deep link for pairing without opening a browser page.
pub fn deep_link(ticket: &str) -> String {
    nikgob_core::mesh_ticket::pair_deep_link(ticket)
}

/// True when `ticket` starts with the join-me prefix (`nkj1`).
pub fn is_join_ticket(ticket: &str) -> bool {
    nikgob_core::mesh_ticket::is_join_ticket(ticket)
}

/// Extract a canonical invite or join-me ticket after v1 validation.
pub fn extract_ticket(input: &str) -> Option<String> {
    nikgob_core::mesh_ticket::extract_ticket(input)
}

/// Row-major dark modules, including four light modules on every side.
pub fn qr_modules(payload: &str) -> Option<(usize, Vec<bool>)> {
    if payload.is_empty() {
        return None;
    }
    let code =
        qrcode::QrCode::with_error_correction_level(payload.as_bytes(), qrcode::EcLevel::H).ok()?;
    let w = code.width();
    let n = w + QUIET * 2;
    let mut modules = vec![false; n * n];
    for y in 0..w {
        for x in 0..w {
            modules[(y + QUIET) * n + x + QUIET] = code[(x, y)] == qrcode::Color::Dark;
        }
    }
    Some((n, modules))
}

type Matrix = Arc<(String, usize, Vec<bool>)>;

fn cached_matrix(ctx: &egui::Context, id: egui::Id, payload: &str) -> Matrix {
    let key = id.with("qr-matrix");
    if let Some(matrix) = ctx.data_mut(|data| data.get_temp::<Matrix>(key))
        && matrix.0 == payload
    {
        return matrix;
    }
    // Encode outside the context lock. A zero width caches a failed encode too.
    let (n, modules) = qr_modules(payload).unwrap_or_default();
    let matrix = Arc::new((payload.to_owned(), n, modules));
    ctx.data_mut(|data| {
        data.remove::<CachedMesh>(id.with("qr-data"));
        data.insert_temp(key, matrix.clone());
    });
    matrix
}

/// Round the two 38.5% margins equally to leave a centered 23% badge.
/// Even the smallest code keeps its finder, separator, timing and format modules.
fn logo_span(w: usize) -> Range<usize> {
    let margin = ((77 * w + 100) / 200).max(9);
    margin..w - margin
}

fn finder(x: usize, y: usize, w: usize) -> bool {
    (y < 7 && (x < 7 || x >= w - 7)) || (x < 7 && y >= w - 7)
}

fn data_mesh(cell: f32, n: usize, modules: &[bool], cut: Range<usize>) -> Mesh {
    let w = n - 2 * QUIET;
    // Batch the dark cells in one mesh. Reuse the same fractional outline so
    // adjacent cells meet even at a non-integral display scale.
    let unit = Rect::from_min_size(Pos2::ZERO, Vec2::splat(1.0)).expand(0.02);
    let outline = paint::rounded_rect_points(unit, Radii::all(0.28));
    let mut mesh = Mesh::default();
    mesh.reserve_vertices(w * w / 2 * outline.len());
    mesh.reserve_triangles(w * w / 2 * (outline.len() - 2));
    for y in 0..w {
        for x in 0..w {
            if !modules[(y + QUIET) * n + x + QUIET]
                || finder(x, y, w)
                || (cut.contains(&x) && cut.contains(&y))
            {
                continue;
            }
            let corner = Pos2::ZERO + vec2(x as f32, y as f32) * cell;
            let base = mesh.vertices.len() as u32;
            for p in &outline {
                mesh.colored_vertex(corner + p.to_vec2() * cell, INK);
            }
            for i in 1..outline.len() as u32 - 1 {
                mesh.add_triangle(base, base + i, base + i + 1);
            }
        }
    }
    mesh
}

#[derive(Clone)]
struct CachedMesh {
    matrix: Matrix,
    cell_bits: u32,
    cut: Range<usize>,
    mesh: Arc<Mesh>,
}

/// Keep one mesh per plate so renewals and resizes replace the previous geometry.
fn cached_data_mesh(
    ctx: &egui::Context,
    id: egui::Id,
    matrix: &Matrix,
    cell: f32,
    cut: Range<usize>,
) -> Arc<Mesh> {
    let slot = id.with("qr-data");
    if let Some(cached) = ctx.data(|d| d.get_temp::<CachedMesh>(slot))
        && cached.matrix.0 == matrix.0
        && cached.cell_bits == cell.to_bits()
        && cached.cut == cut
    {
        return cached.mesh;
    }
    let mesh = Arc::new(data_mesh(cell, matrix.1, &matrix.2, cut.clone()));
    let cached = CachedMesh {
        matrix: matrix.clone(),
        cell_bits: cell.to_bits(),
        cut,
        mesh: mesh.clone(),
    };
    ctx.data_mut(|d| d.insert_temp(slot, cached));
    mesh
}

/// Paint a branded QR in an already allocated plate. Keep the ID stable when
/// the invitation changes so the new payload replaces the previous one.
pub fn paint_qr(
    ui: &mut egui::Ui,
    rect: egui::Rect,
    payload: &str,
    id: egui::Id,
    guest_badge: Option<&str>,
) {
    if !rect.is_positive() || !ui.is_rect_visible(rect) {
        return;
    }
    let theme = Theme::get(ui.ctx());
    let s = theme.scheme;
    let (plate, stroke) = if theme.dark {
        (Color32::from_rgb(0xf7, 0xef, 0xf0), Stroke::NONE)
    } else {
        (
            Color32::from_rgb(0xff, 0xfb, 0xfb),
            Stroke::new(1.0, s.outline_variant),
        )
    };
    let painter = ui.painter();
    paint::container(painter, rect, Radii::all(18.0), plate, stroke);

    let mut area = rect;
    if let Some(label) = guest_badge.map(str::trim).filter(|text| !text.is_empty()) {
        area.max.y -= 22.0 + 4.0;
        if !area.is_positive() {
            return;
        }
        let fg = s.on_tertiary_container;
        let text = text_line(
            painter,
            label,
            TypeRole::LabelSmall.emphasized(),
            fg,
            rect.width() - 32.0,
        );
        let center = pos2(rect.center().x, rect.bottom() - 11.0);
        let pill = Rect::from_center_size(center, vec2(text.size().x + 20.0, 20.0));
        paint::container(
            painter,
            pill,
            Radii::all(10.0),
            s.tertiary_container,
            Stroke::NONE,
        );
        painter.galley(center - text.size() * 0.5, text, fg);
    }

    let matrix = cached_matrix(ui.ctx(), id, payload);
    let n = matrix.1;
    if n == 0 {
        return;
    }
    let w = n - 2 * QUIET;
    let cell = area.width().min(area.height()) / n as f32;
    let origin = area.center() - Vec2::splat(w as f32 * cell * 0.5);
    let cut = logo_span(w);
    let cached = cached_data_mesh(ui.ctx(), id, &matrix, cell, cut.clone());
    let mut data = (*cached).clone();
    data.translate(origin.to_vec2());
    painter.add(Shape::mesh(data));

    // Square finder corners give scanners an exact reference for the grid.
    for (x, y) in [(0, 0), (w - 7, 0), (0, w - 7)] {
        let corner = origin + vec2(x as f32, y as f32) * cell;
        let eye = Rect::from_min_size(corner, Vec2::splat(7.0 * cell));
        for (inset, color) in [(0.0, INK), (1.0, plate), (2.0, INK)] {
            let shape = egui::epaint::RectShape::filled(eye.shrink(inset * cell), 0.0, color);
            painter.add(shape.with_round_to_pixels(false));
        }
    }

    let cut_px = cut.len() as f32 * cell;
    let pad = Rect::from_center_size(area.center(), Vec2::splat(cut_px));
    let badge = egui::epaint::RectShape::filled(pad, cut_px * 0.24, plate);
    painter.add(badge.with_round_to_pixels(false));
    let logo_rect = pad.shrink(cut_px * 0.04);
    egui::Image::new(NIKGOB_MARK).paint_at(ui, logo_rect);
}

#[cfg(test)]
pub(crate) fn test_tickets(key: [u8; 32]) -> [String; 2] {
    use nikgob_core::mesh_ticket::{RawInviteTicket, RawJoinTicket};

    let invite = RawInviteTicket {
        holder: key,
        invite: [1; 8],
        secret: [2; 16],
        expires_ms: 4_102_444_800_000,
        addrs: vec![],
    };
    let join = RawJoinTicket {
        node_id: key,
        code: *b"012345",
        expires_ms: invite.expires_ms,
        addrs: vec![],
        name: Some("Kitchen".into()),
    };
    [invite.encode(), join.encode()]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn invite_and_join_pastes_are_canonical() {
        let [invite, join] = test_tickets([7; 32]);
        assert!(!is_join_ticket(""));
        for (ticket, is_join) in [(invite, false), (join, true)] {
            let upper = ticket.to_ascii_uppercase();
            let padded = format!("  {upper}\n");
            let wrapped = format!("{}\r\n  {}\t{}", &upper[..7], &upper[7..15], &upper[15..]);
            assert_eq!(is_join_ticket(&ticket), is_join);
            assert_eq!(is_join_ticket(&padded), is_join);
            assert_eq!(
                pair_url(&padded),
                format!("https://music.nikgob.com/pair#{ticket}")
            );
            assert_eq!(deep_link(&padded), format!("nikgob://pair?t={ticket}"));
            for input in [
                ticket.clone(),
                upper.clone(),
                format!(" < '{wrapped}' > "),
                format!("nikgobd pair {upper}"),
                format!("/usr/local/bin/nikgobd pair\n\"{wrapped}\""),
                format!("\"C:\\Program Files\\NikGob\\nikgobd.exe\" PAIR '{wrapped}'"),
                format!("Invitation received\n<{upper}>\nfrom the desktop"),
                pair_url(&ticket),
                deep_link(&ticket),
            ] {
                assert_eq!(
                    extract_ticket(&input).as_deref(),
                    Some(ticket.as_str()),
                    "{input}"
                );
            }
        }
    }

    #[test]
    fn supported_routes_and_parameters() {
        for ticket in test_tickets([7; 32]) {
            let upper = ticket.to_ascii_uppercase();
            for root in [
                "NikGob://PAIR",
                "https://MUSIC.nikgob.com/pair",
                "https://music-api.nikgob.com/pair",
                "http://music-api.nikgob.com/pair",
            ] {
                for separator in ["/", "#", "#t=", "?t=", "?ticket=", "?src=qr&T="] {
                    let input = format!("{root}{separator}{upper}");
                    assert_eq!(
                        extract_ticket(&input).as_deref(),
                        Some(ticket.as_str()),
                        "{input}"
                    );
                }
            }
            let encoded = format!("nikgob://pair?t=%4E{}&src=qr", &ticket[1..]);
            assert_eq!(extract_ticket(&encoded), Some(ticket));
        }
    }

    #[test]
    fn rejected_urls_never_fall_back_to_pasted_tokens() {
        let tickets = test_tickets([7; 32]);
        for url in [
            "https://foreign.example/pair",
            "https://music.nikgob.com.evil.example/pair",
            "https://music.nikgob.com@evil.example/pair",
            "https://music.nikgob.com:443@evil.example/pair",
            "https://user:pass@music.nikgob.com/pair",
            "https://music-api.nikgob.com/wrong/pair",
            "https://music.nikgob.com/pairing",
            "//foreign.example/pair",
            "ftp://music.nikgob.com/pair",
            "nikgob://pair.evil.example",
            "nikgob://tv-pair",
        ] {
            for ticket in &tickets {
                assert_eq!(extract_ticket(&format!("{url}#{ticket}")), None, "{url}");
                assert_eq!(extract_ticket(&format!("{url} {ticket}")), None, "{url}");
            }
        }
    }

    #[test]
    fn open_accepts_at_most_two_wrappers() {
        fn wrap(link: &str) -> String {
            let encoded = link
                .replace('%', "%25")
                .replace(':', "%3A")
                .replace('/', "%2F")
                .replace('#', "%23")
                .replace('?', "%3F")
                .replace('=', "%3D");
            format!("nikgob://open?url={encoded}")
        }
        for ticket in test_tickets([7; 32]) {
            let once = wrap(&pair_url(&ticket));
            let twice = wrap(&once);
            assert_eq!(extract_ticket(&once).as_deref(), Some(ticket.as_str()));
            assert_eq!(extract_ticket(&twice).as_deref(), Some(ticket.as_str()));
            assert_eq!(extract_ticket(&wrap(&twice)), None);
            let foreign = format!("https://other.example/pair#{ticket}");
            assert_eq!(extract_ticket(&wrap(&foreign)), None);
        }
    }

    #[test]
    fn rejects_invalid_tickets_and_malformed_escapes() {
        for bad in ["", "nkm1", "nkj1", "nikgob://open", "nikgob://pair?t=short"] {
            assert_eq!(extract_ticket(bad), None);
        }
        for (ticket, zero_key) in test_tickets([7; 32]).into_iter().zip(test_tickets([0; 32])) {
            for bad in [
                zero_key,
                ticket[..ticket.len() - 1].to_owned(),
                format!("{}abcdefghijklmn234567", &ticket[..4]),
                format!("prefix{ticket}"),
            ] {
                assert_eq!(extract_ticket(&bad), None);
                assert_eq!(extract_ticket(&pair_url(&bad)), None);
                assert_eq!(extract_ticket(&deep_link(&bad)), None);
            }
            for bad in ["0", "1", "8", "9", "_", "=", "а", "!", "?", "@"] {
                let mut malformed = ticket.clone();
                malformed.replace_range(10..11, bad);
                assert_eq!(extract_ticket(&malformed), None);
            }
            for bad in ["%", "%0", "%zz", "%ff", "%00"] {
                assert_eq!(
                    extract_ticket(&format!("nikgob://pair#{ticket}{bad}")),
                    None
                );
            }
        }
    }

    #[test]
    fn encoder_preserves_case_and_includes_exact_quiet_zone() {
        let payload = "https://music.nikgob.com/pair#MixedCase";
        let code =
            qrcode::QrCode::with_error_correction_level(payload.as_bytes(), qrcode::EcLevel::H)
                .unwrap();
        let (n, modules) = qr_modules(payload).unwrap();
        let quiet = (n - code.width()) / 2;
        assert!(quiet >= 4, "ISO quiet zone must be at least 4 modules: {quiet}");
        assert_eq!(n, code.width() + QUIET * 2);
        assert_eq!(modules.len(), n * n);
        for y in 0..n {
            for x in 0..n {
                let dark = (QUIET..n - QUIET).contains(&x)
                    && (QUIET..n - QUIET).contains(&y)
                    && code[(x - QUIET, y - QUIET)] == qrcode::Color::Dark;
                assert_eq!(modules[y * n + x], dark, "({x},{y})");
            }
        }
        assert!(qr_modules("").is_none());
        assert!(qr_modules(&"a".repeat(4096)).is_none());
    }

    #[test]
    fn cache_tracks_payload_per_widget_and_clears_stale_codes() {
        let ctx = egui::Context::default();
        let id = egui::Id::new("invite");
        let [ticket, _] = test_tickets([7; 32]);
        let first = cached_matrix(&ctx, id, &ticket);
        assert!(Arc::ptr_eq(&first, &cached_matrix(&ctx, id, &ticket)));
        let other = cached_matrix(&ctx, id.with("other"), &ticket);
        assert!(!Arc::ptr_eq(&first, &other));
        let changed = cached_matrix(&ctx, id, &ticket.to_ascii_uppercase());
        assert_ne!(first.2, changed.2);
        let empty = cached_matrix(&ctx, id, "");
        assert_eq!(empty.1, 0);
        assert!(empty.2.is_empty());
        assert!(Arc::ptr_eq(&empty, &cached_matrix(&ctx, id, "")));
    }

    #[test]
    fn logo_is_centered_and_clear_of_functional_modules_for_all_versions() {
        for w in (21..=177).step_by(4) {
            let span = logo_span(w);
            assert!(span.start >= 9 && span.end <= w - 9, "w={w}: {span:?}");
            assert_eq!(span.start, w - span.end);
            assert_eq!(span.len() % 2, w % 2);
            // Rounding both margins can change the width by at most one module.
            if w > 21 {
                assert!((span.len() as f32 - 0.23 * w as f32).abs() <= 1.0, "w={w}");
            }
            let area_ratio = (span.len() * span.len()) as f32 / (w * w) as f32;
            assert!(area_ratio < 0.075, "w={w}: area_ratio={area_ratio}");
            for y in span.clone() {
                for x in span.clone() {
                    let finder_or_sep = (y < 8 && (x < 8 || x >= w - 8)) || (x < 8 && y >= w - 8);
                    let timing = x == 6 || y == 6;
                    let format_info = (y == 8 && (x <= 8 || x >= w - 8))
                        || (x == 8 && (y <= 8 || y >= w - 8));
                    assert!(
                        !finder(x, y, w) && !finder_or_sep && !timing && !format_info,
                        "w={w}: ({x},{y}) overlaps functional module"
                    );
                }
            }
        }
    }

    #[test]
    fn data_mesh_skips_all_three_eyes_and_the_entire_logo() {
        let w = 29;
        let n = w + QUIET * 2;
        let cut = logo_span(w);
        let mut modules = vec![false; n * n];
        for y in 0..w {
            for x in 0..w {
                let eye = (x < 7 && y < 7) || (x >= w - 7 && y < 7) || (x < 7 && y >= w - 7);
                modules[(y + QUIET) * n + x + QUIET] =
                    eye || (cut.contains(&x) && cut.contains(&y));
            }
        }
        let mesh = data_mesh(3.0, n, &modules, cut.clone());
        assert!(mesh.vertices.is_empty());
        modules[(w - 1 + QUIET) * n + w - 1 + QUIET] = true;
        let mesh = data_mesh(3.0, n, &modules, cut);
        assert!(!mesh.indices.is_empty());
        assert!(mesh.is_valid());
    }

    #[test]
    fn geometry_is_reused_across_moves_but_tracks_size_cutout_and_payload() {
        let ctx = egui::Context::default();
        let id = egui::Id::new("plate");
        let [invite, join] = test_tickets([7; 32]);
        let matrix = cached_matrix(&ctx, id, &invite);
        let cut = logo_span(matrix.1 - 2 * QUIET);
        let get = |matrix, cell, cut| cached_data_mesh(&ctx, id, matrix, cell, cut);
        let first = get(&matrix, 2.0, cut.clone());
        let mut moved = (*first).clone();
        moved.translate(vec2(32.0, 18.0));
        let again = get(&matrix, 2.0, cut.clone());
        assert!(Arc::ptr_eq(&first, &again));
        assert_ne!(again.vertices[0].pos, moved.vertices[0].pos);
        let scaled = get(&matrix, 2.5, cut.clone());
        assert!(!Arc::ptr_eq(&first, &scaled));
        let smaller = cut.start + 1..cut.end - 1;
        let changed = get(&matrix, 2.5, smaller.clone());
        assert!(!Arc::ptr_eq(&scaled, &changed));
        let next = cached_matrix(&ctx, id, &join);
        assert!(!Arc::ptr_eq(&changed, &get(&next, 2.5, smaller)));
        cached_matrix(&ctx, id, "");
        assert!(ctx.data(|d| d.get_temp::<CachedMesh>(id.with("qr-data"))).is_none());
    }
}
