//! "Add a server": address, detection (OpenSubsonic or Jellyfin), sign-in and Jellyfin Quick Connect.

use std::time::{Duration, Instant};

use egui::{Align2, RichText, Ui, vec2};

use crate::app::{Act, App};
use crate::backend::jellyfin::{self, QuickConnect};
use crate::backend::{self, Secret, ServerConfig};
use crate::load::Load;
use crate::model::{ServerInfo, ServerKind};
use crate::store::random_id;

use super::theme::Palette;

#[derive(Default)]
pub struct AddServer {
    pub url: String,
    pub name: String,
    pub username: String,
    pub password: String,
    pub api_key: String,
    pub insecure: bool,
    /// The normalised address that answered, and what it is.
    pub detect: Load<(String, ServerInfo)>,
    pub login: Load<(ServerConfig, Secret)>,
    qc_start: Load<QuickConnect>,
    qc: Option<QuickConnect>,
    qc_poll: Load<Option<Secret>>,
    qc_next: Option<Instant>,
}

impl AddServer {
    fn reset(&mut self) {
        *self = AddServer::default();
    }

    fn found(&self) -> Option<&(String, ServerInfo)> {
        self.detect.ready()
    }
}

fn start_detect(app: &mut App) {
    let url = app.add.url.trim().to_string();
    if url.is_empty() {
        return;
    }
    crate::net::trust_host(&url, app.add.insecure);
    let http = app.http.clone();
    app.add.detect = Load::start(&app.ctx, move || backend::detect(http.as_ref(), &url));
    app.add.login = Load::Idle;
    app.add.qc = None;
}

fn config_for(app: &App, base: &str, info: &ServerInfo, username: &str) -> ServerConfig {
    let kind = info.kind.unwrap_or(ServerKind::Subsonic);
    let name = if app.add.name.trim().is_empty() {
        let product = if info.product.is_empty() {
            kind.label().to_string()
        } else {
            info.product.clone()
        };
        format!("{} ({})", crate::net::host_of(base), product)
    } else {
        app.add.name.trim().to_string()
    };
    ServerConfig {
        id: random_id(6),
        name,
        url: base.to_string(),
        kind,
        username: username.to_string(),
        insecure_tls: app.add.insecure,
    }
}

fn start_login(app: &mut App) {
    let Some((base, info)) = app.add.found().cloned() else {
        return;
    };
    let cfg = config_for(app, &base, &info, app.add.username.trim());
    let password = app.add.password.clone();
    let key = (!app.add.api_key.trim().is_empty()).then(|| app.add.api_key.trim().to_string());
    let (http, device) = (app.http.clone(), app.cfg.device_id.clone());
    app.add.login = Load::start(&app.ctx, move || {
        let (secret, _backend) = backend::sign_in(http, &cfg, &password, key.as_deref(), &device)?;
        Ok((cfg, secret))
    });
}

fn start_quick_connect(app: &mut App) {
    let Some((base, _)) = app.add.found().cloned() else {
        return;
    };
    let (http, device) = (app.http.clone(), app.cfg.device_id.clone());
    app.add.qc_start = Load::start(&app.ctx, move || {
        jellyfin::quick_connect_start(http.as_ref(), &base, &device)
    });
}

/// Poll the background steps; returns a finished sign-in to store.
fn advance(app: &mut App) -> Option<(ServerConfig, Secret)> {
    app.add.detect.poll();
    app.add.login.poll();
    app.add.qc_start.poll();
    app.add.qc_poll.poll();
    if let Load::Ready(_) = app.add.qc_start
        && let Load::Ready(qc) = std::mem::take(&mut app.add.qc_start)
    {
        app.add.qc = Some(qc);
        app.add.qc_next = Some(Instant::now());
    }
    // Ask every three seconds whether the code was approved.
    if let (Some(qc), Some(at)) = (&app.add.qc, app.add.qc_next) {
        let waiting = matches!(app.add.qc_poll, Load::Idle | Load::Ready(None));
        if waiting && Instant::now() >= at {
            let q = QuickConnect {
                secret: qc.secret.clone(),
                code: qc.code.clone(),
            };
            let (base, _) = app.add.found().cloned().unwrap_or_default();
            let (http, device) = (app.http.clone(), app.cfg.device_id.clone());
            app.add.qc_poll = Load::start(&app.ctx, move || {
                jellyfin::quick_connect_poll(http.as_ref(), &base, &device, &q)
            });
            app.add.qc_next = Some(Instant::now() + Duration::from_secs(3));
        }
        app.ctx.request_repaint_after(Duration::from_millis(500));
    }
    if let Load::Ready(Some(_)) = app.add.qc_poll
        && let Load::Ready(Some(secret)) = std::mem::take(&mut app.add.qc_poll)
        && let Some((base, info)) = app.add.found().cloned()
    {
        let cfg = config_for(app, &base, &info, "Quick Connect");
        return Some((cfg, secret));
    }
    if let Load::Ready(_) = app.add.login
        && let Load::Ready(done) = std::mem::take(&mut app.add.login)
    {
        return Some(done);
    }
    None
}

