//! Library pages: albums, artists, genres, playlists, favorites, search and the detail views.

use egui::{Align, Layout, Rect, RichText, Sense, Ui, pos2, vec2};
use rand::seq::SliceRandom as _;

use crate::app::{Act, App, View};
use crate::backend::MusicBackend;
use crate::images::Images;
use crate::load::Load;
use crate::model::*;

use super::theme::Palette;
use super::widgets::{self, Glyph, TableOpts};

const CARD: f32 = 168.0;
const GAP: f32 = 18.0;
const CARD_H: f32 = CARD + 46.0;

fn album_sub(a: &Album) -> String {
    match a.year {
        Some(y) if y > 0 => format!("{} - {}", a.artist, y),
        _ => a.artist.clone(),
    }
}

/// A wrapped, virtualised grid of album covers.
fn album_grid(
    ui: &mut Ui,
    id: &str,
    albums: &[Album],
    images: &mut Images,
    backend: Option<&dyn MusicBackend>,
    acts: &mut Vec<Act>,
) -> usize {
    let pal = Palette::of(ui);
    let cols = (((ui.available_width() + GAP) / (CARD + GAP)).floor() as usize).max(1);
    let rows = albums.len().div_ceil(cols);
    let mut last_row = 0;
    egui::ScrollArea::vertical()
        .id_salt(id)
        .auto_shrink([false, false])
        .show_rows(ui, CARD_H + 10.0, rows, |ui, range| {
            last_row = range.end;
            for r in range {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = GAP;
                    for a in albums.iter().skip(r * cols).take(cols) {
                        let (rect, resp) =
                            ui.allocate_exact_size(vec2(CARD, CARD_H), Sense::click());
                        widgets::name(&resp, &a.name);
                        let cover = Rect::from_min_size(rect.min, vec2(CARD, CARD));
                        widgets::paint_cover(ui, images, backend, a.cover.as_deref(), cover, &pal);
                        if resp.hovered() {
                            ui.painter().rect_stroke(
                                cover,
                                8.0,
                                egui::Stroke::new(2.0, pal.accent),
                                egui::StrokeKind::Inside,
                            );
                        }
                        let clip = ui.painter().with_clip_rect(Rect::from_min_size(
                            pos2(rect.left(), cover.bottom()),
                            vec2(CARD, 46.0),
                        ));
                        clip.text(
                            pos2(rect.left() + 1.0, cover.bottom() + 12.0),
                            egui::Align2::LEFT_CENTER,
                            &a.name,
                            egui::FontId::proportional(14.0),
                            pal.text,
                        );
                        clip.text(
                            pos2(rect.left() + 1.0, cover.bottom() + 30.0),
                            egui::Align2::LEFT_CENTER,
                            album_sub(a),
                            egui::FontId::proportional(12.0),
                            pal.weak,
                        );
                        if resp.clicked() {
                            acts.push(Act::Go(View::Album(a.id.clone())));
                        }
                        resp.context_menu(|ui| {
                            if ui.button("Open").clicked() {
                                acts.push(Act::Go(View::Album(a.id.clone())));
                                ui.close();
                            }
                            if let Some(id) = &a.artist_id
                                && ui.button("Go to artist").clicked()
                            {
                                acts.push(Act::Go(View::Artist(id.clone())));
                                ui.close();
                            }
                            let label = if a.starred {
                                "Remove from favorites"
                            } else {
                                "Add to favorites"
                            };
                            if ui.button(label).clicked() {
                                acts.push(Act::Favorite(ItemKind::Album, a.id.clone(), !a.starred));
                                ui.close();
                            }
                        });
                    }
                });
                ui.add_space(10.0);
            }
        });
    last_row.saturating_sub(1) * cols
}

