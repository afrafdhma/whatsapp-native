#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::{
    collections::{HashMap, HashSet},
    ffi::OsStr,
    fs,
    os::windows::ffi::OsStrExt,
    path::PathBuf,
    ptr,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::Duration,
};

use tao::{
    dpi::LogicalSize,
    event::{Event, StartCause, WindowEvent},
    event_loop::{ControlFlow, EventLoopBuilder},
    platform::windows::WindowExtWindows,
    window::{Icon as WindowIcon, WindowBuilder},
};
use tray_icon::{
    MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent,
    menu::{CheckMenuItem, Menu, MenuEvent, MenuItem, PredefinedMenuItem},
};
use windows_sys::Win32::{
    Foundation::{CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, HWND, INVALID_HANDLE_VALUE},
    System::{
        Diagnostics::ToolHelp::{
            CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
            TH32CS_SNAPPROCESS,
        },
        ProcessStatus::{EmptyWorkingSet, GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS},
        Registry::{
            HKEY, HKEY_CURRENT_USER, KEY_READ, KEY_WRITE, REG_SZ, RegCloseKey, RegDeleteValueW,
            RegOpenKeyExW, RegQueryValueExW, RegSetValueExW,
        },
        Threading::{
            GetCurrentProcessId, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SET_QUOTA,
        },
    },
    UI::{
        Shell::ShellExecuteW,
        WindowsAndMessaging::{
            IsIconic, IsWindow, SW_RESTORE, SW_SHOW, SetForegroundWindow, ShowWindow,
        },
    },
};
use wry::{WebContext, WebViewBuilder, WebViewBuilderExtWindows};

const WHATSAPP_URL: &str = "https://web.whatsapp.com/";
const MUTEX_NAME: &str = "Local\\WhatsAppNative_SingleInstance_v1";
const RUN_KEY_PATH: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Run";
const RUN_VALUE_NAME: &str = "WhatsAppNative";

// Raw 64x64 RGBA icon embedded directly into the binary (zero decoder dependency).
const ICON_RGBA: &[u8] = include_bytes!("../assets/icon_64.rgba");
const ICON_SIZE: u32 = 64;

// Chromium / WebView2 flags tuned for low RAM while keeping all WhatsApp Web
// features working (calls, voice notes, camera, media, notifications, sync).
const WEBVIEW2_ARGS: &str = concat!(
    "--disable-extensions ",
    "--disable-sync ",
    "--disable-translate ",
    "--disable-default-apps ",
    "--disable-background-networking ",
    "--disable-component-update ",
    "--disable-domain-reliability ",
    "--disable-breakpad ",
    "--disable-client-side-phishing-detection ",
    "--disable-hang-monitor ",
    "--no-default-browser-check ",
    "--no-first-run ",
    "--metrics-recording-only ",
    "--renderer-process-limit=1 ",
    "--disk-cache-size=67108864 ",
    "--media-cache-size=33554432 ",
    "--js-flags=--max-old-space-size=256 --optimize-for-size ",
    "--disable-features=msWebOOUI,msPdfOOUI,msSmartScreenProtection,Translate,OptimizationHints,MediaRouter,AutofillServerCommunication,InterestFeedContentSuggestions,HardwareMediaKeyHandling,BackForwardCache,Prerender2"
);

#[derive(Debug)]
enum UserEvent {
    TrayClick,
    Menu(MenuEvent),
    PeriodicTrim,
}

fn wide_null(s: &str) -> Vec<u16> {
    OsStr::new(s).encode_wide().chain(Some(0)).collect()
}

fn app_dir() -> PathBuf {
    let base = dirs::data_local_dir().unwrap_or_else(|| PathBuf::from("."));
    base.join("WhatsAppNative")
}

fn profile_dir() -> PathBuf {
    app_dir().join("WebView2Data")
}

fn hwnd_file() -> PathBuf {
    app_dir().join("instance.hwnd")
}

fn save_instance_hwnd(hwnd: HWND) {
    let dir = app_dir();
    let _ = fs::create_dir_all(&dir);
    let _ = fs::write(hwnd_file(), (hwnd as isize).to_string());
}

fn clear_instance_hwnd() {
    let _ = fs::remove_file(hwnd_file());
}

fn activate_existing_instance() {
    if let Ok(text) = fs::read_to_string(hwnd_file())
        && let Ok(val) = text.trim().parse::<isize>()
    {
        let hwnd = val as HWND;
        unsafe {
            if IsWindow(hwnd) != 0 {
                if IsIconic(hwnd) != 0 {
                    ShowWindow(hwnd, SW_RESTORE);
                } else {
                    ShowWindow(hwnd, SW_SHOW);
                }
                SetForegroundWindow(hwnd);
            }
        }
    }
}

