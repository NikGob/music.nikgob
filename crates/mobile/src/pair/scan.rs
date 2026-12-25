//! Camera QR scanning offered by the platform shell.
//!
//! The Android shell (`nikgob-android`) marks the scanner as available on
//! every frame and drains the request after the UI pass, launching its native
//! camera activity. Other hosts never set the flag, so the button stays hidden
//! and nothing here depends on Android. A scanned code returns through the
//! regular `Command::OpenUrl` path, which opens the matching pairing sheet.
//!
//! Keep both keys in sync with `crates/android/src/qr_scan.rs`.

use egui::{Context, Id, Ui};
use nikgob_core::i18n::{Locale, mesh_in};
use nikgob_md3e::components::{Button, Size, Style};

/// `bool` set to `true` by a host that can scan QR codes with the camera.
pub(crate) const AVAILABLE_KEY: &str = "nikgob-qr-scanner-available";
/// `Locale` of the UI that asked the host to open its scanner.
pub(crate) const REQUEST_KEY: &str = "nikgob-qr-scanner-request";

pub(crate) fn available(ctx: &Context) -> bool {
    ctx.data(|d| d.get_temp::<bool>(Id::new(AVAILABLE_KEY)))
        .unwrap_or(false)
}

pub(crate) fn request(ctx: &Context, loc: Locale) {
    ctx.data_mut(|d| d.insert_temp(Id::new(REQUEST_KEY), loc));
    ctx.request_repaint();
}

/// Full-width scan action, shown only when the host has a scanner.
pub(super) fn button(ui: &mut Ui, loc: Locale, enabled: bool, id_salt: &str) {
    if !available(ui.ctx()) {
        return;
    }
    let button = Button::new(mesh_in(loc).qr_scan_button)
        .size(Size::M)
        .min_width(ui.available_width())
        .style(Style::Tonal)
        .enabled(enabled)
        .id_salt(id_salt);
    if ui.add(button).clicked() && enabled {
        request(ui.ctx(), loc);
    }
}
