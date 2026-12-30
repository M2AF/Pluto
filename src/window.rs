//! The Win32 window: a standard resizable frame with its caption removed, and
//! the routing of mouse, cursor and drag-and-drop to whichever webview is
//! under the pointer (visual hosting leaves that to the host).

use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

use serde_json::json;
use webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2CompositionController3;
use windows::core::{implement, w, Interface, Ref, Result, BOOL, HSTRING, PCWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Dwm::{DwmSetWindowAttribute, DWMWA_USE_IMMERSIVE_DARK_MODE};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MonitorFromWindow, ScreenToClient, MONITORINFO, MONITOR_DEFAULTTONEAREST,
};
use windows::Win32::System::Com::IDataObject;
use windows::Win32::System::DataExchange::COPYDATASTRUCT;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Ole::{
    IDropTarget, IDropTarget_Impl, RegisterDragDrop, RevokeDragDrop, DROPEFFECT,
};
use windows::Win32::System::SystemServices::MODIFIERKEYS_FLAGS;
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::HiDpi::{GetDpiForWindow, GetSystemMetricsForDpi};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, GetCapture, ReleaseCapture, SetCapture, TrackMouseEvent, TME_LEAVE,
    TME_NONCLIENT, TRACKMOUSEEVENT, TRACKMOUSEEVENT_FLAGS, VK_LBUTTON,
};
use windows::Win32::UI::Shell::{
    SHAppBarMessage, ABE_BOTTOM, ABE_LEFT, ABE_RIGHT, ABE_TOP, ABM_GETAUTOHIDEBAREX, APPBARDATA,
};
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::app::{
    App, Tab, TIMER_AGENT, TIMER_CLIPBOARD, TIMER_DOWNLOADS, TIMER_GUARD, TIMER_SLEEP,
    TIMER_UPDATE, WM_AGENT, WM_COMMANDS, WM_EXTENSIONS, WM_STATE, WM_UPDATE, WM_VERIFIED,
};
use crate::glass::Glass;
use crate::store::Store;
use crate::system::HANDOFF;
use crate::view::View;

/// How close to the top edge the pointer must come to summon the islands (dip).
const REVEAL: f32 = 12.0;
const TOP_GRIP: f32 = 4.0;
/// How close to the right edge the pointer brings back a page's scrollbar.
const SCROLLBAR: f32 = 16.0;
/// While the islands are out, the strip they sit in is the title bar (dip).
const TITLE_STRIP: f32 = 58.0;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Fullscreen {
    Off,
    /// F11: islands still available.
    Window,
    /// A video or other element: nothing on top of it.
    Page,
}

/// What a webview-bound event is aimed at.
#[derive(Clone)]
enum Target {
    Ui(Rc<App>),
    Page(Rc<Tab>),
}

impl Target {
    fn view(&self) -> Option<&View> {
        match self {
            Target::Ui(app) => app.ui.get(),
            Target::Page(tab) => Some(&tab.view),
        }
    }
    fn is(&self, other: &Target) -> bool {
        match (self.view(), other.view()) {
            (Some(a), Some(b)) => a.same(b),
            _ => false,
        }
    }
}

thread_local! {
    static APP: RefCell<Option<Rc<App>>> = const { RefCell::new(None) };
    static HOVER: RefCell<Option<Target>> = const { RefCell::new(None) };
    static NEAR: Cell<bool> = const { Cell::new(false) };
    static TRACKING: Cell<bool> = const { Cell::new(false) };
    static AT_EDGE: Cell<bool> = const { Cell::new(false) };
    static PLACEMENT: Cell<Option<(WINDOWPLACEMENT, isize)>> = const { Cell::new(None) };
}

pub fn app() -> Option<Rc<App>> {
    APP.try_with(|a| a.try_borrow().ok().and_then(|a| a.clone()))
        .ok()
        .flatten()
}

