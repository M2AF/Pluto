//! Tab sleeping: a page nobody has looked at for a while is suspended, which
//! stops its scripts and lets Windows take back its memory. WebView2 wakes it
//! when it is shown again, exactly as it was left.
//!
//! The engine suspends whatever it is asked to, a call in progress included, so
//! what must stay awake is decided here. When that is unclear, the tab stays awake.
//!
//! Much later its webview is closed altogether, which frees nearly all it used.
//! The tab stays in the list and loads its address again when it is shown.

use std::rc::Rc;
use std::time::{Duration, Instant};

use webview2_com::Microsoft::Web::WebView2::Win32::*;
use webview2_com::{
    DownloadStartingEventHandler, GetNonDefaultPermissionSettingsCompletedHandler,
    IsDocumentPlayingAudioChangedEventHandler, TrySuspendCompletedHandler,
};
use windows::core::{Interface, Result};
use windows::Win32::UI::WindowsAndMessaging::SetTimer;
use windows::UI::Composition::ContainerVisual;

use super::{App, Cmd, Tab, TIMER_SLEEP};
use crate::view::{flag, text, View};
use crate::window;

/// How often to look for tabs to put to sleep.
const CHECK_EVERY: Duration = Duration::from_secs(30);

/// `None` means never: zero, negative or absurd settings.
fn delay(minutes: f64) -> Option<Duration> {
    Duration::try_from_secs_f64(minutes * 60.0)
        .ok()
        .filter(|d| !d.is_zero())
}

impl Tab {
    pub fn show(&self, on: bool) {
        let since = self.hidden_since.get().unwrap_or_else(Instant::now);
        self.hidden_since.set((!on).then_some(since));
        self.view.show(on);
    }

    /// How long it has been both out of sight and silent. Going by the last
    /// sound keeps a call awake through its pauses.
    fn idle_for(&self) -> Option<Duration> {
        let hidden = self.hidden_since.get()?;
        let since = self.last_sound.get().map_or(hidden, |s| s.max(hidden));
        Some(since.elapsed())
    }

    /// Work the user would notice stopping.
    fn busy(&self) -> bool {
        // SAFETY: COM calls on the UI thread with valid out-pointers.
        unsafe {
            let mut downloads = self.downloads.take();
            downloads.retain(|d| {
                let mut state = COREWEBVIEW2_DOWNLOAD_STATE::default();
                d.State(&mut state).is_ok() && state == COREWEBVIEW2_DOWNLOAD_STATE_IN_PROGRESS
            });
            let downloading = !downloads.is_empty();
            self.downloads.borrow_mut().append(&mut downloads);
            self.loading.get()
                || downloading
                || self
                    .view
                    .web
                    .cast::<ICoreWebView2_8>()
                    .is_ok_and(|w| flag(|p| w.IsDocumentPlayingAudio(p)))
        }
    }

    /// Loading the address again would bring back what is there now, as far as
    /// can be told: nothing was typed, and it is an ordinary page.
    fn reloadable(&self) -> bool {
        !self.edited.get() && self.url.borrow().starts_with("http")
    }

    /// Suspend, or have the app discard, unless this site may use the microphone
    /// or camera: a muted call makes no sound, and nothing reports that one is
    /// being used.
    fn rest(self: &Rc<Self>, app: &Rc<App>, discard: bool) -> Result<()> {
        // SAFETY: COM calls on the UI thread. The handler holds a weak reference.
        unsafe {
            let web: ICoreWebView2_3 = self.view.web.cast()?;
            if !discard && flag(|p| web.IsSuspended(p)) {
                return Ok(());
            }
            let profile: ICoreWebView2Profile4 =
                web.cast::<ICoreWebView2_13>()?.Profile()?.cast()?;
            let (weak, app) = (Rc::downgrade(self), Rc::downgrade(app));
            let handler = GetNonDefaultPermissionSettingsCompletedHandler::create(Box::new(
                move |status, settings| {
                    status?;
                    let (Some(tab), Some(settings)) = (weak.upgrade(), settings) else {
                        return Ok(());
                    };
                    // It may have been shown, or started something, meanwhile.
                    if tab.hidden_since.get().is_none()
                        || tab.busy()
                        || may_capture(&settings, &tab.url.borrow())?
                    {
                        return Ok(());
                    }
                    if discard {
                        // Not from inside a call its own webview is making.
                        if let Some(app) = app.upgrade() {
                            app.post(Cmd::Discard(tab.id));
                        }
                        return Ok(());
                    }
                    // Nothing to do afterwards: a page that was not suspended
                    // is asked again at the next check.
                    web.TrySuspend(&TrySuspendCompletedHandler::create(Box::new(|_, _| Ok(()))))
                },
            ));
            profile.GetNonDefaultPermissionSettings(&handler)
        }
    }
}

