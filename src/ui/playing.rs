//! Now playing: large cover, signal path details and lyrics (synchronised when the server has them).

use egui::{Align, Layout, RichText, Sense, Ui};

use crate::app::{Act, App, View};
use crate::audio::engine::PlayState;
use crate::load::Load;
use crate::model::{ItemKind, fmt_duration};

use super::theme::Palette;
use super::widgets::{self, Glyph};

fn row(ui: &mut Ui, pal: &Palette, name: &str, value: &str) {
    ui.horizontal(|ui| {
        ui.label(RichText::new(name).size(12.5).color(pal.weak));
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            ui.label(RichText::new(value).size(12.5));
        });
    });
}

pub fn draw(app: &mut App, ui: &mut Ui) {
    let pal = Palette::of(ui);
    let Some(track) = app.now.track.clone() else {
        widgets::header(app, ui, "Now playing", "", true);
        widgets::empty_state(ui, "Nothing is playing", "Pick an album and press Play.");
        return;
    };
    let backend = app.backend.clone();
    ui.horizontal_top(|ui| {
        if !app.history.is_empty()
            && widgets::icon_button(ui, Glyph::Back, 30.0, false, "Back").clicked()
        {
            app.acts.push(Act::Back);
        }
        // The cover takes the height that is left after the title, seek bar and buttons.
        let side = (ui.available_width() * 0.40)
            .clamp(220.0, 460.0)
            .min((ui.available_height() - 215.0).max(200.0));
        ui.vertical(|ui| {
            ui.set_width(side);
            egui::ScrollArea::vertical()
                .id_salt("playing-left")
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    widgets::cover(
                        ui,
                        &mut app.images,
                        backend.as_deref(),
                        track.cover.as_deref(),
                        side,
                    );
                    ui.add_space(12.0);
                    ui.add(
                        egui::Label::new(RichText::new(&track.title).size(22.0).strong())
                            .truncate(),
                    );
                    let artist = RichText::new(track.display_artist())
                        .size(15.0)
                        .color(pal.accent);
                    if ui
                        .add(egui::Label::new(artist).sense(Sense::click()).truncate())
                        .clicked()
                        && let Some(id) = &track.artist_id
                    {
                        app.acts.push(Act::Go(View::Artist(id.clone())));
                    }
                    let album = RichText::new(&track.album).size(13.5).color(pal.weak);
                    if ui
                        .add(egui::Label::new(album).sense(Sense::click()).truncate())
                        .clicked()
                        && let Some(id) = &track.album_id
                    {
                        app.acts.push(Act::Go(View::Album(id.clone())));
                    }
                    ui.add_space(6.0);
                    let (pos, dur) = (app.snap.position, app.snap.duration.max(track.duration));
                    let seekable = app.snap.seekable && app.snap.state != PlayState::Stopped;
                    if let Some(p) = super::bar::seek_bar(ui, pos, dur, seekable, "playing") {
                        app.acts.push(Act::SeekTo(p));
                    }
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(fmt_duration(pos)).size(11.5).color(pal.weak));
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            ui.label(RichText::new(fmt_duration(dur)).size(11.5).color(pal.weak));
                        });
                    });
                    ui.add_space(2.0);
                    ui.horizontal(|ui| {
                        let playing = app.is_playing();
                        let total = 34.0 * 2.0 + 44.0 + 24.0 + 3.0 * ui.spacing().item_spacing.x;
                        ui.add_space(((ui.available_width() - total) / 2.0).max(0.0));
                        if widgets::icon_button(ui, Glyph::Previous, 34.0, false, "Previous")
                            .clicked()
                        {
                            app.acts.push(Act::Previous);
                        }
                        let g = if playing { Glyph::Pause } else { Glyph::Play };
                        if widgets::icon_button(ui, g, 44.0, true, "Play / pause").clicked() {
                            app.acts.push(Act::TogglePause);
                        }
                        if widgets::icon_button(ui, Glyph::Next, 34.0, false, "Next").clicked() {
                            app.acts.push(Act::Next);
                        }
                        if widgets::heart_button(ui, track.starred, 24.0).clicked() {
                            app.acts.push(Act::Favorite(
                                ItemKind::Track,
                                track.id.clone(),
                                !track.starred,
                            ));
                        }
                    });
                });
        });
        ui.add_space(24.0);
        ui.vertical(|ui| {
            ui.add_space(2.0);
            super::bar::status_chips(app, ui, 14.0);
            ui.add_space(10.0);
            signal_path(app, ui, &pal);
            ui.add_space(14.0);
            lyrics(app, ui, &pal);
        });
    });
}