pub fn albums(app: &mut App, ui: &mut Ui) {
    let current = app.lib.list.clone().unwrap_or(AlbumList::Newest);
    widgets::header(app, ui, "Albums", &current.label(), false);
    ui.horizontal_wrapped(|ui| {
        for l in [
            AlbumList::Newest,
            AlbumList::Frequent,
            AlbumList::Recent,
            AlbumList::Random,
            AlbumList::AlphaByName,
            AlbumList::Starred,
        ] {
            let name = l.label();
            if widgets::pill(ui, &name, current == l).clicked() {
                app.acts.push(Act::SetAlbumList(l));
            }
        }
        if let AlbumList::ByGenre(_) = current {
            widgets::pill(ui, &current.label(), true);
        }
    });
    ui.add_space(10.0);
    if app.backend.is_none() {
        widgets::empty_state(
            ui,
            "No server connected",
            "Add a server in Settings to see your library.",
        );
        return;
    }
    if app.lib.albums.is_empty() {
        if app.lib.albums_load.is_busy() || app.lib.albums_load.is_idle() {
            widgets::busy(ui, "Loading albums");
        } else if app.lib.albums_done {
            widgets::empty_state(ui, "Nothing here yet", "This list has no albums.");
        }
        return;
    }
    let backend = app.backend.clone();
    let shown = album_grid(
        ui,
        "albums",
        &app.lib.albums,
        &mut app.images,
        backend.as_deref(),
        &mut app.acts,
    );
    if shown + 24 >= app.lib.albums.len() && !app.lib.albums_done && app.lib.albums_load.is_idle() {
        app.acts.push(Act::LoadMoreAlbums);
    }
}

pub fn artists(app: &mut App, ui: &mut Ui) {
    let count = app.lib.artists.ready().map_or(0, Vec::len);
    widgets::header(app, ui, "Artists", &format!("{count} artists"), false);
    ui.add(
        egui::TextEdit::singleline(&mut app.lib.artist_filter)
            .hint_text("Filter artists")
            .desired_width(280.0),
    );
    ui.add_space(8.0);
    let pal = Palette::of(ui);
    match &app.lib.artists {
        Load::Ready(list) => {
            let q = app.lib.artist_filter.to_lowercase();
            let shown: Vec<&Artist> = list
                .iter()
                .filter(|a| q.is_empty() || a.name.to_lowercase().contains(&q))
                .collect();
            egui::ScrollArea::vertical()
                .id_salt("artists")
                .auto_shrink([false, false])
                .show_rows(ui, 38.0, shown.len(), |ui, range| {
                    for a in &shown[range] {
                        let (rect, resp) = ui
                            .allocate_exact_size(vec2(ui.available_width(), 38.0), Sense::click());
                        widgets::name(&resp, &a.name);
                        if resp.hovered() {
                            ui.painter()
                                .rect_filled(rect, 6.0, pal.hover.gamma_multiply(0.7));
                        }
                        ui.painter().text(
                            pos2(rect.left() + 12.0, rect.center().y),
                            egui::Align2::LEFT_CENTER,
                            &a.name,
                            egui::FontId::proportional(14.5),
                            pal.text,
                        );
                        ui.painter().text(
                            pos2(rect.right() - 12.0, rect.center().y),
                            egui::Align2::RIGHT_CENTER,
                            format!("{} albums", a.album_count),
                            egui::FontId::proportional(12.5),
                            pal.weak,
                        );
                        if resp.clicked() {
                            app.acts.push(Act::Go(View::Artist(a.id.clone())));
                        }
                    }
                });
        }
        Load::Failed(e) => {
            let e = e.clone();
            widgets::problem(app, ui, &e);
        }
        _ => widgets::busy(ui, "Loading artists"),
    }
}