pub fn open(store: Store, class_name: &HSTRING, first: Option<String>) -> Result<()> {
    // SAFETY: standard window creation on the UI thread; the class name
    // outlives both calls and the procedure is static.
    unsafe {
        let module: HINSTANCE = GetModuleHandleW(None)?.into();
        let class = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(wndproc),
            hInstance: module,
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            hIcon: LoadIconW(Some(module), windows::core::PCWSTR(1 as _)).unwrap_or_default(),
            lpszClassName: PCWSTR(class_name.as_ptr()),
            style: CS_DBLCLKS,
            ..Default::default()
        };
        if RegisterClassExW(&class) == 0 {
            return Err(windows::core::Error::from_thread());
        }
        let hwnd = CreateWindowExW(
            WS_EX_NOREDIRECTIONBITMAP,
            class.lpszClassName,
            w!("Pluto"),
            WS_OVERLAPPEDWINDOW,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            1280,
            820,
            None,
            None,
            Some(module),
            None,
        )?;
        let dark = BOOL(1);
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            (&raw const dark).cast(),
            size_of::<BOOL>() as u32,
        );
        let scale = GetDpiForWindow(hwnd) as f32 / 96.0;
        let app = App::new(hwnd, Glass::new(hwnd)?, scale, store);
        APP.set(Some(app.clone()));
        let drop: IDropTarget = DropTarget {
            app: Rc::downgrade(&app),
            over: RefCell::default(),
        }
        .into();
        RegisterDragDrop(hwnd, &drop)?;
        // Re-run WM_NCCALCSIZE now that the caption is ours, sized for this DPI.
        SetWindowPos(
            hwnd,
            None,
            0,
            0,
            (1280.0 * scale) as i32,
            (820.0 * scale) as i32,
            SWP_NOMOVE | SWP_NOZORDER | SWP_FRAMECHANGED,
        )?;
        let _ = ShowWindow(hwnd, SW_SHOWDEFAULT);
        app.start(first)
    }
}

pub fn client_size(hwnd: HWND) -> (i32, i32) {
    let mut r = RECT::default();
    // SAFETY: valid out-pointer.
    unsafe {
        let _ = GetClientRect(hwnd, &mut r);
    }
    (r.right, r.bottom)
}

pub fn is_maximized(hwnd: HWND) -> bool {
    // SAFETY: no preconditions.
    unsafe { IsZoomed(hwnd).as_bool() }
}

/// Posts `message` to the window, from any thread.
pub fn nudge(hwnd: HWND, message: u32) -> impl Fn() + Send + Sync + 'static {
    let window = hwnd.0 as isize;
    move || {
        // SAFETY: posting is thread-safe and tolerates a closed window.
        unsafe {
            let _ = PostMessageW(Some(HWND(window as _)), message, WPARAM(0), LPARAM(0));
        }
    }
}

pub fn is_minimized(hwnd: HWND) -> bool {
    // SAFETY: no preconditions.
    unsafe { IsIconic(hwnd).as_bool() }
}

/// Come forward for a link opened elsewhere.
pub fn bring_forward(hwnd: HWND) {
    // SAFETY: our own window.
    unsafe {
        if is_minimized(hwnd) {
            let _ = ShowWindow(hwnd, SW_RESTORE);
        }
        let _ = SetForegroundWindow(hwnd);
    }
}

pub fn minimize(hwnd: HWND) {
    // SAFETY: our own window.
    unsafe {
        let _ = ShowWindow(hwnd, SW_MINIMIZE);
    }
}

pub fn toggle_maximize(hwnd: HWND) {
    // SAFETY: our own window.
    unsafe {
        let _ = ShowWindow(
            hwnd,
            if IsZoomed(hwnd).as_bool() {
                SW_RESTORE
            } else {
                SW_MAXIMIZE
            },
        );
    }
}

/// Hand an island drag to Windows, so snapping and shake work as usual.
pub fn begin_drag(app: &Rc<App>) {
    // SAFETY: plain input calls; the button is re-checked because the UI's
    // message arrives after the event that caused it.
    unsafe {
        if GetAsyncKeyState(VK_LBUTTON.0 as i32) >= 0 || app.fullscreen.get() != Fullscreen::Off {
            return;
        }
        let mut at = POINT::default();
        let _ = GetCursorPos(&mut at);
        let screen = LPARAM(((at.y as u16 as isize) << 16) | at.x as u16 as isize);
        if let Some(ui) = app.ui.get() {
            // Release away from the island: over it, this would click the button.
            ui.mouse(
                WM_LBUTTONUP,
                0,
                0,
                POINT {
                    x: -10_000,
                    y: -10_000,
                },
            );
        }
        let _ = ReleaseCapture();
        let _ = PostMessageW(
            Some(app.hwnd),
            WM_NCLBUTTONDOWN,
            WPARAM(HTCAPTION as usize),
            screen,
        );
    }
}

