//! Built-in camera QR scanner: which codes it accepts and the strings it shows.
//!
//! `QrScannerActivity.kt` decodes frames with ZXing and asks
//! `NativeBridge.acceptScannedQr` whether a payload is ours. Only Mesh
//! invitations / Join-Me tickets and Quick Connect TV codes are accepted; they
//! are normalised to the offline deep links the runtime already opens through
//! `Command::OpenUrl`. Everything else is ignored, so a random QR code in view
//! can never trigger navigation.
//!
//! The pair sheet (`crates/mobile/src/pair/scan.rs`) talks to the Android shell
//! through two egui temp-data keys; keep them in sync with that file.

use nikgob_core::i18n::{Locale, common_in, mesh_in};
use nikgob_core::mesh_ticket::{extract_ticket, pair_deep_link};

/// `bool`: the host can open the camera scanner.
pub const AVAILABLE_KEY: &str = "nikgob-qr-scanner-available";
/// `Locale`: the pair sheet asked the host to open the scanner.
pub const REQUEST_KEY: &str = "nikgob-qr-scanner-request";

const TV_SCHEME: &str = "nikgob://tv-pair";
const SITE_HOST: &str = "music.nikgob.com";
/// QR payloads beyond this length are never ours (a Join-Me URL is ~200 chars).
const MAX_PAYLOAD: usize = 2048;

/// Returns the link to open for a scanned payload, or `None` when the code is
/// not a valid music.nikgob pairing code.
pub fn accept(raw: &str) -> Option<String> {
    let text = raw.trim();
    if text.is_empty() || text.len() > MAX_PAYLOAD {
        return None;
    }
    if let Some(ticket) = extract_ticket(text) {
        return Some(pair_deep_link(&ticket));
    }
    tv_code(text).map(|code| format!("{TV_SCHEME}?code={code}"))
}

/// Six-digit code from `nikgob://tv-pair?code=…` or
/// `https://music.nikgob.com/tv?code=…` (spaces and dashes allowed).
fn tv_code(text: &str) -> Option<String> {
    let rest = if let Some(rest) = strip_prefix_ci(text, TV_SCHEME) {
        rest
    } else {
        let after_scheme = strip_prefix_ci(text, "https://")?;
        let (authority, path) = after_scheme.split_at(after_scheme.find(['/', '?', '#'])?);
        if !authority.eq_ignore_ascii_case(SITE_HOST) {
            return None;
        }
        strip_prefix_ci(path, "/tv")?
    };
    let rest = rest.strip_prefix('/').unwrap_or(rest);
    let query = rest.strip_prefix('?')?;
    let query = query.split('#').next().unwrap_or("");
    let value = query
        .split('&')
        .find_map(|pair| pair.strip_prefix("code="))?;
    let digits: String = value
        .replace("%20", "")
        .chars()
        .filter(|c| !matches!(c, ' ' | '-' | '+' | '\u{a0}'))
        .collect();
    (digits.len() == 6 && digits.bytes().all(|b| b.is_ascii_digit())).then_some(digits)
}

fn strip_prefix_ci<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    let head = s.get(..prefix.len())?;
    head.eq_ignore_ascii_case(prefix).then_some(&s[prefix.len()..])
}

/// Localised scanner labels, one per line, in the order
/// `QrScannerActivity` reads them.
pub fn scanner_strings(loc: Locale) -> String {
    let m = mesh_in(loc);
    [
        m.qr_scan_aim,
        m.qr_scan_not_nikgob,
        m.qr_scan_no_permission,
        m.qr_scan_allow,
        m.qr_scan_open_settings,
        m.qr_scan_no_camera,
        m.qr_scan_torch_on,
        m.qr_scan_torch_off,
        common_in(loc).close,
        common_in(loc).retry,
    ]
    .join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use nikgob_core::mesh_ticket::pair_url;

    const JOIN: &str = "nkj1ahlvvgabqkyqvn6vjp7nhslea45a5yls6pnkmizfv4bbu2hxa5irumbrgiztiniaaab3wlgd3aaacbgavaasvodublijvumd2gc5bporr4";

    #[test]
    fn pairing_codes_open_as_offline_deep_links() {
        let link = format!("nikgob://pair?t={JOIN}");
        for raw in [
            JOIN.to_owned(),
            pair_url(JOIN),
            format!("  {}  ", pair_url(JOIN)),
            format!("https://music.nikgob.com/pair#t={JOIN}"),
            link.clone(),
            JOIN.to_ascii_uppercase(),
        ] {
            assert_eq!(accept(&raw).as_deref(), Some(link.as_str()), "{raw}");
        }
    }

    #[test]
    fn tv_codes_are_normalised() {
        for raw in [
            "https://music.nikgob.com/tv?code=482917",
            "https://music.nikgob.com/tv/?code=482917",
            "HTTPS://MUSIC.NIKGOB.COM/tv?code=482-917",
            "https://music.nikgob.com/tv?x=1&code=482%20917",
            "nikgob://tv-pair?code=482917",
            "nikgob://tv-pair/?code=482+917#frag",
        ] {
            assert_eq!(accept(raw).as_deref(), Some("nikgob://tv-pair?code=482917"), "{raw}");
        }
    }

    #[test]
    fn foreign_and_broken_codes_are_ignored() {
        for raw in [
            "",
            "hello",
            "https://example.com/",
            "https://evil.example/tv?code=482917",
            "https://music.nikgob.com@evil.example/tv?code=482917",
            "https://music.nikgob.com.evil.example/tv?code=482917",
            "https://music.nikgob.com/tvx?code=482917",
            "https://music.nikgob.com/tv?code=48291",
            "https://music.nikgob.com/tv?code=4829177",
            "https://music.nikgob.com/tv?code=abcdef",
            "http://music.nikgob.com/tv?code=482917",
            "nikgob://tv-pair",
            "nikgob://open?url=https%3A%2F%2Fexample.com",
            "https://music.nikgob.com/pair#nkm1invalid",
            "WIFI:S:home;T:WPA;P:secret;;",
        ] {
            assert_eq!(accept(raw), None, "{raw}");
        }
        assert_eq!(accept(&format!("{}{}", pair_url(JOIN), "a".repeat(MAX_PAYLOAD))), None);
    }

    #[test]
    fn scanner_strings_follow_the_app_language() {
        for loc in [Locale::Ru, Locale::En] {
            let text = scanner_strings(loc);
            let lines: Vec<&str> = text.split('\n').map(str::trim).collect();
            assert_eq!(lines.len(), 10);
            assert!(lines.iter().all(|l| !l.is_empty()));
            assert_eq!(lines[0], mesh_in(loc).qr_scan_aim);
            assert_eq!(lines[8], common_in(loc).close);
            assert_eq!(lines[9], common_in(loc).retry);
        }
    }
}
