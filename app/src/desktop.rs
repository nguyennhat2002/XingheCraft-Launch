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
    let mut pixels = vec![0; 32 * 32 * 4];
    for y in 0..32 {
        for x in 0..32 {
            let dx = (x as f32 - 15.5).abs();
            let dy = (y as f32 - 15.5).abs();
            let star = (dx / 12.0 + dy / 3.5 <= 1.0) || (dx / 3.5 + dy / 12.0 <= 1.0);
            let color = if star {
                [250, 249, 246, 255]
            } else if dx * dx + dy * dy < 240.0 {
                [45, 129, 255, 255]
            } else {
                [0, 0, 0, 0]
            };
            pixels[(y * 32 + x) * 4..(y * 32 + x + 1) * 4].copy_from_slice(&color);
        }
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

pub fn system_dark() -> bool {
    #[cfg(windows)]
    {
        use winreg::{RegKey, enums::HKEY_CURRENT_USER};
        RegKey::predef(HKEY_CURRENT_USER)
            .open_subkey(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize")
            .and_then(|k| k.get_value::<u32, _>("AppsUseLightTheme"))
            .unwrap_or(1)
            == 0
    }
    #[cfg(not(windows))]
    {
        false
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
