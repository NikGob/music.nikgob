use super::initials;

/// The grid takes the same room whether its rows are laid out or not.
#[test]
fn grid_rows_out_of_sight_keep_their_room() {
    let height_with = |screen_h: f32| {
        let ctx = egui::Context::default();
        let mut h = 0.0;
        for i in 0..3 {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(1000.0, screen_h))),
                time: Some(f64::from(i) * 0.05),
                ..Default::default()
            };
            let mut out = ctx.run_ui(input, |ui| {
                let items: Vec<u32> = (0..203).collect();
                let top = ui.cursor().top();
                let mut drawn = 0;
                super::grid(ui, &items, 160.0, |_, w| w + 56.0, |ui, _, w| {
                    drawn += 1;
                    ui.allocate_exact_size(egui::vec2(w, w + 56.0), egui::Sense::hover());
                    None
                });
                h = ui.cursor().top() - top;
                let _ = drawn;
            });
            out.textures_delta.clear();
        }
        h
    };
    assert_eq!(height_with(400.0), height_with(100_000.0));
}

#[test]
fn initials_skip_particles() {
    assert_eq!(initials("Boards of Canada"), "BC");
    assert_eq!(initials("Кино"), "К");
    assert_eq!(initials("Molchat Doma"), "MD");
    assert_eq!(initials("the xx"), "TX");
    assert_eq!(initials("Nick Cave & the Bad Seeds"), "NS");
    assert_eq!(initials(""), "");
}

/// Overflowing horizontal card rows near the bottom fold of a page can report a
/// tiny viewport height on their first layout frame (or in compact strips) and
/// must never panic when clamping scroll-button geometry.
#[test]
fn card_row_handles_short_viewport_heights_without_panicking() {
    for avail_h in [0.0_f32, 12.0, 24.0, 42.0, 46.0, 220.0] {
        let ctx = egui::Context::default();
        let screen = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(800.0, 600.0));
        for frame in 0..2 {
            let input = egui::RawInput {
                screen_rect: Some(screen),
                time: Some(f64::from(frame) * 0.05),
                ..Default::default()
            };
            let mut out = ctx.run_ui(input, |ui| {
                egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
                    ui.add_space((600.0 - avail_h).max(0.0));
                    super::card_row(ui, "short-row", |ui| {
                        for _ in 0..8 {
                            ui.allocate_exact_size(egui::vec2(180.0, 210.0), egui::Sense::hover());
                        }
                    });
                });
            });
            out.textures_delta.clear();
        }
    }
}