fn signal_path(app: &App, ui: &mut Ui, pal: &Palette) {
    egui::Frame::new()
        .fill(pal.raised)
        .corner_radius(10.0)
        .inner_margin(egui::Margin::symmetric(14, 10))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(RichText::new("SIGNAL PATH").size(10.5).color(pal.weak));
            ui.add_space(2.0);
            let info = app.snap.info.as_ref().or(app.now.info.as_ref());
            let out = app.snap.output.as_ref().or(app.now.output.as_ref());
            match (info, out) {
                (Some(i), Some(o)) => {
                    row(ui, pal, "Source", &i.label());
                    row(ui, pal, "Output", &o.label());
                    row(ui, pal, "Device", &o.device_name);
                    let gain = match app.snap.gain_db.or(app.now.gain_db) {
                        Some(g) => format!("{g:+.1} dB (ReplayGain)"),
                        None => "none".into(),
                    };
                    row(ui, pal, "Gain", &gain);
                    let verdict = if app.snap.bit_perfect {
                        "Bit-perfect: samples reach the device unchanged"
                    } else if o.path == crate::audio::output::Path::SharedResampled {
                        "Resampled to the device rate"
                    } else {
                        "Not bit-perfect: gain, volume or the system mixer is in the path"
                    };
                    ui.add_space(2.0);
                    ui.label(
                        RichText::new(verdict)
                            .size(12.0)
                            .color(if app.snap.bit_perfect {
                                pal.accent
                            } else {
                                pal.weak
                            }),
                    );
                }
                _ => {
                    ui.label(RichText::new("Starting").color(pal.weak));
                }
            }
        });
}

fn lyrics(app: &mut App, ui: &mut Ui, pal: &Palette) {
    ui.label(RichText::new("LYRICS").size(10.5).color(pal.weak));
    ui.add_space(6.0);
    match &app.now.lyrics {
        Load::Ready(Some(l)) if !l.lines.is_empty() => {
            let cur = l.current_line(app.snap.position);
            let mut seek: Option<f64> = None;
            egui::ScrollArea::vertical()
                .id_salt("lyrics")
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    for (i, line) in l.lines.iter().enumerate() {
                        let active = cur == Some(i);
                        let text = if line.text.is_empty() {
                            " "
                        } else {
                            line.text.as_str()
                        };
                        let rt = RichText::new(text)
                            .size(if active { 22.0 } else { 18.0 })
                            .color(if active {
                                pal.text
                            } else if l.synced {
                                pal.weak
                            } else {
                                pal.text
                            });
                        let resp = ui.add(egui::Label::new(rt).sense(if l.synced {
                            Sense::click()
                        } else {
                            Sense::hover()
                        }));
                        if active {
                            resp.scroll_to_me(Some(Align::Center));
                        }
                        if resp.clicked() {
                            seek = line.start;
                        }
                        ui.add_space(4.0);
                    }
                });
            if let Some(s) = seek {
                app.acts.push(Act::SeekTo(s));
            }
        }
        Load::Ready(_) => {
            ui.add_space(20.0);
            ui.label(RichText::new("No lyrics for this track").color(pal.weak));
        }
        Load::Failed(_) => {
            ui.label(RichText::new("Lyrics are not available from this server").color(pal.weak));
        }
        _ => {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label("Looking for lyrics");
            });
        }
    }
}
