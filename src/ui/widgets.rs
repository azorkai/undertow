//! Small reusable widgets: navigation items, covers, transport buttons, the track table.

use egui::{
    Align2, Color32, CornerRadius, FontId, Pos2, Rect, Response, RichText, Sense, Stroke,
    StrokeKind, Ui, pos2, vec2,
};

use crate::app::{Act, App, View};
use crate::backend::MusicBackend;
use crate::images::Images;
use crate::model::{ItemKind, Playlist, Track, fmt_duration};

use super::icons;
use super::theme::Palette;

/// Names a custom-painted control so screen readers (and the UI tests) can find it.
pub fn name(resp: &Response, label: &str) {
    let label = label.to_string();
    resp.widget_info(move || egui::WidgetInfo::labeled(egui::Role::Button, true, label.clone()));
}

pub fn nav_item(ui: &mut Ui, label: &str, on: bool, pal: &Palette) -> Response {
    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 32.0), Sense::click());
    name(&resp, label);
    if on {
        ui.painter()
            .rect_filled(rect, 7.0, pal.accent.gamma_multiply(0.16));
    } else if resp.hovered() {
        ui.painter().rect_filled(rect, 7.0, pal.hover);
    }
    ui.painter().text(
        pos2(rect.left() + 12.0, rect.center().y),
        Align2::LEFT_CENTER,
        label,
        FontId::proportional(14.0),
        if on { pal.accent } else { pal.text },
    );
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// Cover art of `size` points. Shows a quiet placeholder while loading or when there is none.
pub fn cover(
    ui: &mut Ui,
    images: &mut Images,
    backend: Option<&dyn MusicBackend>,
    id: Option<&str>,
    size: f32,
) -> Response {
    let pal = Palette::of(ui);
    let (rect, resp) = ui.allocate_exact_size(vec2(size, size), Sense::click());
    paint_cover(ui, images, backend, id, rect, &pal);
    resp
}

pub fn paint_cover(
    ui: &Ui,
    images: &mut Images,
    backend: Option<&dyn MusicBackend>,
    id: Option<&str>,
    rect: Rect,
    pal: &Palette,
) {
    let radius = (rect.width() * 0.05).clamp(4.0, 10.0);
    ui.painter().rect_filled(rect, radius, pal.raised);
    let tex = id.zip(backend).and_then(|(id, b)| {
        let want = rect.width() * ui.ctx().pixels_per_point();
        let px = if want <= 96.0 {
            128
        } else if want <= 200.0 {
            256
        } else {
            512
        };
        images.get(ui.ctx(), &b.cover_url(id, px), px)
    });
    match tex {
        Some(t) => {
            egui::Image::new(&t)
                .corner_radius(radius)
                .fit_to_exact_size(rect.size())
                .paint_at(ui, rect);
        }
        None => {
            // A neutral glyph: two bars of a note.
            let c = pal.weak.gamma_multiply(0.45);
            let s = rect.width() * 0.14;
            let o = rect.center();
            ui.painter()
                .circle_filled(pos2(o.x - s * 0.9, o.y + s * 1.3), s * 0.9, c);
            ui.painter().rect_filled(
                Rect::from_min_max(
                    pos2(o.x - s * 0.15, o.y - s * 1.8),
                    pos2(o.x + s * 0.2, o.y + s * 1.3),
                ),
                1.0,
                c,
            );
            ui.painter().rect_filled(
                Rect::from_min_max(
                    pos2(o.x - s * 0.15, o.y - s * 1.8),
                    pos2(o.x + s * 1.5, o.y - s * 1.1),
                ),
                1.0,
                c,
            );
        }
    }
    ui.painter().rect_stroke(
        rect,
        radius,
        Stroke::new(1.0, pal.line.gamma_multiply(0.6)),
        StrokeKind::Inside,
    );
}

