//! The Downloads button: what was downloaded since Pluto started, with progress,
//! and what can be done with each. WebView2's own list is kept closed, but not
//! switched off: when the engine has doubts about a file it holds it back until
//! the user answers, and that list is the only place to do it.

use std::cell::Cell;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, Instant};

use serde_json::json;
use webview2_com::Microsoft::Web::WebView2::Win32::*;
use webview2_com::{
    BytesReceivedChangedEventHandler, DownloadStartingEventHandler,
    IsDefaultDownloadDialogOpenChangedEventHandler, StateChangedEventHandler,
};
use windows::core::{w, Interface, Result, HSTRING};
use windows::Win32::Foundation::POINT;
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::{KillTimer, SetTimer, SW_SHOWNORMAL};

use super::{App, Cmd, Tab, TIMER_DOWNLOADS};
use crate::guard::site_host;
use crate::view::{flag, text};

/// Progress arrives far more often than anyone can read it.
const TELL_EVERY_MS: u32 = 200;
/// All of it is here but it is not finished: the engine waits for an answer.
/// Its own checks take a moment too.
const HELD_AFTER: Duration = Duration::from_secs(2);
const MAX_LISTED: usize = 100;

pub struct Download {
    id: u32,
    /// The tab it came from.
    tab: u32,
    operation: ICoreWebView2DownloadOperation,
    /// What it carries on from. Letting go of that one silences this one too.
    _before: Option<Rc<Download>>,
    /// How much had arrived, and since when.
    received: Cell<(i64, Instant)>,
}

#[derive(Clone, Copy, PartialEq)]
pub enum FileAction {
    Open,
    Show,
}

fn path_of(operation: &ICoreWebView2DownloadOperation) -> PathBuf {
    // SAFETY: COM call on the UI thread.
    text(|p| unsafe { operation.ResultFilePath(p) }).into()
}

impl Download {
    fn state(&self) -> COREWEBVIEW2_DOWNLOAD_STATE {
        let mut state = COREWEBVIEW2_DOWNLOAD_STATE_INTERRUPTED;
        // SAFETY: COM call on the UI thread with a valid out-pointer.
        unsafe {
            let _ = self.operation.State(&mut state);
        }
        state
    }

    fn running(&self) -> bool {
        self.state() == COREWEBVIEW2_DOWNLOAD_STATE_IN_PROGRESS
    }

    /// (received, total); the total is zero when the site did not say.
    fn bytes(&self) -> (i64, i64) {
        let (mut received, mut total) = (0, 0);
        // SAFETY: COM calls on the UI thread with valid out-pointers.
        unsafe {
            let _ = self.operation.BytesReceived(&mut received);
            let _ = self.operation.TotalBytesToReceive(&mut total);
        }
        if self.received.get().0 != received {
            self.received.set((received, Instant::now()));
        }
        (received, total.max(0))
    }

    /// Nothing more to receive, as far as can be told, yet still running.
    fn may_be_held(&self) -> bool {
        let (received, total) = self.bytes();
        self.running() && received >= total
    }

    fn held(&self) -> bool {
        self.may_be_held() && self.received.get().1.elapsed() > HELD_AFTER
    }

    fn path(&self) -> PathBuf {
        path_of(&self.operation)
    }

    /// Why it stopped, in the user's words.
    fn problem(&self) -> &'static str {
        let mut reason = COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_NONE;
        // SAFETY: COM call on the UI thread with a valid out-pointer.
        unsafe {
            let _ = self.operation.InterruptReason(&mut reason);
        }
        match reason {
            COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_USER_CANCELED
            | COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_USER_SHUTDOWN => "Cancelled",
            COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_FILE_MALICIOUS
            | COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_FILE_BLOCKED_BY_POLICY
            | COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_FILE_SECURITY_CHECK_FAILED => {
                "Blocked as unsafe"
            }
            COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_FILE_NO_SPACE => "The disk is full",
            COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_FILE_ACCESS_DENIED => {
                "The folder cannot be written to"
            }
            COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_NETWORK_FAILED
            | COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_NETWORK_TIMEOUT
            | COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_NETWORK_DISCONNECTED
            | COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_NETWORK_SERVER_DOWN => {
                "The connection was lost"
            }
            _ => "The download failed",
        }
    }

    fn describe(&self) -> serde_json::Value {
        let (received, total) = self.bytes();
        // SAFETY: COM call on the UI thread.
        let url = text(|p| unsafe { self.operation.Uri(p) });
        let path = self.path();
        let (state, note) = match self.state() {
            COREWEBVIEW2_DOWNLOAD_STATE_IN_PROGRESS if self.held() => {
                ("held", "Is this file safe?")
            }
            COREWEBVIEW2_DOWNLOAD_STATE_IN_PROGRESS => ("running", ""),
            COREWEBVIEW2_DOWNLOAD_STATE_COMPLETED if path.exists() => ("done", ""),
            COREWEBVIEW2_DOWNLOAD_STATE_COMPLETED => ("gone", "Moved or deleted"),
            _ => ("failed", self.problem()),
        };
        json!({
            "id": self.id,
            "name": path.file_name().unwrap_or_default().to_string_lossy(),
            "site": site_host(&url),
            "state": state,
            "note": note,
            "received": received,
            "total": total,
        })
    }
}