pub fn set_fullscreen(app: &Rc<App>, mode: Fullscreen) {
    let was = app.fullscreen.replace(mode);
    if was == mode {
        return;
    }
    let hwnd = app.hwnd;
    // SAFETY: window style and placement calls on our own window.
    unsafe {
        if was == Fullscreen::Off {
            let mut placement = WINDOWPLACEMENT {
                length: size_of::<WINDOWPLACEMENT>() as u32,
                ..Default::default()
            };
            let _ = GetWindowPlacement(hwnd, &mut placement);
            let style = GetWindowLongPtrW(hwnd, GWL_STYLE);
            PLACEMENT.set(Some((placement, style)));
            let mut info = MONITORINFO {
                cbSize: size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            let _ = GetMonitorInfoW(MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST), &mut info);
            let r = info.rcMonitor;
            SetWindowLongPtrW(
                hwnd,
                GWL_STYLE,
                style & !((WS_OVERLAPPEDWINDOW | WS_MAXIMIZE).0 as isize),
            );
            let _ = SetWindowPos(
                hwnd,
                Some(HWND_TOP),
                r.left,
                r.top,
                r.right - r.left,
                r.bottom - r.top,
                SWP_FRAMECHANGED | SWP_NOOWNERZORDER,
            );
        } else if mode == Fullscreen::Off {
            if let Some((placement, style)) = PLACEMENT.take() {
                SetWindowLongPtrW(hwnd, GWL_STYLE, style & !(WS_MAXIMIZE.0 as isize));
                let _ = SetWindowPlacement(hwnd, &placement);
                let _ = SetWindowPos(
                    hwnd,
                    None,
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOOWNERZORDER | SWP_FRAMECHANGED,
                );
            }
        }
    }
    app.changed();
}

/// A webview is going away: drop any reference to it.
pub fn forget(view: &View) {
    HOVER.with_borrow_mut(|h| {
        if h.as_ref()
            .and_then(Target::view)
            .is_some_and(|v| v.same(view))
        {
            *h = None;
        }
    });
}

fn point(lp: LPARAM) -> POINT {
    POINT {
        x: lp.0 as i16 as i32,
        y: (lp.0 >> 16) as i16 as i32,
    }
}

fn inside(r: &[f32; 4], x: f32, y: f32) -> bool {
    x >= r[0] && y >= r[1] && x < r[0] + r[2] && y < r[1] + r[3]
}

fn target_at(app: &Rc<App>, at: POINT) -> Option<Target> {
    let s = app.scale.get();
    let (x, y) = (at.x as f32 / s, at.y as f32 / s);
    let over_ui = app.fullscreen.get() != Fullscreen::Page
        && app.hits.borrow().iter().any(|r| inside(r, x, y));
    if over_ui {
        Some(Target::Ui(app.clone()))
    } else {
        app.active_tab().map(Target::Page)
    }
}

/// Tell the UI when the pointer comes near (or leaves) the islands.
fn set_near(app: &App, near: bool) {
    if NEAR.replace(near) != near {
        app.to_ui(json!({ "t": if near { "enter" } else { "leave" } }));
    }
}

fn track_leave(hwnd: HWND, extra: TRACKMOUSEEVENT_FLAGS) {
    let mut t = TRACKMOUSEEVENT {
        cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
        dwFlags: TME_LEAVE | extra,
        hwndTrack: hwnd,
        dwHoverTime: 0,
    };
    // SAFETY: valid struct.
    unsafe {
        let _ = TrackMouseEvent(&mut t);
    }
}