/// A rounded status badge: `from`, an arrow and `to` (the arrow is drawn: the bundled fonts have no
/// arrow glyph). `lit` tints it with the accent (bit-perfect paths). Long text is cut with "...".
pub fn badge(ui: &mut Ui, from: &str, to: Option<&str>, lit: bool, size: f32) -> Response {
    let pal = Palette::of(ui);
    let (fill, line, fg) = if lit {
        (
            pal.accent.gamma_multiply(0.14),
            pal.accent.gamma_multiply(0.55),
            pal.accent,
        )
    } else {
        (pal.raised, pal.line, pal.weak)
    };
    let (padx, pady) = (size * 0.7, size * 0.28);
    let arrow = if to.is_some() { size * 1.5 } else { 0.0 };
    let font = FontId::proportional(size);
    let layout = |ui: &Ui, text: &str, max: f32| {
        let mut job =
            egui::text::LayoutJob::simple(text.to_string(), font.clone(), fg, max.max(20.0));
        job.wrap.max_rows = 1;
        job.wrap.break_anywhere = true;
        job.wrap.overflow_character = Some('\u{2026}');
        ui.painter().layout_job(job)
    };
    let room = (ui.available_width() - 2.0 * padx - arrow).max(40.0);
    let g1 = layout(ui, from, room);
    let g2 = to.map(|t| layout(ui, t, (room - g1.size().x).max(40.0)));
    let w = 2.0 * padx + g1.size().x + arrow + g2.as_ref().map_or(0.0, |g| g.size().x);
    let h = g1.size().y + 2.0 * pady;
    let (rect, resp) = ui.allocate_exact_size(vec2(w, h), Sense::hover());
    let r = CornerRadius::same((h / 2.0) as u8);
    ui.painter().rect_filled(rect, r, fill);
    ui.painter()
        .rect_stroke(rect, r, Stroke::new(1.0, line), StrokeKind::Inside);
    let mut x = rect.left() + padx;
    let y = rect.center().y;
    ui.painter()
        .galley(pos2(x, y - g1.size().y / 2.0), g1.clone(), fg);
    x += g1.size().x;
    if let Some(g2) = g2 {
        let (a0, a1) = (x + size * 0.4, x + size * 1.1);
        let stroke = Stroke::new(1.4, fg);
        ui.painter()
            .line_segment([pos2(a0, y), pos2(a1, y)], stroke);
        let tip = size * 0.28;
        ui.painter()
            .line_segment([pos2(a1 - tip, y - tip), pos2(a1, y)], stroke);
        ui.painter()
            .line_segment([pos2(a1 - tip, y + tip), pos2(a1, y)], stroke);
        x += arrow;
        ui.painter().galley(pos2(x, y - g2.size().y / 2.0), g2, fg);
    }
    resp
}

#[derive(Clone, Copy, PartialEq)]
pub enum Glyph {
    Play,
    Pause,
    Next,
    Previous,
    Back,
    Close,
}

/// Round icon button. `primary` is the filled accent one (play/pause).
pub fn icon_button(ui: &mut Ui, glyph: Glyph, size: f32, primary: bool, tip: &str) -> Response {
    let pal = Palette::of(ui);
    let (rect, resp) = ui.allocate_exact_size(vec2(size, size), Sense::click());
    name(&resp, tip);
    let (fill, fg) = if primary {
        (
            if resp.hovered() {
                pal.accent.gamma_multiply(0.88)
            } else {
                pal.accent
            },
            pal.on_accent,
        )
    } else {
        (
            if resp.hovered() {
                pal.hover
            } else {
                Color32::TRANSPARENT
            },
            pal.text,
        )
    };
    ui.painter().circle_filled(rect.center(), size / 2.0, fill);
    let inner = rect.shrink(size * 0.08);
    match glyph {
        Glyph::Play => icons::play(ui.painter(), inner, fg),
        Glyph::Pause => icons::pause(ui.painter(), inner, fg),
        Glyph::Next => icons::skip(ui.painter(), inner, fg, true),
        Glyph::Previous => icons::skip(ui.painter(), inner, fg, false),
        Glyph::Back => icons::chevron_left(ui.painter(), inner, fg),
        Glyph::Close => icons::cross(ui.painter(), inner, fg),
    }
    resp.on_hover_text(tip)
        .on_hover_cursor(egui::CursorIcon::PointingHand)
}