pub fn genres(app: &mut App, ui: &mut Ui) {
    widgets::header(app, ui, "Genres", "", false);
    let pal = Palette::of(ui);
    match &app.lib.genres {
        Load::Ready(list) => {
            egui::ScrollArea::vertical()
                .id_salt("genres")
                .auto_shrink([false, false])
                .show_rows(ui, 38.0, list.len(), |ui, range| {
                    for g in &list[range] {
                        let (rect, resp) = ui
                            .allocate_exact_size(vec2(ui.available_width(), 38.0), Sense::click());
                        widgets::name(&resp, &g.name);
                        if resp.hovered() {
                            ui.painter()
                                .rect_filled(rect, 6.0, pal.hover.gamma_multiply(0.7));
                        }
                        ui.painter().text(
                            pos2(rect.left() + 12.0, rect.center().y),
                            egui::Align2::LEFT_CENTER,
                            &g.name,
                            egui::FontId::proportional(14.5),
                            pal.text,
                        );
                        ui.painter().text(
                            pos2(rect.right() - 12.0, rect.center().y),
                            egui::Align2::RIGHT_CENTER,
                            format!("{} albums - {} tracks", g.album_count, g.track_count),
                            egui::FontId::proportional(12.5),
                            pal.weak,
                        );
                        if resp.clicked() {
                            app.acts
                                .push(Act::SetAlbumList(AlbumList::ByGenre(g.name.clone())));
                            app.acts.push(Act::Go(View::Albums));
                        }
                    }
                });
        }
        Load::Failed(e) => {
            let e = e.clone();
            widgets::problem(app, ui, &e);
        }
        _ => widgets::busy(ui, "Loading genres"),
    }
}

pub fn playlists(app: &mut App, ui: &mut Ui) {
    let count = app.lib.playlists.ready().map_or(0, Vec::len);
    widgets::header(app, ui, "Playlists", &format!("{count} playlists"), false);
    ui.horizontal(|ui| {
        ui.add(
            egui::TextEdit::singleline(&mut app.new_playlist_name)
                .hint_text("New playlist name")
                .desired_width(260.0),
        );
        let ok = !app.new_playlist_name.trim().is_empty();
        if ui.add_enabled(ok, egui::Button::new("Create")).clicked() {
            let name = std::mem::take(&mut app.new_playlist_name);
            app.acts
                .push(Act::NewPlaylist(name.trim().to_string(), vec![]));
        }
    });
    ui.add_space(8.0);
    let pal = Palette::of(ui);
    match &app.lib.playlists {
        Load::Ready(list) if list.is_empty() => {
            widgets::empty_state(
                ui,
                "No playlists",
                "Create one above, or add tracks from any track menu.",
            );
        }
        Load::Ready(list) => {
            egui::ScrollArea::vertical()
                .id_salt("playlists")
                .auto_shrink([false, false])
                .show_rows(ui, 44.0, list.len(), |ui, range| {
                    for p in &list[range] {
                        let (rect, resp) = ui
                            .allocate_exact_size(vec2(ui.available_width(), 44.0), Sense::click());
                        widgets::name(&resp, &p.name);
                        if resp.hovered() {
                            ui.painter()
                                .rect_filled(rect, 6.0, pal.hover.gamma_multiply(0.7));
                        }
                        ui.painter().text(
                            pos2(rect.left() + 12.0, rect.center().y - 7.0),
                            egui::Align2::LEFT_CENTER,
                            &p.name,
                            egui::FontId::proportional(14.5),
                            pal.text,
                        );
                        let sub = match &p.owner {
                            Some(o) => format!("{} tracks - {}", p.track_count, o),
                            None => format!("{} tracks", p.track_count),
                        };
                        ui.painter().text(
                            pos2(rect.left() + 12.0, rect.center().y + 10.0),
                            egui::Align2::LEFT_CENTER,
                            sub,
                            egui::FontId::proportional(12.0),
                            pal.weak,
                        );
                        ui.painter().text(
                            pos2(rect.right() - 12.0, rect.center().y),
                            egui::Align2::RIGHT_CENTER,
                            fmt_duration(p.duration),
                            egui::FontId::proportional(12.5),
                            pal.weak,
                        );
                        if resp.clicked() {
                            app.acts.push(Act::Go(View::Playlist(p.id.clone())));
                        }
                    }
                });
        }
        Load::Failed(e) => {
            let e = e.clone();
            widgets::problem(app, ui, &e);
        }
        _ => widgets::busy(ui, "Loading playlists"),
    }
}