/// Returns true if this is the first running instance; holds the mutex handle for app lifetime.
fn acquire_single_instance() -> Option<windows_sys::Win32::Foundation::HANDLE> {
    unsafe {
        let name = wide_null(MUTEX_NAME);
        let handle = windows_sys::Win32::System::Threading::CreateMutexW(
            ptr::null(),
            1,
            name.as_ptr(),
        );
        if handle.is_null() {
            return None;
        }
        if GetLastError() == ERROR_ALREADY_EXISTS {
            CloseHandle(handle);
            return None;
        }
        Some(handle)
    }
}

/// Collects current PID + all descendant PIDs (only this app's WebView2 process tree).
fn process_tree_pids() -> Vec<u32> {
    let root = unsafe { GetCurrentProcessId() };
    let mut children: HashMap<u32, Vec<u32>> = HashMap::new();

    unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snap != INVALID_HANDLE_VALUE {
            let mut entry: PROCESSENTRY32W = std::mem::zeroed();
            entry.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
            if Process32FirstW(snap, &mut entry) != 0 {
                loop {
                    children
                        .entry(entry.th32ParentProcessID)
                        .or_default()
                        .push(entry.th32ProcessID);
                    if Process32NextW(snap, &mut entry) == 0 {
                        break;
                    }
                }
            }
            CloseHandle(snap);
        }
    }

    let mut result = Vec::new();
    let mut visited = HashSet::new();
    let mut stack = vec![root];
    while let Some(pid) = stack.pop() {
        if visited.insert(pid) {
            result.push(pid);
            if let Some(kids) = children.get(&pid) {
                stack.extend(kids.iter().copied());
            }
        }
    }
    result
}

/// Trims unused working-set pages for our app and its WebView2 child processes,
/// returning the total working set in megabytes after trimming.
fn trim_process_tree_ram() -> f64 {
    let pids = process_tree_pids();
    let mut total_bytes: u64 = 0;

    for pid in pids {
        unsafe {
            let handle = OpenProcess(
                PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SET_QUOTA,
                0,
                pid,
            );
            if handle.is_null() {
                continue;
            }
            let _ = EmptyWorkingSet(handle);
            let mut counters: PROCESS_MEMORY_COUNTERS = std::mem::zeroed();
            counters.cb = std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
            if GetProcessMemoryInfo(handle, &mut counters, counters.cb) != 0 {
                total_bytes = total_bytes.saturating_add(counters.WorkingSetSize as u64);
            }
            CloseHandle(handle);
        }
    }
    total_bytes as f64 / (1024.0 * 1024.0)
}

fn measure_process_tree_ram_mb() -> f64 {
    let pids = process_tree_pids();
    let mut total_bytes: u64 = 0;

    for pid in pids {
        unsafe {
            let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            if handle.is_null() {
                continue;
            }
            let mut counters: PROCESS_MEMORY_COUNTERS = std::mem::zeroed();
            counters.cb = std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
            if GetProcessMemoryInfo(handle, &mut counters, counters.cb) != 0 {
                total_bytes = total_bytes.saturating_add(counters.WorkingSetSize as u64);
            }
            CloseHandle(handle);
        }
    }
    total_bytes as f64 / (1024.0 * 1024.0)
}

fn open_external_url(url: &str) {
    let op = wide_null("open");
    let target = wide_null(url);
    unsafe {
        ShellExecuteW(
            ptr::null_mut(),
            op.as_ptr(),
            target.as_ptr(),
            ptr::null(),
            ptr::null(),
            SW_SHOW,
        );
    }
}

fn is_whatsapp_url(url: &str) -> bool {
    let lower = url.to_ascii_lowercase();
    if lower.starts_with("about:") || lower.starts_with("blob:") || lower.starts_with("data:") {
        return true;
    }
    let Some(rest) = lower
        .strip_prefix("https://")
        .or_else(|| lower.strip_prefix("http://"))
    else {
        return false;
    };
    let host = rest.split('/').next().unwrap_or("");
    let host = host.split(':').next().unwrap_or("");
    host == "whatsapp.com"
        || host.ends_with(".whatsapp.com")
        || host == "whatsapp.net"
        || host.ends_with(".whatsapp.net")
        || host == "wa.me"
        || host.ends_with(".fbcdn.net")
        || host == "whatsapp.cc"
        || host.ends_with(".whatsapp.cc")
}

fn is_autostart_enabled() -> bool {
    unsafe {
        let mut hkey: HKEY = ptr::null_mut();
        let subkey = wide_null(RUN_KEY_PATH);
        if RegOpenKeyExW(HKEY_CURRENT_USER, subkey.as_ptr(), 0, KEY_READ, &mut hkey) != 0 {
            return false;
        }
        let val_name = wide_null(RUN_VALUE_NAME);
        let mut size: u32 = 0;
        let status = RegQueryValueExW(
            hkey,
            val_name.as_ptr(),
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            &mut size,
        );
        RegCloseKey(hkey);
        status == 0 && size > 0
    }
}

