//! Settings: servers, audio output, playback, appearance.

use egui::{Align, Layout, RichText, Ui};

use crate::app::{Act, App};
use crate::model::Transcode;
use crate::replaygain::GainMode;
use crate::store::Theme;

use super::theme::Palette;
use super::widgets;

fn card(ui: &mut Ui, pal: &Palette, title: &str, add: impl FnOnce(&mut Ui)) {
    ui.label(
        RichText::new(title.to_uppercase())
            .size(10.5)
            .color(pal.weak),
    );
    ui.add_space(2.0);
    egui::Frame::new()
        .fill(pal.panel)
        .stroke(egui::Stroke::new(1.0, pal.line))
        .corner_radius(10.0)
        .inner_margin(egui::Margin::symmetric(16, 12))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            add(ui);
        });
    ui.add_space(16.0);
}

fn labelled(ui: &mut Ui, pal: &Palette, label: &str, hint: &str, add: impl FnOnce(&mut Ui)) {
    ui.horizontal(|ui| {
        ui.vertical(|ui| {
            ui.label(label);
            if !hint.is_empty() {
                ui.label(RichText::new(hint).size(11.5).color(pal.weak));
            }
        });
        ui.with_layout(Layout::right_to_left(Align::Center), add);
    });
    ui.add_space(4.0);
}

pub fn draw(app: &mut App, ui: &mut Ui) {
    let pal = Palette::of(ui);
    widgets::header(app, ui, "Settings", "", false);
    let before = app.cfg.settings.clone();
    egui::ScrollArea::vertical()
        .id_salt("settings")
        .auto_shrink([false, false])
        .show(ui, |ui| {
            ui.set_max_width(720.0);
            servers(app, ui, &pal);
            audio(app, ui, &pal);
            playback(app, ui, &pal);
            appearance(app, ui, &pal);
            about(app, ui, &pal);
        });
    if before != app.cfg.settings {
        app.acts.push(Act::SettingsChanged);
    }
}

fn servers(app: &mut App, ui: &mut Ui, pal: &Palette) {
    card(ui, pal, "Servers", |ui| {
        let active = app.cfg.active_server.clone();
        let list = app.cfg.servers.clone();
        if list.is_empty() {
            ui.label(RichText::new("No server yet").color(pal.weak));
        }
        for s in list {
            let is_active = active.as_deref() == Some(s.id.as_str());
            ui.horizontal(|ui| {
                ui.vertical(|ui| {
                    ui.label(RichText::new(&s.name).strong());
                    ui.label(
                        RichText::new(format!("{} - {} - {}", s.kind.label(), s.url, s.username))
                            .size(11.5)
                            .color(pal.weak),
                    );
                });
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui.button("Remove").clicked() {
                        app.acts.push(Act::RemoveServer(s.id.clone()));
                    }
                    if is_active {
                        ui.label(RichText::new("Active").color(pal.accent));
                    } else if ui.button("Use").clicked() {
                        app.acts.push(Act::SwitchServer(s.id.clone()));
                    }
                });
            });
            ui.add_space(4.0);
        }
        if ui.button("Add a server").clicked() {
            app.acts.push(Act::ShowAddServer(true));
        }
    });
}

