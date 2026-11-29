use crate::Capabilities;
use eframe::egui::{Context, ViewportCommand};
use std::sync::mpsc::{self, Receiver};
use tray_icon::{
    Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent,
    menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem},
};

#[derive(Clone, Copy, Debug)]
pub struct MutexWaitPolicy {
    pub retry_delay: std::time::Duration,
    pub timeout: std::time::Duration,
}

impl Default for MutexWaitPolicy {
    fn default() -> Self {
        Self {
            retry_delay: std::time::Duration::from_millis(250),
            timeout: std::time::Duration::from_secs(60),
        }
    }
}

pub fn wait_for_instance<T>(
    policy: MutexWaitPolicy,
    mut acquire: impl FnMut() -> Result<Option<T>, String>,
    mut now: impl FnMut() -> std::time::Instant,
    mut sleep: impl FnMut(std::time::Duration),
) -> Result<T, String> {
    if policy.retry_delay.is_zero() {
        return Err("Mutex retry delay must be greater than zero.".into());
    }
    let started = now();
    loop {
        if let Some(instance) = acquire()? {
            return Ok(instance);
        }
        let elapsed = now().saturating_duration_since(started);
        if elapsed >= policy.timeout {
            return Err(
                "Timed out waiting for the previous Xinghe Launcher instance to exit.".into(),
            );
        }
        sleep(policy.retry_delay.min(policy.timeout - elapsed));
    }
}

#[derive(Clone, Copy)]
pub enum DesktopEvent {
    Show,
    Check,
    Settings,
    Quit,
}

pub struct Desktop {
    _tray: TrayIcon,
    pub events: Receiver<DesktopEvent>,
}

pub fn icon_rgba() -> Vec<u8> {
    let logo = image::load_from_memory(include_bytes!("../assets/images/xinghe-logo-blue.png"))
        .expect("static Xinghe logo must decode")
        .thumbnail(28, 20)
        .to_rgba8();
    let mut pixels = vec![0; 32 * 32 * 4];
    let left = (32 - logo.width() as usize) / 2;
    let top = (32 - logo.height() as usize) / 2;
    for (row, source) in logo
        .as_raw()
        .chunks_exact(logo.width() as usize * 4)
        .enumerate()
    {
        let start = ((top + row) * 32 + left) * 4;
        pixels[start..start + source.len()].copy_from_slice(source);
    }
    pixels
}

impl Desktop {
    pub fn new(ctx: &Context) -> Result<Self, String> {
        let menu = Menu::new();
        let show = MenuItem::with_id("show", "Open Xinghe Launcher", true, None);
        let check = MenuItem::with_id("check", "Check for updates", true, None);
        let settings = MenuItem::with_id("settings", "Settings", true, None);
        let quit = MenuItem::with_id("quit", "Quit Xinghe Launcher", true, None);
        menu.append_items(&[
            &show,
            &check,
            &settings,
            &PredefinedMenuItem::separator(),
            &quit,
        ])
        .map_err(|e| e.to_string())?;
        let tray = TrayIconBuilder::new()
            .with_tooltip("Xinghe Launcher")
            .with_menu(Box::new(menu))
            .with_menu_on_left_click(false)
            .with_icon(Icon::from_rgba(icon_rgba(), 32, 32).map_err(|e| e.to_string())?)
            .build()
            .map_err(|e| e.to_string())?;
        let (tx, events) = mpsc::channel();
        let t = tx.clone();
        let c = ctx.clone();
        MenuEvent::set_event_handler(Some(move |e: MenuEvent| {
            let event = match e.id.as_ref() {
                "check" => DesktopEvent::Check,
                "settings" => DesktopEvent::Settings,
                "quit" => DesktopEvent::Quit,
                _ => DesktopEvent::Show,
            };
            c.send_viewport_cmd(ViewportCommand::Visible(true));
            c.send_viewport_cmd(ViewportCommand::Minimized(false));
            c.send_viewport_cmd(ViewportCommand::Focus);
            let _ = t.send(event);
            c.request_repaint();
        }));
        let c = ctx.clone();
        TrayIconEvent::set_event_handler(Some(move |e: TrayIconEvent| {
            if matches!(
                e,
                TrayIconEvent::Click {
                    button: MouseButton::Left,
                    button_state: MouseButtonState::Up,
                    ..
                }
            ) {
                c.send_viewport_cmd(ViewportCommand::Visible(true));
                c.send_viewport_cmd(ViewportCommand::Minimized(false));
                c.send_viewport_cmd(ViewportCommand::Focus);
                let _ = tx.send(DesktopEvent::Show);
                c.request_repaint();
            }
        }));
        Ok(Self {
            _tray: tray,
            events,
        })
    }
}

