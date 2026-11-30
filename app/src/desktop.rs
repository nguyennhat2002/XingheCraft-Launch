use crate::Capabilities;
use eframe::egui::{Context, ViewportCommand};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
    mpsc::{self, Receiver, Sender},
};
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
            timeout: std::time::Duration::from_secs(10),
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

#[derive(Clone, Copy, Debug)]
pub struct ActivationPolicy {
    pub retry_delay: std::time::Duration,
    pub timeout: std::time::Duration,
}

impl Default for ActivationPolicy {
    fn default() -> Self {
        Self {
            retry_delay: std::time::Duration::from_millis(100),
            timeout: std::time::Duration::from_secs(5),
        }
    }
}

fn activate_existing_with(
    policy: ActivationPolicy,
    message: u32,
    mut find: impl FnMut() -> Option<isize>,
    mut send: impl FnMut(isize, u32) -> bool,
    mut now: impl FnMut() -> std::time::Instant,
    mut sleep: impl FnMut(std::time::Duration),
) -> Result<(), String> {
    if policy.retry_delay.is_zero() {
        return Err("Activation retry delay must be greater than zero.".into());
    }
    let started = now();
    log::info!(target: "desktop", "ipc_activation_started message={message}");
    loop {
        if let Some(window) = find()
            && send(window, message)
        {
            log::info!(target: "desktop", "ipc_activation_succeeded message={message}");
            return Ok(());
        }
        let elapsed = now().saturating_duration_since(started);
        if elapsed >= policy.timeout {
            let error = "Could not activate the existing Xinghe Launcher window.".to_owned();
            log::warn!(target: "desktop", "ipc_activation_failed message={message} error={error}");
            return Err(error);
        }
        sleep(policy.retry_delay.min(policy.timeout - elapsed));
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DesktopEvent {
    Show,
    Check,
    Settings,
    Quit,
}

pub struct IpcEvents {
    pub events: Receiver<DesktopEvent>,
    pub quit_requested: Arc<AtomicBool>,
    pub show_requested: Arc<AtomicBool>,
}

#[cfg(windows)]
struct IpcSender {
    events: Sender<DesktopEvent>,
    quit_requested: Arc<AtomicBool>,
    show_requested: Arc<AtomicBool>,
    released: Arc<AtomicBool>,
}

#[cfg(windows)]
fn release_creation_resource<T>(resource: *mut T, released: &AtomicBool) {
    if !resource.is_null() && !released.swap(true, Ordering::AcqRel) {
        unsafe {
            drop(Box::from_raw(resource));
        }
    }
}

#[cfg(windows)]
const WM_APP_SHOW: u32 = windows_sys::Win32::UI::WindowsAndMessaging::WM_APP + 1;
#[cfg(windows)]
const WM_APP_QUIT: u32 = windows_sys::Win32::UI::WindowsAndMessaging::WM_APP + 2;

#[cfg(windows)]
fn ipc_class_name() -> Vec<u16> {
    #[cfg(test)]
    let name = format!("XingheLauncher.Ipc.Test.{}", std::process::id());
    #[cfg(not(test))]
    let name = "XingheLauncher.Ipc.013".to_owned();
    name.encode_utf16().chain(Some(0)).collect()
}

#[cfg(windows)]
#[link(name = "user32")]
unsafe extern "system" {
    fn RegisterClassW(class: *const windows_sys::Win32::UI::WindowsAndMessaging::WNDCLASSW) -> u16;
    fn CreateWindowExW(
        ex_style: u32,
        class_name: *const u16,
        window_name: *const u16,
        style: u32,
        x: i32,
        y: i32,
        width: i32,
        height: i32,
        parent: windows_sys::Win32::Foundation::HWND,
        menu: windows_sys::Win32::UI::WindowsAndMessaging::HMENU,
        instance: windows_sys::Win32::Foundation::HINSTANCE,
        param: *mut std::ffi::c_void,
    ) -> windows_sys::Win32::Foundation::HWND;
    fn DefWindowProcW(
        window: windows_sys::Win32::Foundation::HWND,
        message: u32,
        wparam: windows_sys::Win32::Foundation::WPARAM,
        lparam: windows_sys::Win32::Foundation::LPARAM,
    ) -> windows_sys::Win32::Foundation::LRESULT;
    fn TranslateMessage(message: *const windows_sys::Win32::UI::WindowsAndMessaging::MSG) -> i32;
    fn DispatchMessageW(
        message: *const windows_sys::Win32::UI::WindowsAndMessaging::MSG,
    ) -> windows_sys::Win32::Foundation::LRESULT;
    fn DestroyWindow(window: windows_sys::Win32::Foundation::HWND) -> i32;
    fn PostQuitMessage(exit_code: i32);
    fn GetWindowLongPtrW(window: windows_sys::Win32::Foundation::HWND, index: i32) -> isize;
    fn SetWindowLongPtrW(
        window: windows_sys::Win32::Foundation::HWND,
        index: i32,
        value: isize,
    ) -> isize;
    fn GetModuleHandleW(name: *const u16) -> windows_sys::Win32::Foundation::HMODULE;
}

#[cfg(windows)]
unsafe extern "system" fn ipc_window_proc(
    window: windows_sys::Win32::Foundation::HWND,
    message: u32,
    _wparam: windows_sys::Win32::Foundation::WPARAM,
    lparam: windows_sys::Win32::Foundation::LPARAM,
) -> windows_sys::Win32::Foundation::LRESULT {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CREATESTRUCTW, GWLP_USERDATA, WM_CLOSE, WM_NCCREATE, WM_NCDESTROY,
    };
    unsafe {
        match message {
            WM_NCCREATE => {
                let create = &*(lparam as *const CREATESTRUCTW);
                SetWindowLongPtrW(window, GWLP_USERDATA, create.lpCreateParams as isize);
                1
            }
            WM_APP_SHOW | WM_APP_QUIT => {
                let sender = GetWindowLongPtrW(window, GWLP_USERDATA) as *mut IpcSender;
                if !sender.is_null() {
                    if message == WM_APP_QUIT {
                        log::info!(target: "desktop", "ipc_quit_received");
                        (*sender).quit_requested.store(true, Ordering::Release);
                        let _ = (*sender).events.send(DesktopEvent::Quit);
                        request_main_window_close();
                    } else {
                        log::info!(target: "desktop", "ipc_show_received");
                        (*sender).show_requested.store(true, Ordering::Release);
                        let _ = (*sender).events.send(DesktopEvent::Show);
                        focus_main_window();
                    }
                }
                1
            }
            WM_CLOSE => {
                DestroyWindow(window);
                PostQuitMessage(0);
                0
            }
            WM_NCDESTROY => {
                let sender = GetWindowLongPtrW(window, GWLP_USERDATA) as *mut IpcSender;
                SetWindowLongPtrW(window, GWLP_USERDATA, 0);
                if !sender.is_null() {
                    let released = (*sender).released.clone();
                    release_creation_resource(sender, &released);
                }
                0
            }
            _ => DefWindowProcW(window, message, _wparam, lparam),
        }
    }
}

#[cfg(windows)]
fn create_ipc_shutdown_event() -> Result<windows_sys::Win32::Foundation::HANDLE, String> {
    use windows_sys::Win32::System::Threading::CreateEventW;

    let handle = unsafe { CreateEventW(std::ptr::null(), 0, 0, std::ptr::null()) };
    if handle.is_null() {
        Err(format!(
            "Could not create IPC shutdown event: {}",
            std::io::Error::last_os_error()
        ))
    } else {
        Ok(handle)
    }
}

#[cfg(windows)]
struct IpcShutdownEvent(windows_sys::Win32::Foundation::HANDLE);

#[cfg(windows)]
impl Drop for IpcShutdownEvent {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                windows_sys::Win32::Foundation::CloseHandle(self.0);
            }
        }
    }
}

