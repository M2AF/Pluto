//! Running extensions: installing, updating, removing, and their buttons.
//! WebView2 runs the extensions; everything a toolbar would do is here.

use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::Serialize;
use serde_json::{json, Value};
use webview2_com::Microsoft::Web::WebView2::Win32::*;
use webview2_com::*;
use windows::core::{Interface, Result, HSTRING};
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{
    PostMessageW, MB_DEFBUTTON2, MB_ICONINFORMATION, MB_ICONWARNING, MB_YESNO,
};

use super::{App, Cmd, Opener, WM_EXTENSIONS};
use crate::extensions::{self as files, Manifest, Record, Records};
use crate::popup::Popup;
use crate::system;
use crate::view::{flag, text};

const UPDATE_EVERY: u64 = 24 * 60 * 60;
/// Parts of WebView2 itself. Anything else is listed, even if Pluto has no
/// record of adding it: a running extension must never be invisible.
const BUILT_IN: [&str; 2] = [
    "dgiklkfkllikcanfonkcabmbdfmgleag", // clipboard
    "mhjfbmdgcfjbbpaeojofohoefgiehjai", // PDF viewer
];
const POPUP_TABS: &str = include_str!("../../ui/popup-tabs.js");
const POPUP_PAGE: &str = include_str!("../../ui/popup-page.js");

/// Where the popup is, asked from inside the extension: it may be set, changed
/// or moved to a side panel while running, so the manifest is not enough. Also
/// wakes the worker, and tells which tab the popup itself is.
const FIND_POPUP: &str = "(async () => {
  const worker = await navigator.serviceWorker?.getRegistration?.().catch(() => null)
  worker?.active?.postMessage(null)
  const own = await chrome.tabs?.getCurrent?.().catch(() => null)
  const popup = await chrome.action?.getPopup?.({}).catch(() => '')
  const panel = popup ? null : await chrome.sidePanel?.getOptions?.({}).catch(() => null)
  const url = popup || (panel?.path && panel.enabled !== false ? chrome.runtime.getURL(panel.path) : '')
  return { url, own: own?.id ?? -1, worker: !!worker }
})()";
/// How often to look for a worker that is starting, 100 ms apart: briefly when
/// there is a popup to show anyway, longer when the worker is all there is.
const WORKER_TRIES: (u32, u32) = (5, 100);

#[derive(Clone, Serialize)]
pub(super) struct Installed {
    id: String,
    name: String,
    version: String,
    icon: String,
    enabled: bool,
    options: bool,
}

/// Finished background work, handed to the UI thread.
pub(super) enum Work {
    /// Verified and unpacked in the staging folder.
    Ready {
        id: String,
        update: bool,
    },
    /// Copied from another browser into the staging folder, already agreed to.
    Copied(String),
    Failed(String),
    Checked,
}

/// Call a DevTools method; `done` gets its result, or null on failure.
fn devtools(
    web: &ICoreWebView2,
    session: Option<&str>,
    method: &str,
    params: Value,
    done: impl FnOnce(Value) + 'static,
) -> Result<()> {
    let handler =
        CallDevToolsProtocolMethodCompletedHandler::create(Box::new(move |status, result| {
            let value = status
                .ok()
                .and_then(|()| serde_json::from_str(&result).ok())
                .unwrap_or_default();
            done(value);
            Ok(())
        }));
    let (method, params) = (HSTRING::from(method), HSTRING::from(params.to_string()));
    // SAFETY: strings outlive the calls.
    unsafe {
        match session {
            None => web.CallDevToolsProtocolMethod(&method, &params, &handler),
            Some(s) => web
                .cast::<ICoreWebView2_11>()?
                .CallDevToolsProtocolMethodForSession(
                    &HSTRING::from(s),
                    &method,
                    &params,
                    &handler,
                ),
        }
    }
}

