//! The play queue: reorder by dragging a row, remove with the x, jump with a double-click.

use egui::{Align2, FontId, Rect, Sense, Ui, pos2, vec2};

use crate::app::Act;
use crate::app::App;
use crate::model::fmt_duration;

use super::theme::Palette;
use super::widgets::{self, ROW_H};

pub fn draw(app: &mut App, ui: &mut Ui) {
    let pal = Palette::of(ui);
    let n = app.queue.len();
    let sub = if n == 0 {
        String::new()
    } else {
        format!("{n} tracks - {}", fmt_duration(app.queue.total_duration()))
    };
    widgets::header(app, ui, "Queue", &sub, false);
    if n == 0 {
        widgets::empty_state(
            ui,
            "The queue is empty",
            "Play an album or add tracks from any track menu.",
        );
        return;
    }
    ui.horizontal(|ui| {
        if ui.button("Clear queue").clicked() {
            app.acts.push(Act::ClearQueue);
        }
        ui.label(
            egui::RichText::new("Drag a row to reorder. Double-click to play it.")
                .size(12.0)
                .color(pal.weak),
        );
    });
    ui.add_space(8.0);
    let current = app.queue.current_index();
    let playing = app.is_playing();
    egui::ScrollArea::vertical()
        .id_salt("queue")
        .auto_shrink([false, false])
        .show_rows(ui, ROW_H, n, |ui, range| {
            for i in range {
                let t = &app.queue.tracks()[i];
                let (rect, resp) = ui.allocate_exact_size(
                    vec2(ui.available_width(), ROW_H),
                    Sense::click_and_drag(),
                );
                super::widgets::name(&resp, &t.title);
                let is_current = current == Some(i);
                if is_current {
                    ui.painter()
                        .rect_filled(rect, 6.0, pal.accent.gamma_multiply(0.12));
                } else if resp.hovered() {
                    ui.painter()
                        .rect_filled(rect, 6.0, pal.hover.gamma_multiply(0.7));
                }
                let mid = rect.center().y;
                if is_current && playing {
                    super::icons::speaker(
                        ui.painter(),
                        Rect::from_center_size(pos2(rect.left() + 22.0, mid), vec2(22.0, 22.0)),
                        pal.accent,
                        0.4,
                    );
                } else {
                    ui.painter().text(
                        pos2(rect.left() + 32.0, mid),
                        Align2::RIGHT_CENTER,
                        (i + 1).to_string(),
                        FontId::proportional(13.0),
                        pal.weak,
                    );
                }
                let title_w = (rect.width() - 44.0 - 70.0 - 44.0).max(60.0);
                let clip = ui.painter().with_clip_rect(Rect::from_min_size(
                    pos2(rect.left() + 44.0, rect.top()),
                    vec2(title_w, ROW_H),
                ));
                clip.text(
                    pos2(rect.left() + 44.0, mid - 8.0),
                    Align2::LEFT_CENTER,
                    &t.title,
                    FontId::proportional(14.0),
                    if is_current { pal.accent } else { pal.text },
                );
                clip.text(
                    pos2(rect.left() + 44.0, mid + 9.0),
                    Align2::LEFT_CENTER,
                    t.display_artist(),
                    FontId::proportional(12.0),
                    pal.weak,
                );
                ui.painter().text(
                    pos2(rect.right() - 54.0, mid),
                    Align2::RIGHT_CENTER,
                    fmt_duration(t.duration),
                    FontId::proportional(13.0),
                    pal.weak,
                );
                let x_rect =
                    Rect::from_center_size(pos2(rect.right() - 20.0, mid), vec2(26.0, 26.0));
                let x = ui.interact(x_rect, ui.scope_id().with(("queue-x", i)), Sense::click());
                if resp.hovered() || x.hovered() {
                    super::icons::cross(
                        ui.painter(),
                        x_rect,
                        if x.hovered() { pal.text } else { pal.weak },
                    );
                }
                if x.clicked() {
                    app.acts.push(Act::RemoveQueue(i));
                }
                resp.dnd_set_drag_payload(i);
                if let Some(from) = resp.dnd_release_payload::<usize>() {
                    app.acts.push(Act::MoveQueue(*from, i));
                }
                if resp.dnd_hover_payload::<usize>().is_some() {
                    ui.painter().hline(
                        rect.x_range(),
                        rect.top(),
                        egui::Stroke::new(2.0, pal.accent),
                    );
                }
                if resp.double_clicked() && !x.hovered() {
                    app.acts.push(Act::JumpQueue(i));
                }
            }
        });
}
