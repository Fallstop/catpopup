//! Cat Popup for Windows.
//!
//! On average once every two hours (random, exponential gaps), and whenever
//! Ctrl+Alt+Shift+C is pressed, a random cat appears in the centre of every
//! monitor with a vine boom, then immediately fades out over two seconds.
//!
//! Running the exe from anywhere other than the install folder installs it
//! (per-user, no admin), sets it to start at login and starts it. It shows up
//! in Settings → Apps as "Cat Popup" and can be uninstalled from there.
#![windows_subsystem = "windows"]

use std::cell::RefCell;
use std::ffi::c_void;
use std::io::Read;
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Graphics::Dwm::*;
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::Media::Audio::*;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Registry::*;
use windows_sys::Win32::System::Threading::CreateMutexW;
use windows_sys::Win32::UI::HiDpi::*;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::*;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

const APP_NAME: &str = "Cat Popup";
const CONTROL_CLASS: &str = "CatPopupControlWindow";
const POPUP_CLASS: &str = "CatPopupImageWindow";
const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const UNINSTALL_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Uninstall\CatPopup";

const MEAN_INTERVAL_SECS: f64 = 2.0 * 60.0 * 60.0;
const FADE: Duration = Duration::from_secs(2);
const MAX_SIZE: u32 = 600;

const WM_APP_TRIGGER: u32 = WM_APP + 1;
const HOTKEY_ID: i32 = 1;
const FADE_TIMER_ID: usize = 1;

static VINE_BOOM: &[u8] = include_bytes!("../assets/vine-boom.wav");

/// Next cat, downloaded ahead of time so the popup is instant.
static NEXT_CAT: Mutex<Option<Cat>> = Mutex::new(None);
static FETCHING: AtomicBool = AtomicBool::new(false);

struct Cat {
    width: i32,
    height: i32,
    bgra: Vec<u8>,
}

struct Fade {
    start: Instant,
    windows: Vec<HWND>,
}