#[cfg(windows)]
fn wait_for_ipc_ready(
    ready_rx: Receiver<Result<(isize, u32), String>>,
    shutdown: IpcShutdownEvent,
) -> Result<(windows_sys::Win32::Foundation::HWND, u32, IpcShutdownEvent), String> {
    let (window, thread_id) = ready_rx
        .recv()
        .map_err(|_| "IPC window thread stopped before it was ready.".to_string())??;
    Ok((
        window as windows_sys::Win32::Foundation::HWND,
        thread_id,
        shutdown,
    ))
}

#[cfg(windows)]
pub struct IpcWindow {
    window: windows_sys::Win32::Foundation::HWND,
    thread_id: u32,
    shutdown: IpcShutdownEvent,
    thread: Option<std::thread::JoinHandle<()>>,
}

#[cfg(windows)]
impl IpcWindow {
    pub fn new() -> Result<(Self, IpcEvents), String> {
        let class_name = ipc_class_name();
        let (sender, events) = mpsc::channel();
        let quit_requested = Arc::new(AtomicBool::new(false));
        let thread_quit_requested = Arc::clone(&quit_requested);
        let show_requested = Arc::new(AtomicBool::new(false));
        let thread_show_requested = Arc::clone(&show_requested);
        let released = Arc::new(AtomicBool::new(false));
        let thread_released = Arc::clone(&released);
        let (ready_tx, ready_rx) = mpsc::channel();
        let shutdown = IpcShutdownEvent(create_ipc_shutdown_event()?);
        let thread_shutdown = shutdown.0 as usize;
        let thread_class_name = class_name.clone();
        let thread = std::thread::spawn(move || {
            use std::ffi::c_void;
            use windows_sys::Win32::{
                Foundation::{HANDLE, WAIT_FAILED, WAIT_OBJECT_0},
                System::Threading::INFINITE,
                UI::WindowsAndMessaging::{
                    HWND_MESSAGE, MSG, MsgWaitForMultipleObjects, PM_REMOVE, PeekMessageW,
                    QS_ALLINPUT, WM_QUIT, WNDCLASSW, WS_OVERLAPPED,
                },
            };
            unsafe {
                let instance = GetModuleHandleW(std::ptr::null());
                let class = WNDCLASSW {
                    lpfnWndProc: Some(ipc_window_proc),
                    hInstance: instance,
                    lpszClassName: thread_class_name.as_ptr(),
                    ..Default::default()
                };
                if RegisterClassW(&class) == 0
                    && std::io::Error::last_os_error().raw_os_error() != Some(1410)
                {
                    let _ = ready_tx.send(Err(format!(
                        "Could not register IPC window class: {}",
                        std::io::Error::last_os_error()
                    )));
                    return;
                }
                let create_param = Box::into_raw(Box::new(IpcSender {
                    events: sender,
                    quit_requested: thread_quit_requested,
                    show_requested: thread_show_requested,
                    released: thread_released,
                })) as *mut c_void;
                let window = CreateWindowExW(
                    0,
                    thread_class_name.as_ptr(),
                    thread_class_name.as_ptr(),
                    WS_OVERLAPPED,
                    0,
                    0,
                    0,
                    0,
                    HWND_MESSAGE,
                    std::ptr::null_mut(),
                    instance,
                    create_param,
                );
                if window.is_null() {
                    release_creation_resource(create_param as *mut IpcSender, &released);
                    let _ = ready_tx.send(Err(format!(
                        "Could not create IPC window: {}",
                        std::io::Error::last_os_error()
                    )));
                    return;
                }
                let _ = ready_tx.send(Ok((window as isize, GetCurrentThreadId())));
                let shutdown = thread_shutdown as HANDLE;
                let mut message = MSG::default();
                'messages: loop {
                    let wait = MsgWaitForMultipleObjects(1, &shutdown, 0, INFINITE, QS_ALLINPUT);
                    match wait {
                        WAIT_OBJECT_0 => break,
                        value if value == WAIT_OBJECT_0 + 1 => {
                            while PeekMessageW(&mut message, std::ptr::null_mut(), 0, 0, PM_REMOVE)
                                != 0
                            {
                                if message.message == WM_QUIT {
                                    break 'messages;
                                }
                                TranslateMessage(&message);
                                DispatchMessageW(&message);
                            }
                        }
                        WAIT_FAILED => break,
                        _ => break,
                    }
                }
                DestroyWindow(window);
            }
        });
        let (window, thread_id, shutdown) = wait_for_ipc_ready(ready_rx, shutdown)?;
        Ok((
            Self {
                window,
                thread_id,
                shutdown,
                thread: Some(thread),
            },
            IpcEvents {
                events,
                quit_requested,
                show_requested,
            },
        ))
    }
}

#[cfg(windows)]
impl Drop for IpcWindow {
    fn drop(&mut self) {
        use windows_sys::Win32::{
            System::Threading::SetEvent,
            UI::WindowsAndMessaging::{PostMessageW, PostThreadMessageW, WM_CLOSE, WM_QUIT},
        };
        unsafe {
            if PostMessageW(self.window, WM_CLOSE, 0, 0) == 0 {
                let _ = PostThreadMessageW(self.thread_id, WM_QUIT, 0, 0);
            }
            let _ = SetEvent(self.shutdown.0);
        }
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

#[cfg(windows)]
fn find_ipc_window() -> Option<isize> {
    use windows_sys::Win32::UI::WindowsAndMessaging::FindWindowW;
    let class_name = ipc_class_name();
    unsafe {
        let window = FindWindowW(class_name.as_ptr(), std::ptr::null());
        (!window.is_null()).then_some(window as isize)
    }
}

#[cfg(windows)]
fn post_ipc_message(window: isize, message: u32) -> bool {
    use windows_sys::Win32::{Foundation::HWND, UI::WindowsAndMessaging::PostMessageW};
    unsafe { PostMessageW(window as HWND, message, 0, 0) != 0 }
}

#[cfg(windows)]
fn main_window_title() -> &'static str {
    #[cfg(test)]
    {
        "Xinghe Launcher Test"
    }
    #[cfg(not(test))]
    {
        "Xinghe Launcher"
    }
}

#[cfg(windows)]
fn find_main_window() -> Option<windows_sys::Win32::Foundation::HWND> {
    use windows_sys::Win32::{
        Foundation::{HWND, LPARAM},
        UI::WindowsAndMessaging::{EnumWindows, GetWindowTextW, GetWindowThreadProcessId},
    };

    struct Search {
        process_id: u32,
        title: Vec<u16>,
        found: Option<HWND>,
    }

    unsafe extern "system" fn enumerate(window: HWND, lparam: LPARAM) -> i32 {
        let search = unsafe { &mut *(lparam as *mut Search) };
        let mut process_id = 0;
        unsafe {
            GetWindowThreadProcessId(window, &mut process_id);
            if process_id == search.process_id {
                let mut title = [0_u16; 128];
                let length = GetWindowTextW(window, title.as_mut_ptr(), title.len() as i32);
                if length > 0 && title[..length as usize] == search.title[..] {
                    search.found = Some(window);
                    return 0;
                }
            }
        }
        1
    }

    let mut search = Search {
        process_id: unsafe { GetCurrentProcessId() },
        title: main_window_title().encode_utf16().collect(),
        found: None,
    };
    unsafe {
        EnumWindows(Some(enumerate), (&mut search as *mut Search) as isize);
    }
    search.found
}

#[cfg(windows)]
fn focus_main_window() {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        SW_RESTORE, SetForegroundWindow, ShowWindow,
    };
    if let Some(window) = find_main_window() {
        unsafe {
            ShowWindow(window, SW_RESTORE);
            SetForegroundWindow(window);
        }
    }
}

