#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod catalog;
mod desktop;
// Task 7 keeps RollingLog and write_snapshot for its inline tests. They share
// this production module, so only non-test builds need the dead-code allowance.
#[cfg_attr(not(test), allow(dead_code))]
mod diagnostics;
mod i18n;
mod scheduler;
mod style;
mod ui;
mod updater;

use eframe::egui;
use std::path::PathBuf;
use xinghe_launcher::Capabilities;

#[derive(Default)]
pub struct Options {
    pub screenshot: Option<PathBuf>,
    pub view: Option<String>,
    pub theme: Option<String>,
    pub language: Option<String>,
    pub width: Option<f32>,
    pub height: Option<f32>,
    pub offline: bool,
    pub background: bool,
    pub smoke: bool,
    pub after_update: bool,
    pub quit: bool,
}

impl Options {
    pub fn diagnostic(&self) -> bool {
        self.screenshot.is_some() || self.smoke
    }

    pub fn capabilities(&self) -> Capabilities {
        if self.diagnostic() {
            Capabilities::diagnostic()
        } else {
            Capabilities::ordinary(self.offline)
        }
    }
}

fn parse() -> Result<Options, String> {
    parse_from(std::env::args().skip(1))
}

fn parse_from(args: impl IntoIterator<Item = String>) -> Result<Options, String> {
    let mut o = Options::default();
    let mut args = args.into_iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--screenshot" => {
                o.screenshot = Some(PathBuf::from(
                    args.next().ok_or("--screenshot needs a PNG path")?,
                ))
            }
            "--view" => {
                o.view = Some(
                    args.next()
                        .ok_or("--view needs grid, table, settings or an app ID")?,
                )
            }
            "--theme" => o.theme = Some(args.next().ok_or("--theme needs light, dark or system")?),
            "--language" => {
                o.language = Some(args.next().ok_or("--language needs a language code")?)
            }
            "--width" => {
                o.width = Some(
                    args.next()
                        .ok_or("--width needs points")?
                        .parse()
                        .map_err(|_| "Invalid width")?,
                )
            }
            "--height" => {
                o.height = Some(
                    args.next()
                        .ok_or("--height needs points")?
                        .parse()
                        .map_err(|_| "Invalid height")?,
                )
            }
            "--offline" => o.offline = true,
            "--background" => o.background = true,
            "--smoke" => o.smoke = true,
            "--after-update" => o.after_update = true,
            "--quit" => o.quit = true,
            "--help" | "-h" => {
                println!(
                    "Xinghe Launcher\n  --screenshot <file.png>  Render 120 frames, capture and exit\n  --view grid|table|settings|<app-id>\n  --theme light|dark|system  --language <code>\n  --width <points> --height <points>\n  --offline  --background  --smoke (bounded UI interaction check)\n  --after-update (internal relaunch; waits for the previous instance)\n  --quit (ask the running launcher to save and exit)\nScreenshot and smoke modes use isolated, read-only diagnostic state.\nSet XINGHE_DATA_DIR to isolate saved state in ordinary mode."
                );
                std::process::exit(0);
            }
            _ => return Err(format!("Unknown option: {arg}")),
        }
    }
    if o.width.is_some_and(|v| !v.is_finite() || v < 720.0)
        || o.height.is_some_and(|v| !v.is_finite() || v < 500.0)
    {
        return Err("Minimum window size is 720 × 500.".into());
    }
    o.offline |= o.screenshot.is_some() || o.smoke;
    Ok(o)
}

fn log_process_start(options: &Options) {
    log::info!(
        target: "lifecycle",
        "process_started version={} offline={} background={} after_update={}",
        env!("CARGO_PKG_VERSION"),
        options.offline,
        options.background,
        options.after_update
    );
}

pub(crate) fn log_quit_request(source: &'static str) {
    log::info!(target: "desktop", "quit_requested source={source}");
}