pub fn heart_button(ui: &mut Ui, on: bool, size: f32) -> Response {
    let pal = Palette::of(ui);
    let (rect, resp) = ui.allocate_exact_size(vec2(size, size), Sense::click());
    name(
        &resp,
        if on {
            "Remove from favorites"
        } else {
            "Add to favorites"
        },
    );
    heart_at(ui, rect, on, resp.hovered(), &pal);
    resp.on_hover_text(if on {
        "Remove from favorites"
    } else {
        "Add to favorites"
    })
    .on_hover_cursor(egui::CursorIcon::PointingHand)
}

pub fn heart_at(ui: &Ui, rect: Rect, on: bool, hovered: bool, pal: &Palette) {
    let c = if on {
        pal.accent
    } else if hovered {
        pal.text
    } else {
        pal.weak
    };
    icons::heart(ui.painter(), rect, c, on);
}

/// A toggle chip ("Shuffle", "Repeat all", filters).
pub fn pill(ui: &mut Ui, text: &str, on: bool) -> Response {
    let pal = Palette::of(ui);
    let galley = ui.painter().layout_no_wrap(
        text.to_string(),
        FontId::proportional(13.0),
        if on { pal.on_accent } else { pal.text },
    );
    let size = vec2(galley.size().x + 22.0, 26.0);
    let (rect, resp) = ui.allocate_exact_size(size, Sense::click());
    let fill = if on {
        pal.accent
    } else if resp.hovered() {
        pal.hover
    } else {
        pal.raised
    };
    ui.painter().rect_filled(rect, CornerRadius::same(13), fill);
    if !on {
        ui.painter().rect_stroke(
            rect,
            CornerRadius::same(13),
            Stroke::new(1.0, pal.line),
            StrokeKind::Inside,
        );
    }
    ui.painter().galley(
        pos2(rect.left() + 11.0, rect.center().y - galley.size().y / 2.0),
        galley,
        pal.text,
    );
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// Page title row: optional back button, title, subtitle.
pub fn header(app: &mut App, ui: &mut Ui, title: &str, subtitle: &str, back: bool) {
    let can_back = back && !app.history.is_empty();
    header_parts(ui, &mut app.acts, can_back, title, subtitle);
}

pub fn header_parts(ui: &mut Ui, acts: &mut Vec<Act>, can_back: bool, title: &str, subtitle: &str) {
    let pal = Palette::of(ui);
    ui.horizontal(|ui| {
        if can_back && icon_button(ui, Glyph::Back, 30.0, false, "Back").clicked() {
            acts.push(Act::Back);
        }
        ui.vertical(|ui| {
            ui.add(egui::Label::new(RichText::new(title).size(24.0).strong()).truncate());
            if !subtitle.is_empty() {
                ui.label(RichText::new(subtitle).size(12.5).color(pal.weak));
            }
        });
    });
    ui.add_space(10.0);
}

pub fn empty_state(ui: &mut Ui, title: &str, hint: &str) {
    let pal = Palette::of(ui);
    ui.add_space(ui.available_height() * 0.22);
    ui.vertical_centered(|ui| {
        ui.label(RichText::new(title).size(18.0).strong());
        ui.add_space(4.0);
        ui.label(RichText::new(hint).color(pal.weak));
    });
}

pub fn busy(ui: &mut Ui, what: &str) {
    ui.add_space(24.0);
    ui.horizontal(|ui| {
        ui.spinner();
        ui.label(what);
    });
}

pub fn problem(app: &mut App, ui: &mut Ui, message: &str) {
    let pal = Palette::of(ui);
    ui.add_space(16.0);
    ui.label(
        RichText::new("Something went wrong")
            .strong()
            .color(pal.danger),
    );
    ui.label(message);
    ui.add_space(6.0);
    if ui.button("Try again").clicked() {
        app.acts.push(Act::Reload);
    }
}

pub fn toast(app: &mut App, ctx: &egui::Context, pal: &Palette) {
    let Some(t) = &app.toast else { return };
    egui::Area::new(egui::Id::unique("toast"))
        .anchor(
            Align2::CENTER_BOTTOM,
            vec2(0.0, -(super::BAR_HEIGHT + 14.0)),
        )
        .order(egui::Order::Foreground)
        .interactable(false)
        .show(ctx, |ui| {
            egui::Frame::new()
                .fill(if t.error { pal.danger_bg } else { pal.raised })
                .stroke(Stroke::new(
                    1.0,
                    if t.error { pal.danger } else { pal.line },
                ))
                .corner_radius(9.0)
                .inner_margin(egui::Margin::symmetric(14, 9))
                .show(ui, |ui| {
                    ui.set_max_width(520.0);
                    ui.label(RichText::new(&t.text).color(pal.text));
                });
        });
}

// ---- track table ---------------------------------------------------------------------------

pub const ROW_H: f32 = 40.0;

pub struct TableOpts<'a> {
    pub id: &'a str,
    pub playlists: &'a [Playlist],
    pub current: Option<&'a str>,
    pub playing: bool,
    pub show_album: bool,
    pub numbers: bool,
    /// Set when the table shows a playlist: enables "Remove from playlist".
    pub playlist: Option<&'a str>,
    pub acts: &'a mut Vec<Act>,
}

