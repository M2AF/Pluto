//! The update button: looks for a release at startup and once a day, downloads
//! it when asked, and brings the open tabs back after the restart.

use std::path::PathBuf;
use std::rc::Rc;
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};
use serde_json::json;
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{
    PostMessageW, SetTimer, MB_DEFBUTTON2, MB_ICONWARNING, MB_YESNO,
};

use super::{App, START_URL, TIMER_UPDATE, WM_UPDATE};
use crate::update::{self, Release, VERSION};

/// Late enough not to slow the start down.
const FIRST_CHECK_MS: u32 = 10_000;
const CHECK_EVERY_MS: u32 = 24 * 60 * 60 * 1000;

#[derive(Clone, Default)]
enum Stage {
    #[default]
    Idle,
    Checking,
    Latest,
    Available(Release),
    Downloading(Release, usize),
    /// In place; the next start runs it.
    Ready(Release),
    /// With the release that could not be installed, or none if checking failed.
    Failed(Option<Release>, String),
}

/// Shared with the thread that checks or downloads.
#[derive(Clone, Default)]
pub struct Updater(Arc<Mutex<Stage>>);

impl Updater {
    fn get(&self) -> Stage {
        self.0.lock().map(|s| s.clone()).unwrap_or_default()
    }

    fn set(&self, stage: Stage) {
        if let Ok(mut s) = self.0.lock() {
            *s = stage;
        }
    }
}

/// `reopen.json`: the tabs to bring back after an update.
#[derive(Default, Serialize, Deserialize)]
struct Reopen {
    urls: Vec<String>,
    active: usize,
}

impl App {
    pub(super) fn start_updates(&self) {
        // SAFETY: a timer on our own window.
        unsafe {
            SetTimer(Some(self.hwnd), TIMER_UPDATE, FIRST_CHECK_MS, None);
        }
    }

    pub fn update_timer(&self) {
        // SAFETY: replaces the timer that just fired.
        unsafe {
            SetTimer(Some(self.hwnd), TIMER_UPDATE, CHECK_EVERY_MS, None);
        }
        if let Ok(exe) = std::env::current_exe() {
            update::clean_up(&exe);
        }
        if self.store.settings().check_for_updates {
            self.check_for_update(false);
        }
    }

    /// `asked`: the user wants to see the answer, even a failure.
    pub(super) fn check_for_update(&self, asked: bool) {
        let before = self.updater.get();
        if matches!(
            before,
            Stage::Checking | Stage::Downloading(..) | Stage::Ready(_)
        ) {
            return;
        }
        self.updater.set(Stage::Checking);
        self.send_update();
        self.update_thread(move |stage, _| {
            stage.set(match update::check() {
                Ok(Some(release)) => Stage::Available(release),
                Ok(None) if asked => Stage::Latest,
                Ok(None) => Stage::Idle,
                Err(why) if asked => Stage::Failed(None, why),
                Err(why) => {
                    eprintln!("[update] {why}");
                    before
                }
            });
        });
    }

    pub(super) fn download_update(&self) {
        let (Stage::Available(release) | Stage::Failed(Some(release), _)) = self.updater.get()
        else {
            return;
        };
        self.updater.set(Stage::Downloading(release.clone(), 0));
        self.send_update();
        self.update_thread(move |stage, tell| {
            let result = std::env::current_exe()
                .map_err(|e| e.to_string())
                .and_then(|exe| {
                    update::install(&release, &exe, |percent| {
                        stage.set(Stage::Downloading(release.clone(), percent));
                        tell();
                    })
                });
            stage.set(match result {
                Ok(()) => Stage::Ready(release),
                Err(why) => Stage::Failed(Some(release), why),
            });
        });
    }