fn initialize_logging(options: &Options) {
    if options.diagnostic() {
        return;
    }
    let data_dir = xinghe_launcher::model::data_dir();
    if let Err(error) = diagnostics::init(&data_dir) {
        log_process_start(options);
        log::warn!(target: "diagnostics", "logger_init_failed error={error}");
    } else {
        log_process_start(options);
    }
}

fn main() -> eframe::Result<()> {
    let options = match parse() {
        Ok(o) => o,
        Err(e) => {
            eprintln!("{e}");
            std::process::exit(2)
        }
    };
    initialize_logging(&options);
    #[cfg(windows)]
    if options.quit {
        log_quit_request("cli");
        if let Err(error) = desktop::Instance::request_quit() {
            eprintln!("{error}");
            std::process::exit(1);
        }
        return Ok(());
    }
    #[cfg(not(windows))]
    if options.quit {
        eprintln!("Graceful shutdown is available on Windows.");
        std::process::exit(1);
    }
    #[cfg(windows)]
    let (_instance, desktop_events) = if options.after_update && !options.diagnostic() {
        match desktop::Instance::acquire_after_update() {
            Ok((instance, events)) => (Some(instance), Some(events)),
            Err(error) => {
                return Err(eframe::Error::AppCreation(Box::new(std::io::Error::other(
                    error,
                ))));
            }
        }
    } else if options.screenshot.is_none() && !options.smoke {
        match desktop::Instance::acquire() {
            Ok(Some((instance, events))) => (Some(instance), Some(events)),
            Ok(None) => return Ok(()),
            Err(error) => {
                return Err(eframe::Error::AppCreation(Box::new(std::io::Error::other(
                    error,
                ))));
            }
        }
    } else {
        (None, None)
    };
    #[cfg(not(windows))]
    let desktop_events = None;
    let native = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("Xinghe Launcher")
            .with_inner_size([
                options.width.unwrap_or(1120.0),
                options.height.unwrap_or(760.0),
            ])
            .with_min_inner_size([720.0, 500.0])
            .with_decorations(false)
            .with_resizable(true)
            .with_icon(egui::IconData {
                rgba: desktop::icon_rgba(),
                width: 32,
                height: 32,
            }),
        renderer: eframe::Renderer::Glow,
        centered: true,
        persist_window: false,
        ..Default::default()
    };
    eframe::run_native(
        "Xinghe Launcher",
        native,
        Box::new(move |cc| Ok(Box::new(ui::Launcher::new(cc, options, desktop_events)?))),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_internal_after_update_mode() {
        let options = parse_from(["--after-update".to_string()]).unwrap();
        assert!(options.after_update);
    }

    #[test]
    fn parses_quit_mode_without_starting_the_ui() {
        let options = parse_from(["--quit".to_string()]).unwrap();
        assert!(options.quit);
        assert!(!options.diagnostic());
    }

    fn args(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| (*value).to_owned()).collect()
    }

    #[test]
    fn screenshot_forces_offline_regardless_of_argument_order() {
        for values in [
            &["--screenshot", "capture.png"][..],
            &["--offline", "--screenshot", "capture.png"][..],
            &["--screenshot", "capture.png", "--offline"][..],
        ] {
            let options = parse_from(args(values)).unwrap();
            assert!(options.offline, "arguments: {values:?}");
            assert_eq!(options.screenshot, Some(PathBuf::from("capture.png")));
        }
    }

    #[test]
    fn smoke_forces_offline_regardless_of_argument_order() {
        for values in [
            &["--smoke"][..],
            &["--offline", "--smoke"][..],
            &["--smoke", "--offline"][..],
        ] {
            let options = parse_from(args(values)).unwrap();
            assert!(options.offline, "arguments: {values:?}");
            assert!(options.smoke);
        }
    }

    #[test]
    fn ordinary_modes_keep_their_explicit_offline_choice() {
        assert!(!parse_from(args(&[])).unwrap().offline);
        assert!(parse_from(args(&["--offline"])).unwrap().offline);
    }

    #[test]
    fn diagnostic_options_always_select_diagnostic_capabilities() {
        for values in [
            &["--screenshot", "capture.png"][..],
            &["--smoke"][..],
            &["--smoke", "--screenshot", "capture.png"][..],
        ] {
            let options = parse_from(args(values)).unwrap();
            assert!(options.diagnostic(), "arguments: {values:?}");
            assert_eq!(options.capabilities(), Capabilities::diagnostic());
        }
    }

    #[test]
    fn ordinary_options_select_capabilities_from_offline_mode() {
        assert_eq!(
            parse_from(args(&[])).unwrap().capabilities(),
            Capabilities::ordinary(false)
        );
        assert_eq!(
            parse_from(args(&["--offline"])).unwrap().capabilities(),
            Capabilities::ordinary(true)
        );
    }

    fn run_startup_child(mode: &str, data_dir: &std::path::Path) {
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "tests::task8_startup_child", "--nocapture"])
            .env("XINGHE_TASK8_STARTUP_CHILD", mode)
            .env("XINGHE_DATA_DIR", data_dir)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "startup child {mode} failed\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }

    #[test]
    fn diagnostic_modes_do_not_initialize_logging_or_touch_user_data() {
        let temp = tempfile::tempdir().unwrap();
        std::fs::write(temp.path().join("state.json"), b"unchanged").unwrap();

        run_startup_child("diagnostic", temp.path());

        assert_eq!(
            std::fs::read(temp.path().join("state.json")).unwrap(),
            b"unchanged"
        );
        assert!(!temp.path().join("logs").exists());
        assert!(!temp.path().join("diagnostics").exists());
    }

    #[test]
    fn ordinary_logging_initialization_failure_is_nonfatal() {
        let temp = tempfile::tempdir().unwrap();
        let blocked = temp.path().join("blocked");
        std::fs::write(&blocked, b"not a directory").unwrap();

        run_startup_child("blocked", &blocked);

        assert!(!blocked.join("logs").exists());
    }

    #[test]
    fn ordinary_log_smoke_uses_startup_quit_helpers_and_redacts() {
        let temp = tempfile::tempdir().unwrap();
        let data = temp.path().to_path_buf();

        run_startup_child("ordinary", &data);

        let log = std::fs::read_to_string(data.join("logs/launcher.log")).unwrap();
        let started = log.find("process_started").expect("missing process start");
        let quit = log.find("quit_requested").expect("missing quit request");
        let redaction = log
            .find("smoke_redaction")
            .expect("missing redaction smoke marker");
        assert!(started < quit && quit < redaction, "log order:\n{log}");
        assert!(log.contains(env!("CARGO_PKG_VERSION")), "{log}");
        assert!(log.contains("<redacted>"), "{log}");
        assert!(!log.contains("task8-redaction-sentinel"), "{log}");
        assert!(!log.contains(&data.display().to_string()), "{log}");
    }

    #[test]
    fn task8_startup_child() {
        let Some(mode) = std::env::var_os("XINGHE_TASK8_STARTUP_CHILD") else {
            return;
        };
        let mode = mode.to_string_lossy().into_owned();
        let data = xinghe_launcher::model::data_dir();
        match mode.as_str() {
            "diagnostic" => {
                for values in [&["--screenshot", "capture.png"][..], &["--smoke"][..]] {
                    let options = parse_from(args(values)).unwrap();
                    initialize_logging(&options);
                    assert_eq!(diagnostics::status(), diagnostics::LoggerStatus::default());
                }
                assert!(!data.join("logs").exists());
            }
            "blocked" => {
                initialize_logging(&parse_from(args(&[])).unwrap());
                let status = diagnostics::status();
                assert!(!status.initialized);
                assert!(status.last_error.is_some());
            }
            "ordinary" => {
                initialize_logging(&parse_from(args(&[])).unwrap());
                assert!(diagnostics::status().initialized);
                log_quit_request("cli");
                log::warn!(
                    target: "diagnostics",
                    "smoke_redaction data_dir={} token=task8-redaction-sentinel",
                    data.display()
                );
            }
            other => panic!("unknown startup child mode: {other}"),
        }
    }
}
