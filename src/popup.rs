//! The small window an extension's button opens. Unlike everything else it is
//! an ordinary child-window webview: it floats over the page, and closes when
//! it loses focus.

use std::cell::Cell;
use std::rc::Rc;
use std::sync::Once;

use webview2_com::CreateCoreWebView2ControllerCompletedHandler;
use webview2_com::Microsoft::Web::WebView2::Win32::*;
use windows::core::{w, Result};
use windows::Win32::Foundation::{
    E_POINTER, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM,
};
use windows::Win32::Graphics::Dwm::{
    DwmSetWindowAttribute, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND,
};
use windows::Win32::Graphics::Gdi::ClientToScreen;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::app::Cmd;
use crate::window;

/// Until the page says how large it wants to be (dip).
const DEFAULT_SIZE: (f32, f32) = (380.0, 600.0);

pub struct Popup {
    pub hwnd: HWND,
    pub web: ICoreWebView2,
    ctl: ICoreWebView2Controller,
    /// The extension it belongs to.
    pub id: String,
    /// The page is the extension's popup, not yet the lookup before it.
    pub loaded: Cell<bool>,
    /// Top right corner on screen (px).
    corner: POINT,
    scale: f32,
}

impl Popup {
    /// Create it hidden. `right` and `top` are in the owner's client area (dip).
    pub fn create(
        env: &ICoreWebView2Environment,
        owner: HWND,
        id: String,
        (right, top): (f32, f32),
        scale: f32,
        done: impl FnOnce(Result<Rc<Popup>>) + 'static,
    ) -> Result<()> {
        static CLASS: Once = Once::new();
        // SAFETY: standard window creation on the UI thread; the class name and
        // procedure are static.
        unsafe {
            let module: HINSTANCE = GetModuleHandleW(None)?.into();
            CLASS.call_once(|| {
                RegisterClassExW(&WNDCLASSEXW {
                    cbSize: size_of::<WNDCLASSEXW>() as u32,
                    lpfnWndProc: Some(wndproc),
                    hInstance: module,
                    lpszClassName: w!("PlutoPopup"),
                    ..Default::default()
                });
            });
            let mut corner = POINT {
                x: (right * scale) as i32,
                y: (top * scale) as i32,
            };
            let _ = ClientToScreen(owner, &mut corner);
            let hwnd = CreateWindowExW(
                WS_EX_TOOLWINDOW,
                w!("PlutoPopup"),
                w!("Pluto extension"),
                WS_POPUP,
                0,
                0,
                0,
                0,
                Some(owner),
                None,
                Some(module),
                None,
            )?;
            let round = DWMWCP_ROUND;
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_WINDOW_CORNER_PREFERENCE,
                (&raw const round).cast(),
                size_of_val(&round) as u32,
            );
            let attach = move |ctl: Option<ICoreWebView2Controller>| {
                let ctl = ctl.ok_or(E_POINTER)?;
                let popup = Popup {
                    hwnd,
                    web: ctl.CoreWebView2()?,
                    ctl,
                    id,
                    loaded: Cell::new(false),
                    corner,
                    scale,
                };
                popup.resize(DEFAULT_SIZE.0, DEFAULT_SIZE.1);
                Ok(Rc::new(popup))
            };
            let handler = CreateCoreWebView2ControllerCompletedHandler::create(Box::new(
                move |status, ctl| {
                    let popup = status.and_then(|()| attach(ctl));
                    if popup.is_err() {
                        let _ = DestroyWindow(hwnd);
                    }
                    done(popup);
                    Ok(())
                },
            ));
            let started = env.CreateCoreWebView2Controller(hwnd, &handler);
            if started.is_err() {
                let _ = DestroyWindow(hwnd);
            }
            started
        }
    }

    /// Fit the page, within the limits Chrome sets for popups.
    pub fn resize(&self, w: f32, h: f32) {
        // Too small to be real: the page sizes itself to the window instead.
        let w = if w < 60.0 { DEFAULT_SIZE.0 } else { w };
        let h = if h < 40.0 { DEFAULT_SIZE.1 } else { h };
        let w = (w.min(800.0) * self.scale).ceil() as i32;
        let h = (h.min(600.0) * self.scale).ceil() as i32;
        // SAFETY: our own live window and controller.
        unsafe {
            let _ = SetWindowPos(
                self.hwnd,
                None,
                self.corner.x - w,
                self.corner.y,
                w,
                h,
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
            let _ = self.ctl.SetBounds(RECT {
                left: 0,
                top: 0,
                right: w,
                bottom: h,
            });
        }
    }

    pub fn show(&self) {
        // SAFETY: our own live window and controller.
        unsafe {
            if !IsWindowVisible(self.hwnd).as_bool() {
                let _ = ShowWindow(self.hwnd, SW_SHOW);
                // Made in a hidden window, the webview stays hidden until told.
                let _ = self.ctl.SetIsVisible(true);
                let _ = self
                    .ctl
                    .MoveFocus(COREWEBVIEW2_MOVE_FOCUS_REASON_PROGRAMMATIC);
            }
        }
    }

    pub fn close(&self) {
        // SAFETY: closing our own controller, then its window.
        unsafe {
            let _ = self.ctl.Close();
            let _ = DestroyWindow(self.hwnd);
        }
    }
}

extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    // SAFETY: called by Windows on the UI thread with parameters valid for `msg`.
    unsafe {
        let leaving = msg == WM_ACTIVATE && (wp.0 & 0xffff) as u32 == WA_INACTIVE;
        if leaving || msg == WM_CLOSE {
            if let Some(app) = window::app() {
                app.post(Cmd::ClosePopup(hwnd.0 as isize));
            }
            return LRESULT(0);
        }
        DefWindowProcW(hwnd, msg, wp, lp)
    }
}