#[cfg(windows)]
fn request_main_window_close() {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        PostMessageW, SW_SHOWNOACTIVATE, ShowWindow, WM_CLOSE,
    };
    if let Some(window) = find_main_window() {
        unsafe {
            ShowWindow(window, SW_SHOWNOACTIVATE);
            let _ = PostMessageW(window, WM_CLOSE, 0, 0);
        }
    }
}

#[cfg(windows)]
fn current_executable_path() -> Option<String> {
    std::env::current_exe()
        .ok()
        .map(|path| path.to_string_lossy().into_owned())
}

#[cfg(windows)]
fn launcher_image_matches(image: &str, current: &str) -> bool {
    use std::path::Path;

    if image.eq_ignore_ascii_case(current) {
        return true;
    }
    let path = Path::new(image);
    if path.file_name().is_some_and(|name| {
        name.to_string_lossy()
            .eq_ignore_ascii_case("xinghe-launcher.exe")
    }) {
        return true;
    }
    path.extension()
        .is_some_and(|extension| extension.to_string_lossy().eq_ignore_ascii_case("rbf"))
        && path
            .parent()
            .and_then(Path::file_name)
            .is_some_and(|parent| parent.to_string_lossy().eq_ignore_ascii_case("Config.Msi"))
}

#[cfg(windows)]
fn process_matches_current_executable(process_id: u32, current: &str) -> bool {
    use windows_sys::Win32::System::Threading::{
        OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
    };

    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, process_id) };
    if handle.is_null() {
        return false;
    }
    let mut path = [0_u16; 32768];
    let mut length = path.len() as u32;
    let read = unsafe { QueryFullProcessImageNameW(handle, 0, path.as_mut_ptr(), &mut length) };
    unsafe {
        CloseHandle(handle);
    }
    read != 0
        && launcher_image_matches(&String::from_utf16_lossy(&path[..length as usize]), current)
}

#[cfg(windows)]
#[derive(Clone, Copy)]
struct LegacyWindow {
    window: windows_sys::Win32::Foundation::HWND,
    process_id: u32,
    visible: bool,
}

#[cfg(windows)]
unsafe extern "system" fn collect_legacy_windows(
    window: windows_sys::Win32::Foundation::HWND,
    lparam: windows_sys::Win32::Foundation::LPARAM,
) -> i32 {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetWindowTextW, GetWindowThreadProcessId, IsWindowVisible,
    };

    let windows = unsafe { &mut *(lparam as *mut Vec<LegacyWindow>) };
    let mut title = [0_u16; 64];
    let length = unsafe { GetWindowTextW(window, title.as_mut_ptr(), title.len() as i32) };
    if length <= 0 || String::from_utf16_lossy(&title[..length as usize]) != main_window_title() {
        return 1;
    }
    let mut process_id = 0;
    unsafe {
        GetWindowThreadProcessId(window, &mut process_id);
    }
    if process_id != unsafe { GetCurrentProcessId() } {
        windows.push(LegacyWindow {
            window,
            process_id,
            visible: unsafe { IsWindowVisible(window) != 0 },
        });
    }
    1
}

#[cfg(windows)]
fn legacy_windows() -> Vec<LegacyWindow> {
    use windows_sys::Win32::UI::WindowsAndMessaging::EnumWindows;

    let mut windows = Vec::new();
    unsafe {
        EnumWindows(
            Some(collect_legacy_windows),
            (&mut windows as *mut Vec<LegacyWindow>) as isize,
        );
    }
    windows
}

#[cfg(windows)]
fn activate_legacy_window() -> bool {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        SW_RESTORE, SetForegroundWindow, ShowWindow,
    };

    let Some(current) = current_executable_path() else {
        return false;
    };
    let Some(window) = legacy_windows().into_iter().find(|window| {
        window.visible && process_matches_current_executable(window.process_id, &current)
    }) else {
        return false;
    };
    unsafe {
        ShowWindow(window.window, SW_RESTORE);
        SetForegroundWindow(window.window);
    }
    log::info!(target: "desktop", "legacy_instance_activated");
    true
}

#[cfg(windows)]
fn terminate_hidden_legacy_instances() -> Result<usize, String> {
    use windows_sys::Win32::{
        Storage::FileSystem::SYNCHRONIZE,
        System::Threading::{
            OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_TERMINATE, TerminateProcess,
            WaitForSingleObject,
        },
    };

    let current = current_executable_path()
        .ok_or_else(|| "Could not resolve the running Xinghe Launcher path.".to_string())?;
    let mut process_ids = Vec::new();
    for window in legacy_windows() {
        if !window.visible
            && !process_ids.contains(&window.process_id)
            && process_matches_current_executable(window.process_id, &current)
        {
            process_ids.push(window.process_id);
        }
    }
    let mut stopped = 0;
    for process_id in process_ids {
        let handle = unsafe {
            OpenProcess(
                PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_TERMINATE | SYNCHRONIZE,
                0,
                process_id,
            )
        };
        if handle.is_null() {
            continue;
        }
        if unsafe { TerminateProcess(handle, 1) } != 0 {
            stopped += 1;
            unsafe {
                WaitForSingleObject(handle, 5_000);
            }
        }
        unsafe {
            CloseHandle(handle);
        }
    }
    if stopped > 0 {
        log::warn!(target: "desktop", "legacy_instance_takeover stopped={stopped}");
    }
    Ok(stopped)
}