/// List what a tab downloads, and keep the engine's own list closed.
pub fn watch(app: &Rc<App>, tab: &Rc<Tab>) -> Result<()> {
    let Ok(web) = tab.view.web.cast::<ICoreWebView2_4>() else {
        return Ok(());
    };
    if let Ok(web) = tab.view.web.cast::<ICoreWebView2_9>() {
        let app = Rc::downgrade(app);
        let handler =
            IsDefaultDownloadDialogOpenChangedEventHandler::create(Box::new(move |web, _| {
                let (Some(app), Some(web)) = (app.upgrade(), web) else {
                    return Ok(());
                };
                let web: ICoreWebView2_9 = web.cast()?;
                if !flag(|p| unsafe { web.IsDefaultDownloadDialogOpen(p) }) {
                    app.reviewing.set(false);
                } else if !app.reviewing.get() {
                    // SAFETY: COM call on the UI thread.
                    unsafe { web.CloseDefaultDownloadDialog()? };
                }
                Ok(())
            }));
        // SAFETY: COM call on the UI thread; the handler holds a weak reference.
        unsafe { web.add_IsDefaultDownloadDialogOpenChanged(&handler, &mut 0)? };
    }
    let (app, tab) = (Rc::downgrade(app), Rc::downgrade(tab));
    let handler = DownloadStartingEventHandler::create(Box::new(move |_, args| {
        let (Some(app), Some(args)) = (app.upgrade(), args) else {
            return Ok(());
        };
        // SAFETY: COM calls on the UI thread; handlers hold weak references.
        let operation = unsafe {
            let operation = args.DownloadOperation()?;
            let weak = Rc::downgrade(&app);
            let on_bytes = BytesReceivedChangedEventHandler::create(Box::new(move |_, _| {
                if let Some(app) = weak.upgrade() {
                    app.downloads_changed();
                }
                Ok(())
            }));
            operation.add_BytesReceivedChanged(&on_bytes, &mut 0)?;
            let weak = Rc::downgrade(&app);
            let on_state = StateChangedEventHandler::create(Box::new(move |_, _| {
                if let Some(app) = weak.upgrade() {
                    app.downloads_changed();
                }
                Ok(())
            }));
            operation.add_StateChanged(&on_state, &mut 0)?;
            operation
        };
        // So the tab is not put to sleep meanwhile.
        let Some(tab) = tab.upgrade() else {
            return Ok(());
        };
        let path = path_of(&operation);
        let mut running = tab.downloads.take();
        running.retain(|d| path_of(d) != path);
        running.push(operation.clone());
        tab.downloads.replace(running);
        app.add_download(tab.id, operation);
        Ok(())
    }));
    // SAFETY: COM call on the UI thread; the handler holds weak references.
    unsafe { web.add_DownloadStarting(&handler, &mut 0) }
}

impl App {
    fn add_download(&self, tab: u32, operation: ICoreWebView2DownloadOperation) {
        let mut list = self.downloads.borrow().clone();
        // The engine picks a broken download up again as a new one for the same
        // file, and the old one never ends. Any other is about a file now replaced.
        let path = path_of(&operation);
        let resumed = list
            .iter()
            .find(|d| d.running() && d.path() == path)
            .cloned();
        let id = resumed.as_ref().map_or_else(
            || self.next_download.replace(self.next_download.get() + 1),
            |d| d.id,
        );
        list.retain(|d| d.path() != path);
        list.insert(
            0,
            Rc::new(Download {
                id,
                tab,
                operation,
                _before: resumed,
                received: Cell::new((0, Instant::now())),
            }),
        );
        if list.len() > MAX_LISTED {
            if let Some(oldest) = list.iter().rposition(|d| !d.running()) {
                list.remove(oldest);
            }
        }
        self.downloads.replace(list);
        self.downloads_changed();
    }

    pub(super) fn is_downloading(&self) -> bool {
        self.downloads.borrow().clone().iter().any(|d| d.running())
    }