pub fn window(app: &mut App, ctx: &egui::Context) {
    if !app.show_add {
        return;
    }
    if let Some((cfg, secret)) = advance(app) {
        match app.add_server(cfg, secret) {
            Ok(()) => {
                app.add.reset();
                app.show_add = false;
                app.say("Connected");
            }
            Err(e) => {
                app.add.login = Load::Failed(format!("Could not save the credentials: {e:#}"))
            }
        }
        return;
    }
    let pal = Palette {
        ..if ctx.global_style().visuals.dark_mode {
            super::theme::DARK
        } else {
            super::theme::LIGHT
        }
    };
    let first_run = app.cfg.servers.is_empty();
    egui::Window::new("Add a server")
        .collapsible(false)
        .resizable(false)
        .anchor(Align2::CENTER_CENTER, vec2(0.0, 0.0))
        .fixed_size(vec2(440.0, 0.0))
        .show(ctx, |ui| form(app, ui, &pal, first_run));
}

fn form(app: &mut App, ui: &mut Ui, pal: &Palette, first_run: bool) {
    if first_run {
        ui.label(
            RichText::new("Connect to your music server. Undertow works with Navidrome, Gonic, Airsonic and other OpenSubsonic servers, and with Jellyfin.")
                .color(pal.weak),
        );
        ui.add_space(8.0);
    }
    ui.label("Server address");
    ui.horizontal(|ui| {
        let r = ui.add(
            egui::TextEdit::singleline(&mut app.add.url)
                .hint_text("https://music.example.com")
                .desired_width(300.0),
        );
        if r.changed() {
            app.add.detect = Load::Idle;
        }
        let busy = app.add.detect.is_busy();
        let go = ui.add_enabled(!busy, egui::Button::new("Check")).clicked()
            || (r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)));
        if go {
            start_detect(app);
        }
    });
    if ui
        .checkbox(&mut app.add.insecure, "Trust a self-signed certificate")
        .changed()
    {
        app.add.detect = Load::Idle;
    }
    match &app.add.detect {
        Load::Busy(_) => {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label("Looking for a server");
            });
        }
        Load::Failed(e) => {
            ui.label(RichText::new(e).color(pal.danger));
        }
        Load::Ready((base, info)) => {
            let what = match info.kind {
                Some(ServerKind::Jellyfin) => format!("Jellyfin {}", info.version),
                _ if info.open_subsonic => {
                    format!("{} {} (OpenSubsonic)", info.product, info.version)
                }
                _ => format!("{} {} (Subsonic API)", info.product, info.version),
            };
            ui.label(RichText::new(format!("Found {what} at {base}")).color(pal.accent));
        }
        Load::Idle => {}
    }
    if app.add.found().is_some() {
        credentials(app, ui, pal);
    }
    ui.add_space(6.0);
    ui.horizontal(|ui| {
        if !first_run && ui.button("Cancel").clicked() {
            app.acts.push(Act::ShowAddServer(false));
            app.add.reset();
        }
    });
}

fn credentials(app: &mut App, ui: &mut Ui, pal: &Palette) {
    let info = app.add.found().map(|(_, i)| i.clone()).unwrap_or_default();
    let jelly = info.kind == Some(ServerKind::Jellyfin);
    ui.add_space(6.0);
    ui.label("Name (optional)");
    ui.add(egui::TextEdit::singleline(&mut app.add.name).desired_width(f32::INFINITY));
    ui.label("User name");
    ui.add(egui::TextEdit::singleline(&mut app.add.username).desired_width(f32::INFINITY));
    ui.label("Password");
    let pw = ui.add(
        egui::TextEdit::singleline(&mut app.add.password)
            .password(true)
            .desired_width(f32::INFINITY),
    );
    if !jelly && info.api_key_auth {
        ui.label("API key (instead of a password, optional)");
        ui.add(
            egui::TextEdit::singleline(&mut app.add.api_key)
                .password(true)
                .desired_width(f32::INFINITY),
        );
    }
    ui.add_space(4.0);
    let can = (!app.add.username.trim().is_empty() && !app.add.password.is_empty())
        || !app.add.api_key.trim().is_empty();
    let busy = app.add.login.is_busy();
    ui.horizontal(|ui| {
        let sign = ui
            .add_enabled(
                can && !busy,
                egui::Button::new(RichText::new("Sign in").strong().color(pal.on_accent))
                    .fill(pal.accent),
            )
            .clicked()
            || (pw.lost_focus() && can && !busy && ui.input(|i| i.key_pressed(egui::Key::Enter)));
        if sign {
            start_login(app);
        }
        if jelly
            && info.quick_connect
            && app.add.qc.is_none()
            && !app.add.qc_start.is_busy()
            && ui.button("Use Quick Connect").clicked()
        {
            start_quick_connect(app);
        }
        if busy {
            ui.spinner();
        }
    });
    if let Some(e) = app.add.login.error() {
        ui.label(RichText::new(e).color(pal.danger));
    }
    if let Some(e) = app.add.qc_start.error() {
        ui.label(RichText::new(e).color(pal.danger));
    }
    if let Some(qc) = &app.add.qc {
        ui.add_space(6.0);
        ui.label("In Jellyfin, open Quick Connect in your user settings and enter this code:");
        ui.label(
            RichText::new(&qc.code)
                .size(30.0)
                .strong()
                .color(pal.accent),
        );
        ui.horizontal(|ui| {
            ui.spinner();
            ui.label(RichText::new("Waiting for approval").color(pal.weak));
        });
    }
}