fn hover(next: Option<Target>) {
    let old = HOVER.replace(next.clone());
    let same = matches!((&old, &next), (Some(a), Some(b)) if a.is(b));
    if same {
        return;
    }
    if let Some(v) = old.as_ref().and_then(Target::view) {
        v.set_hovered(false);
        v.mouse(WM_MOUSELEAVE, 0, 0, POINT::default());
    }
    if let Some(v) = next.as_ref().and_then(Target::view) {
        v.set_hovered(true);
    }
}

fn mouse(app: &Rc<App>, msg: u32, wp: WPARAM, lp: LPARAM) {
    let mut at = point(lp);
    let wheel = msg == WM_MOUSEWHEEL || msg == WM_MOUSEHWHEEL;
    // SAFETY: capture and coordinate calls on our own window.
    unsafe {
        if wheel {
            let _ = ScreenToClient(app.hwnd, &mut at);
        }
        if !TRACKING.replace(true) {
            track_leave(app.hwnd, TRACKMOUSEEVENT_FLAGS(0));
        }
        // While a button is held, the webview that got the press keeps the pointer.
        let captured = GetCapture() == app.hwnd;
        let target = if captured {
            HOVER.with_borrow(|h| h.clone())
        } else {
            None
        };
        let Some(target) = target.or_else(|| target_at(app, at)) else {
            return;
        };
        let on_ui = matches!(target, Target::Ui(_));
        if !captured {
            set_near(app, on_ui || (at.y as f32) < REVEAL * app.scale.get());
            hover(Some(target.clone()));
        }
        let Some(view) = target.view() else { return };
        let down = matches!(
            msg,
            WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN | WM_XBUTTONDOWN
        );
        let up = matches!(
            msg,
            WM_LBUTTONUP | WM_RBUTTONUP | WM_MBUTTONUP | WM_XBUTTONUP
        );
        if down {
            SetCapture(app.hwnd);
            if !on_ui {
                app.to_ui(json!({ "t": "outside" }));
                view.focus();
            }
        }
        let data = match msg {
            WM_MOUSEWHEEL | WM_MOUSEHWHEEL => (wp.0 >> 16) as i16 as i32 as u32,
            WM_XBUTTONDOWN | WM_XBUTTONUP | WM_XBUTTONDBLCLK => (wp.0 >> 16) as u16 as u32,
            _ => 0,
        };
        view.mouse(msg, wp.0, data, at);
        let at_edge = msg == WM_MOUSEMOVE
            && wp.0 & 0x73 == 0
            && matches!(target, Target::Page(_))
            && at.x as f32 >= client_size(app.hwnd).0 as f32 - SCROLLBAR * app.scale.get();
        if msg == WM_MOUSEMOVE && AT_EDGE.replace(at_edge) != at_edge && at_edge {
            // The engine fades scrollbars out and brings them back for scrolling,
            // but not for the pointer. The smallest sideways tick does that too.
            view.mouse(WM_MOUSEHWHEEL, 0, 1, at);
        }
        // Release once every button is up (MK_LBUTTON|RBUTTON|MBUTTON|XBUTTON1|2).
        if up && wp.0 & 0x73 == 0 && captured {
            let _ = ReleaseCapture();
        }
    }
}

fn hit_test(app: &App, hwnd: HWND, wp: WPARAM, lp: LPARAM) -> LRESULT {
    // SAFETY: default processing plus coordinate conversion.
    unsafe {
        let hit = DefWindowProcW(hwnd, WM_NCHITTEST, wp, lp);
        if hit.0 != HTCLIENT as isize || app.fullscreen.get() != Fullscreen::Off {
            return hit;
        }
        let mut at = point(lp);
        let _ = ScreenToClient(hwnd, &mut at);
        let s = app.scale.get();
        let (x, y) = (at.x as f32 / s, at.y as f32 / s);
        if y < TOP_GRIP && !is_maximized(hwnd) {
            let w = client_size(hwnd).0 as f32 / s;
            let code = if x < 12.0 {
                HTTOPLEFT
            } else if x > w - 12.0 {
                HTTOPRIGHT
            } else {
                HTTOP
            };
            return LRESULT(code as isize);
        }
        // Lets Windows 11 show its Snap layouts from our own maximize button.
        if app.max_button.get().is_some_and(|r| inside(&r, x, y)) {
            return LRESULT(HTMAXBUTTON as isize);
        }
        // Everything in the strip that is not an island drags the window, with
        // Windows' own snapping, double-click to maximize and system menu.
        let islands_shown = app.max_button.get().is_some();
        if islands_shown && y < TITLE_STRIP && !app.hits.borrow().iter().any(|r| inside(r, x, y)) {
            return LRESULT(HTCAPTION as isize);
        }
        hit
    }
}

extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    // SAFETY: called by Windows on the UI thread with parameters valid for `msg`.
    unsafe {
        let Some(app) = app() else {
            return DefWindowProcW(hwnd, msg, wp, lp);
        };
        match msg {
            WM_NCCALCSIZE if wp.0 != 0 => {
                if app.fullscreen.get() != Fullscreen::Off {
                    return LRESULT(0);
                }
                // Keep the side and bottom borders (resize, shadow), drop the caption.
                let params = &mut *(lp.0 as *mut NCCALCSIZE_PARAMS);
                let top = params.rgrc[0].top;
                let result = DefWindowProcW(hwnd, msg, wp, lp);
                params.rgrc[0].top = top;
                if is_maximized(hwnd) {
                    let dpi = GetDpiForWindow(hwnd);
                    params.rgrc[0].top += GetSystemMetricsForDpi(SM_CYSIZEFRAME, dpi)
                        + GetSystemMetricsForDpi(SM_CXPADDEDBORDER, dpi);
                    spare_taskbar(hwnd, &mut params.rgrc[0]);
                }
                return result;
            }
            WM_NCHITTEST => return hit_test(&app, hwnd, wp, lp),
            WM_NCMOUSEMOVE => {
                match wp.0 as u32 {
                    HTTOP | HTCAPTION => {
                        set_near(&app, true);
                        hover(None);
                    }
                    HTMAXBUTTON => {
                        let mut at = point(lp);
                        let _ = ScreenToClient(hwnd, &mut at);
                        set_near(&app, true);
                        hover(Some(Target::Ui(app.clone())));
                        if let Some(ui) = app.ui.get() {
                            ui.mouse(WM_MOUSEMOVE, 0, 0, at);
                        }
                    }
                    _ => {}
                }
                track_leave(hwnd, TME_NONCLIENT);
            }
            WM_NCMOUSELEAVE => {
                let mut at = POINT::default();
                let _ = GetCursorPos(&mut at);
                if WindowFromPoint(at) != hwnd {
                    set_near(&app, false);
                    hover(None);
                }
            }
            WM_NCLBUTTONDOWN if wp.0 as u32 == HTCAPTION => app.to_ui(json!({ "t": "outside" })),
            WM_NCLBUTTONDOWN | WM_NCLBUTTONDBLCLK if wp.0 as u32 == HTMAXBUTTON => {
                return LRESULT(0)
            }
            WM_NCLBUTTONUP if wp.0 as u32 == HTMAXBUTTON => {
                toggle_maximize(hwnd);
                return LRESULT(0);
            }
            WM_MOUSEMOVE | WM_LBUTTONDOWN | WM_LBUTTONUP | WM_LBUTTONDBLCLK | WM_RBUTTONDOWN
            | WM_RBUTTONUP | WM_RBUTTONDBLCLK | WM_MBUTTONDOWN | WM_MBUTTONUP
            | WM_MBUTTONDBLCLK | WM_MOUSEWHEEL | WM_MOUSEHWHEEL => {
                mouse(&app, msg, wp, lp);
                return LRESULT(0);
            }
            WM_XBUTTONDOWN | WM_XBUTTONUP | WM_XBUTTONDBLCLK => {
                mouse(&app, msg, wp, lp);
                return LRESULT(1);
            }
            WM_MOUSELEAVE => {
                TRACKING.set(false);
                AT_EDGE.set(false);
                let mut at = POINT::default();
                let _ = GetCursorPos(&mut at);
                // Moving onto the top grip or maximize button is not leaving.
                if WindowFromPoint(at) != hwnd {
                    set_near(&app, false);
                }
                hover(None);
                return LRESULT(0);
            }
            WM_SETCURSOR if (lp.0 & 0xffff) as u32 == HTCLIENT => {
                let cursor =
                    HOVER.with_borrow(|h| h.as_ref().and_then(Target::view).map(View::cursor));
                if let Some(cursor) = cursor.filter(|c| !c.is_invalid()) {
                    SetCursor(Some(cursor));
                    return LRESULT(1);
                }
            }
            WM_SETFOCUS => {
                app.focus_active();
                return LRESULT(0);
            }
            WM_SIZE => {
                let minimized = wp.0 as u32 == SIZE_MINIMIZED;
                app.show_views(!minimized);
                if !minimized {
                    relayout(&app);
                    app.changed();
                }
                return LRESULT(0);
            }
            WM_MOVE => app.each_shown_view(|v| {
                let _ = v.ctl.NotifyParentWindowPositionChanged();
            }),
            WM_GETMINMAXINFO => {
                let info = &mut *(lp.0 as *mut MINMAXINFO);
                let s = app.scale.get();
                info.ptMinTrackSize = POINT {
                    x: (560.0 * s) as i32,
                    y: (360.0 * s) as i32,
                };
                return LRESULT(0);
            }
            WM_DPICHANGED => {
                app.scale.set((wp.0 & 0xffff) as f32 / 96.0);
                let r = &*(lp.0 as *const RECT);
                let _ = SetWindowPos(
                    hwnd,
                    None,
                    r.left,
                    r.top,
                    r.right - r.left,
                    r.bottom - r.top,
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
                relayout(&app);
                return LRESULT(0);
            }
            WM_ERASEBKGND => return LRESULT(1),
            WM_COMMANDS => {
                app.run_commands();
                return LRESULT(0);
            }
            WM_STATE => {
                app.push_state();
                return LRESULT(0);
            }
            WM_COPYDATA if lp.0 != 0 => {
                // Another copy of Pluto was started for this profile. Any program
                // can send this, so treat the contents as an untrusted address.
                let data = &*(lp.0 as *const COPYDATASTRUCT);
                if data.dwData != HANDOFF {
                    return LRESULT(0);
                }
                let wide: Vec<u16> = if data.lpData.is_null() {
                    vec![]
                } else {
                    std::slice::from_raw_parts(data.lpData.cast::<u8>(), data.cbData as usize)
                        .chunks_exact(2)
                        .map(|b| u16::from_le_bytes([b[0], b[1]]))
                        .collect()
                };
                return LRESULT(app.open_from_outside(&String::from_utf16_lossy(&wide)) as isize);
            }
            WM_EXTENSIONS => {
                app.extension_work();
                return LRESULT(0);
            }
            WM_AGENT => {
                app.agent_events();
                return LRESULT(0);
            }
            WM_UPDATE => {
                app.send_update();
                return LRESULT(0);
            }
            WM_VERIFIED => {
                app.verified();
                return LRESULT(0);
            }
            WM_TIMER if wp.0 == TIMER_CLIPBOARD => {
                app.clear_clipboard();
                return LRESULT(0);
            }
            WM_TIMER if wp.0 == TIMER_AGENT => {
                app.agent_timer();
                return LRESULT(0);
            }
            WM_TIMER if wp.0 == TIMER_GUARD => {
                let _ = KillTimer(Some(hwnd), TIMER_GUARD);
                app.push_state();
                return LRESULT(0);
            }
            WM_TIMER if wp.0 == TIMER_DOWNLOADS => {
                app.send_downloads();
                return LRESULT(0);
            }
            WM_TIMER if wp.0 == TIMER_UPDATE => {
                app.update_timer();
                return LRESULT(0);
            }
            WM_TIMER if wp.0 == TIMER_SLEEP => {
                app.rest_idle_tabs();
                return LRESULT(0);
            }
            WM_CLOSE => {
                app.quit();
                return LRESULT(0);
            }
            WM_DESTROY => {
                let _ = RevokeDragDrop(hwnd);
                HOVER.set(None);
                APP.set(None);
                PostQuitMessage(0);
                return LRESULT(0);
            }
            _ => {}
        }
        DefWindowProcW(hwnd, msg, wp, lp)
    }
}

