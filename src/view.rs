//! One WebView2 hosted as a composition visual, plus small COM conveniences.

use std::cell::Cell;
use std::rc::Rc;

use webview2_com::Microsoft::Web::WebView2::Win32::*;
use webview2_com::{
    take_pwstr, CreateCoreWebView2CompositionControllerCompletedHandler, CursorChangedEventHandler,
};
use windows::core::{Interface, Result, BOOL, HSTRING, PWSTR};
use windows::Win32::Foundation::{E_POINTER, HWND, POINT, RECT};
use windows::Win32::UI::Shell::SHCreateMemStream;
use windows::Win32::UI::WindowsAndMessaging::{SetCursor, HCURSOR};
use windows::UI::Composition::ContainerVisual;

/// Read a string out-parameter; empty on failure.
pub fn text(get: impl FnOnce(*mut PWSTR) -> Result<()>) -> String {
    let mut p = PWSTR::null();
    match get(&mut p) {
        Ok(()) => take_pwstr(p),
        Err(_) => String::new(),
    }
}

/// Read a BOOL out-parameter; false on failure.
pub fn flag(get: impl FnOnce(*mut BOOL) -> Result<()>) -> bool {
    let mut b = BOOL(0);
    get(&mut b).is_ok() && b.as_bool()
}

pub struct View {
    pub web: ICoreWebView2,
    pub ctl: ICoreWebView2Controller,
    pub comp: ICoreWebView2CompositionController,
    cursor: Rc<Cell<HCURSOR>>,
    hovered: Rc<Cell<bool>>,
}

impl View {
    /// Create a webview drawn into `visual`. `done` runs later on this thread.
    /// A named `profile` shares nothing with the default one: no cookies, and
    /// no extensions.
    pub fn create(
        env: &ICoreWebView2Environment,
        hwnd: HWND,
        profile: Option<&str>,
        visual: &ContainerVisual,
        done: impl FnOnce(Result<View>) + 'static,
    ) -> Result<()> {
        let env: ICoreWebView2Environment10 = env.cast()?;
        let visual = visual.clone();
        let handler = CreateCoreWebView2CompositionControllerCompletedHandler::create(Box::new(
            move |status, comp| {
                done(status.and_then(|()| View::attach(comp.ok_or(E_POINTER)?, &visual)));
                Ok(())
            },
        ));
        // SAFETY: hwnd is our live top-level window; the name outlives its call.
        unsafe {
            let options = env.CreateCoreWebView2ControllerOptions()?;
            if let Some(name) = profile {
                options.SetProfileName(&HSTRING::from(name))?;
            }
            env.CreateCoreWebView2CompositionControllerWithOptions(hwnd, &options, &handler)
        }
    }

    fn attach(comp: ICoreWebView2CompositionController, visual: &ContainerVisual) -> Result<View> {
        let ctl: ICoreWebView2Controller = comp.cast()?;
        let cursor = Rc::new(Cell::new(HCURSOR::default()));
        let hovered = Rc::new(Cell::new(false));
        // SAFETY: COM calls on the UI thread with valid out-pointers.
        unsafe {
            comp.SetRootVisualTarget(visual)?;
            let web = ctl.CoreWebView2()?;
            let (c, h) = (cursor.clone(), hovered.clone());
            let on_cursor = CursorChangedEventHandler::create(Box::new(move |comp, _| {
                if let Some(comp) = comp {
                    let mut value = HCURSOR::default();
                    if comp.Cursor(&mut value).is_ok() {
                        c.set(value);
                        if h.get() {
                            SetCursor(Some(value));
                        }
                    }
                }
                Ok(())
            }));
            comp.add_CursorChanged(&on_cursor, &mut 0)?;
            Ok(View {
                web,
                ctl,
                comp,
                cursor,
                hovered,
            })
        }
    }

    pub fn same(&self, other: &View) -> bool {
        self.ctl == other.ctl
    }

    pub fn set_hovered(&self, on: bool) {
        self.hovered.set(on);
    }

    pub fn cursor(&self) -> HCURSOR {
        self.cursor.get()
    }

    pub fn layout(&self, w: i32, h: i32, scale: f32) {
        // SAFETY: COM calls on the UI thread. Failures only mean the view is closing.
        unsafe {
            if let Ok(c3) = self.ctl.cast::<ICoreWebView2Controller3>() {
                let _ = c3.SetShouldDetectMonitorScaleChanges(false);
                let _ = c3.SetRasterizationScale(scale as f64);
            }
            let _ = self.ctl.SetBounds(RECT {
                left: 0,
                top: 0,
                right: w,
                bottom: h,
            });
        }
    }

    pub fn show(&self, on: bool) {
        // SAFETY: COM call on the UI thread.
        unsafe {
            let _ = self.ctl.SetIsVisible(on);
        }
    }

    pub fn focus(&self) {
        // SAFETY: COM call on the UI thread.
        unsafe {
            let _ = self
                .ctl
                .MoveFocus(COREWEBVIEW2_MOVE_FOCUS_REASON_PROGRAMMATIC);
        }
    }

    pub fn mouse(&self, message: u32, keys: usize, data: u32, at: POINT) {
        // SAFETY: event kinds are defined as the matching WM_ values.
        unsafe {
            let _ = self.comp.SendMouseInput(
                COREWEBVIEW2_MOUSE_EVENT_KIND(message as i32),
                COREWEBVIEW2_MOUSE_EVENT_VIRTUAL_KEYS((keys & 0xffff) as i32),
                data,
                at,
            );
        }
    }

    pub fn navigate(&self, url: &str) {
        // SAFETY: the string outlives the call.
        unsafe {
            if let Err(e) = self.web.Navigate(&HSTRING::from(url)) {
                eprintln!("[view] navigate failed: {e}");
            }
        }
    }
}

/// An HTTP response served from memory.
pub fn response(
    env: &ICoreWebView2Environment,
    status: i32,
    reason: &str,
    headers: &str,
    body: &[u8],
) -> Result<ICoreWebView2WebResourceResponse> {
    // SAFETY: SHCreateMemStream copies `body`.
    unsafe {
        let stream = (!body.is_empty())
            .then(|| SHCreateMemStream(Some(body)))
            .flatten();
        env.CreateWebResourceResponse(
            stream.as_ref(),
            status,
            &HSTRING::from(reason),
            &HSTRING::from(headers),
        )
    }
}