pub fn set_start_at_login(enabled: bool, capabilities: Capabilities) -> Result<(), String> {
    capabilities.require_package_mutation()?;
    #[cfg(windows)]
    {
        use winreg::{RegKey, enums::HKEY_CURRENT_USER};
        let (key, _) = RegKey::predef(HKEY_CURRENT_USER)
            .create_subkey(r"Software\Microsoft\Windows\CurrentVersion\Run")
            .map_err(|e| e.to_string())?;
        if enabled {
            let exe = std::env::current_exe().map_err(|e| e.to_string())?;
            key.set_value(
                "XingheLauncher",
                &format!("\"{}\" --background", exe.display()),
            )
            .map_err(|e| e.to_string())
        } else {
            match key.delete_value("XingheLauncher") {
                Ok(()) => Ok(()),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
                Err(e) => Err(e.to_string()),
            }
        }
    }
    #[cfg(not(windows))]
    {
        let _ = enabled;
        Err("Login integration is available on Windows.".into())
    }
}

pub fn notify(title: &str, body: &str, capabilities: Capabilities) -> Result<(), String> {
    capabilities.require_package_mutation()?;
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let title = title.replace('\'', "''");
        let body = body.replace('\'', "''");
        let script = format!(
            "Add-Type -AssemblyName System.Windows.Forms; Add-Type -AssemblyName System.Drawing; $n=New-Object System.Windows.Forms.NotifyIcon; $n.Icon=[System.Drawing.SystemIcons]::Information; $n.Visible=$true; $n.BalloonTipTitle='{title}'; $n.BalloonTipText='{body}'; $n.ShowBalloonTip(5000); Start-Sleep -Milliseconds 5500; $n.Dispose()"
        );
        std::thread::spawn(move || {
            let _ = std::process::Command::new("powershell.exe")
                .args([
                    "-NoProfile",
                    "-NonInteractive",
                    "-WindowStyle",
                    "Hidden",
                    "-Command",
                    &script,
                ])
                .creation_flags(0x08000000)
                .status();
        });
    }
    Ok(())
}

#[cfg(windows)]
pub struct Instance(*mut std::ffi::c_void);

#[cfg(windows)]
#[link(name = "kernel32")]
unsafe extern "system" {
    fn CreateMutexW(
        attributes: *const std::ffi::c_void,
        owner: i32,
        name: *const u16,
    ) -> *mut std::ffi::c_void;
    fn SetLastError(error: u32);
    fn GetLastError() -> u32;
    fn CloseHandle(handle: *mut std::ffi::c_void) -> i32;
}

#[cfg(windows)]
impl Instance {
    fn try_acquire() -> Result<Option<Self>, String> {
        let name: Vec<_> = "Local\\XingheLauncher-Independent-013"
            .encode_utf16()
            .chain(Some(0))
            .collect();
        // The NUL-terminated name stays alive through the Win32 call; handle is owned here.
        unsafe {
            SetLastError(0);
        }
        let handle = unsafe { CreateMutexW(std::ptr::null(), 0, name.as_ptr()) };
        if handle.is_null() {
            return Err(std::io::Error::last_os_error().to_string());
        }
        if unsafe { GetLastError() } == 183 {
            // This is only our duplicate handle, never the old process's owning handle.
            unsafe {
                CloseHandle(handle);
            }
            return Ok(None);
        }
        Ok(Some(Self(handle)))
    }

    fn focus_existing() {
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            FindWindowW, SW_RESTORE, SetForegroundWindow, ShowWindow,
        };
        let title: Vec<_> = "Xinghe Launcher".encode_utf16().chain(Some(0)).collect();
        unsafe {
            let window = FindWindowW(std::ptr::null(), title.as_ptr());
            if !window.is_null() {
                ShowWindow(window, SW_RESTORE);
                SetForegroundWindow(window);
            }
        }
    }

    pub fn acquire() -> Result<Option<Self>, String> {
        match Self::try_acquire()? {
            Some(instance) => Ok(Some(instance)),
            None => {
                Self::focus_existing();
                Ok(None)
            }
        }
    }

    pub fn acquire_after_update() -> Result<Self, String> {
        wait_for_instance(
            MutexWaitPolicy::default(),
            Self::try_acquire,
            std::time::Instant::now,
            std::thread::sleep,
        )
    }
}