/// A virtualised list of tracks. Double-click plays from that row; right-click opens a menu.
pub fn track_table(ui: &mut Ui, tracks: &[Track], o: &mut TableOpts<'_>) {
    let pal = Palette::of(ui);
    egui::ScrollArea::vertical()
        .id_salt(o.id)
        .auto_shrink([false, false])
        .show_rows(ui, ROW_H, tracks.len(), |ui, range| {
            for i in range {
                row(ui, tracks, i, o, &pal);
            }
        });
}

fn row(ui: &mut Ui, tracks: &[Track], i: usize, o: &mut TableOpts<'_>, pal: &Palette) {
    let t = &tracks[i];
    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), ROW_H), Sense::click());
    name(&resp, &t.title);
    let is_current = o.current == Some(t.id.as_str());
    if is_current {
        ui.painter()
            .rect_filled(rect, 6.0, pal.accent.gamma_multiply(0.12));
    } else if resp.hovered() {
        ui.painter()
            .rect_filled(rect, 6.0, pal.hover.gamma_multiply(0.7));
    }
    let w = rect.width();
    let num_w = if o.numbers { 44.0 } else { 8.0 };
    let time_w = 54.0;
    let heart_w = 36.0;
    let album_w = if o.show_album {
        (w * 0.28).clamp(120.0, 340.0)
    } else {
        0.0
    };
    let title_w = (w - num_w - time_w - heart_w - album_w - 12.0).max(80.0);
    let painter = ui.painter();
    let mid = rect.center().y;

    if o.numbers {
        let num_rect = Rect::from_min_size(rect.min, vec2(num_w, ROW_H));
        if is_current && o.playing {
            icons::speaker(
                painter,
                Rect::from_center_size(num_rect.center(), vec2(22.0, 22.0)),
                pal.accent,
                0.4,
            );
        } else {
            let n = t
                .track_no
                .map(|n| n.to_string())
                .unwrap_or_else(|| (i + 1).to_string());
            painter.text(
                pos2(num_rect.right() - 12.0, mid),
                Align2::RIGHT_CENTER,
                n,
                FontId::proportional(13.0),
                pal.weak,
            );
        }
    }
    let x0 = rect.left() + num_w;
    let clip = |x: f32, width: f32| {
        painter.with_clip_rect(Rect::from_min_size(
            pos2(x, rect.top()),
            vec2(width - 8.0, ROW_H),
        ))
    };
    let title_color = if is_current { pal.accent } else { pal.text };
    clip(x0, title_w).text(
        pos2(x0, mid - 8.0),
        Align2::LEFT_CENTER,
        &t.title,
        FontId::proportional(14.0),
        title_color,
    );
    clip(x0, title_w).text(
        pos2(x0, mid + 9.0),
        Align2::LEFT_CENTER,
        t.display_artist(),
        FontId::proportional(12.0),
        pal.weak,
    );
    let mut x = x0 + title_w;
    if o.show_album {
        clip(x, album_w).text(
            pos2(x, mid),
            Align2::LEFT_CENTER,
            &t.album,
            FontId::proportional(13.0),
            pal.weak,
        );
        x += album_w;
    }
    painter.text(
        pos2(x + time_w - 8.0, mid),
        Align2::RIGHT_CENTER,
        fmt_duration(t.duration),
        FontId::proportional(13.0),
        pal.weak,
    );
    let heart_rect =
        Rect::from_center_size(pos2(x + time_w + heart_w / 2.0, mid), vec2(26.0, 26.0));
    let heart = ui.interact(
        heart_rect,
        ui.scope_id().with((o.id, "heart", i)),
        Sense::click(),
    );
    if t.starred || resp.hovered() || heart.hovered() {
        heart_at(ui, heart_rect, t.starred, heart.hovered(), pal);
    }
    if heart.clicked() {
        o.acts
            .push(Act::Favorite(ItemKind::Track, t.id.clone(), !t.starred));
    }
    if resp.double_clicked() && !heart.hovered() {
        o.acts.push(Act::PlayTracks(tracks.to_vec(), i));
    }
    resp.context_menu(|ui| track_menu(ui, tracks, i, o));
}