/// Which of a small set of tabs is selected; kept in egui memory so pages stay stateless.
fn tab_bar(ui: &mut Ui, key: &str, labels: &[String]) -> usize {
    let id = egui::Id::unique(("tab", key));
    let mut sel: usize = ui.data(|d| d.get_temp(id)).unwrap_or(0);
    ui.horizontal(|ui| {
        for (i, l) in labels.iter().enumerate() {
            if widgets::pill(ui, l, sel == i).clicked() {
                sel = i;
            }
        }
    });
    ui.data_mut(|d| d.insert_temp(id, sel));
    ui.add_space(8.0);
    sel.min(labels.len().saturating_sub(1))
}

fn artist_rows(ui: &mut Ui, id: &str, artists: &[Artist], acts: &mut Vec<Act>) {
    let pal = Palette::of(ui);
    egui::ScrollArea::vertical()
        .id_salt(id)
        .auto_shrink([false, false])
        .show_rows(ui, 38.0, artists.len(), |ui, range| {
            for a in &artists[range] {
                let (rect, resp) =
                    ui.allocate_exact_size(vec2(ui.available_width(), 38.0), Sense::click());
                widgets::name(&resp, &a.name);
                if resp.hovered() {
                    ui.painter()
                        .rect_filled(rect, 6.0, pal.hover.gamma_multiply(0.7));
                }
                ui.painter().text(
                    pos2(rect.left() + 12.0, rect.center().y),
                    egui::Align2::LEFT_CENTER,
                    &a.name,
                    egui::FontId::proportional(14.5),
                    pal.text,
                );
                if resp.clicked() {
                    acts.push(Act::Go(View::Artist(a.id.clone())));
                }
            }
        });
}

pub fn favorites(app: &mut App, ui: &mut Ui) {
    widgets::header(app, ui, "Favorites", "", false);
    let backend = app.backend.clone();
    match &app.lib.favorites {
        Load::Ready(f) => {
            let labels = vec![
                format!("Tracks  {}", f.tracks.len()),
                format!("Albums  {}", f.albums.len()),
                format!("Artists  {}", f.artists.len()),
            ];
            let tab = tab_bar(ui, "fav", &labels);
            match tab {
                0 if f.tracks.is_empty() => {
                    widgets::empty_state(ui, "No favorite tracks", "Use the heart on any track.")
                }
                0 => {
                    let playlists = app.lib.playlists.ready().map_or(&[][..], |v| v.as_slice());
                    let cur = app.now.track.as_ref().map(|t| t.id.as_str());
                    widgets::track_table(
                        ui,
                        &f.tracks,
                        &mut TableOpts {
                            id: "fav-tracks",
                            playlists,
                            current: cur,
                            playing: app.snap.state == crate::audio::engine::PlayState::Playing,
                            show_album: true,
                            numbers: false,
                            playlist: None,
                            acts: &mut app.acts,
                        },
                    );
                }
                1 if f.albums.is_empty() => widgets::empty_state(
                    ui,
                    "No favorite albums",
                    "Open an album and press the heart.",
                ),
                1 => {
                    album_grid(
                        ui,
                        "fav-albums",
                        &f.albums,
                        &mut app.images,
                        backend.as_deref(),
                        &mut app.acts,
                    );
                }
                _ if f.artists.is_empty() => widgets::empty_state(ui, "No favorite artists", ""),
                _ => artist_rows(ui, "fav-artists", &f.artists, &mut app.acts),
            }
        }
        Load::Failed(e) => {
            let e = e.clone();
            widgets::problem(app, ui, &e);
        }
        _ => widgets::busy(ui, "Loading favorites"),
    }
}