fn audio(app: &mut App, ui: &mut Ui, pal: &Palette) {
    card(ui, pal, "Audio output", |ui| {
        let s = &mut app.cfg.settings;
        labelled(ui, pal, "Output device", "", |ui| {
            let current = s.device.clone().unwrap_or_else(|| "System default".into());
            egui::ComboBox::from_id_salt("device")
                .selected_text(current)
                .width(280.0)
                .show_ui(ui, |ui| {
                    ui.selectable_value(&mut s.device, None, "System default");
                    for d in &app.devices {
                        ui.selectable_value(&mut s.device, Some(d.name.clone()), &d.name);
                    }
                });
        });
        if cfg!(windows) {
            labelled(
                ui,
                pal,
                "WASAPI exclusive mode",
                "Bypasses the Windows mixer so samples reach the device unchanged. Other apps cannot play sound meanwhile.",
                |ui| {
                    ui.checkbox(&mut s.exclusive, "");
                },
            );
        }
        labelled(
            ui,
            pal,
            "Match the file's sample rate",
            "Opens the device at each track's own rate when it supports it, instead of resampling.",
            |ui| {
                ui.checkbox(&mut s.bit_perfect, "");
            },
        );
        labelled(
            ui,
            pal,
            "Gapless playback",
            "Joins consecutive tracks without a pause.",
            |ui| {
                ui.checkbox(&mut s.gapless, "");
            },
        );
        labelled(
            ui,
            pal,
            "ReplayGain",
            "Volume levelling from tags. Off keeps samples untouched.",
            |ui| {
                egui::ComboBox::from_id_salt("rg")
                    .selected_text(match s.replaygain {
                        GainMode::Off => "Off",
                        GainMode::Track => "Track gain",
                        GainMode::Album => "Album gain",
                    })
                    .show_ui(ui, |ui| {
                        ui.selectable_value(&mut s.replaygain, GainMode::Off, "Off");
                        ui.selectable_value(&mut s.replaygain, GainMode::Track, "Track gain");
                        ui.selectable_value(&mut s.replaygain, GainMode::Album, "Album gain");
                    });
            },
        );
        if s.replaygain != GainMode::Off {
            labelled(
                ui,
                pal,
                "Pre-amp",
                "Added to tracks that carry ReplayGain tags.",
                |ui| {
                    ui.add(egui::Slider::new(&mut s.preamp_db, -12.0..=12.0).suffix(" dB"));
                },
            );
            labelled(
                ui,
                pal,
                "Untagged tracks",
                "Gain for tracks without ReplayGain tags.",
                |ui| {
                    ui.add(egui::Slider::new(&mut s.untagged_db, -12.0..=6.0).suffix(" dB"));
                },
            );
        }
        labelled(
            ui,
            pal,
            "Network buffer",
            "Seconds of audio read ahead from the server.",
            |ui| {
                ui.add(egui::Slider::new(&mut s.buffer_secs, 2..=30).suffix(" s"));
            },
        );
        labelled(
            ui,
            pal,
            "Streaming quality",
            "Original sends the file as it is stored.",
            |ui| {
                egui::ComboBox::from_id_salt("transcode")
                    .selected_text(s.transcode.label())
                    .width(220.0)
                    .show_ui(ui, |ui| {
                        for t in [
                            Transcode::Original,
                            Transcode::Opus(96),
                            Transcode::Opus(128),
                            Transcode::Opus(192),
                            Transcode::Mp3(128),
                            Transcode::Mp3(192),
                            Transcode::Mp3(320),
                        ] {
                            ui.selectable_value(&mut s.transcode, t, t.label());
                        }
                    });
            },
        );
        if ui.button("Refresh device list").clicked() {
            app.devices = crate::audio::output::list_devices();
        }
    });
}

fn playback(app: &mut App, ui: &mut Ui, pal: &Palette) {
    card(ui, pal, "Playback", |ui| {
        let s = &mut app.cfg.settings;
        labelled(
            ui,
            pal,
            "Report plays to the server",
            "Now playing and scrobbles.",
            |ui| {
                ui.checkbox(&mut s.scrobble, "");
            },
        );
        labelled(ui, pal, "Restore the queue on start", "", |ui| {
            ui.checkbox(&mut s.restore_queue, "");
        });
        labelled(
            ui,
            pal,
            "Media keys and system controls",
            "Takes effect after a restart.",
            |ui| {
                ui.checkbox(&mut s.media_keys, "");
            },
        );
    });
}

fn appearance(app: &mut App, ui: &mut Ui, pal: &Palette) {
    card(ui, pal, "Appearance", |ui| {
        let s = &mut app.cfg.settings;
        labelled(ui, pal, "Theme", "", |ui| {
            egui::ComboBox::from_id_salt("theme")
                .selected_text(s.theme.label())
                .show_ui(ui, |ui| {
                    for t in [Theme::System, Theme::Dark, Theme::Light] {
                        ui.selectable_value(&mut s.theme, t, t.label());
                    }
                });
        });
        labelled(ui, pal, "Interface size", "", |ui| {
            ui.add(egui::Slider::new(&mut s.ui_scale, 0.8..=1.6).fixed_decimals(2));
        });
    });
}

fn about(app: &App, ui: &mut Ui, pal: &Palette) {
    card(ui, pal, "About", |ui| {
        ui.label(format!("Undertow {}", env!("CARGO_PKG_VERSION")));
        ui.label(
            RichText::new(format!("Settings: {}", app.paths.config_dir.display()))
                .size(11.5)
                .color(pal.weak),
        );
        ui.label(
            RichText::new("Passwords and tokens are kept in your system keychain, never in the settings file.")
                .size(11.5)
                .color(pal.weak),
        );
    });
}
