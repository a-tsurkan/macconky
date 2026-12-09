//! The desktop window: a click-through layered window drawn with per-pixel alpha, kept on the desktop
//! layer (raised over "Show desktop"), optional blur behind, a tray icon with a menu, autostart.

use crate::app::App;
use crate::config::Color;
use crate::util::wide;
use std::cell::RefCell;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::time::Instant;

use windows::core::{s, w, BOOL, PCWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::Console::AttachConsole;
use windows::Win32::System::LibraryLoader::{GetModuleFileNameW, GetModuleHandleW, GetProcAddress, LoadLibraryW};
use windows::Win32::System::Registry::*;
use windows::Win32::UI::Accessibility::{SetWinEventHook, UnhookWinEvent, HWINEVENTHOOK};
use windows::Win32::UI::HiDpi::{GetDpiForWindow, SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2};
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;

const WM_REDRAW: u32 = WM_APP + 1;
const WM_TRAY: u32 = WM_APP + 2;
const TIMER_ID: usize = 1;
const RUN_KEY: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Run";
const RUN_VALUE: &str = "WinConky";

const CMD_TOGGLE: usize = 1;
const CMD_RELOAD: usize = 2;
const CMD_EDIT: usize = 3;
const CMD_FOLDER: usize = 4;
const CMD_AUTOSTART: usize = 5;
const CMD_QUIT: usize = 6;
const CMD_ELEVATE: usize = 7;
/// Scheduled task that starts WinConky elevated at logon, without a UAC prompt.
const TASK_NAME: &str = "WinConky";

static MAIN_HWND: AtomicIsize = AtomicIsize::new(0);
static DESKTOP_MODE: AtomicBool = AtomicBool::new(true);
static RAISED: AtomicBool = AtomicBool::new(false);
static REDRAW_PENDING: AtomicBool = AtomicBool::new(false);

struct Dib {
    dc: HDC,
    bmp: HBITMAP,
    old: HGDIOBJ,
    bits: *mut u8,
    w: i32,
    h: i32,
}

impl Drop for Dib {
    fn drop(&mut self) {
        unsafe {
            SelectObject(self.dc, self.old);
            let _ = DeleteObject(HGDIOBJ(self.bmp.0));
            let _ = DeleteDC(self.dc);
        }
    }
}

struct State {
    app: App,
    hwnd: HWND,
    tray: HWND,
    icon: HICON,
    scale: f32,
    visible: bool,
    dib: Option<Dib>,
    updates: u64,
    max_updates: Option<u64>,
    taskbar_created: u32,
    region: (i32, i32, i32),
    timer_ms: u32,
    last_sample: Option<Instant>,
    error: Option<String>,
    blur_on: Option<bool>,
}

thread_local! {
    static STATE: RefCell<Option<State>> = const { RefCell::new(None) };
}

/// Runs `f` on the window state unless it is already in use (re-entrant window messages).
fn with_state<R>(f: impl FnOnce(&mut State) -> R) -> Option<R> {
    STATE.with(|s| s.try_borrow_mut().ok().and_then(|mut g| g.as_mut().map(f)))
}

/// A GUI-subsystem program has no console: borrow the parent's so --help, -o and -s print to the
/// terminal. Redirected output (pipes, files) is left alone.
/// Diagnostics on stderr when WINCONKY_DEBUG is set (CI smoke test).
fn debug(msg: &str) {
    if std::env::var_os("WINCONKY_DEBUG").is_some() {
        eprintln!("[winconky] {msg}");
    }
}

pub fn attach_console() {
    use windows::Win32::System::Console::{GetStdHandle, STD_OUTPUT_HANDLE};
    unsafe {
        let out = GetStdHandle(STD_OUTPUT_HANDLE);
        if out.is_err() || out.as_ref().is_ok_and(|h| h.is_invalid() || h.0.is_null()) {
            let _ = AttachConsole(u32::MAX); // ATTACH_PARENT_PROCESS
        }
    }
}

pub fn message_box(text: &str) {
    let t = wide(text);
    unsafe {
        MessageBoxW(None, PCWSTR(t.as_ptr()), w!("WinConky"), MB_ICONERROR);
    }
}

fn main_hwnd() -> HWND {
    HWND(MAIN_HWND.load(Ordering::Relaxed) as *mut c_void)
}

// ---- monitors

fn monitors() -> Vec<(RECT, bool)> {
    unsafe extern "system" fn cb(m: HMONITOR, _: HDC, _: *mut RECT, data: LPARAM) -> BOOL {
        let list = unsafe { &mut *(data.0 as *mut Vec<(RECT, bool)>) };
        let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
        if unsafe { GetMonitorInfoW(m, &mut mi) }.as_bool() {
            list.push((mi.rcWork, mi.dwFlags & MONITORINFOF_PRIMARY != 0));
        }
        BOOL(1)
    }
    let mut list: Vec<(RECT, bool)> = Vec::new();
    unsafe {
        let _ = EnumDisplayMonitors(None, None, Some(cb), LPARAM(&mut list as *mut _ as isize));
    }
    list
}

fn work_area(head: Option<i64>) -> RECT {
    let list = monitors();
    if let Some(h) = head {
        if let Some(m) = list.get(h.max(0) as usize) {
            return m.0;
        }
    }
    list.iter().find(|m| m.1).or(list.first()).map(|m| m.0).unwrap_or(RECT { left: 0, top: 0, right: 1280, bottom: 720 })
}

/// Window origin for the conky alignment and gaps (gaps in layout pixels).
fn position(alignment: &str, gap_x: f32, gap_y: f32, w: i32, h: i32, area: RECT, scale: f32) -> (i32, i32) {
    let a = alignment.to_lowercase().replace(['-', ' '], "_");
    let a = match a.as_str() {
        "tl" => "top_left",
        "tr" => "top_right",
        "tm" => "top_middle",
        "bl" => "bottom_left",
        "br" => "bottom_right",
        "bm" => "bottom_middle",
        "ml" => "middle_left",
        "mr" => "middle_right",
        "mm" => "middle_middle",
        other => other,
    }
    .to_string();
    let gx = (gap_x * scale).round() as i32;
    let gy = (gap_y * scale).round() as i32;
    let (aw, ah) = (area.right - area.left, area.bottom - area.top);
    if a == "none" {
        return (area.left + gx, area.top + gy);
    }
    let x = if a.ends_with("right") {
        area.right - w - gx
    } else if a.ends_with("middle") {
        area.left + (aw - w) / 2 + gx
    } else {
        area.left + gx
    };
    let y = if a.starts_with("bottom") {
        area.bottom - h - gy
    } else if a.starts_with("middle") {
        area.top + (ah - h) / 2 + gy
    } else {
        area.top + gy
    };
    (x, y)
}

// ---- blur behind (undocumented SetWindowCompositionAttribute, Windows 10 / 11)

#[repr(C)]
struct AccentPolicy {
    state: u32,
    flags: u32,
    gradient: u32,
    animation: u32,
}

#[repr(C)]
struct CompositionData {
    attribute: u32,
    data: *mut c_void,
    size: usize,
}

/// Blur only works with "Transparency effects" on and a local (non-RDP) session; otherwise Windows fills
/// the accent with an opaque colour, so the panel falls back to plain per-pixel transparency.
fn blur_available() -> bool {
    let key = "Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize";
    let reg = crate::metrics::win::reg_dword(HKEY_CURRENT_USER, key, "EnableTransparency");
    let transparency = reg.unwrap_or(1) != 0;
    let remote = unsafe { GetSystemMetrics(SM_REMOTESESSION) } != 0;
    let software = software_display();
    debug(&format!("EnableTransparency {reg:?}, remote session {remote}, software display {software}"));
    transparency && !remote && !software
}

/// True when every display adapter on the desktop is a Microsoft software / virtual one (Basic Display,
/// Hyper-V, Remote Display): DWM draws the blur black there.
fn software_display() -> bool {
    let mut names = Vec::new();
    for i in 0.. {
        let mut dd = DISPLAY_DEVICEW { cb: std::mem::size_of::<DISPLAY_DEVICEW>() as u32, ..Default::default() };
        if !unsafe { EnumDisplayDevicesW(PCWSTR::null(), i, &mut dd, 0) }.as_bool() {
            break;
        }
        if dd.StateFlags & DISPLAY_DEVICE_ATTACHED_TO_DESKTOP != DISPLAY_DEVICE_STATE_FLAGS(0) {
            let end = dd.DeviceString.iter().position(|&c| c == 0).unwrap_or(dd.DeviceString.len());
            names.push(String::from_utf16_lossy(&dd.DeviceString[..end]));
        }
    }
    debug(&format!("display adapters: {names:?}"));
    !names.is_empty()
        && names.iter().all(|n| ["Microsoft Basic", "Microsoft Hyper-V", "Microsoft Remote"].iter().any(|p| n.starts_with(p)))
}

fn set_blur(hwnd: HWND, on: bool, acrylic: bool) {
    type Swca = unsafe extern "system" fn(HWND, *mut CompositionData) -> BOOL;
    unsafe {
        let Ok(user32) = LoadLibraryW(w!("user32.dll")) else { return };
        let Some(f) = GetProcAddress(user32, s!("SetWindowCompositionAttribute")) else { return };
        let f: Swca = std::mem::transmute(f);
        let state = if !on { 0 } else if acrylic { 4 } else { 3 };
        let mut policy = AccentPolicy { state, flags: 0, gradient: 0x0100_0000, animation: 0 };
        let mut data = CompositionData { attribute: 19, data: &mut policy as *mut _ as *mut c_void, size: std::mem::size_of::<AccentPolicy>() };
        let _ = f(hwnd, &mut data);
    }
}

/// The window region covering the drawn panel: per row, the span whose alpha is at least half
/// the panel's own (rows with the same span merged). The panel is convex, so a span per row is
/// exact; pixels outside it are the antialiased edge, which the blur must not reach.
fn panel_region(rgba: &[u8], w: i32, h: i32) -> HRGN {
    let alpha = |x: i32, y: i32| rgba[((y * w + x) * 4 + 3) as usize];
    // The panel background is the faintest pixel in the middle of the middle row (text and bars
    // only add to it).
    let mid = h / 2;
    let panel = (w / 4..(3 * w / 4).max(w / 4 + 1)).map(|x| alpha(x.min(w - 1), mid)).min().unwrap_or(255);
    let threshold = (panel / 2).max(1);
    let span = |y: i32| -> Option<(i32, i32)> {
        let l = (0..w).find(|&x| alpha(x, y) >= threshold)?;
        let r = (0..w).rev().find(|&x| alpha(x, y) >= threshold)?;
        Some((l, r + 1))
    };
    unsafe {
        let rgn = CreateRectRgn(0, 0, 0, 0);
        let mut y = 0;
        while y < h {
            let Some(s) = span(y) else {
                y += 1;
                continue;
            };
            let mut y2 = y + 1;
            while y2 < h && span(y2) == Some(s) {
                y2 += 1;
            }
            let part = CreateRectRgn(s.0, y, s.1, y2);
            CombineRgn(Some(rgn), Some(rgn), Some(part), RGN_OR);
            let _ = DeleteObject(part.into());
            y = y2;
        }
        rgn
    }
}

// ---- autostart

fn exe_path() -> String {
    let mut buf = vec![0u16; 1024];
    let n = unsafe { GetModuleFileNameW(None, &mut buf) } as usize;
    String::from_utf16_lossy(&buf[..n])
}

fn is_elevated() -> bool {
    unsafe { IsUserAnAdmin() }.as_bool()
}

/// Runs a console tool without showing a window; true when it exits with 0.
fn run_hidden(exe: &str, args: &[&str]) -> bool {
    use std::os::windows::process::CommandExt;
    std::process::Command::new(exe).args(args).creation_flags(0x0800_0000).status().is_ok_and(|s| s.success()) // CREATE_NO_WINDOW
}

fn task_exists() -> bool {
    run_hidden("schtasks.exe", &["/Query", "/TN", TASK_NAME])
}

fn autostart_enabled() -> bool {
    crate::metrics::win::reg_string(HKEY_CURRENT_USER, RUN_KEY, RUN_VALUE).is_some() || task_exists()
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

/// Start at logon as administrator: a scheduled task with the highest run level for this user,
/// interactive, allowed on battery and without a time limit (what `schtasks /Create /SC ONLOGON`
/// alone would not give: such a task does not start on a laptop running on battery).
fn create_elevated_task(config: Option<&std::path::Path>) -> bool {
    let user = format!("{}\\{}", std::env::var("USERDOMAIN").unwrap_or_default(), std::env::var("USERNAME").unwrap_or_default());
    let args = config.map(|c| format!("-c \"{}\"", c.display())).unwrap_or_default();
    let xml = format!(
        r#"<?xml version="1.0" encoding="UTF-16"?>
<Task version="1.2" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
  <RegistrationInfo><Description>WinConky desktop system monitor</Description></RegistrationInfo>
  <Triggers><LogonTrigger><Enabled>true</Enabled><UserId>{user}</UserId><Delay>PT10S</Delay></LogonTrigger></Triggers>
  <Principals><Principal id="Author"><UserId>{user}</UserId><LogonType>InteractiveToken</LogonType><RunLevel>HighestAvailable</RunLevel></Principal></Principals>
  <Settings>
    <MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>
    <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>
    <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>
    <ExecutionTimeLimit>PT0S</ExecutionTimeLimit>
    <Priority>7</Priority>
  </Settings>
  <Actions Context="Author"><Exec><Command>{exe}</Command><Arguments>{args}</Arguments></Exec></Actions>
</Task>
"#,
        user = xml_escape(&user),
        exe = xml_escape(&exe_path()),
        args = xml_escape(&args)
    );
    let path = std::env::temp_dir().join("winconky-task.xml");
    // schtasks reads the file as UTF-16 with a byte order mark.
    let mut bytes = vec![0xFF, 0xFE];
    for u in xml.encode_utf16() {
        bytes.extend_from_slice(&u.to_le_bytes());
    }
    if std::fs::write(&path, bytes).is_err() {
        return false;
    }
    let ok = run_hidden("schtasks.exe", &["/Create", "/TN", TASK_NAME, "/XML", &path.to_string_lossy(), "/F"]);
    let _ = std::fs::remove_file(&path);
    ok
}

fn set_run_key(on: bool, config: Option<&std::path::Path>) {
    let (k, v) = (wide(RUN_KEY), wide(RUN_VALUE));
    unsafe {
        if on {
            let mut cmd = format!("\"{}\"", exe_path());
            if let Some(c) = config {
                cmd.push_str(&format!(" -c \"{}\"", c.display()));
            }
            let data = wide(&cmd);
            let _ = RegSetKeyValueW(
                HKEY_CURRENT_USER,
                PCWSTR(k.as_ptr()),
                PCWSTR(v.as_ptr()),
                REG_SZ.0,
                Some(data.as_ptr() as *const c_void),
                (data.len() * 2) as u32,
            );
        } else {
            let _ = RegDeleteKeyValueW(HKEY_CURRENT_USER, PCWSTR(k.as_ptr()), PCWSTR(v.as_ptr()));
        }
    }
}

/// Autostart. Running as administrator, WinConky registers a scheduled task that starts it
/// elevated (needed for GIGABYTE's controller sensors); otherwise the usual Run key.
fn set_autostart(on: bool, config: Option<&std::path::Path>) {
    if on {
        if is_elevated() && create_elevated_task(config) {
            set_run_key(false, None);
        } else {
            set_run_key(true, config);
        }
    } else {
        set_run_key(false, None);
        if task_exists() && !run_hidden("schtasks.exe", &["/Delete", "/TN", TASK_NAME, "/F"]) {
            // A task created as administrator can only be removed as administrator.
            let args = wide(&format!("/Delete /TN {TASK_NAME} /F"));
            unsafe {
                ShellExecuteW(None, w!("runas"), w!("schtasks.exe"), PCWSTR(args.as_ptr()), PCWSTR::null(), SW_HIDE);
            }
        }
    }
}

/// Starts WinConky again as administrator (UAC prompt) with the same arguments, then quits.
fn relaunch_elevated() {
    let args: Vec<String> = std::env::args()
        .skip(1)
        .map(|a| if a.contains(' ') || a.is_empty() { format!("\"{a}\"") } else { a })
        .collect();
    let exe = wide(&exe_path());
    let params = wide(&args.join(" "));
    let r = unsafe { ShellExecuteW(None, w!("runas"), PCWSTR(exe.as_ptr()), PCWSTR(params.as_ptr()), PCWSTR::null(), SW_SHOWNORMAL) };
    if r.0 as isize > 32 {
        // The elevated instance is starting: this one quits (its tray icon goes with it).
        unsafe {
            let _ = DestroyWindow(main_hwnd());
        }
    }
}

// ---- tray icon

fn make_icon() -> HICON {
    use tiny_skia::{FillRule, Paint, PathBuilder, Pixmap, Rect, Stroke, Transform};
    let size = 32u32;
    let mut pm = Pixmap::new(size, size).unwrap();
    let mut paint = Paint { anti_alias: true, ..Default::default() };
    paint.set_color(Color::rgb(0x0B0E14).with_alpha(0.92).skia());
    let r = 7.0;
    let mut pb = PathBuilder::new();
    let (x0, y0, x1, y1) = (1.0, 1.0, 31.0, 31.0);
    pb.move_to(x0 + r, y0);
    pb.line_to(x1 - r, y0);
    pb.quad_to(x1, y0, x1, y0 + r);
    pb.line_to(x1, y1 - r);
    pb.quad_to(x1, y1, x1 - r, y1);
    pb.line_to(x0 + r, y1);
    pb.quad_to(x0, y1, x0, y1 - r);
    pb.line_to(x0, y0 + r);
    pb.quad_to(x0, y0, x0 + r, y0);
    pb.close();
    if let Some(p) = pb.finish() {
        pm.fill_path(&p, &paint, FillRule::Winding, Transform::identity(), None);
        paint.set_color(Color::rgb(0xFFFFFF).with_alpha(0.25).skia());
        pm.stroke_path(&p, &paint, &Stroke { width: 1.0, ..Default::default() }, Transform::identity(), None);
    }
    for (i, (h, c)) in [(14.0, 0x7AA2F7), (20.0, 0xBB9AF7), (10.0, 0x9ECE6A)].iter().enumerate() {
        paint.set_color(Color::rgb(*c).skia());
        if let Some(rect) = Rect::from_xywh(8.0 + i as f32 * 6.0, 25.0 - h, 4.0, *h) {
            pm.fill_rect(rect, &paint, Transform::identity(), None);
        }
    }
    unsafe {
        let mut bmi = BITMAPINFO::default();
        bmi.bmiHeader = BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: size as i32,
            biHeight: -(size as i32),
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        };
        let mut bits: *mut c_void = std::ptr::null_mut();
        let Ok(color) = CreateDIBSection(None, &bmi, DIB_RGB_COLORS, &mut bits, None, 0) else { return HICON::default() };
        copy_bgra(pm.data(), bits as *mut u8);
        let mask = CreateBitmap(size as i32, size as i32, 1, 1, None);
        let info = ICONINFO { fIcon: BOOL(1), xHotspot: 0, yHotspot: 0, hbmMask: mask, hbmColor: color };
        let icon = CreateIconIndirect(&info).unwrap_or_default();
        let _ = DeleteObject(HGDIOBJ(color.0));
        let _ = DeleteObject(HGDIOBJ(mask.0));
        icon
    }
}

fn copy_bgra(rgba: &[u8], dst: *mut u8) {
    let out = unsafe { std::slice::from_raw_parts_mut(dst, rgba.len()) };
    for (o, i) in out.chunks_exact_mut(4).zip(rgba.chunks_exact(4)) {
        o[0] = i[2];
        o[1] = i[1];
        o[2] = i[0];
        o[3] = i[3];
    }
}

fn tray_data(tray: HWND, icon: HICON, tip: &str) -> NOTIFYICONDATAW {
    let mut nid = NOTIFYICONDATAW {
        cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: tray,
        uID: 1,
        uFlags: NIF_ICON | NIF_MESSAGE | NIF_TIP,
        uCallbackMessage: WM_TRAY,
        hIcon: icon,
        ..Default::default()
    };
    for (i, c) in tip.encode_utf16().take(127).enumerate() {
        nid.szTip[i] = c;
    }
    nid
}

fn tray_add(tray: HWND, icon: HICON, tip: &str) {
    let nid = tray_data(tray, icon, tip);
    unsafe {
        let _ = Shell_NotifyIconW(NIM_ADD, &nid);
    }
}

fn tray_remove(tray: HWND) {
    let nid = tray_data(tray, HICON::default(), "");
    unsafe {
        let _ = Shell_NotifyIconW(NIM_DELETE, &nid);
    }
}

fn show_menu(tray: HWND) {
    let (visible, has_config) = with_state(|s| (s.visible, s.app.config_path.is_some())).unwrap_or((true, false));
    unsafe {
        let Ok(menu) = CreatePopupMenu() else { return };
        let item = |id: usize, text: &str, flags: MENU_ITEM_FLAGS| {
            let t = wide(text);
            let _ = AppendMenuW(menu, flags, id, PCWSTR(t.as_ptr()));
        };
        item(CMD_TOGGLE, if visible { "Hide widget" } else { "Show widget" }, MF_STRING);
        item(CMD_RELOAD, "Reload config", MF_STRING);
        item(CMD_EDIT, "Edit config…", MF_STRING);
        if has_config {
            item(CMD_FOLDER, "Open config folder", MF_STRING);
        }
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        item(CMD_AUTOSTART, "Start with Windows", if autostart_enabled() { MF_STRING | MF_CHECKED } else { MF_STRING });
        if !is_elevated() {
            item(CMD_ELEVATE, "Restart as administrator (laptop sensors)", MF_STRING);
        }
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        item(CMD_QUIT, "Quit WinConky", MF_STRING);
        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        let _ = SetForegroundWindow(tray);
        let cmd = TrackPopupMenu(menu, TPM_RETURNCMD | TPM_RIGHTBUTTON | TPM_BOTTOMALIGN, pt.x, pt.y, None, tray, None);
        let _ = PostMessageW(Some(tray), WM_NULL, WPARAM(0), LPARAM(0));
        let _ = DestroyMenu(menu);
        command(cmd.0 as usize);
    }
}

fn command(cmd: usize) {
    match cmd {
        CMD_TOGGLE => {
            with_state(|s| s.visible = !s.visible);
            let visible = with_state(|s| s.visible).unwrap_or(true);
            unsafe {
                let _ = ShowWindow(main_hwnd(), if visible { SW_SHOWNOACTIVATE } else { SW_HIDE });
            }
            if visible {
                request_redraw();
            }
        }
        CMD_RELOAD => {
            with_state(|s| s.reload());
        }
        CMD_EDIT => {
            let path = with_state(|s| s.app.config_path.clone()).flatten().unwrap_or_else(crate::app::default_config_path);
            if !path.exists() {
                if let Some(d) = path.parent() {
                    let _ = std::fs::create_dir_all(d);
                }
                let _ = std::fs::write(&path, crate::app::DEFAULT_CONFIG.replace('\n', "\r\n"));
            }
            let p = wide(&format!("\"{}\"", path.display()));
            unsafe {
                ShellExecuteW(None, w!("open"), w!("notepad.exe"), PCWSTR(p.as_ptr()), PCWSTR::null(), SW_SHOWNORMAL);
            }
        }
        CMD_FOLDER => {
            if let Some(path) = with_state(|s| s.app.config_path.clone()).flatten() {
                let p = wide(&format!("/select,\"{}\"", path.display()));
                unsafe {
                    ShellExecuteW(None, w!("open"), w!("explorer.exe"), PCWSTR(p.as_ptr()), PCWSTR::null(), SW_SHOWNORMAL);
                }
            }
        }
        CMD_AUTOSTART => {
            let cfg = with_state(|s| s.app.opts.config.clone()).flatten();
            set_autostart(!autostart_enabled(), cfg.as_deref());
        }
        CMD_ELEVATE => relaunch_elevated(),
        CMD_QUIT => unsafe {
            let _ = DestroyWindow(main_hwnd());
        },
        _ => {}
    }
}

fn request_redraw() {
    if !REDRAW_PENDING.swap(true, Ordering::AcqRel) {
        unsafe {
            let _ = PostMessageW(Some(main_hwnd()), WM_REDRAW, WPARAM(0), LPARAM(0));
        }
    }
}

// ---- desktop layer: raise over "Show desktop" (Win+D), sink again afterwards

/// The top-level window that draws the desktop (wallpaper and icons): Progman, or the WorkerW
/// hosting SHELLDLL_DefView when a wallpaper engine has split it off.
fn desktop_shell() -> Option<HWND> {
    unsafe {
        let progman = FindWindowW(w!("Progman"), PCWSTR::null()).ok();
        if let Some(p) = progman {
            if FindWindowExW(Some(p), None, w!("SHELLDLL_DefView"), PCWSTR::null()).is_ok() {
                return Some(p);
            }
        }
        let mut after: Option<HWND> = None;
        for _ in 0..64 {
            let Ok(w) = FindWindowExW(None, after, w!("WorkerW"), PCWSTR::null()) else { break };
            if FindWindowExW(Some(w), None, w!("SHELLDLL_DefView"), PCWSTR::null()).is_ok() {
                return Some(w);
            }
            after = Some(w);
        }
        progman
    }
}

/// Where the widget belongs in desktop mode: right above the desktop window, under every other
/// window. HWND_BOTTOM is not that place: it puts the widget under the desktop window itself,
/// where it vanishes behind the wallpaper as soon as the desktop or another window is activated.
/// Returns the window to insert after, or None when the widget is already there.
fn desktop_slot(me: HWND) -> Option<HWND> {
    let Some(shell) = desktop_shell() else { return Some(HWND_BOTTOM) };
    match unsafe { GetWindow(shell, GW_HWNDPREV) } {
        Ok(prev) if prev == me => None,
        Ok(prev) => Some(prev),
        Err(_) => Some(HWND_TOP),
    }
}

/// Puts the widget back right above the desktop window if something moved it.
fn sink_to_desktop(me: HWND) {
    if let Some(after) = desktop_slot(me) {
        unsafe {
            let _ = SetWindowPos(me, Some(after), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOOWNERZORDER);
        }
    }
}

unsafe extern "system" fn foreground_hook(_: HWINEVENTHOOK, _: u32, hwnd: HWND, _: i32, _: i32, _: u32, _: u32) {
    if !DESKTOP_MODE.load(Ordering::Relaxed) || hwnd.0.is_null() {
        return;
    }
    let mut buf = [0u16; 64];
    let n = unsafe { GetClassNameW(hwnd, &mut buf) } as usize;
    let class = String::from_utf16_lossy(&buf[..n]);
    let me = main_hwnd();
    if hwnd == me {
        return;
    }
    let desktop = class == "WorkerW" || class == "Progman";
    let flags = SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOOWNERZORDER;
    unsafe {
        if desktop && !RAISED.swap(true, Ordering::Relaxed) {
            let _ = SetWindowPos(me, Some(HWND_TOPMOST), 0, 0, 0, 0, flags);
        } else if !desktop && RAISED.swap(false, Ordering::Relaxed) {
            let _ = SetWindowPos(me, Some(HWND_NOTOPMOST), 0, 0, 0, 0, flags);
            sink_to_desktop(me);
        }
    }
}

impl State {
    fn reload(&mut self) {
        match self.app.reload() {
            Ok(()) => {
                self.error = None;
                self.apply_settings();
                self.region = (0, 0, -1);
                self.render(true);
            }
            Err(e) => {
                self.error = Some(e.clone());
                // Keep the old config; show the problem in the tray tooltip.
                let nid = tray_data(self.tray, self.icon, &format!("WinConky — config error: {e}"));
                unsafe {
                    let _ = Shell_NotifyIconW(NIM_MODIFY, &nid);
                }
                // Don't retry until the file changes again.
                self.app.config_mtime = self.app.current_mtime();
            }
        }
    }

    fn update_blur(&mut self) {
        let want = self.app.renderer.style.blur && blur_available();
        debug(&format!("blur: config {} -> {}", self.app.renderer.style.blur, want));
        if self.blur_on != Some(want) {
            if want || self.blur_on.is_some() {
                set_blur(self.hwnd, want, self.app.renderer.style.blur_material == "acrylic");
            }
            if !want && self.blur_on == Some(true) {
                unsafe {
                    SetWindowRgn(self.hwnd, None, true);
                }
            }
            self.blur_on = Some(want);
            self.region = (0, 0, -1);
        }
    }

    fn apply_settings(&mut self) {
        let cfg = &self.app.cfg;
        let ms = (self.app.interval() * 1000.0).round().max(100.0) as u32;
        if ms != self.timer_ms {
            self.timer_ms = ms;
            unsafe {
                SetTimer(Some(self.hwnd), TIMER_ID, ms, None);
            }
        }
        let kind = cfg.string("own_window_type", "desktop").to_lowercase();
        let hints = cfg.string("own_window_hints", "").to_lowercase();
        let topmost = kind == "override" || kind == "dock" || kind == "panel" || hints.contains("above");
        DESKTOP_MODE.store(!topmost && kind != "normal", Ordering::Relaxed);
        let click_through = cfg.bool_any(&["windows_click_through", "macos_click_through"], true);
        unsafe {
            let mut ex = WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE;
            if click_through {
                ex |= WS_EX_TRANSPARENT;
            }
            if topmost {
                ex |= WS_EX_TOPMOST;
            }
            SetWindowLongPtrW(self.hwnd, GWL_EXSTYLE, ex.0 as isize);
            let after = if topmost { HWND_TOPMOST } else { HWND_NOTOPMOST };
            let _ = SetWindowPos(self.hwnd, Some(after), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_FRAMECHANGED);
            if DESKTOP_MODE.load(Ordering::Relaxed) {
                sink_to_desktop(self.hwnd);
            }
        }
        self.update_blur();
        let iterations = self.app.opts.iterations.or_else(|| {
            let n = self.app.cfg.int("total_run_times", 0);
            if n > 0 { Some(n as u64) } else { None }
        });
        self.max_updates = iterations;
    }

    /// Samples (when `sample`), evaluates, lays out and pushes the bitmap to the window.
    fn render(&mut self, sample: bool) {
        if sample {
            if self.app.config_changed() {
                self.reload();
                return;
            }
            self.updates += 1;
            self.last_sample = Some(Instant::now());
        }
        if !self.visible {
            if sample {
                let _ = self.app.update(); // keep histories going
            }
            return;
        }
        let elems = if sample { self.app.update() } else { self.app.evaluate() };
        let dpi = unsafe { GetDpiForWindow(self.hwnd) };
        if dpi > 0 {
            self.scale = dpi as f32 / 96.0;
        }
        self.app.renderer.layout(&elems);
        let pm = self.app.renderer.draw(self.scale, None);
        let (w, h) = (pm.width() as i32, pm.height() as i32);
        let cfg = &self.app.cfg;
        let head = cfg.opt("xinerama_head").and_then(|x| x.parse::<i64>().ok());
        let area = work_area(head);
        let (x, y) = position(
            &cfg.string("alignment", "top_left"),
            cfg.double("gap_x", 5.0) as f32,
            cfg.double("gap_y", 60.0) as f32,
            w,
            h,
            area,
            self.scale,
        );
        unsafe {
            if self.dib.as_ref().is_none_or(|d| d.w != w || d.h != h) {
                self.dib = None;
                let mut bmi = BITMAPINFO::default();
                bmi.bmiHeader = BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: w,
                    biHeight: -h,
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                };
                let dc = CreateCompatibleDC(None);
                let mut bits: *mut c_void = std::ptr::null_mut();
                let Ok(bmp) = CreateDIBSection(Some(dc), &bmi, DIB_RGB_COLORS, &mut bits, None, 0) else {
                    let _ = DeleteDC(dc);
                    return;
                };
                let old = SelectObject(dc, HGDIOBJ(bmp.0));
                self.dib = Some(Dib { dc, bmp, old, bits: bits as *mut u8, w, h });
            }
            let dib = self.dib.as_ref().unwrap();
            copy_bgra(pm.data(), dib.bits);
            let dst = POINT { x, y };
            let size = SIZE { cx: w, cy: h };
            let src = POINT { x: 0, y: 0 };
            let blend = BLENDFUNCTION { BlendOp: AC_SRC_OVER as u8, BlendFlags: 0, SourceConstantAlpha: 255, AlphaFormat: AC_SRC_ALPHA as u8 };
            let r = UpdateLayeredWindow(self.hwnd, None, Some(&dst), Some(&size), Some(dib.dc), Some(&src), COLORREF(0), Some(&blend), ULW_ALPHA);
            if self.updates <= 2 {
                let px = pm.pixel(0, 0).map(|p| (p.red(), p.green(), p.blue(), p.alpha()));
                let ex = GetWindowLongPtrW(self.hwnd, GWL_EXSTYLE);
                debug(&format!("ulw {w}x{h} at {x},{y}: {r:?}; corner pixel {px:?}; exstyle {ex:#x}; scale {}", self.scale));
            }
            // Explorer restarts, "Show desktop" and other shells' tricks can move the desktop
            // window over the widget: put it back on top of the desktop on every update.
            if DESKTOP_MODE.load(Ordering::Relaxed) && !RAISED.load(Ordering::Relaxed) {
                sink_to_desktop(self.hwnd);
            }
            // Clip the blur to the rounded panel. The blur fills the whole window region, so the
            // region has to follow the panel as drawn: a GDI round rect does not match its arcs and
            // left blurred, untinted wallpaper showing in the corners.
            let radius = (self.app.renderer.style.corner_radius * self.scale).round() as i32;
            if self.blur_on == Some(true) && self.region != (w, h, radius) {
                self.region = (w, h, radius);
                let rgn = panel_region(pm.data(), w, h);
                SetWindowRgn(self.hwnd, Some(rgn), true);
            }
        }
        if sample && self.max_updates.is_some_and(|m| self.updates >= m) {
            unsafe {
                let _ = DestroyWindow(self.hwnd);
            }
        }
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_TIMER => {
            with_state(|s| s.render(true));
            LRESULT(0)
        }
        WM_REDRAW => {
            REDRAW_PENDING.store(false, Ordering::Release);
            with_state(|s| s.render(false));
            LRESULT(0)
        }
        WM_WINDOWPOSCHANGING => {
            if hwnd == main_hwnd() && DESKTOP_MODE.load(Ordering::Relaxed) && !RAISED.load(Ordering::Relaxed) {
                let wp = unsafe { &mut *(lp.0 as *mut WINDOWPOS) };
                match desktop_slot(hwnd) {
                    None => wp.flags |= SWP_NOZORDER,
                    Some(after) => {
                        wp.hwndInsertAfter = after;
                        wp.flags &= !SWP_NOZORDER;
                    }
                }
            }
            LRESULT(0)
        }
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        WM_TRAY => {
            match (lp.0 as u32) & 0xFFFF {
                WM_RBUTTONUP | WM_CONTEXTMENU => show_menu(hwnd),
                WM_LBUTTONUP => command(CMD_TOGGLE),
                _ => {}
            }
            LRESULT(0)
        }
        WM_DPICHANGED | WM_DISPLAYCHANGE | WM_SETTINGCHANGE => {
            with_state(|s| {
                s.region = (0, 0, -1);
                s.update_blur();
            });
            request_redraw();
            unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
        }
        WM_DEVICECHANGE => {
            // DBT_DEVICEARRIVAL / DBT_DEVICEREMOVECOMPLETE: drives come and go.
            if wp.0 == 0x8000 || wp.0 == 0x8004 {
                with_state(|s| s.app.eval.mon.invalidate_volumes());
                request_redraw();
            }
            LRESULT(1)
        }
        WM_POWERBROADCAST => {
            request_redraw();
            LRESULT(1)
        }
        WM_DESTROY => {
            if hwnd == main_hwnd() {
                with_state(|s| tray_remove(s.tray));
                unsafe { PostQuitMessage(0) };
            }
            LRESULT(0)
        }
        _ => {
            let tb = with_state(|s| s.taskbar_created).unwrap_or(0);
            if tb != 0 && msg == tb {
                // Explorer restarted: the tray icon has to be added again.
                with_state(|s| tray_add(s.tray, s.icon, "WinConky"));
            }
            unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
        }
    }
}