    fn update_thread(&self, job: impl FnOnce(&Updater, &dyn Fn()) + Send + 'static) {
        let (stage, hwnd) = (self.updater.clone(), self.hwnd.0 as isize);
        let spawned = std::thread::Builder::new()
            .name("update".into())
            .spawn(move || {
                let tell = || {
                    // SAFETY: posting is thread-safe and tolerates a closed window.
                    unsafe {
                        let _ =
                            PostMessageW(Some(HWND(hwnd as _)), WM_UPDATE, WPARAM(0), LPARAM(0));
                    }
                };
                job(&stage, &tell);
                tell();
            });
        if let Err(e) = spawned {
            self.updater.set(Stage::Failed(None, e.to_string()));
            self.send_update();
        }
    }

    pub fn send_update(&self) {
        let (stage, version, percent, note) = match self.updater.get() {
            Stage::Idle => ("idle", None, 0, None),
            Stage::Checking => ("checking", None, 0, None),
            Stage::Latest => ("latest", None, 0, None),
            Stage::Available(r) => ("available", Some(r.version), 0, None),
            Stage::Downloading(r, percent) => ("downloading", Some(r.version), percent, None),
            Stage::Ready(r) => ("ready", Some(r.version), 0, None),
            Stage::Failed(r, why) => ("failed", r.map(|r| r.version), 0, Some(why)),
        };
        self.to_ui(json!({
            "t": "update", "stage": stage, "current": VERSION,
            "version": version, "percent": percent, "note": note,
        }));
    }

    // ── Restarting ──────────────────────────────────────────────────────

    fn reopen_file(&self) -> PathBuf {
        self.store.webview_dir().with_file_name("reopen.json")
    }

    pub(super) fn restart_to_update(&self) {
        if !matches!(self.updater.get(), Stage::Ready(_)) {
            return;
        }
        // Agents' tabs belong to another profile, and to work that ends here.
        let mut tabs = self.tabs.borrow().clone();
        tabs.retain(|t| !t.agent.own);
        if self.is_downloading() || tabs.iter().any(|t| t.edited.get()) {
            let text = "Something you typed into a page, or a download that is still running, \
                        will be lost.\n\nRestart Pluto now?";
            let style = MB_YESNO | MB_ICONWARNING | MB_DEFBUTTON2;
            if !self.ask("Restart to update", text, style) {
                return;
            }
        }
        let Ok(exe) = std::env::current_exe() else {
            return;
        };
        let reopen = Reopen {
            urls: tabs
                .iter()
                .map(|t| t.url.borrow().clone())
                .map(|url| {
                    if url.is_empty() {
                        START_URL.into()
                    } else {
                        url
                    }
                })
                .collect(),
            active: tabs
                .iter()
                .position(|t| t.id == self.active.get())
                .unwrap_or_default(),
        };
        let saved = serde_json::to_vec(&reopen)
            .map_err(std::io::Error::from)
            .and_then(|json| std::fs::write(self.reopen_file(), json));
        if let Err(e) = saved {
            let text = format!("Your tabs could not be saved, so Pluto did not restart.\n\n{e}");
            self.ask("Restart to update", &text, MB_ICONWARNING);
            return;
        }
        update::restart_as(exe);
        self.quit();
    }

    /// Open the first tab, or after an update the ones that were open.
    pub(super) fn open_first(self: &Rc<Self>, first: Option<&str>) {
        let file = self.reopen_file();
        let mut reopen: Reopen = std::fs::read(&file)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();
        // Gone before anything opens, so a page that crashes is not brought back.
        let _ = std::fs::remove_file(file);
        if let Some(url) = first {
            reopen.active = reopen.urls.len();
            reopen.urls.push(url.to_owned());
        }
        if reopen.urls.is_empty() {
            reopen.urls.push(START_URL.into());
        }
        let last = reopen.active.min(reopen.urls.len() - 1);
        // A tab opens right after the active one, so those behind it go in reverse.
        let (before, after) = reopen.urls.split_at(last + 1);
        for (i, url) in before.iter().enumerate() {
            self.open(url, i == last, None);
        }
        for url in after.iter().rev() {
            self.open(url, false, None);
        }
    }
}
