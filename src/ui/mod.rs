//! The egui front end. Drawing code reads [`App`] and pushes [`Act`]s; it never mutates the world
//! directly.

pub mod bar;
pub mod icons;
pub mod library;
pub mod playing;
pub mod queue;
pub mod servers;
pub mod settings;
pub mod theme;
pub mod widgets;

use egui::{Align, CentralPanel, Frame, Layout, Margin, Panel, RichText, Ui};

use crate::app::{Act, App, View};
use theme::Palette;

pub const NAV_WIDTH: f32 = 188.0;
pub const BAR_HEIGHT: f32 = 88.0;

/// Draw the whole window. Called from `eframe::App::ui` and from the headless screenshot tests.
pub fn draw(app: &mut App, ui: &mut Ui) {
    let ctx = ui.ctx().clone();
    theme::apply(&ctx, app.cfg.settings.theme);
    app.tick();
    app.handle_keys(&ctx);
    let pal = Palette::of(ui);

    Panel::bottom("player-bar")
        .exact_size(BAR_HEIGHT)
        .show_separator_line(false)
        .frame(
            Frame::new()
                .fill(pal.panel)
                .stroke(egui::Stroke::new(1.0, pal.line))
                .inner_margin(Margin::symmetric(16, 10)),
        )
        .show(ui, |ui| bar::draw(app, ui));

    Panel::left("nav")
        .exact_size(NAV_WIDTH)
        .resizable(false)
        .show_separator_line(false)
        .frame(
            Frame::new()
                .fill(pal.panel)
                .stroke(egui::Stroke::new(1.0, pal.line))
                .inner_margin(Margin::symmetric(12, 14)),
        )
        .show(ui, |ui| nav(app, ui, &pal));

    CentralPanel::default()
        .frame(
            Frame::new()
                .fill(pal.bg)
                .inner_margin(Margin::symmetric(22, 16)),
        )
        .show(ui, |ui| {
            banner(app, ui, &pal);
            match app.view.clone() {
                View::Albums => library::albums(app, ui),
                View::Artists => library::artists(app, ui),
                View::Genres => library::genres(app, ui),
                View::Playlists => library::playlists(app, ui),
                View::Favorites => library::favorites(app, ui),
                View::Search => library::search(app, ui),
                View::Album(_) => library::album(app, ui),
                View::Artist(_) => library::artist(app, ui),
                View::Playlist(_) => library::playlist(app, ui),
                View::Queue => queue::draw(app, ui),
                View::Playing => playing::draw(app, ui),
                View::Settings => settings::draw(app, ui),
            }
        });

    servers::window(app, &ctx);
    widgets::toast(app, &ctx, &pal);
    app.apply_pending();
}

fn nav(app: &mut App, ui: &mut Ui, pal: &Palette) {
    ui.add_space(2.0);
    ui.label(
        RichText::new("Undertow")
            .size(19.0)
            .strong()
            .color(pal.accent),
    );
    ui.add_space(14.0);
    let items = [
        ("Albums", View::Albums),
        ("Artists", View::Artists),
        ("Genres", View::Genres),
        ("Playlists", View::Playlists),
        ("Favorites", View::Favorites),
        ("Search", View::Search),
    ];
    for (label, view) in items {
        let on = app.view == view
            || matches!(
                (&app.view, &view),
                (View::Album(_), View::Albums)
                    | (View::Artist(_), View::Artists)
                    | (View::Playlist(_), View::Playlists)
            );
        if widgets::nav_item(ui, label, on, pal).clicked() {
            app.acts.push(Act::Go(view));
        }
    }
    ui.add_space(14.0);
    ui.label(RichText::new("PLAYING").size(10.5).color(pal.weak));
    ui.add_space(2.0);
    let n = app.queue.len();
    let queue_label = if n > 0 {
        format!("Queue  ({n})")
    } else {
        "Queue".to_string()
    };
    if widgets::nav_item(ui, &queue_label, app.view == View::Queue, pal).clicked() {
        app.acts.push(Act::Go(View::Queue));
    }
    if widgets::nav_item(ui, "Now playing", app.view == View::Playing, pal).clicked() {
        app.acts.push(Act::Go(View::Playing));
    }
    ui.with_layout(Layout::bottom_up(Align::Min), |ui| {
        if widgets::nav_item(ui, "Settings", app.view == View::Settings, pal).clicked() {
            app.acts.push(Act::Go(View::Settings));
        }
        ui.add_space(6.0);
        let name = app.active_name();
        let kind = app
            .cfg
            .active()
            .map(|s| s.kind.label())
            .unwrap_or("not connected");
        ui.label(RichText::new(kind).size(11.0).color(pal.weak));
        ui.add(egui::Label::new(RichText::new(name).size(12.5).color(pal.text)).truncate());
        ui.label(RichText::new("SERVER").size(10.5).color(pal.weak));
    });
}

fn banner(app: &mut App, ui: &mut Ui, pal: &Palette) {
    let Some(err) = app.server_info.error().map(String::from) else {
        return;
    };
    Frame::new()
        .fill(pal.danger_bg)
        .corner_radius(8.0)
        .inner_margin(Margin::symmetric(12, 8))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new("Cannot reach the server")
                        .strong()
                        .color(pal.danger),
                );
                ui.add(egui::Label::new(RichText::new(err).color(pal.text)).truncate());
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui.button("Retry").clicked() {
                        app.acts.push(Act::Retry);
                    }
                });
            });
        });
    ui.add_space(8.0);
}

#[cfg(test)]
mod demo_art;
#[cfg(test)]
mod tests;