/// An auto-hidden taskbar cannot slide out over a borderless window that covers
/// the whole monitor, so leave it a sliver on its own edge.
fn spare_taskbar(hwnd: HWND, r: &mut RECT) {
    const SLIVER: i32 = 2;
    let mut info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    // SAFETY: valid, sized structs for both queries.
    unsafe {
        let _ = GetMonitorInfoW(MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST), &mut info);
        let hidden_on = |edge: u32| {
            let mut bar = APPBARDATA {
                cbSize: size_of::<APPBARDATA>() as u32,
                uEdge: edge,
                rc: info.rcMonitor,
                ..Default::default()
            };
            SHAppBarMessage(ABM_GETAUTOHIDEBAREX, &mut bar) != 0
        };
        if hidden_on(ABE_BOTTOM) {
            r.bottom -= SLIVER;
        } else if hidden_on(ABE_TOP) {
            r.top += SLIVER;
        } else if hidden_on(ABE_LEFT) {
            r.left += SLIVER;
        } else if hidden_on(ABE_RIGHT) {
            r.right -= SLIVER;
        }
    }
}

fn relayout(app: &App) {
    let (w, h) = client_size(app.hwnd);
    let _ = app.glass.resize(w, h);
    app.each_shown_view(|v| v.layout(w, h, app.scale.get()));
}