fn may_capture(settings: &ICoreWebView2PermissionSettingCollectionView, url: &str) -> Result<bool> {
    let mut count = 0;
    // SAFETY: COM calls on the UI thread with valid out-pointers.
    unsafe {
        settings.Count(&mut count)?;
        for i in 0..count {
            let setting = settings.GetValueAtIndex(i)?;
            let mut kind = COREWEBVIEW2_PERMISSION_KIND::default();
            let mut state = COREWEBVIEW2_PERMISSION_STATE::default();
            setting.PermissionKind(&mut kind)?;
            setting.PermissionState(&mut state)?;
            if state == COREWEBVIEW2_PERMISSION_STATE_ALLOW
                && (kind == COREWEBVIEW2_PERMISSION_KIND_MICROPHONE
                    || kind == COREWEBVIEW2_PERMISSION_KIND_CAMERA)
                && same_origin(&text(|p| setting.PermissionOrigin(p)), url)
            {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

fn same_origin(a: &str, b: &str) -> bool {
    match (url::Url::parse(a), url::Url::parse(b)) {
        (Ok(a), Ok(b)) => a.origin() == b.origin(),
        _ => false,
    }
}

/// Remember when a tab was last heard.
pub fn watch_sound(tab: &Rc<Tab>) -> Result<()> {
    let Ok(web) = tab.view.web.cast::<ICoreWebView2_8>() else {
        return Ok(());
    };
    let weak = Rc::downgrade(tab);
    let handler = IsDocumentPlayingAudioChangedEventHandler::create(Box::new(move |_, _| {
        if let Some(tab) = weak.upgrade() {
            tab.last_sound.set(Some(Instant::now()));
        }
        Ok(())
    }));
    // SAFETY: COM call on the UI thread; the handler holds a weak reference.
    unsafe { web.add_IsDocumentPlayingAudioChanged(&handler, &mut 0) }
}

/// Remember a tab's downloads, so it is not put to sleep during one.
pub fn watch_downloads(tab: &Rc<Tab>) -> Result<()> {
    let Ok(web) = tab.view.web.cast::<ICoreWebView2_4>() else {
        return Ok(());
    };
    let weak = Rc::downgrade(tab);
    let handler = DownloadStartingEventHandler::create(Box::new(move |_, args| {
        if let (Some(tab), Some(args)) = (weak.upgrade(), args) {
            // SAFETY: COM call on the UI thread.
            let download = unsafe { args.DownloadOperation()? };
            tab.downloads.borrow_mut().push(download);
        }
        Ok(())
    }));
    // SAFETY: COM call on the UI thread; the handler holds a weak reference.
    unsafe { web.add_DownloadStarting(&handler, &mut 0) }
}

impl App {
    pub fn start_sleeping(&self) {
        let delays = [self.sleep_after_minutes, self.discard_after_minutes];
        if let Some(first) = delays.into_iter().filter_map(delay).min() {
            let every = first.min(CHECK_EVERY).as_millis().max(100) as u32;
            // SAFETY: a timer on our own window, which outlives it.
            unsafe {
                SetTimer(Some(self.hwnd), TIMER_SLEEP, every, None);
            }
        }
    }

    pub fn rest_idle_tabs(self: &Rc<Self>) {
        let sleep = delay(self.sleep_after_minutes);
        let discard = delay(self.discard_after_minutes);
        let tabs = self.tabs.borrow().clone();
        for tab in tabs {
            let Some(idle) = tab.idle_for().filter(|_| !tab.discarded.get()) else {
                continue;
            };
            let due = |after: Option<Duration>| after.is_some_and(|a| idle >= a);
            // The active tab is only out of sight because of a minimized window.
            let discard = due(discard) && tab.id != self.active.get() && tab.reloadable();
            if (discard || due(sleep)) && !tab.busy() {
                if let Err(e) = tab.rest(self, discard) {
                    eprintln!("[sleep] tab {}: {e}", tab.id);
                }
            }
        }
    }

    /// Close a tab's webview but keep the tab. `revive` undoes it.
    pub(super) fn discard(&self, id: u32) {
        let Some(tab) = self.tab(id) else { return };
        // It may have been shown or used since this was asked for.
        if tab.discarded.get()
            || tab.id == self.active.get()
            || tab.hidden_since.get().is_none()
            || tab.busy()
            || !tab.reloadable()
        {
            return;
        }
        tab.discarded.set(true);
        tab.can_back.set(false);
        tab.can_forward.set(false);
        window::forget(&tab.view);
        let _ = self.glass.remove_page(&tab.visual);
        // SAFETY: only run from the message pump, never from the tab's own events.
        unsafe {
            let _ = tab.view.ctl.Close();
        }
        self.changed();
    }

    /// Give a discarded tab a new webview, in the same place, and show it.
    pub(super) fn revive(self: &Rc<Self>, old: &Rc<Tab>) {
        self.reviving.set(Some(old.id));
        if old.reopening.replace(true) {
            return;
        }
        let Some(env) = self.env.get() else { return };
        let result = self.glass.new_page().and_then(|visual| {
            let (app, old, page) = (self.clone(), old.clone(), visual.clone());
            View::create(env, self.hwnd, None, &visual, move |view| {
                old.reopening.set(false);
                let revived = view.and_then(|v| app.replace_tab(&old, v, page.clone()));
                match revived {
                    Ok(true) => {}
                    Ok(false) => drop(app.glass.remove_page(&page)),
                    Err(e) => {
                        eprintln!("[tabs] could not reopen a tab: {e}");
                        let _ = app.glass.remove_page(&page);
                    }
                }
            })
        });
        if let Err(e) = result {
            old.reopening.set(false);
            eprintln!("[tabs] could not reopen a tab: {e}");
        }
    }

    /// False when the tab was closed while its webview was being made.
    fn replace_tab(
        self: &Rc<Self>,
        old: &Rc<Tab>,
        view: View,
        visual: ContainerVisual,
    ) -> Result<bool> {
        if self.tab(old.id).is_none() {
            // SAFETY: nothing else has seen this webview yet.
            unsafe {
                let _ = view.ctl.Close();
            }
            return Ok(false);
        }
        let url = old.url.borrow().clone();
        let tab = self.make_tab(old.id, view, visual, &url)?;
        tab.title.replace(old.title.borrow().clone());
        tab.favicon.replace(old.favicon.borrow().clone());
        tab.blocked_tab.set(old.blocked_tab.get());
        if let Some(slot) = self.tabs.borrow_mut().iter_mut().find(|t| t.id == old.id) {
            *slot = tab.clone();
        }
        tab.view.navigate(&url);
        // Another tab may have been picked while this one was being made.
        if self.reviving.get() == Some(tab.id) {
            self.activate(tab.id);
        } else {
            tab.show(false);
        }
        self.changed();
        Ok(true)
    }

    /// Nothing is on screen while minimized, so nothing needs drawing.
    pub fn show_views(&self, on: bool) {
        if let Some(ui) = self.ui.get() {
            ui.show(on);
        }
        if let Some(tab) = self.active_tab() {
            tab.show(on);
        }
    }

    /// Hidden tabs miss moves and resizes, which could wake them. Catch up.
    pub(super) fn show_tab(&self, tab: &Tab) {
        let on = !window::is_minimized(self.hwnd);
        if on {
            let (w, h) = window::client_size(self.hwnd);
            tab.view.layout(w, h, self.scale.get());
        }
        tab.show(on);
        // SAFETY: COM call on the UI thread.
        unsafe {
            let _ = tab.view.ctl.NotifyParentWindowPositionChanged();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn odd_settings_mean_never() {
        assert_eq!(delay(5.0), Some(Duration::from_secs(300)));
        for m in [0.0, -1.0, f64::NAN, f64::INFINITY, 1e300] {
            assert_eq!(delay(m), None, "{m}");
        }
    }

    #[test]
    fn permissions_belong_to_one_origin() {
        assert!(same_origin(
            "https://meet.test:443",
            "https://meet.test/room?x=1"
        ));
        assert!(!same_origin("https://meet.test", "http://meet.test/"));
        assert!(!same_origin("https://meet.test", "https://evil.meet.test/"));
        assert!(!same_origin("", ""));
    }
}