pub fn run(app: App) -> i32 {
    // Started as administrator with autostart through the Run key: move it to the elevated
    // scheduled task, so the next logon starts WinConky with the laptop's sensors too.
    if is_elevated() && crate::metrics::win::reg_string(HKEY_CURRENT_USER, RUN_KEY, RUN_VALUE).is_some() && !task_exists() {
        if create_elevated_task(app.opts.config.as_deref()) {
            set_run_key(false, None);
            debug("autostart moved to the elevated scheduled task");
        }
    }
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let hinst: HINSTANCE = GetModuleHandleW(None).map(|h| HINSTANCE(h.0)).unwrap_or_default();
        let icon = make_icon();
        let class = w!("WinConkyWindow");
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(wndproc),
            hInstance: hinst,
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            lpszClassName: class,
            hIcon: icon,
            hIconSm: icon,
            ..Default::default()
        };
        if RegisterClassExW(&wc) == 0 {
            message_box("Cannot register the window class.");
            return 1;
        }
        let area = work_area(None);
        let ex = WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TRANSPARENT;
        let Ok(hwnd) = CreateWindowExW(ex, class, w!("WinConky"), WS_POPUP, area.left, area.top, 1, 1, None, None, Some(hinst), None) else {
            message_box("Cannot create the window.");
            return 1;
        };
        let tray = CreateWindowExW(WINDOW_EX_STYLE(0), class, w!("WinConky tray"), WS_POPUP, 0, 0, 0, 0, None, None, Some(hinst), None)
            .unwrap_or(hwnd);
        MAIN_HWND.store(hwnd.0 as isize, Ordering::Relaxed);
        let main_raw = hwnd.0 as isize;
        crate::util::set_redraw_handler(Box::new(move || {
            if !REDRAW_PENDING.swap(true, Ordering::AcqRel) {
                let _ = PostMessageW(Some(HWND(main_raw as *mut c_void)), WM_REDRAW, WPARAM(0), LPARAM(0));
            }
        }));
        let taskbar_created = RegisterWindowMessageW(w!("TaskbarCreated"));
        let hook = SetWinEventHook(EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_FOREGROUND, None, Some(foreground_hook), 0, 0, WINEVENT_OUTOFCONTEXT);
        let dpi = GetDpiForWindow(hwnd);
        let state = State {
            app,
            hwnd,
            tray,
            icon,
            scale: if dpi > 0 { dpi as f32 / 96.0 } else { 1.0 },
            visible: true,
            dib: None,
            updates: 0,
            max_updates: None,
            taskbar_created,
            region: (0, 0, -1),
            timer_ms: 0,
            last_sample: None,
            error: None,
            blur_on: None,
        };
        STATE.with(|s| *s.borrow_mut() = Some(state));
        with_state(|s| {
            s.app.config_mtime = s.app.current_mtime();
            s.apply_settings();
            s.render(true);
        });
        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        tray_add(tray, icon, "WinConky");

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        if !hook.is_invalid() {
            let _ = UnhookWinEvent(hook);
        }
        STATE.with(|s| *s.borrow_mut() = None);
        let _ = DestroyIcon(icon);
    }
    0
}