fn track_menu(ui: &mut Ui, tracks: &[Track], i: usize, o: &mut TableOpts<'_>) {
    let t = &tracks[i];
    if ui.button("Play from here").clicked() {
        o.acts.push(Act::PlayTracks(tracks.to_vec(), i));
        ui.close();
    }
    if ui.button("Play next").clicked() {
        o.acts.push(Act::PlayNext(vec![t.clone()]));
        ui.close();
    }
    if ui.button("Add to queue").clicked() {
        o.acts.push(Act::Enqueue(vec![t.clone()]));
        ui.close();
    }
    if ui
        .button(if t.starred {
            "Remove from favorites"
        } else {
            "Add to favorites"
        })
        .clicked()
    {
        o.acts
            .push(Act::Favorite(ItemKind::Track, t.id.clone(), !t.starred));
        ui.close();
    }
    ui.menu_button("Add to playlist", |ui| {
        if o.playlists.is_empty() {
            ui.label("No playlists yet");
        }
        for p in o.playlists {
            if ui.button(&p.name).clicked() {
                o.acts
                    .push(Act::AddToPlaylist(p.id.clone(), vec![t.id.clone()]));
                ui.close();
            }
        }
    });
    if let Some(id) = &t.album_id
        && ui.button("Go to album").clicked()
    {
        o.acts.push(Act::Go(View::Album(id.clone())));
        ui.close();
    }
    if let Some(id) = &t.artist_id
        && ui.button("Go to artist").clicked()
    {
        o.acts.push(Act::Go(View::Artist(id.clone())));
        ui.close();
    }
    if let Some(pl) = o.playlist
        && ui.button("Remove from this playlist").clicked()
    {
        o.acts.push(Act::RemoveFromPlaylist(pl.to_string(), i));
        ui.close();
    }
}

/// Position of the pointer inside `rect` as 0..=1 along x.
pub fn fraction_x(rect: Rect, p: Pos2) -> f32 {
    ((p.x - rect.left()) / rect.width().max(1.0)).clamp(0.0, 1.0)
}