thread_local! {
    static FADES: RefCell<Vec<Fade>> = const { RefCell::new(Vec::new()) };
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn main() {
    unsafe {
        SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|a| a == "--uninstall") {
        uninstall();
        return;
    }
    let installed = install_path();
    let me = std::env::current_exe().ok().and_then(|p| p.canonicalize().ok());
    let is_installed_copy = match (&me, installed.canonicalize().ok()) {
        (Some(a), Some(b)) => *a == b,
        _ => false,
    };
    if is_installed_copy || args.iter().any(|a| a == "--run") {
        run_daemon();
    } else {
        install();
    }
}

// ---------------------------------------------------------------- install

fn install_dir() -> PathBuf {
    let base = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    base.join("CatPopup")
}

fn install_path() -> PathBuf {
    install_dir().join("CatPopup.exe")
}

fn message_box(text: &str, error: bool) {
    let flags = if error { MB_ICONERROR } else { MB_ICONINFORMATION };
    unsafe {
        MessageBoxW(null_mut(), wide(text).as_ptr(), wide(APP_NAME).as_ptr(), flags | MB_OK);
    }
}

fn set_reg_string(subkey: &str, name: &str, value: &str) {
    let data = wide(value);
    unsafe {
        RegSetKeyValueW(
            HKEY_CURRENT_USER,
            wide(subkey).as_ptr(),
            wide(name).as_ptr(),
            REG_SZ,
            data.as_ptr() as *const c_void,
            (data.len() * 2) as u32,
        );
    }
}

fn set_reg_dword(subkey: &str, name: &str, value: u32) {
    unsafe {
        RegSetKeyValueW(
            HKEY_CURRENT_USER,
            wide(subkey).as_ptr(),
            wide(name).as_ptr(),
            REG_DWORD,
            &value as *const u32 as *const c_void,
            4,
        );
    }
}

/// Ask an already-running copy to quit, and wait for it to go.
fn stop_running_instance() {
    unsafe {
        let hwnd = FindWindowW(wide(CONTROL_CLASS).as_ptr(), null());
        if !hwnd.is_null() {
            PostMessageW(hwnd, WM_CLOSE, 0, 0);
            for _ in 0..50 {
                std::thread::sleep(Duration::from_millis(100));
                if FindWindowW(wide(CONTROL_CLASS).as_ptr(), null()).is_null() {
                    break;
                }
            }
        }
    }
}

fn install() {
    let dest = install_path();
    stop_running_instance();
    let result = (|| -> std::io::Result<()> {
        std::fs::create_dir_all(install_dir())?;
        std::fs::copy(std::env::current_exe()?, &dest)?;
        Ok(())
    })();
    if let Err(e) = result {
        message_box(&format!("Couldn't install Cat Popup:\n{e}"), true);
        return;
    }
    let exe = dest.display().to_string();
    set_reg_string(RUN_KEY, "CatPopup", &format!("\"{exe}\""));
    set_reg_string(UNINSTALL_KEY, "DisplayName", APP_NAME);
    set_reg_string(UNINSTALL_KEY, "DisplayIcon", &exe);
    set_reg_string(UNINSTALL_KEY, "Publisher", "Cat Popup");
    set_reg_string(UNINSTALL_KEY, "DisplayVersion", env!("CARGO_PKG_VERSION"));
    set_reg_string(UNINSTALL_KEY, "InstallLocation", &install_dir().display().to_string());
    set_reg_string(UNINSTALL_KEY, "UninstallString", &format!("\"{exe}\" --uninstall"));
    set_reg_dword(UNINSTALL_KEY, "NoModify", 1);
    set_reg_dword(UNINSTALL_KEY, "NoRepair", 1);

    let _ = std::process::Command::new(&dest).spawn();
    message_box(
        "Cat Popup is installed and running.\n\n\
         A cat will appear at random, about once every two hours.\n\
         Press Ctrl+Alt+Shift+C for a cat on demand.\n\n\
         Uninstall it from Settings → Apps → Installed apps.",
        false,
    );
}

fn uninstall() {
    stop_running_instance();
    unsafe {
        RegDeleteKeyValueW(HKEY_CURRENT_USER, wide(RUN_KEY).as_ptr(), wide("CatPopup").as_ptr());
        RegDeleteTreeW(HKEY_CURRENT_USER, wide(UNINSTALL_KEY).as_ptr());
    }
    // The exe can't delete itself while running, so have cmd do it once we exit.
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let dir = install_dir();
    let _ = std::process::Command::new("cmd")
        .raw_arg(format!(
            "/c ping -n 3 127.0.0.1 >nul & rmdir /s /q \"{}\"",
            dir.display()
        ))
        .creation_flags(CREATE_NO_WINDOW)
        .spawn();
    message_box("Cat Popup has been uninstalled.", false);
}

// ---------------------------------------------------------------- cats

fn fetch_cat() -> Option<Cat> {
    for _ in 0..5 {
        match try_fetch_cat() {
            Ok(Some(cat)) => return Some(cat),
            Ok(None) => continue,
            Err(_) => std::thread::sleep(Duration::from_secs(5)),
        }
    }
    None
}

fn try_fetch_cat() -> Result<Option<Cat>, Box<dyn std::error::Error>> {
    let agent = ureq::AgentBuilder::new()
        .tls_connector(std::sync::Arc::new(native_tls::TlsConnector::new()?))
        .timeout(Duration::from_secs(30))
        .build();
    let json = agent
        .get("https://api.thecatapi.com/v1/images/search")
        .set("User-Agent", "catpopup")
        .call()?
        .into_string()?;
    let marker = "\"url\":\"";
    let start = json.find(marker).ok_or("no url")? + marker.len();
    let end = start + json[start..].find('"').ok_or("bad url")?;
    let url = &json[start..end];
    if url.ends_with(".gif") {
        return Ok(None);
    }
    let mut bytes = Vec::new();
    agent
        .get(url)
        .set("User-Agent", "catpopup")
        .call()?
        .into_reader()
        .take(30 * 1024 * 1024)
        .read_to_end(&mut bytes)?;
    let img = image::load_from_memory(&bytes)?.thumbnail(MAX_SIZE, MAX_SIZE).to_rgba8();
    let (w, h) = img.dimensions();
    let mut bgra = img.into_raw();
    for px in bgra.chunks_exact_mut(4) {
        px.swap(0, 2);
        px[3] = 255;
    }
    Ok(Some(Cat { width: w as i32, height: h as i32, bgra }))
}

/// Download the next cat in the background (if not already doing so).
/// If `then_show` is set, show it as soon as it arrives.
fn refill(control: HWND, then_show: bool) {
    if FETCHING.swap(true, Ordering::SeqCst) {
        return;
    }
    let control = control as isize;
    std::thread::spawn(move || {
        let cat = fetch_cat();
        let ok = cat.is_some();
        if ok {
            *NEXT_CAT.lock().unwrap() = cat;
        }
        FETCHING.store(false, Ordering::SeqCst);
        if ok && then_show {
            unsafe { PostMessageW(control as HWND, WM_APP_TRIGGER, 0, 0) };
        }
    });
}

// ---------------------------------------------------------------- daemon

fn run_daemon() {
    unsafe {
        // Only one copy runs; a second launch just asks the first for a cat.
        CreateMutexW(null(), 0, wide("Local\\CatPopupSingleInstance").as_ptr());
        if GetLastError() == ERROR_ALREADY_EXISTS {
            let hwnd = FindWindowW(wide(CONTROL_CLASS).as_ptr(), null());
            if !hwnd.is_null() {
                PostMessageW(hwnd, WM_APP_TRIGGER, 0, 0);
            }
            return;
        }

        let hinstance = GetModuleHandleW(null());
        let control_class = wide(CONTROL_CLASS);
        RegisterClassW(&WNDCLASSW {
            style: 0,
            lpfnWndProc: Some(control_proc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: hinstance,
            hIcon: null_mut(),
            hCursor: null_mut(),
            hbrBackground: null_mut(),
            lpszMenuName: null(),
            lpszClassName: control_class.as_ptr(),
        });
        let popup_class = wide(POPUP_CLASS);
        RegisterClassW(&WNDCLASSW {
            style: 0,
            lpfnWndProc: Some(DefWindowProcW),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: hinstance,
            hIcon: null_mut(),
            hCursor: null_mut(),
            hbrBackground: null_mut(),
            lpszMenuName: null(),
            lpszClassName: popup_class.as_ptr(),
        });

        // A hidden top-level window (not message-only, so FindWindow sees it).
        let control = CreateWindowExW(
            WS_EX_TOOLWINDOW,
            control_class.as_ptr(),
            wide(APP_NAME).as_ptr(),
            WS_POPUP,
            0, 0, 0, 0,
            null_mut(),
            null_mut(),
            hinstance,
            null(),
        );
        if control.is_null() {
            return;
        }

        RegisterHotKey(control, HOTKEY_ID, MOD_CONTROL | MOD_ALT | MOD_SHIFT | MOD_NOREPEAT, 'C' as u32);
        refill(control, false);

        // Random timer: exponential gaps averaging MEAN_INTERVAL_SECS.
        let control_addr = control as isize;
        std::thread::spawn(move || loop {
            let u = fastrand::f64();
            let secs = -(1.0 - u).ln() * MEAN_INTERVAL_SECS;
            std::thread::sleep(Duration::from_secs_f64(secs));
            PostMessageW(control_addr as HWND, WM_APP_TRIGGER, 0, 0);
        });

        let mut msg: MSG = std::mem::zeroed();
        while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

unsafe extern "system" fn control_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_HOTKEY | WM_APP_TRIGGER => {
            let cat = NEXT_CAT.lock().unwrap().take();
            match cat {
                Some(cat) => {
                    show_cat(hwnd, &cat);
                    refill(hwnd, false);
                }
                None => refill(hwnd, true),
            }
            0
        }
        WM_TIMER if wparam == FADE_TIMER_ID => {
            tick_fades(hwnd);
            0
        }
        WM_DESTROY => {
            PostQuitMessage(0);
            0
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

unsafe extern "system" fn collect_monitor(_: HMONITOR, _: HDC, rect: *mut RECT, data: LPARAM) -> BOOL {
    let list = &mut *(data as *mut Vec<RECT>);
    list.push(*rect);
    TRUE
}

unsafe fn show_cat(control: HWND, cat: &Cat) {
    let mut monitors: Vec<RECT> = Vec::new();
    EnumDisplayMonitors(null_mut(), null(), Some(collect_monitor), &mut monitors as *mut _ as LPARAM);
    if monitors.is_empty() {
        monitors.push(RECT {
            left: 0,
            top: 0,
            right: GetSystemMetrics(SM_CXSCREEN),
            bottom: GetSystemMetrics(SM_CYSCREEN),
        });
    }

    // Build the bitmap once and reuse it for every monitor's window.
    let screen_dc = GetDC(null_mut());
    let mem_dc = CreateCompatibleDC(screen_dc);
    let mut bmi: BITMAPINFO = std::mem::zeroed();
    bmi.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
    bmi.bmiHeader.biWidth = cat.width;
    bmi.bmiHeader.biHeight = -cat.height; // top-down
    bmi.bmiHeader.biPlanes = 1;
    bmi.bmiHeader.biBitCount = 32;
    bmi.bmiHeader.biCompression = BI_RGB;
    let mut bits: *mut c_void = null_mut();
    let bitmap = CreateDIBSection(screen_dc, &bmi, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
    if bitmap.is_null() || bits.is_null() {
        DeleteDC(mem_dc);
        ReleaseDC(null_mut(), screen_dc);
        return;
    }
    std::ptr::copy_nonoverlapping(cat.bgra.as_ptr(), bits as *mut u8, cat.bgra.len());
    let old = SelectObject(mem_dc, bitmap);

    let popup_class = wide(POPUP_CLASS);
    let hinstance = GetModuleHandleW(null());
    let size = SIZE { cx: cat.width, cy: cat.height };
    let src = POINT { x: 0, y: 0 };
    let blend = BLENDFUNCTION {
        BlendOp: AC_SRC_OVER as u8,
        BlendFlags: 0,
        SourceConstantAlpha: 255,
        AlphaFormat: AC_SRC_ALPHA as u8,
    };
    let mut windows = Vec::new();
    for m in &monitors {
        let x = m.left + ((m.right - m.left) - cat.width) / 2;
        let y = m.top + ((m.bottom - m.top) - cat.height) / 2;
        let hwnd = CreateWindowExW(
            WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TRANSPARENT,
            popup_class.as_ptr(),
            wide(APP_NAME).as_ptr(),
            WS_POPUP,
            x, y, cat.width, cat.height,
            null_mut(),
            null_mut(),
            hinstance,
            null(),
        );
        if hwnd.is_null() {
            continue;
        }
        // No open/close animations: it should appear instantly.
        let disable: BOOL = TRUE;
        DwmSetWindowAttribute(
            hwnd,
            DWMWA_TRANSITIONS_FORCEDISABLED as u32,
            &disable as *const BOOL as *const c_void,
            std::mem::size_of::<BOOL>() as u32,
        );
        let dst = POINT { x, y };
        UpdateLayeredWindow(hwnd, screen_dc, &dst, &size, mem_dc, &src, 0, &blend, ULW_ALPHA);
        ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        windows.push(hwnd);
    }

    SelectObject(mem_dc, old);
    DeleteObject(bitmap);
    DeleteDC(mem_dc);
    ReleaseDC(null_mut(), screen_dc);

    if windows.is_empty() {
        return;
    }
    PlaySoundW(VINE_BOOM.as_ptr() as *const u16, null_mut(), SND_MEMORY | SND_ASYNC | SND_NODEFAULT);
    FADES.with(|f| f.borrow_mut().push(Fade { start: Instant::now(), windows }));
    SetTimer(control, FADE_TIMER_ID, 15, None);
}

unsafe fn tick_fades(control: HWND) {
    let remaining = FADES.with(|f| {
        let mut fades = f.borrow_mut();
        fades.retain(|fade| {
            let t = fade.start.elapsed();
            if t >= FADE {
                for &w in &fade.windows {
                    DestroyWindow(w);
                }
                return false;
            }
            let alpha = (255.0 * (1.0 - t.as_secs_f64() / FADE.as_secs_f64())).round() as u8;
            let blend = BLENDFUNCTION {
                BlendOp: AC_SRC_OVER as u8,
                BlendFlags: 0,
                SourceConstantAlpha: alpha,
                AlphaFormat: AC_SRC_ALPHA as u8,
            };
            for &w in &fade.windows {
                UpdateLayeredWindow(w, null_mut(), null(), null(), null_mut(), null(), 0, &blend, ULW_ALPHA);
            }
            true
        });
        fades.len()
    });
    if remaining == 0 {
        KillTimer(control, FADE_TIMER_ID);
    }
}