    /// Tell the interface soon, however many things change until then.
    fn downloads_changed(&self) {
        if !self.downloads_queued.replace(true) {
            // SAFETY: a timer on our own window.
            unsafe {
                SetTimer(Some(self.hwnd), TIMER_DOWNLOADS, TELL_EVERY_MS, None);
            }
        }
    }

    pub fn send_downloads(&self) {
        self.downloads_queued.set(false);
        // SAFETY: our own timer.
        unsafe {
            let _ = KillTimer(Some(self.hwnd), TIMER_DOWNLOADS);
        }
        let list = self.downloads.borrow().clone();
        self.close_finished_tabs();
        let items: Vec<_> = list.iter().map(|d| d.describe()).collect();
        self.to_ui(json!({ "t": "downloads", "items": items }));
        // Being held back is not announced: look again until it is certain.
        if list.iter().any(|d| d.may_be_held() && !d.held()) {
            self.downloads_changed();
        }
    }

    /// The engine finishes a download without its webview, but no longer says how
    /// it goes. So a closed tab's webview stays until then, empty and unseen.
    pub(super) fn finish_downloads_of(&self, tab: Rc<Tab>) {
        tab.view.show(false);
        tab.view.navigate("about:blank");
        self.finishing.borrow_mut().push(tab);
    }

    fn close_finished_tabs(&self) {
        let tabs = self.finishing.take();
        let (still, done): (Vec<_>, Vec<_>) = tabs.into_iter().partition(|t| t.downloading());
        self.finishing.borrow_mut().extend(still);
        for tab in done {
            // SAFETY: closing our own webview, from a timer or a message.
            unsafe {
                let _ = tab.view.ctl.Close();
            }
        }
    }

    fn download(&self, id: u32) -> Option<Rc<Download>> {
        self.downloads.borrow().iter().find(|d| d.id == id).cloned()
    }

    pub(super) fn cancel_download(&self, id: u32) {
        if let Some(d) = self.download(id) {
            // SAFETY: COM call on the UI thread.
            unsafe {
                let _ = d.operation.Cancel();
            }
            self.downloads_changed();
        }
    }

    /// Show the engine's own list, to keep or delete a file it holds back.
    pub(super) fn review_download(&self, id: u32) {
        let owner = self.download(id).and_then(|d| self.tab(d.tab));
        // Each tab lists the downloads of all; a sleeping or closed one cannot.
        let Some(tab) = owner
            .filter(|t| t.id == self.active.get())
            .or_else(|| self.active_tab())
        else {
            return;
        };
        self.reviewing.set(true);
        // SAFETY: COM calls on the UI thread.
        unsafe {
            if let Ok(web) = tab.view.web.cast::<ICoreWebView2_9>() {
                let scale = self.scale.get();
                let _ = web.SetDefaultDownloadDialogCornerAlignment(
                    COREWEBVIEW2_DEFAULT_DOWNLOAD_DIALOG_CORNER_ALIGNMENT_TOP_RIGHT,
                );
                let _ = web.SetDefaultDownloadDialogMargin(POINT {
                    x: (10.0 * scale) as i32,
                    y: (58.0 * scale) as i32,
                });
                if let Err(e) = web.OpenDefaultDownloadDialog() {
                    self.reviewing.set(false);
                    eprintln!("[downloads] {e}");
                }
            }
        }
    }

    /// Empty the list, except for what is still running. The files stay.
    pub(super) fn clear_downloads(&self) {
        let mut list = self.downloads.borrow().clone();
        list.retain(|d| d.running());
        self.downloads.replace(list);
        self.send_downloads();
    }

    pub(super) fn use_file(&self, id: u32, action: FileAction) {
        let Some(path) = self.download(id).map(|d| d.path()) else {
            return;
        };
        if !path.exists() {
            return self.send_downloads();
        }
        let done = match action {
            // Windows runs its own check on programs from the internet.
            FileAction::Open => self.shell_open(&path),
            FileAction::Show => std::process::Command::new("explorer.exe")
                .raw_arg(format!("/select,\"{}\"", path.display()))
                .spawn()
                .is_ok(),
        };
        if !done {
            let text = format!("Windows could not open {}.", path.display());
            self.post(Cmd::Say(text));
        }
    }

    pub(super) fn open_downloads_folder(&self) {
        self.shell_open(Path::new("shell:Downloads"));
    }

    pub(super) fn shell_open(&self, what: &Path) -> bool {
        // SAFETY: strings outlive the call.
        let result = unsafe {
            ShellExecuteW(
                Some(self.hwnd),
                w!("open"),
                &HSTRING::from(what.as_os_str()),
                None,
                None,
                SW_SHOWNORMAL,
            )
        };
        // 5: the user said no to Windows' own question.
        result.0 as usize > 32 || result.0 as usize == 5
    }
}