pub fn search(app: &mut App, ui: &mut Ui) {
    widgets::header(app, ui, "Search", "", false);
    let resp = ui.add(
        egui::TextEdit::singleline(&mut app.lib.search_text)
            .hint_text("Artists, albums, tracks")
            .desired_width(420.0),
    );
    if app.focus_search {
        resp.request_focus();
        app.focus_search = false;
    }
    if resp.changed() {
        app.search_changed();
    }
    ui.add_space(8.0);
    let backend = app.backend.clone();
    match &app.lib.search {
        Load::Ready(r) => {
            let labels = vec![
                format!("Tracks  {}", r.tracks.len()),
                format!("Albums  {}", r.albums.len()),
                format!("Artists  {}", r.artists.len()),
            ];
            let tab = tab_bar(ui, "search", &labels);
            match tab {
                0 if r.tracks.is_empty() => widgets::empty_state(ui, "No tracks found", ""),
                0 => {
                    let playlists = app.lib.playlists.ready().map_or(&[][..], |v| v.as_slice());
                    let cur = app.now.track.as_ref().map(|t| t.id.as_str());
                    widgets::track_table(
                        ui,
                        &r.tracks,
                        &mut TableOpts {
                            id: "search-tracks",
                            playlists,
                            current: cur,
                            playing: app.snap.state == crate::audio::engine::PlayState::Playing,
                            show_album: true,
                            numbers: false,
                            playlist: None,
                            acts: &mut app.acts,
                        },
                    );
                }
                1 if r.albums.is_empty() => widgets::empty_state(ui, "No albums found", ""),
                1 => {
                    album_grid(
                        ui,
                        "search-albums",
                        &r.albums,
                        &mut app.images,
                        backend.as_deref(),
                        &mut app.acts,
                    );
                }
                _ if r.artists.is_empty() => widgets::empty_state(ui, "No artists found", ""),
                _ => artist_rows(ui, "search-artists", &r.artists, &mut app.acts),
            }
        }
        Load::Failed(e) => {
            let e = e.clone();
            widgets::problem(app, ui, &e);
        }
        Load::Busy(_) => widgets::busy(ui, "Searching"),
        Load::Idle => {
            if app.lib.search_text.trim().is_empty() {
                widgets::empty_state(ui, "Search your library", "Type at least two letters.");
            }
        }
    }
}

fn play_buttons(ui: &mut Ui, tracks: &[Track], acts: &mut Vec<Act>) {
    let pal = Palette::of(ui);
    if ui
        .add(
            egui::Button::new(RichText::new("Play").strong().color(pal.on_accent)).fill(pal.accent),
        )
        .clicked()
        && !tracks.is_empty()
    {
        acts.push(Act::PlayTracks(tracks.to_vec(), 0));
    }
    if ui.button("Shuffle").clicked() && !tracks.is_empty() {
        let mut t = tracks.to_vec();
        t.shuffle(&mut rand::rng());
        acts.push(Act::PlayTracks(t, 0));
    }
    if ui.button("Add to queue").clicked() && !tracks.is_empty() {
        acts.push(Act::Enqueue(tracks.to_vec()));
    }
}