#[cfg(windows)]
impl Drop for Instance {
    fn drop(&mut self) {
        unsafe {
            CloseHandle(self.0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{cell::Cell, time::Duration};

    fn policy(timeout_ms: u64) -> MutexWaitPolicy {
        MutexWaitPolicy {
            retry_delay: Duration::from_millis(100),
            timeout: Duration::from_millis(timeout_ms),
        }
    }

    #[test]
    fn native_icon_preserves_the_wide_blue_x_spacecraft_silhouette() {
        use sha2::{Digest, Sha256};

        let bytes = include_bytes!("../assets/images/xinghe-logo-blue.png");
        let digest = Sha256::digest(bytes);
        assert_eq!(
            format!("{digest:x}"),
            "34e7b93a049ddfbbea6c7f3865b575a26bb38563167d3bb97c9440535b615ef1"
        );
        let rgba = icon_rgba();
        assert_eq!(rgba.len(), 32 * 32 * 4);
        for rows in [0..4, 28..32] {
            assert!(
                rgba[rows.start * 32 * 4..rows.end * 32 * 4]
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .all(|pixel| pixel[3] == 0),
                "the landscape logo must leave transparent space above and below it"
            );
        }

        let visible: Vec<_> = rgba
            .as_chunks::<4>()
            .0
            .iter()
            .enumerate()
            .filter(|(_, pixel)| pixel[3] > 16)
            .map(|(index, _)| (index % 32, index / 32))
            .collect();
        let width = visible.iter().map(|(x, _)| *x).max().unwrap()
            - visible.iter().map(|(x, _)| *x).min().unwrap()
            + 1;
        let height = visible.iter().map(|(_, y)| *y).max().unwrap()
            - visible.iter().map(|(_, y)| *y).min().unwrap()
            + 1;
        assert!(width as f32 / height as f32 > 1.25);

        let blue = rgba
            .as_chunks::<4>()
            .0
            .iter()
            .filter(|pixel| {
                pixel[3] > 16 && pixel[2] > 128 && u16::from(pixel[2]) > u16::from(pixel[0]) * 5 / 4
            })
            .count();
        let pearl = rgba
            .as_chunks::<4>()
            .0
            .iter()
            .filter(|pixel| pixel[3] > 16 && pixel[0] > 180 && pixel[1] > 180 && pixel[2] > 180)
            .count();
        assert!(blue > 40, "the approved blue artwork must remain visible");
        assert!(pearl > 3, "the white X and spacecraft must remain visible");
    }

    #[test]
    fn app_icon_file_keeps_the_transparent_brand_logo_at_windows_sizes() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("assets/images/xinghe-logo-blue.ico");
        let bytes = std::fs::read(path).expect("Windows app icon asset must exist");
        assert!(bytes.len() >= 6, "icon directory is truncated");
        assert_eq!(&bytes[..4], &[0, 0, 1, 0]);
        let count = usize::from(u16::from_le_bytes([bytes[4], bytes[5]]));
        assert!(count >= 7, "icon must contain all Windows sizes");
        let directory = bytes
            .get(6..6 + count * 16)
            .expect("icon directory is truncated");
        let (entries, _) = directory.as_chunks::<16>();
        let entries: Vec<_> = entries.iter().collect();
        let sizes: Vec<_> = entries
            .iter()
            .map(|entry| {
                if entry[0] == 0 {
                    256
                } else {
                    usize::from(entry[0])
                }
            })
            .collect();
        for size in [16, 24, 32, 48, 64, 128, 256] {
            assert!(sizes.contains(&size), "missing {size}px icon");
        }

        for entry in entries {
            let size = if entry[0] == 0 {
                256
            } else {
                usize::from(entry[0])
            };
            let length = u32::from_le_bytes(entry[8..12].try_into().unwrap()) as usize;
            let offset = u32::from_le_bytes(entry[12..16].try_into().unwrap()) as usize;
            let frame = bytes
                .get(offset..offset + length)
                .unwrap_or_else(|| panic!("{size}px icon image is out of bounds"));
            let rgba = image::load_from_memory(frame)
                .unwrap_or_else(|error| panic!("{size}px icon image must decode: {error}"))
                .to_rgba8();
            let side = u32::try_from(size).expect("Windows icon size must fit in u32");
            assert_eq!(
                rgba.dimensions(),
                (side, side),
                "{size}px icon must be square"
            );
            assert!(
                rgba.pixels().any(|pixel| pixel.0[3] == 0),
                "{size}px icon must preserve transparency"
            );

            let visible: Vec<_> = rgba
                .enumerate_pixels()
                .filter(|(_, _, pixel)| pixel.0[3] > 16)
                .map(|(x, y, _)| (x, y))
                .collect();
            assert!(!visible.is_empty(), "{size}px icon artwork is missing");
            let min_x = visible.iter().map(|(x, _)| *x).min().unwrap();
            let max_x = visible.iter().map(|(x, _)| *x).max().unwrap();
            let min_y = visible.iter().map(|(_, y)| *y).min().unwrap();
            let max_y = visible.iter().map(|(_, y)| *y).max().unwrap();
            let width = max_x - min_x + 1;
            let height = max_y - min_y + 1;
            assert!(
                width as f32 / height as f32 > 1.25,
                "{size}px icon must preserve the wide X-spacecraft silhouette"
            );

            let blue = rgba
                .pixels()
                .filter(|pixel| {
                    pixel.0[3] > 16
                        && pixel.0[2] > 128
                        && u16::from(pixel.0[2]) > u16::from(pixel.0[0]) * 5 / 4
                })
                .count();
            let pearl = rgba
                .pixels()
                .filter(|pixel| {
                    pixel.0[3] > 16 && pixel.0[0] > 180 && pixel.0[1] > 180 && pixel.0[2] > 180
                })
                .count();
            assert!(blue > 0, "{size}px icon lost the approved blue artwork");
            assert!(pearl > 0, "{size}px icon lost the white X and spacecraft");
        }
    }

    #[test]
    fn mutex_wait_retries_acquisition_without_focusing_the_old_window() {
        let clock = Cell::new(std::time::Instant::now());
        let started = clock.get();
        let mut attempts = 0;
        let instance = wait_for_instance(
            policy(1_000),
            || {
                attempts += 1;
                Ok((attempts == 3).then_some(7u8))
            },
            || clock.get(),
            |delay| clock.set(clock.get() + delay),
        )
        .unwrap();
        assert_eq!(instance, 7);
        assert_eq!(attempts, 3);
        assert_eq!(
            clock.get().duration_since(started),
            Duration::from_millis(200)
        );
    }

    #[test]
    fn mutex_wait_stops_at_its_timeout() {
        let clock = Cell::new(std::time::Instant::now());
        let started = clock.get();
        let mut attempts = 0;
        let error = wait_for_instance(
            policy(250),
            || {
                attempts += 1;
                Ok(None::<u8>)
            },
            || clock.get(),
            |delay| clock.set(clock.get() + delay),
        )
        .unwrap_err();
        assert!(error.contains("Timed out"));
        assert_eq!(attempts, 4);
        assert_eq!(
            clock.get().duration_since(started),
            Duration::from_millis(250)
        );
    }

    #[test]
    fn mutex_wait_does_not_sleep_when_the_mutex_is_already_free() {
        let clock = Cell::new(std::time::Instant::now());
        let started = clock.get();
        let mut sleeps = 0;
        let instance = wait_for_instance(
            policy(250),
            || Ok(Some(11u8)),
            || clock.get(),
            |_| sleeps += 1,
        )
        .unwrap();
        assert_eq!(instance, 11);
        assert_eq!(sleeps, 0);
        assert_eq!(clock.get(), started);
    }

    #[test]
    fn mutex_wait_does_not_retry_operating_system_errors() {
        let clock = Cell::new(std::time::Instant::now());
        let mut attempts = 0;
        let error = wait_for_instance(
            policy(250),
            || {
                attempts += 1;
                Err::<Option<u8>, _>("CreateMutex failed".to_string())
            },
            || clock.get(),
            |_| panic!("errors must not be retried"),
        )
        .unwrap_err();
        assert_eq!(error, "CreateMutex failed");
        assert_eq!(attempts, 1);
    }
}