/// Forwards OLE drags to the webview under the pointer.
#[implement(IDropTarget)]
struct DropTarget {
    app: Weak<App>,
    over: RefCell<Option<(ICoreWebView2CompositionController3, IDataObject)>>,
}

impl DropTarget_Impl {
    fn locate(&self, pt: &POINTL) -> Option<(ICoreWebView2CompositionController3, POINT)> {
        let app = self.app.upgrade()?;
        let mut at = POINT { x: pt.x, y: pt.y };
        // SAFETY: valid pointer to a local.
        unsafe {
            let _ = ScreenToClient(app.hwnd, &mut at);
        }
        let comp = target_at(&app, at)?.view()?.comp.cast().ok()?;
        Some((comp, at))
    }
}

impl IDropTarget_Impl for DropTarget_Impl {
    fn DragEnter(
        &self,
        data: Ref<IDataObject>,
        keys: MODIFIERKEYS_FLAGS,
        pt: &POINTL,
        effect: *mut DROPEFFECT,
    ) -> Result<()> {
        let (Some((comp, at)), Some(data)) = (self.locate(pt), data.as_ref()) else {
            return Ok(());
        };
        self.over.replace(Some((comp.clone(), data.clone())));
        // SAFETY: `effect` is OLE's out-pointer; DROPEFFECT is a transparent u32.
        unsafe { comp.DragEnter(data, keys.0, at, effect.cast()) }
    }

    fn DragOver(
        &self,
        keys: MODIFIERKEYS_FLAGS,
        pt: &POINTL,
        effect: *mut DROPEFFECT,
    ) -> Result<()> {
        let Some((comp, at)) = self.locate(pt) else {
            return Ok(());
        };
        let Some((old, data)) = self.over.borrow().clone() else {
            return Ok(());
        };
        // SAFETY: as in DragEnter.
        unsafe {
            if old != comp {
                let _ = old.DragLeave();
                self.over.replace(Some((comp.clone(), data.clone())));
                let mut ignored = *effect;
                comp.DragEnter(&data, keys.0, at, (&raw mut ignored).cast())?;
            }
            comp.DragOver(keys.0, at, effect.cast())
        }
    }

    fn DragLeave(&self) -> Result<()> {
        // SAFETY: COM call on the UI thread.
        self.over
            .take()
            .map_or(Ok(()), |(comp, _)| unsafe { comp.DragLeave() })
    }

    fn Drop(
        &self,
        data: Ref<IDataObject>,
        keys: MODIFIERKEYS_FLAGS,
        pt: &POINTL,
        effect: *mut DROPEFFECT,
    ) -> Result<()> {
        self.over.take();
        let (Some((comp, at)), Some(data)) = (self.locate(pt), data.as_ref()) else {
            return Ok(());
        };
        // SAFETY: as in DragEnter.
        unsafe { comp.Drop(data, keys.0, at, effect.cast()) }
    }
}