fn evaluate(expression: &str) -> Value {
    json!({ "expression": expression, "awaitPromise": true, "returnByValue": true })
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

impl App {
    // ── What is installed ───────────────────────────────────────────────

    fn extension_dir(&self) -> PathBuf {
        self.store.webview_dir().with_file_name("Extensions")
    }

    fn staging_dir(&self, id: &str) -> PathBuf {
        self.extension_dir().join(format!(".new-{id}"))
    }

    fn records_file(&self) -> PathBuf {
        self.store.webview_dir().with_file_name("extensions.json")
    }

    fn save_records(&self) {
        let file = self.records_file();
        let tmp = file.with_extension("tmp");
        let saved = serde_json::to_vec_pretty(&*self.records.borrow())
            .map_err(std::io::Error::from)
            .and_then(|b| std::fs::write(&tmp, b))
            .and_then(|()| std::fs::rename(&tmp, &file));
        if let Err(e) = saved {
            eprintln!("[extensions] could not save: {e}");
        }
    }

    /// Extensions belong to the profile the tabs share, reached through any tab.
    fn profile(&self) -> Option<ICoreWebView2Profile7> {
        let tab = self
            .tabs
            .borrow()
            .iter()
            .find(|t| !t.discarded.get() && !t.agent.own)
            .cloned()?;
        let web: ICoreWebView2_13 = tab.view.web.cast().ok()?;
        // SAFETY: COM call on the UI thread.
        unsafe { web.Profile() }.ok()?.cast().ok()
    }

    fn with_extensions(
        self: &Rc<Self>,
        then: impl FnOnce(&Rc<App>, Vec<(String, ICoreWebView2BrowserExtension)>) + 'static,
    ) {
        let app = Rc::downgrade(self);
        let handler =
            ProfileGetBrowserExtensionsCompletedHandler::create(Box::new(move |status, list| {
                status?;
                let (Some(app), Some(list)) = (app.upgrade(), list) else {
                    return Ok(());
                };
                let mut count = 0;
                let mut all = vec![];
                // SAFETY: valid out-pointers, indexes below the count.
                unsafe {
                    list.Count(&mut count)?;
                    for i in 0..count {
                        let extension = list.GetValueAtIndex(i)?;
                        all.push((text(|p| extension.Id(p)), extension));
                    }
                }
                then(&app, all);
                Ok(())
            }));
        if let Some(profile) = self.profile() {
            // SAFETY: COM call on the UI thread.
            unsafe {
                let _ = profile.GetBrowserExtensions(&handler);
            }
        }
    }

    /// Runs once, when the first tab gives access to the profile.
    pub(super) fn start_extensions(self: &Rc<Self>) {
        let read = match std::fs::read(self.records_file()) {
            Ok(bytes) => serde_json::from_slice::<Records>(&bytes).ok(),
            Err(_) => Some(Records::default()),
        };
        // Without readable records nothing may be judged unused and deleted.
        if let Some(records) = read {
            files::tidy(&self.extension_dir(), &records);
            self.records.replace(records);
        }
        self.refresh_extensions();
        self.check_updates();
    }

    pub(super) fn refresh_extensions(self: &Rc<Self>) {
        self.with_extensions(|app, all| {
            let records = app.records.borrow().clone();
            let items: Vec<Installed> = all
                .into_iter()
                .filter(|(id, _)| !BUILT_IN.contains(&id.as_str()))
                .map(|(id, extension)| {
                    let manifest = records
                        .items
                        .get(&id)
                        .and_then(|r| Manifest::read(&r.dir).ok());
                    let m = manifest.as_ref();
                    Installed {
                        // SAFETY: valid out-pointers.
                        name: m
                            .map(Manifest::name)
                            .unwrap_or_else(|| text(|p| unsafe { extension.Name(p) })),
                        enabled: flag(|p| unsafe { extension.IsEnabled(p) }),
                        version: m.map(|m| m.version().to_owned()).unwrap_or_default(),
                        icon: m.map(Manifest::icon).unwrap_or_default(),
                        options: m.is_some_and(|m| m.options_page().is_some()),
                        id,
                    }
                })
                .collect();
            app.extensions.replace(items);
            app.send_extensions();
            app.changed();
        });
    }

    pub(super) fn send_extensions(&self) {
        let msg = json!({ "t": "extensions", "items": &*self.extensions.borrow() });
        self.to_ui(msg);
    }

    /// The store page being looked at, and whether Pluto already has it.
    pub(super) fn store_offer(&self, url: &str) -> Option<Value> {
        let id = files::store_id(url)?;
        let installed = self.extensions.borrow().iter().any(|e| e.id == id);
        Some(json!({ "id": id, "installed": installed }))
    }

    pub(super) fn send_other_browsers(&self) {
        let installed = self.extensions.borrow().clone();
        let items: Vec<Value> = files::in_other_browsers()
            .into_iter()
            .filter_map(|f| {
                let m = Manifest::read(&f.dir).ok()?;
                (m.unsupported().is_none() && m.is_from_store()).then(|| {
                    json!({
                        "browser": f.browser,
                        "id": f.id,
                        "name": m.name(),
                        "icon": m.icon(),
                        "installed": installed.iter().any(|e| e.id == f.id),
                    })
                })
            })
            .collect();
        self.to_ui(json!({ "t": "other-browsers", "items": items }));
    }

    // ── Installing. Modal parts run only from `run_commands`. ───────────

    fn confirm(&self, manifest: &Manifest, question: &str, warnings: &[String]) -> bool {
        const SHOWN: usize = 8;
        let mut text = format!("{question} \"{}\"?\n\n", manifest.name());
        if warnings.is_empty() {
            text += "It asks for no special access.";
        } else {
            text += "It will be able to:\n";
            for w in warnings.iter().take(SHOWN) {
                text += &format!("\u{2022} {w}\n");
            }
            if warnings.len() > SHOWN {
                text += &format!("\u{2022} and {} more\n", warnings.len() - SHOWN);
            }
        }
        self.ask(
            "Extensions",
            &text,
            MB_YESNO | MB_ICONINFORMATION | MB_DEFBUTTON2,
        )
    }

    fn refuse(&self, why: &str) {
        self.ask("Extensions", why, MB_ICONWARNING);
    }

    pub(super) fn add_folder(self: &Rc<Self>) {
        let Some(dir) = system::pick_folder(self.hwnd) else {
            return;
        };
        match Manifest::read(&dir) {
            Err(e) => self.refuse(&e),
            Ok(m) => match m.unsupported() {
                Some(why) => self.refuse(why),
                None if self.confirm(&m, "Add", &m.warnings()) => self.load(dir, false, true),
                None => {}
            },
        }
    }

    pub(super) fn add_from_browser(self: &Rc<Self>, browser: &str, id: &str) {
        let found = files::in_other_browsers()
            .into_iter()
            .find(|f| f.browser == browser && f.id == id);
        let Some(found) = found else { return };
        if self.downloading.get() {
            return;
        }
        let manifest = match Manifest::read(&found.dir) {
            Ok(m) => m,
            Err(e) => return self.refuse(&e),
        };
        if !self.confirm(&manifest, "Add", &manifest.warnings()) {
            return;
        }
        let staged = self.staging_dir(id);
        let id = id.to_owned();
        self.downloading.set(true);
        self.changed();
        // Wallets run to a hundred megabytes: far too long to hold the window up.
        self.background(move || {
            let _ = std::fs::remove_dir_all(&staged);
            vec![match files::copy(&found.dir, &staged) {
                Ok(()) => Work::Copied(id),
                Err(e) => {
                    let _ = std::fs::remove_dir_all(&staged);
                    Work::Failed(format!("The extension could not be copied.\n\n{e}"))
                }
            }]
        });
    }

    /// Fetch the extension whose store page is showing.
    pub(super) fn add_from_store(&self) {
        let Some(tab) = self.active_tab() else { return };
        let Some(id) = files::store_id(&tab.url.borrow()).map(str::to_owned) else {
            return;
        };
        if self.downloading.replace(true) {
            return;
        }
        self.changed();
        let staged = self.staging_dir(&id);
        let engine = self.engine();
        self.background(move || vec![fetch(&id, &engine, &staged, false)]);
    }

    /// The version the store is told, so it sends something that runs here.
    fn engine(&self) -> String {
        // SAFETY: COM call on the UI thread.
        let version = self
            .env
            .get()
            .map(|e| text(|p| unsafe { e.BrowserVersionString(p) }))
            .unwrap_or_default();
        let major = version.split('.').next().unwrap_or_default();
        let known = !major.is_empty() && major.bytes().all(|b| b.is_ascii_digit());
        format!("{}.0.0.0", if known { major } else { "140" })
    }

    fn background(&self, job: impl FnOnce() -> Vec<Work> + Send + 'static) {
        let (done, hwnd) = (self.work.clone(), self.hwnd.0 as isize);
        let spawned = std::thread::Builder::new()
            .name("extensions".into())
            .spawn(move || {
                let work = job();
                if let Ok(mut queue) = done.lock() {
                    queue.extend(work);
                }
                // SAFETY: posting is thread-safe and tolerates a closed window.
                unsafe {
                    let _ =
                        PostMessageW(Some(HWND(hwnd as _)), WM_EXTENSIONS, WPARAM(0), LPARAM(0));
                }
            });
        if spawned.is_err() {
            self.downloading.set(false);
        }
    }

    pub fn extension_work(&self) {
        let work = self
            .work
            .lock()
            .map(|mut w| std::mem::take(&mut *w))
            .unwrap_or_default();
        for item in work {
            match item {
                Work::Ready { id, update } => {
                    self.post(Cmd::ExtensionReady(id, update));
                }
                Work::Copied(id) => self.post(Cmd::ExtensionCopied(id)),
                Work::Failed(why) => {
                    self.downloading.set(false);
                    self.post(Cmd::Say(why));
                }
                Work::Checked => {
                    self.records.borrow_mut().checked = now();
                    self.save_records();
                }
            }
        }
        self.changed();
    }

    /// A verified download is waiting in its staging folder.
    pub(super) fn extension_ready(self: &Rc<Self>, id: &str, update: bool) {
        let staged = self.staging_dir(id);
        let manifest = match Manifest::read(&staged) {
            Ok(m) => m,
            Err(e) => {
                self.not_downloading();
                return self.refuse(&e);
            }
        };
        let agreed = if update {
            // Only ask again when an update wants more than was agreed to.
            let old = self
                .records
                .borrow()
                .items
                .get(id)
                .and_then(|r| Manifest::read(&r.dir).ok())
                .map(|m| m.warnings())
                .unwrap_or_default();
            let mut more = manifest.warnings();
            more.retain(|w| !old.contains(w));
            more.is_empty() || self.confirm(&manifest, "An update wants more access. Update", &more)
        } else if let Some(why) = manifest.unsupported() {
            self.refuse(why);
            false
        } else {
            self.confirm(&manifest, "Add", &manifest.warnings())
        };
        if agreed {
            self.settle_staged(id, !update);
        } else {
            self.not_downloading();
            let _ = std::fs::remove_dir_all(staged);
        }
    }

    fn not_downloading(&self) {
        self.downloading.set(false);
        self.changed();
    }

    /// Move a staged extension to its own versioned folder and run it.
    pub(super) fn settle_staged(self: &Rc<Self>, id: &str, enable: bool) {
        let staged = self.staging_dir(id);
        let moved = Manifest::read(&staged).and_then(|m| {
            // The version becomes a folder name, so let nothing else through.
            let version: String = m
                .version()
                .chars()
                .filter(|c| c.is_ascii_digit() || *c == '.')
                .collect();
            let dir = self.extension_dir().join(id).join(format!("v{version}"));
            if dir.exists() {
                std::fs::remove_dir_all(&staged).map_err(|e| e.to_string())?;
            } else {
                std::fs::create_dir_all(self.extension_dir().join(id))
                    .and_then(|()| rename_patiently(&staged, &dir))
                    .map_err(|e| format!("The extension could not be stored.\n\n{e}"))?;
            }
            Ok(dir)
        });
        match moved {
            Ok(dir) => self.load(dir, true, enable),
            Err(e) => {
                self.not_downloading();
                self.refuse(&e);
            }
        }
    }

    fn load(self: &Rc<Self>, dir: PathBuf, store: bool, enable: bool) {
        let Some(profile) = self.profile() else {
            return;
        };
        let app = Rc::downgrade(self);
        let path = HSTRING::from(dir.as_os_str());
        let handler = ProfileAddBrowserExtensionCompletedHandler::create(Box::new(
            move |status, extension| {
                let Some(app) = app.upgrade() else {
                    return Ok(());
                };
                app.not_downloading();
                match status.and_then(|()| extension.ok_or(windows::core::Error::empty())) {
                    Ok(extension) => {
                        // SAFETY: valid out-pointer.
                        let id = text(|p| unsafe { extension.Id(p) });
                        // An update must not switch on what the user switched off.
                        let off = !enable
                            && app
                                .extensions
                                .borrow()
                                .iter()
                                .any(|e| e.id == id && !e.enabled);
                        app.records
                            .borrow_mut()
                            .items
                            .insert(id.clone(), Record { dir, store });
                        app.save_records();
                        if off {
                            app.set_extension(&id, false);
                        } else {
                            app.refresh_extensions();
                        }
                    }
                    Err(e) => app.post(Cmd::Say(format!(
                        "The engine would not run this extension.\n\n{} ({:#010x})",
                        e.message(),
                        e.code().0
                    ))),
                }
                Ok(())
            },
        ));
        // SAFETY: the path outlives the call.
        unsafe {
            let _ = profile.AddBrowserExtension(&path, &handler);
        }
    }

    fn check_updates(&self) {
        let records = self.records.borrow().clone();
        if now().saturating_sub(records.checked) < UPDATE_EVERY {
            return;
        }
        let jobs: Vec<(String, String, PathBuf)> = records
            .items
            .iter()
            .filter(|(_, r)| r.store)
            .filter_map(|(id, r)| {
                let version = Manifest::read(&r.dir).ok()?.version().to_owned();
                Some((id.clone(), version, self.staging_dir(id)))
            })
            .collect();
        if jobs.is_empty() {
            return;
        }
        let engine = self.engine();
        self.background(move || {
            let mut out = vec![];
            for (id, version, staged) in jobs {
                match files::latest(&id, &version, &engine) {
                    // Offline: try again at the next start.
                    Err(_) => return out,
                    Ok(Some(new)) if files::version_key(&new) > files::version_key(&version) => {
                        // A failed update is retried tomorrow, without a message.
                        let work = fetch(&id, &engine, &staged, true);
                        if matches!(work, Work::Ready { .. }) {
                            out.push(work);
                        }
                    }
                    Ok(_) => {}
                }
            }
            out.push(Work::Checked);
            out
        });
    }

    // ── Changing ────────────────────────────────────────────────────────

    pub(super) fn set_extension(self: &Rc<Self>, id: &str, on: bool) {
        let id = id.to_owned();
        self.with_extensions(move |app, all| {
            let Some((_, extension)) = all.into_iter().find(|(i, _)| *i == id) else {
                return;
            };
            let app = Rc::downgrade(app);
            let done = BrowserExtensionEnableCompletedHandler::create(Box::new(move |status| {
                if let Some(app) = app.upgrade() {
                    app.refresh_extensions();
                }
                status
            }));
            // SAFETY: COM call on the UI thread.
            unsafe {
                let _ = extension.Enable(on, &done);
            }
        });
    }

    pub(super) fn remove_extension(self: &Rc<Self>, id: &str) {
        let name = self
            .extensions
            .borrow()
            .iter()
            .find(|e| e.id == id)
            .map(|e| e.name.clone());
        let Some(name) = name else { return };
        let text = format!(
            "Remove \"{name}\" and everything it has stored in Pluto?\n\nIf it is a wallet, its keys are deleted from this browser. You can only get them back with your recovery phrase. This cannot be undone."
        );
        if !self.ask(
            "Extensions",
            &text,
            MB_YESNO | MB_ICONWARNING | MB_DEFBUTTON2,
        ) {
            return;
        }
        let id = id.to_owned();
        self.with_extensions(move |app, all| {
            let Some((_, extension)) = all.into_iter().find(|(i, _)| *i == id) else {
                return;
            };
            let app = Rc::downgrade(app);
            let done = BrowserExtensionRemoveCompletedHandler::create(Box::new(move |status| {
                let Some(app) = app.upgrade() else {
                    return Ok(());
                };
                if status.is_ok() {
                    app.records.borrow_mut().items.remove(&id);
                    app.save_records();
                    files::tidy(&app.extension_dir(), &app.records.borrow());
                }
                app.refresh_extensions();
                status
            }));
            // SAFETY: COM call on the UI thread.
            unsafe {
                let _ = extension.Remove(&done);
            }
        });
    }

    pub(super) fn open_extension_options(self: &Rc<Self>, id: &str) {
        let page = self
            .records
            .borrow()
            .items
            .get(id)
            .and_then(|r| Manifest::read(&r.dir).ok())
            .and_then(|m| m.options_page().map(str::to_owned));
        if let Some(page) = page {
            let url = format!("chrome-extension://{id}/{}", page.trim_start_matches('/'));
            self.open(&url, true, None);
        }
    }

    // ── The extension's button ──────────────────────────────────────────

    /// Open its popup below the island, or deliver a click if it has none.
    pub(super) fn click_extension(self: &Rc<Self>, id: &str, corner: (f32, f32)) {
        let known = self
            .extensions
            .borrow()
            .iter()
            .any(|e| e.id == id && e.enabled);
        let (Some(env), true) = (self.env.get(), known) else {
            return;
        };
        self.close_popup(None);
        let app = Rc::downgrade(self);
        let created = Popup::create(
            env,
            self.hwnd,
            id.to_owned(),
            corner,
            self.scale.get(),
            move |popup| {
                let (Some(app), Ok(popup)) = (app.upgrade(), popup) else {
                    return;
                };
                app.close_popup(None);
                app.popup.replace(Some(popup.clone()));
                if let Err(e) = app.wire_popup(&popup) {
                    eprintln!("[extensions] popup: {e}");
                    app.close_popup(None);
                }
            },
        );
        if let Err(e) = created {
            eprintln!("[extensions] popup: {e}");
        }
    }

    /// Close the popup, or only the one with this window.
    pub(super) fn close_popup(&self, only: Option<isize>) {
        let matches = self
            .popup
            .borrow()
            .as_ref()
            .is_some_and(|p| only.is_none_or(|h| h == p.hwnd.0 as isize));
        if matches {
            if let Some(popup) = self.popup.take() {
                popup.close();
            }
        }
    }

    fn wire_popup(self: &Rc<Self>, popup: &Rc<Popup>) -> Result<()> {
        let page = self
            .active_tab()
            .map(|t| t.url.borrow().clone())
            .unwrap_or_default();
        let origin = format!("chrome-extension://{}/", popup.id);
        let web = &popup.web;
        let ctx = || (Rc::downgrade(self), Rc::downgrade(popup));
        // SAFETY: COM calls on the UI thread. Handlers hold weak references, so
        // a late event on a closed popup does nothing.
        unsafe {
            let settings = web.Settings()?;
            settings.SetAreHostObjectsAllowed(false)?;
            settings.SetIsStatusBarEnabled(false)?;
            let script = format!(
                "if (window.top === window && location.protocol === 'chrome-extension:') {{
                  {}
                  (() => {{ 'use strict';\n{POPUP_PAGE}}})() }}",
                point_at(
                    &page,
                    "chrome.tabs?.getCurrent?.().then(t => t?.id, () => -1)"
                )
            );
            web.AddScriptToExecuteOnDocumentCreated(
                &HSTRING::from(script),
                &AddScriptToExecuteOnDocumentCreatedCompletedHandler::create(Box::new(|s, _| s)),
            )?;

            // The only thing the page can say is how large it is.
            let popup_size = Rc::downgrade(popup);
            let h = WebMessageReceivedEventHandler::create(Box::new(move |_, args| {
                let (Some(popup), Some(args)) = (popup_size.upgrade(), args) else {
                    return Ok(());
                };
                let message = text(|p| args.WebMessageAsJson(p));
                if let Ok([w, h]) = serde_json::from_str::<[f32; 2]>(&message) {
                    if popup.loaded.get() {
                        popup.resize(w, h);
                        popup.show();
                    }
                }
                Ok(())
            }));
            web.add_WebMessageReceived(&h, &mut 0)?;

            let (app, home) = (Rc::downgrade(self), origin.clone());
            let h = NavigationStartingEventHandler::create(Box::new(move |_, args| {
                let (Some(app), Some(args)) = (app.upgrade(), args) else {
                    return Ok(());
                };
                let url = text(|p| args.Uri(p));
                if !url.starts_with(&home) {
                    args.SetCancel(true)?;
                    if url.starts_with("https://") || url.starts_with("http://") {
                        app.post(Cmd::New(url));
                    }
                }
                Ok(())
            }));
            web.add_NavigationStarting(&h, &mut 0)?;

            let c = ctx();
            let h = NewWindowRequestedEventHandler::create(Box::new(move |_, args| {
                let (Some(app), Some(args)) = (c.0.upgrade(), args) else {
                    return Ok(());
                };
                args.SetHandled(true)?;
                let (weak, popup) = c.clone();
                let opener = Opener {
                    deferral: args.GetDeferral()?,
                    is_open: Box::new(move || {
                        let (app, popup) = (weak.upgrade(), popup.upgrade());
                        app.zip(popup).is_some_and(|(app, popup)| {
                            app.popup
                                .borrow()
                                .as_ref()
                                .is_some_and(|p| Rc::ptr_eq(p, &popup))
                        })
                    }),
                    args: args.clone(),
                };
                app.open(&text(|p| args.Uri(p)), true, Some(opener));
                Ok(())
            }));
            web.add_NewWindowRequested(&h, &mut 0)?;

            let c = ctx();
            let h = WindowCloseRequestedEventHandler::create(Box::new(move |_, _| {
                if let (Some(app), Some(popup)) = (c.0.upgrade(), c.1.upgrade()) {
                    app.post(Cmd::ClosePopup(popup.hwnd.0 as isize));
                }
                Ok(())
            }));
            web.add_WindowCloseRequested(&h, &mut 0)?;

            let c = ctx();
            let h = NavigationCompletedEventHandler::create(Box::new(move |_, _| {
                let (Some(app), Some(popup)) = (c.0.upgrade(), c.1.upgrade()) else {
                    return Ok(());
                };
                if popup.loaded.get() {
                    // Even if the page never reported a size.
                    popup.show();
                    return Ok(());
                }
                popup.loaded.set(true);
                let (weak, page) = ((Rc::downgrade(&app), Rc::downgrade(&popup)), page.clone());
                devtools(
                    &popup.web,
                    None,
                    "Runtime.evaluate",
                    evaluate(FIND_POPUP),
                    move |found| {
                        let (Some(app), Some(popup)) = (weak.0.upgrade(), weak.1.upgrade()) else {
                            return;
                        };
                        let found = &found["result"]["value"];
                        let url = found["url"].as_str().unwrap_or_default().to_owned();
                        let own = found["own"].to_string();
                        let tries = match found["worker"] == true {
                            true if url.is_empty() => WORKER_TRIES.1,
                            true => WORKER_TRIES.0,
                            false => 0,
                        };
                        let origin = format!("chrome-extension://{}/", popup.id);
                        app.with_worker(&popup, tries, move |app, popup, session| {
                            if !url.starts_with(&origin) {
                                return app.deliver_click(popup, session, &page);
                            }
                            // The worker must see the page below before the popup asks it.
                            if session.is_some() {
                                let script = evaluate(&point_at(&page, &own));
                                let _ = devtools(
                                    &popup.web,
                                    session,
                                    "Runtime.evaluate",
                                    script,
                                    |_| {},
                                );
                            }
                            let _ = popup.web.Navigate(&HSTRING::from(url));
                        });
                    },
                )
            }));
            web.add_NavigationCompleted(&h, &mut 0)?;

            // Any file of the extension gives a page that may ask about it.
            web.Navigate(&HSTRING::from(format!("{origin}manifest.json")))
        }
    }

    /// Reach the extension's background worker, waiting while it starts.
    fn with_worker(
        self: &Rc<Self>,
        popup: &Rc<Popup>,
        tries: u32,
        then: impl FnOnce(&Rc<App>, &Rc<Popup>, Option<&str>) + 'static,
    ) {
        let weak = (Rc::downgrade(self), Rc::downgrade(popup));
        let both = move || weak.0.upgrade().zip(weak.1.upgrade());
        let origin = format!("chrome-extension://{}/", popup.id);
        let _ = devtools(&popup.web, None, "Target.getTargets", json!({}), move |r| {
            let Some((app, popup)) = both() else { return };
            let target = r["targetInfos"]
                .as_array()
                .into_iter()
                .flatten()
                .find(|t| {
                    t["type"] == "service_worker"
                        && t["url"].as_str().is_some_and(|u| u.starts_with(&origin))
                })
                .map(|t| t["targetId"].clone());
            match target {
                Some(target) => {
                    let params = json!({ "targetId": target, "flatten": true });
                    let _ = devtools(
                        &popup.web,
                        None,
                        "Target.attachToTarget",
                        params,
                        move |r| {
                            if let Some((app, popup)) = both() {
                                then(&app, &popup, r["sessionId"].as_str());
                            }
                        },
                    );
                }
                None if tries > 0 => {
                    let wait = evaluate("new Promise(done => setTimeout(done, 100))");
                    let _ = devtools(&popup.web, None, "Runtime.evaluate", wait, move |_| {
                        if let Some((app, popup)) = both() {
                            app.with_worker(&popup, tries - 1, then);
                        }
                    });
                }
                None => then(&app, &popup, None),
            }
        });
    }

    /// Tell the extension's worker that its button was pressed. The engine has
    /// no call for this, so the event is raised inside the worker itself.
    fn deliver_click(self: &Rc<Self>, popup: &Rc<Popup>, session: Option<&str>, page: &str) {
        let click = format!(
            "(async () => {{
              const clicked = chrome.action?.onClicked
              if (!clicked?.hasListeners()) return false
              const all = (await chrome.tabs.query({{}})).sort((a, b) => (b.lastAccessed ?? 0) - (a.lastAccessed ?? 0))
              clicked.dispatch(all.find(t => t.url === {}) ?? all[0])
              return true
            }})()",
            json!(page)
        );
        let app = Rc::downgrade(self);
        let (id, window) = (popup.id.clone(), popup.hwnd.0 as isize);
        let finish = move |r: Value| {
            let Some(app) = app.upgrade() else { return };
            // Queued: this runs inside one of the popup's own callbacks.
            app.post(Cmd::ClosePopup(window));
            if r["result"]["value"] != true {
                app.to_ui(json!({ "t": "no-popup", "id": id }));
            }
        };
        if session.is_some() {
            let _ = devtools(
                &popup.web,
                session,
                "Runtime.evaluate",
                evaluate(&click),
                finish,
            );
        } else {
            finish(Value::Null);
        }
    }
}

/// Script that makes the page, not the popup, an extension's current tab.
/// `own` is an expression for the popup's tab id.
fn point_at(page: &str, own: &str) -> String {
    format!(
        "((page, own) => {{ 'use strict';\n{POPUP_TABS}}})({}, {own});",
        json!(page)
    )
}

/// Runs on a worker thread.
fn fetch(id: &str, engine: &str, staged: &Path, update: bool) -> Work {
    let _ = std::fs::remove_dir_all(staged);
    let done = files::download(id, engine).and_then(|crx| files::unpack(&crx, id, staged));
    match done {
        Ok(()) => Work::Ready {
            id: id.to_owned(),
            update,
        },
        Err(why) => {
            let _ = std::fs::remove_dir_all(staged);
            Work::Failed(why)
        }
    }
}

/// A virus scanner may still be reading files that were just written.
fn rename_patiently(from: &Path, to: &Path) -> std::io::Result<()> {
    let mut tries = 0;
    loop {
        match std::fs::rename(from, to) {
            Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied && tries < 15 => {
                tries += 1;
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
            result => return result,
        }
    }
}