pub fn album(app: &mut App, ui: &mut Ui) {
    let backend = app.backend.clone();
    let pal = Palette::of(ui);
    match &app.lib.album.1 {
        Load::Ready((album, tracks)) => {
            ui.horizontal(|ui| {
                if !app.history.is_empty()
                    && widgets::icon_button(ui, Glyph::Back, 30.0, false, "Back").clicked()
                {
                    app.acts.push(Act::Back);
                }
                widgets::cover(
                    ui,
                    &mut app.images,
                    backend.as_deref(),
                    album.cover.as_deref(),
                    150.0,
                );
                ui.vertical(|ui| {
                    ui.add_space(4.0);
                    ui.add(
                        egui::Label::new(RichText::new(&album.name).size(26.0).strong()).truncate(),
                    );
                    ui.horizontal(|ui| {
                        if let Some(id) = &album.artist_id {
                            if ui
                                .add(
                                    egui::Label::new(
                                        RichText::new(&album.artist).size(15.0).color(pal.accent),
                                    )
                                    .sense(Sense::click()),
                                )
                                .clicked()
                            {
                                app.acts.push(Act::Go(View::Artist(id.clone())));
                            }
                        } else {
                            ui.label(RichText::new(&album.artist).size(15.0));
                        }
                    });
                    let total: f64 = tracks.iter().map(|t| t.duration).sum();
                    let mut meta = vec![format!("{} tracks", tracks.len()), fmt_duration(total)];
                    if let Some(y) = album.year.filter(|y| *y > 0) {
                        meta.insert(0, y.to_string());
                    }
                    if let Some(g) = &album.genre {
                        meta.push(g.clone());
                    }
                    ui.label(RichText::new(meta.join("  -  ")).size(12.5).color(pal.weak));
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        play_buttons(ui, tracks, &mut app.acts);
                        if widgets::heart_button(ui, album.starred, 26.0).clicked() {
                            app.acts.push(Act::Favorite(
                                ItemKind::Album,
                                album.id.clone(),
                                !album.starred,
                            ));
                        }
                    });
                });
            });
            ui.add_space(12.0);
            let playlists = app.lib.playlists.ready().map_or(&[][..], |v| v.as_slice());
            let cur = app.now.track.as_ref().map(|t| t.id.as_str());
            widgets::track_table(
                ui,
                tracks,
                &mut TableOpts {
                    id: "album-tracks",
                    playlists,
                    current: cur,
                    playing: app.snap.state == crate::audio::engine::PlayState::Playing,
                    show_album: false,
                    numbers: true,
                    playlist: None,
                    acts: &mut app.acts,
                },
            );
        }
        Load::Failed(e) => {
            let e = e.clone();
            widgets::header(app, ui, "Album", "", true);
            widgets::problem(app, ui, &e);
        }
        _ => {
            widgets::header(app, ui, "Album", "", true);
            widgets::busy(ui, "Loading album");
        }
    }
}

pub fn artist(app: &mut App, ui: &mut Ui) {
    let backend = app.backend.clone();
    match &app.lib.artist.1 {
        Load::Ready((artist, albums)) => {
            widgets::header_parts(
                ui,
                &mut app.acts,
                !app.history.is_empty(),
                &artist.name,
                &format!("{} albums", albums.len()),
            );
            album_grid(
                ui,
                "artist-albums",
                albums,
                &mut app.images,
                backend.as_deref(),
                &mut app.acts,
            );
        }
        Load::Failed(e) => {
            let e = e.clone();
            widgets::header(app, ui, "Artist", "", true);
            widgets::problem(app, ui, &e);
        }
        _ => {
            widgets::header(app, ui, "Artist", "", true);
            widgets::busy(ui, "Loading artist");
        }
    }
}

pub fn playlist(app: &mut App, ui: &mut Ui) {
    match &app.lib.playlist.1 {
        Load::Ready((pl, tracks)) => {
            let sub = format!("{} tracks - {}", tracks.len(), fmt_duration(pl.duration));
            widgets::header_parts(ui, &mut app.acts, !app.history.is_empty(), &pl.name, &sub);
            ui.horizontal(|ui| {
                play_buttons(ui, tracks, &mut app.acts);
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui.button("Delete playlist").clicked() {
                        app.acts.push(Act::DeletePlaylist(pl.id.clone()));
                    }
                });
            });
            ui.add_space(8.0);
            let playlists = app.lib.playlists.ready().map_or(&[][..], |v| v.as_slice());
            let cur = app.now.track.as_ref().map(|t| t.id.as_str());
            widgets::track_table(
                ui,
                tracks,
                &mut TableOpts {
                    id: "playlist-tracks",
                    playlists,
                    current: cur,
                    playing: app.snap.state == crate::audio::engine::PlayState::Playing,
                    show_album: true,
                    numbers: false,
                    playlist: Some(&pl.id),
                    acts: &mut app.acts,
                },
            );
        }
        Load::Failed(e) => {
            let e = e.clone();
            widgets::header(app, ui, "Playlist", "", true);
            widgets::problem(app, ui, &e);
        }
        _ => {
            widgets::header(app, ui, "Playlist", "", true);
            widgets::busy(ui, "Loading playlist");
        }
    }
}
