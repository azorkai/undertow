// Console output (--version, --devices, --probe) needs a console; the GUI does not want one.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

use std::ffi::c_void;

use undertow::app::{App, Options};
use undertow::ui;

const HELP: &str = "Undertow - a native music player for OpenSubsonic and Jellyfin servers

Usage: undertow [OPTION]

  (no option)                        open the player
  --version                          print the version
  --devices                          list audio output devices (opens nothing)
  --device-formats [DEVICE]          Windows: sample formats the device accepts in exclusive mode
  --probe-file PATH [SECONDS]        decode a local file into a silent test sink
  --probe-server URL USER PASSWORD [SECONDS]
                                     sign in, play the first track into a silent test sink
  --write-icon PATH [SIZE]           write the application icon as a PNG
  --help                             this text
";

#[cfg(windows)]
fn attach_console() {
    use windows_sys::Win32::System::Console::{ATTACH_PARENT_PROCESS, AttachConsole};
    // SAFETY: plain Win32 call without pointers; failure just means there is no parent console.
    unsafe {
        AttachConsole(ATTACH_PARENT_PROCESS);
    }
}

#[cfg(not(windows))]
fn attach_console() {}

fn cli(args: &[String]) -> Option<i32> {
    let first = args.first()?.as_str();
    attach_console();
    let num = |i: usize, default: f64| args.get(i).and_then(|s| s.parse().ok()).unwrap_or(default);
    Some(match first {
        "--version" | "-V" => {
            println!("undertow {}", env!("CARGO_PKG_VERSION"));
            0
        }
        "--help" | "-h" => {
            print!("{HELP}");
            0
        }
        "--devices" => {
            let devices = undertow::audio::output::list_devices();
            if devices.is_empty() {
                println!("no output devices found");
            }
            for d in devices {
                println!(
                    "{}{}",
                    d.name,
                    if d.is_default { "  (default)" } else { "" }
                );
            }
            0
        }
        "--device-formats" => device_formats(args.get(1).map(String::as_str)),
        "--probe-file" => match args.get(1) {
            Some(p) => report(undertow::probe::probe_file(p, num(2, 5.0))),
            None => usage("--probe-file PATH [SECONDS]"),
        },
        "--probe-server" => match (args.get(1), args.get(2), args.get(3)) {
            (Some(u), Some(n), Some(p)) => {
                report(undertow::probe::probe_server(u, n, p, num(4, 8.0)))
            }
            _ => usage("--probe-server URL USER PASSWORD [SECONDS]"),
        },
        "--write-icon" => match args.get(1) {
            Some(path) => match std::fs::write(path, undertow::icon::png(num(2, 256.0) as u32)) {
                Ok(()) => 0,
                Err(e) => {
                    eprintln!("cannot write {path}: {e}");
                    1
                }
            },
            None => usage("--write-icon PATH [SIZE]"),
        },
        other => {
            eprintln!("unknown option {other}\n\n{HELP}");
            2
        }
    })
}

fn usage(s: &str) -> i32 {
    eprintln!("usage: undertow {s}");
    2
}

fn report(r: anyhow::Result<undertow::probe::PlayReport>) -> i32 {
    match r {
        Ok(r) => {
            println!("{}", r.summary());
            0
        }
        Err(e) => {
            eprintln!("failed: {e:#}");
            1
        }
    }
}

#[cfg(windows)]
fn device_formats(device: Option<&str>) -> i32 {
    match undertow::audio::output::exclusive::query_formats(device) {
        Ok(lines) => {
            for l in lines {
                println!("{l}");
            }
            0
        }
        Err(e) => {
            eprintln!("failed: {e:#}");
            1
        }
    }
}

#[cfg(not(windows))]
fn device_formats(_device: Option<&str>) -> i32 {
    eprintln!("exclusive mode is only available on Windows");
    1
}

fn hwnd_of(cc: &eframe::CreationContext<'_>) -> Option<*mut c_void> {
    use raw_window_handle::{HasWindowHandle as _, RawWindowHandle};
    match cc.window_handle().ok()?.as_raw() {
        RawWindowHandle::Win32(h) => Some(h.hwnd.get() as *mut c_void),
        _ => None,
    }
}

struct Shell {
    app: App,
}

impl eframe::App for Shell {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        ui::draw(&mut self.app, ui);
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        self.app.shutdown();
    }
}

fn main() -> eframe::Result {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let Some(code) = cli(&args) {
        std::process::exit(code);
    }
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("warn")).init();
    let icon = egui::IconData {
        rgba: undertow::icon::rgba(256),
        width: 256,
        height: 256,
    };
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("Undertow")
            .with_app_id("undertow")
            .with_inner_size([1180.0, 760.0])
            .with_min_inner_size([860.0, 560.0])
            .with_icon(icon),
        ..Default::default()
    };
    eframe::run_native(
        "Undertow",
        options,
        Box::new(|cc| {
            let hwnd = hwnd_of(cc);
            let app = App::new(&cc.egui_ctx, Options::real(hwnd));
            cc.egui_ctx
                .set_zoom_factor(app.cfg.settings.ui_scale.clamp(0.75, 2.0));
            Ok(Box::new(Shell { app }))
        }),
    )
}
