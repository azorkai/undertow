//! The player bar: track, transport, seek and output status. Always visible.

use egui::{Align, Layout, Rect, RichText, Sense, Ui, pos2, vec2};

use crate::app::{Act, App, View};
use crate::audio::engine::PlayState;
use crate::audio::output::Path;
use crate::model::{ItemKind, fmt_duration};
use crate::queue::Repeat;

use super::icons;
use super::theme::Palette;
use super::widgets::{self, Glyph};

/// Seek / progress bar. Returns the new position (seconds) when the user picked one.
pub fn seek_bar(ui: &mut Ui, pos: f64, duration: f64, enabled: bool, id: &str) -> Option<f64> {
    let pal = Palette::of(ui);
    let (rect, resp) = ui.allocate_exact_size(
        vec2(ui.available_width(), 18.0),
        if enabled {
            Sense::click_and_drag()
        } else {
            Sense::hover()
        },
    );
    let drag_id = egui::Id::unique(("seek-drag", id));
    let dragging: Option<f32> = ui.data(|d| d.get_temp(drag_id));
    let mut picked = None;
    if enabled && duration > 0.0 {
        if let Some(p) = resp.interact_pointer_pos()
            && (resp.dragged() || resp.drag_started())
        {
            let f = widgets::fraction_x(rect, p);
            ui.data_mut(|d| d.insert_temp(drag_id, f));
        }
        if resp.drag_stopped() {
            if let Some(f) = dragging {
                picked = Some(f as f64 * duration);
            }
            ui.data_mut(|d| d.remove::<f32>(drag_id));
        } else if resp.clicked()
            && let Some(p) = resp.interact_pointer_pos()
        {
            picked = Some(widgets::fraction_x(rect, p) as f64 * duration);
        }
    }
    let frac = match dragging {
        Some(f) if resp.dragged() => f,
        _ if duration > 0.0 => (pos / duration).clamp(0.0, 1.0) as f32,
        _ => 0.0,
    };
    let track = Rect::from_center_size(rect.center(), vec2(rect.width(), 4.0));
    ui.painter().rect_filled(track, 2.0, pal.line);
    let filled = Rect::from_min_max(
        track.min,
        pos2(track.left() + track.width() * frac, track.max.y),
    );
    ui.painter()
        .rect_filled(filled, 2.0, if enabled { pal.accent } else { pal.weak });
    if enabled && (resp.hovered() || resp.dragged()) {
        ui.painter()
            .circle_filled(pos2(filled.right(), rect.center().y), 6.0, pal.text);
    }
    picked
}

fn path_label(p: Path) -> &'static str {
    match p {
        Path::Null => "Test output",
        Path::Exclusive => "Exclusive",
        Path::SharedNative => "Shared",
        Path::SharedResampled => "Shared, resampled",
    }
}

/// The two honest status chips: what the file is, and how it reaches the device.
pub fn status_chips(app: &App, ui: &mut Ui, pal: &Palette) {
    let Some(info) = app.snap.info.as_ref().or(app.now.info.as_ref()) else {
        return;
    };
    ui.label(RichText::new(info.label()).size(12.0).color(pal.weak));
    if let Some(out) = app.snap.output.as_ref().or(app.now.output.as_ref()) {
        let bp = app.snap.bit_perfect;
        let (text, color) = if bp {
            ("Bit-perfect".to_string(), pal.accent)
        } else {
            (path_label(out.path).to_string(), pal.weak)
        };
        let resp = ui.label(RichText::new(text).size(12.0).strong().color(color));
        resp.on_hover_text(format!("{}\nDevice: {}", out.label(), out.device_name));
    }
}