#[cfg(windows)]
fn activate_existing(message: u32) -> Result<(), String> {
    activate_existing_with(
        ActivationPolicy::default(),
        message,
        find_ipc_window,
        post_ipc_message,
        std::time::Instant::now,
        std::thread::sleep,
    )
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

fn dispatch_menu_event(ctx: &Context, tx: &Sender<DesktopEvent>, id: &str) {
    let event = match id {
        "check" => DesktopEvent::Check,
        "settings" => DesktopEvent::Settings,
        "quit" => DesktopEvent::Quit,
        _ => DesktopEvent::Show,
    };
    log::info!(target: "desktop", "tray_action action={event:?}");
    let _ = tx.send(event);
    ctx.request_repaint();
}

impl Desktop {
    pub fn new(ctx: &Context, ipc_events: Option<Receiver<DesktopEvent>>) -> Result<Self, String> {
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
        if let Some(ipc_events) = ipc_events {
            let sender = tx.clone();
            let ctx = ctx.clone();
            std::thread::spawn(move || {
                for event in ipc_events {
                    if sender.send(event).is_err() {
                        break;
                    }
                    ctx.request_repaint();
                }
            });
        }
        let t = tx.clone();
        let c = ctx.clone();
        MenuEvent::set_event_handler(Some(move |e: MenuEvent| {
            dispatch_menu_event(&c, &t, e.id.as_ref());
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
                log::info!(target: "desktop", "tray_show_requested");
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
pub struct Instance {
    handle: *mut std::ffi::c_void,
    ipc: Option<IpcWindow>,
}

#[cfg(windows)]
fn mutex_name() -> Vec<u16> {
    #[cfg(test)]
    let name = format!("Local\\XingheLauncher.Test.{}", std::process::id());
    #[cfg(not(test))]
    let name = "Local\\XingheLauncher-Independent-013".to_owned();
    name.encode_utf16().chain(Some(0)).collect()
}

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
    fn GetCurrentProcessId() -> u32;
    fn GetCurrentThreadId() -> u32;
    fn CloseHandle(handle: *mut std::ffi::c_void) -> i32;
}

#[cfg(windows)]
impl Instance {
    pub fn request_quit() -> Result<(), String> {
        log::info!(target: "desktop", "ipc_quit_send_requested");
        activate_existing(WM_APP_QUIT)
    }

    fn try_acquire() -> Result<Option<(Self, IpcEvents)>, String> {
        let name = mutex_name();
        // The NUL-terminated name stays alive through the Win32 call; handle is owned here.
        unsafe {
            SetLastError(0);
        }
        let handle = unsafe { CreateMutexW(std::ptr::null(), 0, name.as_ptr()) };
        if handle.is_null() {
            let error = std::io::Error::last_os_error().to_string();
            log::error!(target: "desktop", "singleton_acquire_failed error={error}");
            return Err(error);
        }
        if unsafe { GetLastError() } == 183 {
            // This is only our duplicate handle, never the old process's owning handle.
            unsafe {
                CloseHandle(handle);
            }
            log::info!(target: "desktop", "singleton_existing_detected");
            return Ok(None);
        }
        let (ipc, ipc_events) = match IpcWindow::new() {
            Ok(ipc) => ipc,
            Err(error) => {
                log::error!(target: "desktop", "ipc_window_create_failed error={error}");
                unsafe {
                    CloseHandle(handle);
                }
                return Err(error);
            }
        };
        log::info!(target: "desktop", "singleton_acquired");
        Ok(Some((
            Self {
                handle,
                ipc: Some(ipc),
            },
            ipc_events,
        )))
    }

    fn acquire_with_activation(
        activate: impl FnOnce() -> Result<(), String>,
    ) -> Result<Option<(Self, IpcEvents)>, String> {
        match Self::try_acquire()? {
            Some(instance) => Ok(Some(instance)),
            None => match activate() {
                Ok(()) => {
                    log::info!(target: "desktop", "existing_instance_activated");
                    Ok(None)
                }
                Err(error) => {
                    log::warn!(target: "desktop", "singleton_activation_failed error={error}");
                    match Self::try_acquire()? {
                        Some(instance) => Ok(Some(instance)),
                        None => {
                            if activate_legacy_window() {
                                return Ok(None);
                            }
                            let stopped = terminate_hidden_legacy_instances()
                                .map_err(|takeover| format!("{error} {takeover}"))?;
                            if stopped == 0 {
                                return match Self::try_acquire()? {
                                    Some(instance) => Ok(Some(instance)),
                                    None => Err(error),
                                };
                            }
                            wait_for_instance(
                                MutexWaitPolicy {
                                    retry_delay: std::time::Duration::from_millis(50),
                                    timeout: std::time::Duration::from_secs(5),
                                },
                                Self::try_acquire,
                                std::time::Instant::now,
                                std::thread::sleep,
                            )
                            .map(Some)
                            .map_err(|wait| format!("{error} {wait}"))
                        }
                    }
                }
            },
        }
    }

    fn acquire_with_policy(policy: ActivationPolicy) -> Result<Option<(Self, IpcEvents)>, String> {
        Self::acquire_with_activation(|| {
            activate_existing_with(
                policy,
                WM_APP_SHOW,
                find_ipc_window,
                post_ipc_message,
                std::time::Instant::now,
                std::thread::sleep,
            )
        })
    }

    pub fn acquire() -> Result<Option<(Self, IpcEvents)>, String> {
        Self::acquire_with_policy(ActivationPolicy::default())
    }

    pub fn acquire_after_update() -> Result<(Self, IpcEvents), String> {
        log::info!(target: "desktop", "singleton_wait_started mode=after_update");
        match wait_for_instance(
            MutexWaitPolicy::default(),
            Self::try_acquire,
            std::time::Instant::now,
            std::thread::sleep,
        ) {
            Ok(instance) => {
                log::info!(target: "desktop", "singleton_wait_succeeded mode=after_update");
                Ok(instance)
            }
            Err(wait_error) => {
                log::warn!(target: "desktop", "singleton_wait_failed mode=after_update error={wait_error}");
                let stopped = terminate_hidden_legacy_instances()
                    .map_err(|takeover| format!("{wait_error} {takeover}"))?;
                if stopped == 0 {
                    return Err(wait_error);
                }
                wait_for_instance(
                    MutexWaitPolicy {
                        retry_delay: std::time::Duration::from_millis(50),
                        timeout: std::time::Duration::from_secs(5),
                    },
                    Self::try_acquire,
                    std::time::Instant::now,
                    std::thread::sleep,
                )
                .map_err(|wait| format!("{wait_error} {wait}"))
            }
        }
    }
}

#[cfg(windows)]
impl Drop for Instance {
    fn drop(&mut self) {
        log::info!(target: "desktop", "singleton_released");
        if let Some(ipc) = self.ipc.take() {
            drop(ipc);
        }
        unsafe {
            CloseHandle(self.handle);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{cell::Cell, sync::Mutex, time::Duration};

    static IPC_TEST_LOCK: Mutex<()> = Mutex::new(());
    static WAKE_CLOSE_RECEIVED: AtomicBool = AtomicBool::new(false);

    fn policy(timeout_ms: u64) -> MutexWaitPolicy {
        MutexWaitPolicy {
            retry_delay: Duration::from_millis(100),
            timeout: Duration::from_millis(timeout_ms),
        }
    }

    #[test]
    fn tray_menu_dispatch_maps_actions_without_viewport_commands() {
        for (id, expected) in [
            ("show", DesktopEvent::Show),
            ("check", DesktopEvent::Check),
            ("settings", DesktopEvent::Settings),
            ("quit", DesktopEvent::Quit),
            ("unknown", DesktopEvent::Show),
        ] {
            let ctx = Context::default();
            let (tx, rx) = mpsc::channel();
            let input = eframe::egui::RawInput {
                screen_rect: Some(eframe::egui::Rect::from_min_size(
                    eframe::egui::pos2(0.0, 0.0),
                    eframe::egui::vec2(800.0, 600.0),
                )),
                ..Default::default()
            };

            let output = ctx.run(input, |ctx| dispatch_menu_event(ctx, &tx, id));

            assert_eq!(rx.try_recv().unwrap(), expected);
            assert!(
                output.viewport_output[&eframe::egui::ViewportId::ROOT]
                    .commands
                    .is_empty()
            );
        }
    }

    #[cfg(windows)]
    #[test]
    fn launcher_image_matching_accepts_installs_and_msi_rollback_files() {
        let current = r"C:\Users\Nhat\AppData\Local\Xinghe Launcher\xinghe-launcher.exe";
        assert!(launcher_image_matches(current, current));
        assert!(launcher_image_matches(
            r"C:\USERS\NHAT\APPDATA\LOCAL\XINGHE LAUNCHER\XINGHE-LAUNCHER.EXE",
            current
        ));
        assert!(launcher_image_matches(
            r"C:\Program Files\Xinghe\xinghe-launcher.exe",
            current
        ));
        assert!(launcher_image_matches(
            r"C:\Config.Msi\ab867b9.rbf",
            current
        ));
        assert!(!launcher_image_matches(r"C:\Config.Msi\other.exe", current));
        assert!(!launcher_image_matches(r"C:\Temp\xinghe.rbf", current));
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

    #[cfg(windows)]
    #[test]
    fn ipc_creation_resource_is_released_once_after_window_cleanup() {
        use std::sync::atomic::AtomicUsize;

        struct DropCounter(Arc<AtomicUsize>);

        impl Drop for DropCounter {
            fn drop(&mut self) {
                self.0.fetch_add(1, Ordering::AcqRel);
            }
        }

        let drops = Arc::new(AtomicUsize::new(0));
        let released = Arc::new(AtomicBool::new(false));
        let resource = Box::into_raw(Box::new(DropCounter(Arc::clone(&drops))));

        release_creation_resource(resource, &released);
        release_creation_resource(resource, &released);

        assert_eq!(drops.load(Ordering::Acquire), 1);
    }

    #[cfg(windows)]
    fn duplicate_ipc_event(handle: windows_sys::Win32::Foundation::HANDLE) -> IpcShutdownEvent {
        use windows_sys::Win32::{
            Foundation::{DUPLICATE_SAME_ACCESS, DuplicateHandle},
            System::Threading::GetCurrentProcess,
        };

        let process = unsafe { GetCurrentProcess() };
        let mut duplicate = std::ptr::null_mut();
        assert_ne!(
            unsafe {
                DuplicateHandle(
                    process,
                    handle,
                    process,
                    &mut duplicate,
                    0,
                    0,
                    DUPLICATE_SAME_ACCESS,
                )
            },
            0
        );
        IpcShutdownEvent(duplicate)
    }

    #[cfg(windows)]
    #[test]
    fn ipc_readiness_disconnect_closes_the_shutdown_event() {
        use windows_sys::Win32::Foundation::CompareObjectHandles;

        let shutdown = IpcShutdownEvent(
            create_ipc_shutdown_event().expect("shutdown event should be created"),
        );
        let handle = shutdown.0;
        let duplicate = duplicate_ipc_event(handle);
        assert_ne!(unsafe { CompareObjectHandles(handle, duplicate.0) }, 0);

        let (ready_tx, ready_rx) = mpsc::channel::<Result<(isize, u32), String>>();
        drop(ready_tx);
        let error = match wait_for_ipc_ready(ready_rx, shutdown) {
            Err(error) => error,
            Ok(_) => panic!("a disconnected readiness channel must fail construction"),
        };

        assert!(error.contains("stopped before it was ready"));
        let same_object = unsafe { CompareObjectHandles(handle, duplicate.0) };
        drop(duplicate);
        assert_eq!(
            same_object, 0,
            "failed IPC construction must close its shutdown event"
        );
    }

    #[cfg(windows)]
    #[test]
    fn ipc_readiness_error_closes_the_shutdown_event() {
        use windows_sys::Win32::Foundation::CompareObjectHandles;

        let shutdown = IpcShutdownEvent(
            create_ipc_shutdown_event().expect("shutdown event should be created"),
        );
        let handle = shutdown.0;
        let duplicate = duplicate_ipc_event(handle);
        assert_ne!(unsafe { CompareObjectHandles(handle, duplicate.0) }, 0);

        let (ready_tx, ready_rx) = mpsc::channel();
        ready_tx
            .send(Err("injected readiness failure".to_owned()))
            .unwrap();
        let error = match wait_for_ipc_ready(ready_rx, shutdown) {
            Err(error) => error,
            Ok(_) => panic!("an IPC thread error must fail construction"),
        };

        assert_eq!(error, "injected readiness failure");
        let same_object = unsafe { CompareObjectHandles(handle, duplicate.0) };
        drop(duplicate);
        assert_eq!(
            same_object, 0,
            "failed IPC construction must close its shutdown event"
        );
    }

    #[test]
    fn activation_retries_until_the_primary_window_exists() {
        let clock = Cell::new(std::time::Instant::now());
        let started = clock.get();
        let mut lookups = 0;
        let mut messages = Vec::new();
        activate_existing_with(
            ActivationPolicy {
                retry_delay: Duration::from_millis(100),
                timeout: Duration::from_secs(1),
            },
            0x8001,
            || {
                lookups += 1;
                (lookups == 3).then_some(42)
            },
            |window, message| {
                assert_eq!(window, 42);
                messages.push(message);
                true
            },
            || clock.get(),
            |delay| clock.set(clock.get() + delay),
        )
        .unwrap();
        assert_eq!(lookups, 3);
        assert_eq!(messages, vec![0x8001]);
        assert_eq!(
            clock.get().duration_since(started),
            Duration::from_millis(200)
        );
    }

    #[cfg(windows)]
    #[test]
    fn duplicate_launch_reports_activation_failure() {
        let _guard = IPC_TEST_LOCK.lock().unwrap();
        let name = mutex_name();
        unsafe {
            SetLastError(0);
        }
        let handle = unsafe { CreateMutexW(std::ptr::null(), 0, name.as_ptr()) };
        assert!(!handle.is_null());
        assert_ne!(unsafe { GetLastError() }, 183);

        let result = Instance::acquire_with_policy(ActivationPolicy {
            retry_delay: Duration::from_millis(20),
            timeout: Duration::from_millis(100),
        });

        unsafe {
            CloseHandle(handle);
        }
        let error = match result {
            Err(error) => error,
            Ok(_) => panic!("an unreachable primary must not be reported as activated"),
        };
        assert!(error.contains("Could not activate"));
    }

    #[cfg(windows)]
    #[test]
    fn ipc_window_process_helper() {
        let Ok(ready) = std::env::var("XINGHE_TEST_IPC_READY") else {
            return;
        };
        let (_ipc, _events) = IpcWindow::new().expect("IPC window should start");
        let class = ipc_class_name();
        let class = String::from_utf16(&class[..class.len() - 1]).expect("IPC class is UTF-16");
        std::fs::write(ready, class).expect("write IPC ready marker");
        std::thread::sleep(Duration::from_secs(30));
    }

    #[cfg(windows)]
    #[test]
    fn ipc_window_is_discoverable_from_another_process() {
        use std::process::{Command, Stdio};

        struct KillOnDrop(std::process::Child);

        impl Drop for KillOnDrop {
            fn drop(&mut self) {
                let _ = self.0.kill();
                let _ = self.0.wait();
            }
        }

        let _guard = IPC_TEST_LOCK.lock().unwrap();
        let ready_dir = tempfile::tempdir().expect("IPC ready marker directory");
        let ready = ready_dir.path().join("ready");
        let child = Command::new(std::env::current_exe().expect("test executable"))
            .args([
                "--exact",
                "desktop::tests::ipc_window_process_helper",
                "--nocapture",
            ])
            .env("XINGHE_TEST_IPC_READY", &ready)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn IPC helper");
        let mut holder = KillOnDrop(child);

        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while !ready.exists() {
            assert!(
                matches!(holder.0.try_wait(), Ok(None)),
                "IPC helper exited before it became ready"
            );
            if std::time::Instant::now() >= deadline {
                panic!("IPC helper did not become ready");
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        let class = std::fs::read_to_string(&ready).expect("read IPC ready marker");
        let class: Vec<u16> = class.encode_utf16().chain(Some(0)).collect();
        let window = unsafe {
            windows_sys::Win32::UI::WindowsAndMessaging::FindWindowW(
                class.as_ptr(),
                std::ptr::null(),
            )
        };
        assert!(
            !window.is_null(),
            "another process must be able to find the IPC window"
        );
    }

    #[cfg(windows)]
    #[test]
    fn stale_instance_process_helper() {
        let Ok(name) = std::env::var("XINGHE_TEST_STALE_MUTEX") else {
            return;
        };
        let ready = std::env::var("XINGHE_TEST_STALE_READY").expect("ready marker path");
        let name: Vec<u16> = name.encode_utf16().chain(Some(0)).collect();
        unsafe {
            SetLastError(0);
        }
        let handle = unsafe { CreateMutexW(std::ptr::null(), 0, name.as_ptr()) };
        assert!(!handle.is_null());
        assert_ne!(unsafe { GetLastError() }, 183);

        use windows_sys::Win32::{
            Foundation::{HWND, LPARAM, LRESULT, WPARAM},
            UI::WindowsAndMessaging::{
                CreateWindowExW, DefWindowProcW, RegisterClassW, WNDCLASSW, WS_OVERLAPPED,
            },
        };

        unsafe extern "system" fn stale_window_proc(
            window: HWND,
            message: u32,
            wparam: WPARAM,
            lparam: LPARAM,
        ) -> LRESULT {
            unsafe { DefWindowProcW(window, message, wparam, lparam) }
        }

        let class_name = format!("XingheLauncher.StaleTest.{}", unsafe {
            GetCurrentProcessId()
        })
        .encode_utf16()
        .chain(Some(0))
        .collect::<Vec<_>>();
        let title = main_window_title()
            .encode_utf16()
            .chain(Some(0))
            .collect::<Vec<_>>();
        let instance = unsafe { GetModuleHandleW(std::ptr::null()) };
        let class = WNDCLASSW {
            lpfnWndProc: Some(stale_window_proc),
            hInstance: instance,
            lpszClassName: class_name.as_ptr(),
            ..Default::default()
        };
        assert_ne!(unsafe { RegisterClassW(&class) }, 0);
        let window = unsafe {
            CreateWindowExW(
                0,
                class_name.as_ptr(),
                title.as_ptr(),
                WS_OVERLAPPED,
                0,
                0,
                0,
                0,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                instance,
                std::ptr::null_mut(),
            )
        };
        assert!(!window.is_null(), "stale window should be created");

        std::fs::write(ready, b"ready").expect("write ready marker");
        std::thread::sleep(Duration::from_secs(30));
        unsafe {
            DestroyWindow(window);
            CloseHandle(handle);
        }
    }

    #[cfg(windows)]
    #[test]
    fn launch_takes_over_an_unreachable_legacy_instance() {
        use std::process::{Command, Stdio};

        struct KillOnDrop(std::process::Child);

        impl Drop for KillOnDrop {
            fn drop(&mut self) {
                let _ = self.0.kill();
                let _ = self.0.wait();
            }
        }

        let _guard = IPC_TEST_LOCK.lock().unwrap();
        let name = mutex_name();
        let name = String::from_utf16(&name[..name.len() - 1]).expect("mutex name must be UTF-16");
        let ready_dir = tempfile::tempdir().expect("ready marker directory");
        let ready = ready_dir.path().join("ready");
        let child = Command::new(std::env::current_exe().expect("test executable"))
            .args([
                "--exact",
                "desktop::tests::stale_instance_process_helper",
                "--nocapture",
            ])
            .env("XINGHE_TEST_STALE_MUTEX", &name)
            .env("XINGHE_TEST_STALE_READY", &ready)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn stale instance helper");
        let mut holder = KillOnDrop(child);

        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while !ready.exists() {
            assert!(
                matches!(holder.0.try_wait(), Ok(None)),
                "stale instance helper exited before it acquired the mutex"
            );
            if std::time::Instant::now() >= deadline {
                panic!("stale instance helper did not become ready");
            }
            std::thread::sleep(Duration::from_millis(20));
        }

        let result = Instance::acquire_with_policy(ActivationPolicy {
            retry_delay: Duration::from_millis(20),
            timeout: Duration::from_millis(200),
        });
        let Some((instance, _events)) = result.expect("launcher must take over the stale instance")
        else {
            panic!("the launcher must become primary after stopping the stale instance");
        };

        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while matches!(holder.0.try_wait(), Ok(None)) {
            if std::time::Instant::now() >= deadline {
                panic!("the stale instance must be terminated before startup continues");
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        drop(instance);
    }

    #[cfg(windows)]
    #[test]
    fn duplicate_acquires_the_mutex_if_the_primary_exits_during_activation() {
        let _guard = IPC_TEST_LOCK.lock().unwrap();
        let name = mutex_name();
        unsafe {
            SetLastError(0);
        }
        let handle = unsafe { CreateMutexW(std::ptr::null(), 0, name.as_ptr()) };
        assert!(!handle.is_null());
        assert_ne!(unsafe { GetLastError() }, 183);

        let releasing_handle = handle as usize;
        let mut activation_called = false;
        let result = Instance::acquire_with_activation(|| {
            activation_called = true;
            assert_ne!(
                unsafe { CloseHandle(releasing_handle as *mut std::ffi::c_void) },
                0
            );
            Err("injected activation failure".to_owned())
        });

        assert!(
            activation_called,
            "the initial acquisition must observe the existing primary"
        );
        let Some((instance, _events)) =
            result.expect("the duplicate must become the primary after the old process exits")
        else {
            panic!("the duplicate must acquire the released mutex");
        };
        drop(instance);
    }

    #[cfg(windows)]
    #[test]
    fn ipc_window_receives_show_and_quit_requests() {
        let _guard = IPC_TEST_LOCK.lock().unwrap();
        let (_ipc, ipc_events) = IpcWindow::new().expect("IPC window should start");
        activate_existing_with(
            ActivationPolicy {
                retry_delay: Duration::from_millis(20),
                timeout: Duration::from_secs(2),
            },
            WM_APP_SHOW,
            find_ipc_window,
            post_ipc_message,
            std::time::Instant::now,
            std::thread::sleep,
        )
        .unwrap();
        assert!(matches!(
            ipc_events.events.recv_timeout(Duration::from_secs(2)),
            Ok(DesktopEvent::Show)
        ));
        activate_existing_with(
            ActivationPolicy {
                retry_delay: Duration::from_millis(20),
                timeout: Duration::from_secs(2),
            },
            WM_APP_QUIT,
            find_ipc_window,
            post_ipc_message,
            std::time::Instant::now,
            std::thread::sleep,
        )
        .unwrap();
        assert!(matches!(
            ipc_events.events.recv_timeout(Duration::from_secs(2)),
            Ok(DesktopEvent::Quit)
        ));
    }

    #[cfg(windows)]
    #[test]
    fn ipc_shutdown_does_not_wait_forever_when_the_window_is_gone() {
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            GetWindowThreadProcessId, PostThreadMessageW, WM_QUIT,
        };

        let _guard = IPC_TEST_LOCK.lock().unwrap();
        let (mut ipc, _ipc_events) = IpcWindow::new().expect("IPC window should start");
        let mut process_id = 0;
        let thread_id = unsafe { GetWindowThreadProcessId(ipc.window, &mut process_id) };
        assert_ne!(thread_id, 0);
        ipc.window = 1usize as windows_sys::Win32::Foundation::HWND;

        struct SendIpcWindow {
            _ipc: IpcWindow,
        }
        unsafe impl Send for SendIpcWindow {}

        let (done_tx, done_rx) = mpsc::channel();
        let ipc = SendIpcWindow { _ipc: ipc };
        let dropper = std::thread::spawn(move || {
            drop(ipc);
            let _ = done_tx.send(());
        });
        if done_rx.recv_timeout(Duration::from_secs(1)).is_err() {
            unsafe {
                PostThreadMessageW(thread_id, WM_QUIT, 0, 0);
            }
            dropper.join().unwrap();
            panic!("IPC shutdown must not join a live thread after its window is destroyed");
        }
        dropper.join().unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn ipc_shutdown_uses_event_when_both_message_posts_fail() {
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            GetWindowThreadProcessId, PostThreadMessageW, WM_QUIT,
        };

        let _guard = IPC_TEST_LOCK.lock().unwrap();
        let (mut ipc, _ipc_events) = IpcWindow::new().expect("IPC window should start");
        let mut process_id = 0;
        let thread_id = unsafe { GetWindowThreadProcessId(ipc.window, &mut process_id) };
        assert_ne!(thread_id, 0);
        ipc.window = 1usize as windows_sys::Win32::Foundation::HWND;
        ipc.thread_id = u32::MAX;

        struct SendIpcWindow {
            _ipc: IpcWindow,
        }
        unsafe impl Send for SendIpcWindow {}

        let (done_tx, done_rx) = mpsc::channel();
        let ipc = SendIpcWindow { _ipc: ipc };
        let dropper = std::thread::spawn(move || {
            drop(ipc);
            let _ = done_tx.send(());
        });

        if done_rx.recv_timeout(Duration::from_secs(1)).is_err() {
            unsafe {
                PostThreadMessageW(thread_id, WM_QUIT, 0, 0);
            }
            dropper.join().unwrap();
            panic!("IPC shutdown must not depend on posting to a stale window or thread");
        }
        dropper.join().unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn instance_keeps_the_mutex_until_the_ipc_thread_stops() {
        use windows_sys::Win32::{
            Foundation::HWND,
            System::Threading::{OpenMutexW, SYNCHRONIZATION_SYNCHRONIZE},
            UI::WindowsAndMessaging::{
                CreateWindowExW, GetMessageW, HWND_MESSAGE, MSG, PM_NOREMOVE, PeekMessageW,
                TranslateMessage, WM_CLOSE, WS_OVERLAPPED,
            },
        };

        struct SendInstance(Instance);
        unsafe impl Send for SendInstance {}
        impl SendInstance {
            fn shutdown(self) {
                drop(self.0);
            }
        }

        let _guard = IPC_TEST_LOCK.lock().unwrap();
        let name = mutex_name();
        unsafe {
            SetLastError(0);
        }
        let handle = unsafe { CreateMutexW(std::ptr::null(), 0, name.as_ptr()) };
        assert!(!handle.is_null());
        assert_ne!(unsafe { GetLastError() }, 183);

        let (gate_tx, gate_rx) = mpsc::channel();
        let (ready_tx, ready_rx) = mpsc::channel();
        let (close_tx, close_rx) = mpsc::channel();
        let (finish_gate_tx, finish_gate_rx) = mpsc::channel();
        let ipc_thread = std::thread::spawn(move || {
            let class_name = "STATIC".encode_utf16().chain(Some(0)).collect::<Vec<_>>();
            let window = unsafe {
                CreateWindowExW(
                    0,
                    class_name.as_ptr(),
                    class_name.as_ptr(),
                    WS_OVERLAPPED,
                    0,
                    0,
                    0,
                    0,
                    HWND_MESSAGE,
                    std::ptr::null_mut(),
                    GetModuleHandleW(std::ptr::null()),
                    std::ptr::null_mut(),
                )
            };
            if window.is_null() {
                let _ = ready_tx.send(Err(std::io::Error::last_os_error().to_string()));
                return;
            }
            if ready_tx
                .send(Ok((window as isize, unsafe { GetCurrentThreadId() })))
                .is_err()
                || gate_rx.recv().is_err()
            {
                unsafe {
                    DestroyWindow(window);
                }
                return;
            }

            let mut message = MSG::default();
            loop {
                if unsafe { PeekMessageW(&mut message, std::ptr::null_mut(), 0, 0, PM_NOREMOVE) }
                    == 0
                {
                    std::thread::sleep(Duration::from_millis(5));
                    continue;
                }
                if message.message == WM_CLOSE {
                    let _ = close_tx.send(());
                    let _ = finish_gate_rx.recv();
                }
                if unsafe { GetMessageW(&mut message, std::ptr::null_mut(), 0, 0) } <= 0 {
                    break;
                }
                unsafe {
                    TranslateMessage(&message);
                }
                unsafe {
                    windows_sys::Win32::UI::WindowsAndMessaging::DispatchMessageW(&message);
                }
                if message.message == WM_CLOSE {
                    break;
                }
            }
            unsafe {
                DestroyWindow(window);
            }
        });
        let (window, thread_id) = match ready_rx.recv_timeout(Duration::from_secs(2)) {
            Ok(Ok(window)) => window,
            Ok(Err(error)) => {
                unsafe {
                    CloseHandle(handle);
                }
                panic!("Could not create the teardown-test window: {error}");
            }
            Err(_) => {
                unsafe {
                    CloseHandle(handle);
                }
                panic!("The teardown-test window thread did not become ready");
            }
        };
        let instance = SendInstance(Instance {
            handle,
            ipc: Some(IpcWindow {
                window: window as HWND,
                thread_id,
                shutdown: IpcShutdownEvent(
                    create_ipc_shutdown_event().expect("shutdown event should be created"),
                ),
                thread: Some(ipc_thread),
            }),
        });
        let dropper = std::thread::spawn(move || instance.shutdown());
        let _ = gate_tx.send(());

        if close_rx.recv_timeout(Duration::from_secs(2)).is_err() {
            let _ = finish_gate_tx.send(());
            dropper.join().unwrap();
            panic!("Instance teardown did not start IPC shutdown");
        }
        let open_during_shutdown =
            unsafe { OpenMutexW(SYNCHRONIZATION_SYNCHRONIZE, 0, name.as_ptr()) };
        let _ = finish_gate_tx.send(());
        dropper.join().unwrap();
        if !open_during_shutdown.is_null() {
            unsafe {
                CloseHandle(open_during_shutdown);
            }
        }
        let open_after_shutdown =
            unsafe { OpenMutexW(SYNCHRONIZATION_SYNCHRONIZE, 0, name.as_ptr()) };

        assert!(
            !open_during_shutdown.is_null(),
            "the mutex must remain available while the IPC thread is stopping"
        );
        assert!(
            open_after_shutdown.is_null(),
            "the mutex must be released after the IPC thread has stopped"
        );
    }

    #[cfg(windows)]
    #[test]
    fn acquired_instance_exposes_ipc_show_requests() {
        let _guard = IPC_TEST_LOCK.lock().unwrap();
        let Some((instance, ipc_events)) = Instance::try_acquire().unwrap() else {
            panic!("the test mutex should be free");
        };
        activate_existing(WM_APP_SHOW).unwrap();
        assert!(matches!(
            ipc_events.events.recv_timeout(Duration::from_secs(2)),
            Ok(DesktopEvent::Show)
        ));
        drop(instance);
    }

    #[cfg(windows)]
    #[test]
    fn quit_request_reaches_the_running_ipc_window() {
        let _guard = IPC_TEST_LOCK.lock().unwrap();
        let (_ipc, ipc_events) = IpcWindow::new().expect("IPC window should start");
        Instance::request_quit().unwrap();
        assert!(matches!(
            ipc_events.events.recv_timeout(Duration::from_secs(2)),
            Ok(DesktopEvent::Quit)
        ));
        assert!(
            ipc_events
                .quit_requested
                .load(std::sync::atomic::Ordering::Acquire)
        );
    }

    #[cfg(windows)]
    #[test]
    fn show_request_stays_latched_across_startup_background_hide() {
        let _guard = IPC_TEST_LOCK.lock().unwrap();
        let (_ipc, ipc_events) = IpcWindow::new().expect("IPC window should start");
        activate_existing(WM_APP_SHOW).unwrap();
        assert!(matches!(
            ipc_events.events.recv_timeout(Duration::from_secs(2)),
            Ok(DesktopEvent::Show)
        ));
        assert!(
            ipc_events
                .show_requested
                .load(std::sync::atomic::Ordering::Acquire)
        );
        activate_existing(WM_APP_QUIT).unwrap();
        assert!(matches!(
            ipc_events.events.recv_timeout(Duration::from_secs(2)),
            Ok(DesktopEvent::Quit)
        ));
        assert!(
            ipc_events
                .show_requested
                .load(std::sync::atomic::Ordering::Acquire)
        );
    }

    #[cfg(windows)]
    #[test]
    fn quit_wake_shows_the_hidden_main_window_before_posting_close() {
        use windows_sys::Win32::{
            Foundation::{HWND, LPARAM, LRESULT, WPARAM},
            UI::WindowsAndMessaging::{
                CreateWindowExW, DefWindowProcW, DispatchMessageW, IsWindowVisible, MSG, PM_REMOVE,
                PeekMessageW, RegisterClassW, TranslateMessage, WM_CLOSE, WNDCLASSW, WS_OVERLAPPED,
            },
        };

        struct TestWindow(HWND);

        impl Drop for TestWindow {
            fn drop(&mut self) {
                unsafe {
                    let _ = DestroyWindow(self.0);
                }
            }
        }

        unsafe extern "system" fn window_proc(
            window: HWND,
            message: u32,
            wparam: WPARAM,
            lparam: LPARAM,
        ) -> LRESULT {
            if message == WM_CLOSE {
                WAKE_CLOSE_RECEIVED.store(true, Ordering::Relaxed);
                0
            } else {
                unsafe { DefWindowProcW(window, message, wparam, lparam) }
            }
        }

        let _ipc_lock = IPC_TEST_LOCK.lock().unwrap();
        WAKE_CLOSE_RECEIVED.store(false, Ordering::Relaxed);
        let class_name = format!("XingheLauncher.WakeTest.{}", std::process::id())
            .encode_utf16()
            .chain(Some(0))
            .collect::<Vec<_>>();
        let title = main_window_title()
            .encode_utf16()
            .chain(Some(0))
            .collect::<Vec<_>>();
        let instance = unsafe { GetModuleHandleW(std::ptr::null()) };
        let class = WNDCLASSW {
            lpfnWndProc: Some(window_proc),
            hInstance: instance,
            lpszClassName: class_name.as_ptr(),
            ..Default::default()
        };
        assert_ne!(
            unsafe { RegisterClassW(&class) },
            0,
            "wake test window class should register"
        );
        let window = unsafe {
            CreateWindowExW(
                0,
                class_name.as_ptr(),
                title.as_ptr(),
                WS_OVERLAPPED,
                0,
                0,
                320,
                240,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                instance,
                std::ptr::null_mut(),
            )
        };
        assert!(!window.is_null(), "wake test window should be created");
        let _window = TestWindow(window);
        assert_eq!(unsafe { IsWindowVisible(window) }, 0);

        request_main_window_close();

        assert_ne!(
            unsafe { IsWindowVisible(window) },
            0,
            "a hidden winit window must be shown to wake its event loop"
        );
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        let mut message = MSG::default();
        while !WAKE_CLOSE_RECEIVED.load(Ordering::Relaxed) && std::time::Instant::now() < deadline {
            unsafe {
                while PeekMessageW(&mut message, std::ptr::null_mut(), 0, 0, PM_REMOVE) != 0 {
                    TranslateMessage(&message);
                    DispatchMessageW(&message);
                }
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(
            WAKE_CLOSE_RECEIVED.load(Ordering::Relaxed),
            "the wake sequence must still post WM_CLOSE"
        );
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