fn set_autostart(enabled: bool) {
    unsafe {
        let mut hkey: HKEY = ptr::null_mut();
        let subkey = wide_null(RUN_KEY_PATH);
        if RegOpenKeyExW(HKEY_CURRENT_USER, subkey.as_ptr(), 0, KEY_WRITE, &mut hkey) != 0 {
            return;
        }
        let val_name = wide_null(RUN_VALUE_NAME);
        if enabled {
            if let Ok(exe) = std::env::current_exe() {
                let cmd = format!("\"{}\" --minimized", exe.display());
                let wide_cmd = wide_null(&cmd);
                let byte_len = (wide_cmd.len() * std::mem::size_of::<u16>()) as u32;
                let _ = RegSetValueExW(
                    hkey,
                    val_name.as_ptr(),
                    0,
                    REG_SZ,
                    wide_cmd.as_ptr() as *const u8,
                    byte_len,
                );
            }
        } else {
            let _ = RegDeleteValueW(hkey, val_name.as_ptr());
        }
        RegCloseKey(hkey);
    }
}

fn main() {
    // 1. Single instance: keep WhatsApp profile locked to one process so login never breaks.
    let Some(_mutex) = acquire_single_instance() else {
        activate_existing_instance();
        return;
    };

    let start_minimized = std::env::args().any(|a| a == "--minimized");

    // 2. Persistent profile directory inside %LOCALAPPDATA% (never %TEMP%, never wiped on close).
    let data_dir = profile_dir();
    let _ = fs::create_dir_all(&data_dir);

    let event_loop = EventLoopBuilder::<UserEvent>::with_user_event().build();
    let proxy = event_loop.create_proxy();

    // Forward tray clicks and menu events into tao event loop.
    let tray_proxy = proxy.clone();
    TrayIconEvent::set_event_handler(Some(move |event| {
        if let TrayIconEvent::Click {
            button: MouseButton::Left,
            button_state: MouseButtonState::Up,
            ..
        }
        | TrayIconEvent::DoubleClick {
            button: MouseButton::Left,
            ..
        } = event
        {
            let _ = tray_proxy.send_event(UserEvent::TrayClick);
        }
    }));

    let menu_proxy = proxy.clone();
    MenuEvent::set_event_handler(Some(Arc::new(move |event| {
        let _ = menu_proxy.send_event(UserEvent::Menu(event));
    })));

    // 3. Build window & embedded icon.
    let win_icon = WindowIcon::from_rgba(ICON_RGBA.to_vec(), ICON_SIZE, ICON_SIZE)
        .expect("embedded RGBA icon must be valid");
    let tray_icon_img = tray_icon::Icon::from_rgba(ICON_RGBA.to_vec(), ICON_SIZE, ICON_SIZE)
        .expect("embedded tray icon must be valid");

    let window = WindowBuilder::new()
        .with_title("WhatsApp")
        .with_inner_size(LogicalSize::new(1120.0, 760.0))
        .with_min_inner_size(LogicalSize::new(420.0, 480.0))
        .with_window_icon(Some(win_icon))
        .with_visible(!start_minimized)
        .build(&event_loop)
        .expect("failed to create main window");

    save_instance_hwnd(window.hwnd() as HWND);

    // 4. Build system tray menu.
    let tray_menu = Menu::new();
    let item_open = MenuItem::new("Buka WhatsApp", true, None);
    let item_trim = MenuItem::new("Bersihkan RAM Sekarang", true, None);
    let item_reload = MenuItem::new("Muat Ulang", true, None);
    let item_autostart = CheckMenuItem::new(
        "Mulai saat Windows boot",
        true,
        is_autostart_enabled(),
        None,
    );
    let item_quit = MenuItem::new("Keluar", true, None);

    let _ = tray_menu.append(&item_open);
    let _ = tray_menu.append(&item_trim);
    let _ = tray_menu.append(&item_reload);
    let _ = tray_menu.append(&PredefinedMenuItem::separator());
    let _ = tray_menu.append(&item_autostart);
    let _ = tray_menu.append(&PredefinedMenuItem::separator());
    let _ = tray_menu.append(&item_quit);

    let tray = TrayIconBuilder::new()
        .with_menu(Box::new(tray_menu))
        .with_tooltip("WhatsApp")
        .with_icon(tray_icon_img)
        .build()
        .expect("failed to create system tray icon");

    // 5. Persistent WebContext + optimized WebView2 instance. UI of web.whatsapp.com is untouched.
    let mut web_context = WebContext::new(Some(data_dir));
    let webview = WebViewBuilder::new_with_web_context(&mut web_context)
        .with_url(WHATSAPP_URL)
        .with_additional_browser_args(WEBVIEW2_ARGS)
        .with_devtools(cfg!(debug_assertions))
        .with_navigation_handler(|url| {
            if is_whatsapp_url(&url) {
                true
            } else {
                open_external_url(&url);
                false
            }
        })
        .with_new_window_req_handler(|url, _features| {
            if !url.is_empty() {
                open_external_url(&url);
            }
            wry::NewWindowResponse::Deny
        })
        .build(&window)
        .expect("failed to create WebView2 instance (is WebView2 Runtime installed?)");

    // 6. Lightweight background timer to trim working set while hidden/minimized.
    let is_hidden = Arc::new(AtomicBool::new(start_minimized));
    let trim_proxy = proxy.clone();
    let hidden_flag = is_hidden.clone();
    thread::spawn(move || {
        // Initial settle trim after WhatsApp Web loads.
        thread::sleep(Duration::from_secs(10));
        let _ = trim_proxy.send_event(UserEvent::PeriodicTrim);

        loop {
            thread::sleep(Duration::from_secs(45));
            if hidden_flag.load(Ordering::Relaxed) {
                let _ = trim_proxy.send_event(UserEvent::PeriodicTrim);
            }
        }
    });

    let open_id = item_open.id().clone();
    let trim_id = item_trim.id().clone();
    let reload_id = item_reload.id().clone();
    let autostart_id = item_autostart.id().clone();
    let quit_id = item_quit.id().clone();

    let mut webview = Some(webview);
    let mut tray_opt = Some(tray);

    event_loop.run(move |event, _, control_flow| {
        *control_flow = ControlFlow::Wait;

        match event {
            Event::NewEvents(StartCause::Init) => {
                if start_minimized {
                    let mb = trim_process_tree_ram();
                    if let Some(t) = tray_opt.as_ref() {
                        let _ = t.set_tooltip(Some(format!("WhatsApp ({mb:.0} MB)")));
                    }
                }
            }
            Event::WindowEvent {
                event: WindowEvent::CloseRequested,
                ..
            } => {
                // Hide to tray instead of exiting: keeps session signed in & notifications live.
                window.set_visible(false);
                is_hidden.store(true, Ordering::Relaxed);
                let mb = trim_process_tree_ram();
                if let Some(t) = tray_opt.as_ref() {
                    let _ = t.set_tooltip(Some(format!("WhatsApp ({mb:.0} MB)")));
                }
            }
            Event::WindowEvent {
                event: WindowEvent::Resized(_),
                ..
            } => {
                if window.is_minimized() {
                    is_hidden.store(true, Ordering::Relaxed);
                    let mb = trim_process_tree_ram();
                    if let Some(t) = tray_opt.as_ref() {
                        let _ = t.set_tooltip(Some(format!("WhatsApp ({mb:.0} MB)")));
                    }
                } else if window.is_visible() {
                    is_hidden.store(false, Ordering::Relaxed);
                }
            }
            Event::UserEvent(UserEvent::TrayClick) => {
                if window.is_visible() && !window.is_minimized() {
                    window.set_focus();
                } else {
                    window.set_minimized(false);
                    window.set_visible(true);
                    window.set_focus();
                    is_hidden.store(false, Ordering::Relaxed);
                }
            }
            Event::UserEvent(UserEvent::PeriodicTrim) => {
                let mb = if is_hidden.load(Ordering::Relaxed) {
                    trim_process_tree_ram()
                } else {
                    measure_process_tree_ram_mb()
                };
                if let Some(t) = tray_opt.as_ref() {
                    let _ = t.set_tooltip(Some(format!("WhatsApp ({mb:.0} MB)")));
                }
            }
            Event::UserEvent(UserEvent::Menu(menu_event)) => {
                let id = menu_event.id;
                if id == open_id {
                    window.set_minimized(false);
                    window.set_visible(true);
                    window.set_focus();
                    is_hidden.store(false, Ordering::Relaxed);
                } else if id == trim_id {
                    let mb = trim_process_tree_ram();
                    if let Some(t) = tray_opt.as_ref() {
                        let _ = t.set_tooltip(Some(format!("WhatsApp ({mb:.0} MB)")));
                    }
                } else if id == reload_id {
                    if let Some(wv) = webview.as_ref() {
                        let _ = wv.load_url(WHATSAPP_URL);
                    }
                } else if id == autostart_id {
                    let next = !is_autostart_enabled();
                    set_autostart(next);
                    item_autostart.set_checked(next);
                } else if id == quit_id {
                    // Drop WebView cleanly so WebView2 flushes cookies/IndexedDB/session to disk.
                    drop(webview.take());
                    drop(tray_opt.take());
                    clear_instance_hwnd();
                    *control_flow = ControlFlow::Exit;
                }
            }
            _ => {}
        }
    });
}