pub fn draw(app: &mut App, ui: &mut Ui) {
    let pal = Palette::of(ui);
    let backend = app.backend.clone();
    let track = app.now.track.clone();
    let playing = app.is_playing();
    let w = ui.available_width();
    ui.horizontal_centered(|ui| {
        // Left: cover and names.
        ui.allocate_ui_with_layout(
            vec2((w * 0.28).max(180.0), 64.0),
            Layout::left_to_right(Align::Center),
            |ui| {
                let cover = widgets::cover(
                    ui,
                    &mut app.images,
                    backend.as_deref(),
                    track.as_ref().and_then(|t| t.cover.as_deref()),
                    60.0,
                );
                if cover.clicked() && track.is_some() {
                    app.acts.push(Act::Go(View::Playing));
                }
                ui.vertical(|ui| match &track {
                    Some(t) => {
                        ui.add(
                            egui::Label::new(RichText::new(&t.title).size(14.5).strong())
                                .truncate(),
                        );
                        ui.add(
                            egui::Label::new(
                                RichText::new(t.display_artist()).size(12.5).color(pal.weak),
                            )
                            .truncate(),
                        );
                        ui.horizontal(|ui| status_chips(app, ui, &pal));
                    }
                    None => {
                        ui.add_space(14.0);
                        ui.label(RichText::new("Nothing playing").color(pal.weak));
                    }
                });
                if let Some(t) = &track
                    && widgets::heart_button(ui, t.starred, 22.0).clicked()
                {
                    app.acts
                        .push(Act::Favorite(ItemKind::Track, t.id.clone(), !t.starred));
                }
            },
        );

        // Centre: transport and seek bar.
        let centre_w = (ui.available_width() - (w * 0.26).max(200.0)).max(240.0);
        ui.allocate_ui_with_layout(
            vec2(centre_w, 64.0),
            Layout::top_down(Align::Center),
            |ui| {
                ui.horizontal(|ui| {
                    let btn = 54.0;
                    let total = 36.0 * 2.0 + btn + 3.0 * ui.spacing().item_spacing.x;
                    ui.add_space(((ui.available_width() - total) / 2.0).max(0.0));
                    if widgets::icon_button(ui, Glyph::Previous, 36.0, false, "Previous").clicked()
                    {
                        app.acts.push(Act::Previous);
                    }
                    let g = if playing { Glyph::Pause } else { Glyph::Play };
                    if widgets::icon_button(
                        ui,
                        g,
                        btn - 14.0,
                        true,
                        if playing {
                            "Pause (Space)"
                        } else {
                            "Play (Space)"
                        },
                    )
                    .clicked()
                    {
                        app.acts.push(Act::TogglePause);
                    }
                    if widgets::icon_button(ui, Glyph::Next, 36.0, false, "Next").clicked() {
                        app.acts.push(Act::Next);
                    }
                });
                ui.horizontal(|ui| {
                    let (pos, dur) = (
                        app.snap.position,
                        app.snap
                            .duration
                            .max(track.as_ref().map_or(0.0, |t| t.duration)),
                    );
                    ui.label(RichText::new(fmt_duration(pos)).size(11.5).color(pal.weak));
                    let time_w = 44.0;
                    let bar_w =
                        (ui.available_width() - time_w - ui.spacing().item_spacing.x).max(40.0);
                    let seekable = app.snap.seekable && app.snap.state != PlayState::Stopped;
                    ui.allocate_ui(vec2(bar_w, 18.0), |ui| {
                        if let Some(p) = seek_bar(ui, pos, dur, seekable, "bar") {
                            app.acts.push(Act::SeekTo(p));
                        }
                    });
                    ui.label(RichText::new(fmt_duration(dur)).size(11.5).color(pal.weak));
                });
            },
        );

        // Right: modes and volume.
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if widgets::pill(ui, "Queue", app.view == View::Queue).clicked() {
                app.acts.push(Act::Go(View::Queue));
            }
            let repeat = app.queue.repeat();
            let label = match repeat {
                Repeat::Off => "Repeat",
                Repeat::All => "Repeat all",
                Repeat::One => "Repeat one",
            };
            if widgets::pill(ui, label, repeat != Repeat::Off).clicked() {
                app.acts.push(Act::CycleRepeat);
            }
            if widgets::pill(ui, "Shuffle", app.queue.shuffle()).clicked() {
                app.acts.push(Act::ToggleShuffle);
            }
            ui.add_space(6.0);
            volume(app, ui, &pal);
        });
    });
}

fn volume(app: &mut App, ui: &mut Ui, pal: &Palette) {
    let mut v = app.cfg.settings.volume;
    let (rect, resp) = ui.allocate_exact_size(vec2(84.0, 22.0), Sense::click_and_drag());
    if let Some(p) = resp.interact_pointer_pos()
        && (resp.dragged() || resp.clicked())
    {
        v = widgets::fraction_x(rect, p);
        if v < 0.02 {
            v = 0.0;
        }
        app.acts.push(Act::SetVolume(v));
    }
    let track = Rect::from_center_size(rect.center(), vec2(rect.width(), 4.0));
    ui.painter().rect_filled(track, 2.0, pal.line);
    ui.painter().rect_filled(
        Rect::from_min_max(
            track.min,
            pos2(track.left() + track.width() * v, track.max.y),
        ),
        2.0,
        pal.weak,
    );
    resp.on_hover_text(format!("Volume {}%", (v * 100.0).round()));
    let (icon_rect, _) = ui.allocate_exact_size(vec2(24.0, 22.0), Sense::hover());
    icons::speaker(ui.painter(), icon_rect, pal.weak, v);
}
