//! Browser state: tabs, the island UI's messages, and the Magic Guard hooks.
//!
//! Everything runs on the UI thread. COM calls can re-enter this code, so state
//! lives in cells and no borrow is ever held across a COM or window call.
//! Work that would destroy the caller (closing a tab from its own event) or
//! open a modal loop is queued as a [`Cmd`] and run from the message pump.

mod agent;
mod downloads;
mod extensions;
mod logins;
mod sleep;
mod update;

use std::cell::{Cell, OnceCell, RefCell};
use std::collections::{HashSet, VecDeque};
use std::rc::{Rc, Weak};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use serde::Deserialize;
use serde_json::json;
use webview2_com::Microsoft::Web::WebView2::Win32::*;
use webview2_com::*;
use windows::core::{Interface, Result, HSTRING, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::System::Com::{IStream, STREAM_SEEK_SET};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetKeyState, VK_CONTROL, VK_MENU, VK_SHIFT};
use windows::Win32::UI::WindowsAndMessaging::{
    DestroyWindow, MessageBoxW, PostMessageW, SetTimer, SetWindowTextW, IDYES, MB_DEFBUTTON2,
    MB_ICONWARNING, MB_YESNO, MESSAGEBOX_STYLE, WM_APP,
};
use windows::UI::Composition::ContainerVisual;

use crate::address;
use crate::extensions::Records;
use crate::glass::{Glass, Shape};
use crate::guard::{is_phishing, site_host, Guard};
use crate::popup::Popup;
use crate::start::{self, base64};
use crate::store::{remember, Recent, Settings, Store};
use crate::system;
use crate::vault::{LoginInfo, Vault};
use crate::view::{flag, response, text, View};
use crate::window::{self, Fullscreen};
use downloads::FileAction;
use extensions::{Installed, Work};
use logins::{Attempt, OfferAnswer, Secret};

pub const WM_COMMANDS: u32 = WM_APP + 1;
pub const WM_STATE: u32 = WM_APP + 2;
pub const WM_VERIFIED: u32 = WM_APP + 3;
pub const WM_EXTENSIONS: u32 = WM_APP + 4;
pub const WM_UPDATE: u32 = WM_APP + 5;
pub const WM_AGENT: u32 = WM_APP + 6;
pub const TIMER_GUARD: usize = 1;
pub const TIMER_CLIPBOARD: usize = 2;
pub const TIMER_SLEEP: usize = 3;
pub const TIMER_UPDATE: usize = 4;
pub const TIMER_DOWNLOADS: usize = 5;
pub const TIMER_AGENT: usize = 6;

// `.invalid` is reserved (RFC 2606): these can never resolve to a real site.
const UI_ORIGIN: &str = "https://ui.pluto.invalid/";
const START_URL: &str = "https://start.pluto.invalid/";
/// Without this Windows spends two seconds failing to look those up, and each
/// new tab and the islands wait for it.
const NO_LOOKUP: &str = r#"--host-resolver-rules="MAP *.pluto.invalid ^NOTFOUND""#;
const WEB_STORE: &str = "https://chromewebstore.google.com/category/extensions";
/// The interface can see passwords, so it lives where extensions cannot reach.
const UI_PROFILE: &str = "PlutoInterface";

const UI_FILES: [(&str, &str, &[u8]); 4] = [
    (
        "",
        "text/html; charset=utf-8",
        include_bytes!("../ui/chrome.html"),
    ),
    (
        "chrome.css",
        "text/css; charset=utf-8",
        include_bytes!("../ui/chrome.css"),
    ),
    (
        "chrome.js",
        "text/javascript; charset=utf-8",
        include_bytes!("../ui/chrome.js"),
    ),
    (
        "magic-guard.png",
        "image/png",
        include_bytes!("../ui/magic-guard.png"),
    ),
];

pub enum Cmd {
    New(String),
    Close(u32),
    Reopen,
    Step(isize),
    Jump(usize),
    Edit,
    Fullscreen,
    Phishing(u32, String),
    Crashed(u32),
    Discard(u32),
    ImportLogins,
    DeleteLogin(u32),
    BeDefault,
    Say(String),
    AddFolder,
    AddFromBrowser(String, String),
    /// Downloaded and verified; true for an update.
    ExtensionReady(String, bool),
    ExtensionCopied(String),
    RemoveExtension(String),
    ClosePopup(isize),
    Restart,
    UseFile(u32, FileAction),
    ReviewDownload(u32),
    DownloadsFolder,
}

pub struct Tab {
    pub id: u32,
    pub view: View,
    visual: ContainerVisual,
    url: RefCell<String>,
    title: RefCell<String>,
    favicon: RefCell<String>,
    loading: Cell<bool>,
    can_back: Cell<bool>,
    can_forward: Cell<bool>,
    blocked_page: Cell<u32>,
    blocked_tab: Cell<u32>,
    crashed: Cell<bool>,
    attempt: RefCell<Option<Attempt>>,
    /// The saved logins were already shown for this page.
    prompted: Cell<bool>,
    /// When it left the screen; `None` while it is showing.
    hidden_since: Cell<Option<Instant>>,
    last_sound: Cell<Option<Instant>>,
    downloads: RefCell<Vec<ICoreWebView2DownloadOperation>>,
    /// Something was typed into this page.
    edited: Cell<bool>,
    /// Its webview was closed to save memory; `view` and `visual` are dead.
    discarded: Cell<bool>,
    /// A new webview for it is on its way.
    reopening: Cell<bool>,
    pub agent: agent::TabState,
}

#[derive(Deserialize)]
#[serde(tag = "t", rename_all = "kebab-case")]
enum UiMsg {
    Ready,
    Glass {
        islands: Vec<Shape>,
        hits: Vec<[f32; 4]>,
        max: Option<[f32; 4]>,
    },
    Navigate {
        text: String,
    },
    New,
    Close {
        id: u32,
    },
    Select {
        id: u32,
    },
    Back,
    Forward,
    Reload,
    Stop,
    Minimize,
    Maximize,
    CloseWindow,
    Drag,
    FocusPage,
    Editing {
        on: bool,
    },
    Recents,
    ClearRecents,
    Guard {
        scope: String,
        on: bool,
    },
    Logins,
    Fill {
        id: u32,
    },
    Copy {
        id: u32,
    },
    Reveal {
        id: u32,
    },
    DeleteLogin {
        id: u32,
    },
    AddLogin {
        site: String,
        username: String,
        password: String,
    },
    Offer {
        answer: OfferAnswer,
        username: String,
    },
    ImportLogins,
    CheckDefault,
    BeDefault,
    CheckUpdate,
    DownloadUpdate,
    Restart,
    Downloads,
    AllowAgents {
        on: bool,
    },
    AnswerAgent {
        id: u32,
        answer: agent::Answer,
    },
    PauseAgents {
        on: bool,
    },
    StopAgents,
    ResumeAgents,
    ShowAgentTab,
    ShareTab {
        on: bool,
    },
    ForgetAgentSite {
        host: String,
    },
    CopyAgentSetup {
        program: String,
    },
    AgentsFolder,
    OpenDownload {
        id: u32,
    },
    ShowDownload {
        id: u32,
    },
    CancelDownload {
        id: u32,
    },
    ReviewDownload {
        id: u32,
    },
    ClearDownloads,
    DownloadsFolder,
    Extensions,
    OtherBrowsers,
    OpenStore,
    AddFromStore,
    AddFolder,
    AddFromBrowser {
        browser: String,
        id: String,
    },
    SetExtension {
        id: String,
        on: bool,
    },
    RemoveExtension {
        id: String,
    },
    ExtensionOptions {
        id: String,
    },
    ClickExtension {
        id: String,
        right: f32,
        top: f32,
    },
}

/// A page's request for a new window, held until the tab for it exists.
struct Opener {
    args: ICoreWebView2NewWindowRequestedEventArgs,
    deferral: ICoreWebView2Deferral,
    /// Pages can close themselves right after asking.
    is_open: Box<dyn Fn() -> bool>,
}

pub struct App {
    pub hwnd: HWND,
    pub glass: Glass,
    pub ui: OnceCell<View>,
    pub scale: Cell<f32>,
    pub hits: RefCell<Vec<[f32; 4]>>,
    pub max_button: Cell<Option<[f32; 4]>>,
    pub fullscreen: Cell<Fullscreen>,
    env: OnceCell<ICoreWebView2Environment>,
    guard: Guard,
    store: Store,
    search: String,
    sleep_after_minutes: f64,
    discard_after_minutes: f64,
    recents: RefCell<Vec<Recent>>,
    tabs: RefCell<Vec<Rc<Tab>>>,
    active: Cell<u32>,
    /// The discarded tab to show once it has a webview again.
    reviving: Cell<Option<u32>>,
    next_id: Cell<u32>,
    closed: RefCell<Vec<String>>,
    trusted: RefCell<HashSet<String>>,
    queue: RefCell<VecDeque<Cmd>>,
    ui_ready: Cell<bool>,
    /// The address island has the keyboard.
    editing: Cell<bool>,
    state_queued: Cell<bool>,
    guard_queued: Cell<bool>,
    vault: Vault,
    /// Sites and usernames only; passwords stay in the encrypted file.
    logins: RefCell<Vec<LoginInfo>>,
    logins_error: RefCell<Option<String>>,
    secret: Cell<Option<Secret>>,
    verify_passed: Arc<AtomicBool>,
    verified_at: Cell<Option<Instant>>,
    copied: Cell<Option<u32>>,
    extensions: RefCell<Vec<Installed>>,
    records: RefCell<Records>,
    popup: RefCell<Option<Rc<Popup>>>,
    extensions_started: Cell<bool>,
    downloading: Cell<bool>,
    work: Arc<Mutex<Vec<Work>>>,
    updater: update::Updater,
    /// Newest first.
    downloads: RefCell<Vec<Rc<downloads::Download>>>,
    next_download: Cell<u32>,
    downloads_queued: Cell<bool>,
    /// Closed tabs whose webview still has a download to finish.
    finishing: RefCell<Vec<Rc<Tab>>>,
    /// The engine's own list was asked for.
    reviewing: Cell<bool>,
    agents: agent::Agents,
}

impl App {
    pub fn new(hwnd: HWND, glass: Glass, scale: f32, store: Store) -> Rc<Self> {
        let settings = store.settings();
        let recents = store.recents();
        let vault = Vault::new(store.webview_dir().with_file_name("passwords.dat"));
        let app = Rc::new(Self {
            hwnd,
            glass,
            ui: OnceCell::new(),
            scale: Cell::new(scale),
            hits: RefCell::default(),
            max_button: Cell::new(None),
            fullscreen: Cell::new(Fullscreen::Off),
            env: OnceCell::new(),
            guard: Guard::new(settings.magic_guard_enabled, settings.site_exceptions),
            store,
            search: settings.search_url,
            sleep_after_minutes: settings.sleep_after_minutes,
            discard_after_minutes: settings.discard_after_minutes,
            recents: RefCell::new(recents),
            tabs: RefCell::default(),
            active: Cell::new(0),
            reviving: Cell::new(None),
            next_id: Cell::new(1),
            closed: RefCell::default(),
            trusted: RefCell::default(),
            queue: RefCell::default(),
            ui_ready: Cell::new(false),
            editing: Cell::new(false),
            state_queued: Cell::new(false),
            guard_queued: Cell::new(false),
            vault,
            logins: RefCell::default(),
            logins_error: RefCell::default(),
            secret: Cell::new(None),
            verify_passed: Arc::default(),
            verified_at: Cell::new(None),
            copied: Cell::new(None),
            extensions: RefCell::default(),
            records: RefCell::default(),
            popup: RefCell::default(),
            extensions_started: Cell::new(false),
            downloading: Cell::new(false),
            work: Arc::default(),
            updater: Default::default(),
            downloads: RefCell::default(),
            next_download: Cell::new(1),
            downloads_queued: Cell::new(false),
            finishing: RefCell::default(),
            reviewing: Cell::new(false),
            agents: agent::Agents::new(crate::window::nudge(hwnd, WM_AGENT)),
        });
        app.reload_logins();
        app
    }

    /// Start the filter engine and the web engine; the first tab follows.
    pub fn start(self: &Rc<Self>, first: Option<String>) -> Result<()> {
        let hwnd = self.hwnd.0 as isize;
        self.guard.load(move || {
            // SAFETY: posting is thread-safe and tolerates a closed window.
            unsafe {
                let _ = PostMessageW(Some(HWND(hwnd as _)), WM_STATE, WPARAM(0), LPARAM(0));
            }
        });
        self.start_sleeping();
        self.start_updates();
        self.start_agents();
        let dir = HSTRING::from(self.store.webview_dir().as_os_str());
        let app = self.clone();
        let handler =
            CreateCoreWebView2EnvironmentCompletedHandler::create(Box::new(move |status, env| {
                let result = status.and_then(|()| app.env_ready(env, first));
                if let Err(e) = result {
                    crate::fatal("The Microsoft Edge WebView2 Runtime could not start.", &e);
                    app.quit();
                }
                Ok(())
            }));
        let options = CoreWebView2EnvironmentOptions::default();
        // SAFETY: the options are not shared yet; strings outlive the call; the
        // handler is reference counted.
        unsafe {
            options.set_are_browser_extensions_enabled(true);
            options.set_additional_browser_arguments(NO_LOOKUP.into());
            // Drawn over the page, and only while it is wanted.
            options.set_scroll_bar_style(COREWEBVIEW2_SCROLLBAR_STYLE_FLUENT_OVERLAY);
            let options: ICoreWebView2EnvironmentOptions = options.into();
            CreateCoreWebView2EnvironmentWithOptions(PCWSTR::null(), &dir, &options, &handler)
        }
    }

    fn env_ready(
        self: &Rc<Self>,
        env: Option<ICoreWebView2Environment>,
        first: Option<String>,
    ) -> Result<()> {
        let env = env.ok_or(windows::Win32::Foundation::E_POINTER)?;
        let _ = self.env.set(env.clone());
        let app = self.clone();
        View::create(
            &env,
            self.hwnd,
            Some(UI_PROFILE),
            &self.glass.ui,
            move |view| {
                if let Err(e) = view.and_then(|v| app.ui_created(v)) {
                    crate::fatal("The browser interface could not start.", &e);
                    app.quit();
                }
            },
        )?;
        self.open_first(first.as_deref());
        Ok(())
    }

    // ── The island UI ───────────────────────────────────────────────────

    fn ui_created(self: &Rc<Self>, view: View) -> Result<()> {
        // SAFETY: COM calls on the UI thread; handlers hold weak references.
        unsafe {
            let c2: ICoreWebView2Controller2 = view.ctl.cast()?;
            c2.SetDefaultBackgroundColor(COREWEBVIEW2_COLOR {
                A: 0,
                R: 0,
                G: 0,
                B: 0,
            })?;
            let settings = view.web.Settings()?;
            settings.SetAreDevToolsEnabled(cfg!(debug_assertions))?;
            settings.SetIsStatusBarEnabled(false)?;
            settings.SetIsZoomControlEnabled(false)?;
            settings.SetAreHostObjectsAllowed(false)?;
            if let Ok(s3) = settings.cast::<ICoreWebView2Settings3>() {
                s3.SetAreBrowserAcceleratorKeysEnabled(false)?;
            }

            let env = self.env.get().cloned();
            let on_request = WebResourceRequestedEventHandler::create(Box::new(move |_, args| {
                let (Some(args), Some(env)) = (args, env.as_ref()) else {
                    return Ok(());
                };
                let url = text(|p| args.Request()?.Uri(p));
                let path = url.strip_prefix(UI_ORIGIN).unwrap_or("?");
                let reply = match UI_FILES.iter().find(|f| f.0 == path) {
                    Some((_, mime, body)) => response(
                        env,
                        200,
                        "OK",
                        &format!("Content-Type: {mime}\r\nContent-Security-Policy: default-src 'self'; img-src 'self' data:; style-src 'self' 'unsafe-inline'"),
                        body,
                    )?,
                    None => response(env, 404, "Not Found", "", b"")?,
                };
                args.SetResponse(&reply)
            }));
            view.web.AddWebResourceRequestedFilter(
                &HSTRING::from("*"),
                COREWEBVIEW2_WEB_RESOURCE_CONTEXT_ALL,
            )?;
            view.web.add_WebResourceRequested(&on_request, &mut 0)?;

            // The UI is privileged: it may only ever be our own page.
            let on_nav = NavigationStartingEventHandler::create(Box::new(|_, args| {
                if let Some(args) = args {
                    if text(|p| args.Uri(p)) != UI_ORIGIN {
                        args.SetCancel(true)?;
                    }
                }
                Ok(())
            }));
            view.web.add_NavigationStarting(&on_nav, &mut 0)?;
            let on_window = NewWindowRequestedEventHandler::create(Box::new(|_, args| {
                args.map_or(Ok(()), |a| a.SetHandled(true))
            }));
            view.web.add_NewWindowRequested(&on_window, &mut 0)?;

            let app = Rc::downgrade(self);
            let on_message = WebMessageReceivedEventHandler::create(Box::new(move |_, args| {
                let (Some(app), Some(args)) = (app.upgrade(), args) else {
                    return Ok(());
                };
                if text(|p| args.Source(p)) != UI_ORIGIN {
                    return Ok(());
                }
                match serde_json::from_str(&text(|p| args.WebMessageAsJson(p))) {
                    Ok(msg) => app.ui_message(msg),
                    Err(e) => eprintln!("[ui] bad message: {e}"),
                }
                Ok(())
            }));
            view.web.add_WebMessageReceived(&on_message, &mut 0)?;

            let on_fail = ProcessFailedEventHandler::create(Box::new(|web, args| {
                let mut kind = COREWEBVIEW2_PROCESS_FAILED_KIND::default();
                if let (Some(web), Some(args)) = (web, args) {
                    if args.ProcessFailedKind(&mut kind).is_ok()
                        && kind == COREWEBVIEW2_PROCESS_FAILED_KIND_RENDER_PROCESS_EXITED
                    {
                        web.Reload()?;
                    }
                }
                Ok(())
            }));
            view.web.add_ProcessFailed(&on_fail, &mut 0)?;
        }
        self.add_shortcuts(&view)?;
        let (w, h) = window::client_size(self.hwnd);
        view.layout(w, h, self.scale.get());
        view.navigate(UI_ORIGIN);
        let _ = self.ui.set(view);
        Ok(())
    }

    pub fn to_ui(&self, msg: serde_json::Value) {
        if let (true, Some(ui)) = (self.ui_ready.get(), self.ui.get()) {
            // SAFETY: the string outlives the call.
            unsafe {
                let _ = ui.web.PostWebMessageAsJson(&HSTRING::from(msg.to_string()));
            }
        }
    }

    fn ui_message(self: &Rc<Self>, msg: UiMsg) {
        let tab = self.active_tab();
        let web = tab.as_ref().map(|t| t.view.web.clone());
        // SAFETY: simple COM calls on the UI thread; a failure means there is
        // nothing to go back/forward to, or the tab is closing.
        unsafe {
            match msg {
                UiMsg::Ready => {
                    self.ui_ready.set(true);
                    self.send_extensions();
                    self.send_update();
                    self.changed();
                    self.focus_active();
                }
                UiMsg::Glass { islands, hits, max } => {
                    if let Err(e) = self.glass.set_islands(&islands, self.scale.get()) {
                        eprintln!("[glass] {e}");
                    }
                    self.hits.replace(hits);
                    self.max_button.set(max);
                }
                UiMsg::Navigate { text } => {
                    if let (Some(url), Some(tab)) = (address::resolve(&text, &self.search), tab) {
                        tab.view.navigate(&url);
                        tab.view.focus();
                    }
                }
                UiMsg::New => self.open(START_URL, true, None),
                UiMsg::Close { id } => self.close(id),
                UiMsg::Select { id } => self.activate(id),
                UiMsg::Back => drop(web.map(|w| w.GoBack())),
                UiMsg::Forward => drop(web.map(|w| w.GoForward())),
                UiMsg::Reload => drop(web.map(|w| w.Reload())),
                UiMsg::Stop => drop(web.map(|w| w.Stop())),
                UiMsg::Minimize => window::minimize(self.hwnd),
                UiMsg::Maximize => window::toggle_maximize(self.hwnd),
                UiMsg::CloseWindow => self.quit(),
                UiMsg::Drag => window::begin_drag(self),
                UiMsg::Editing { on } => self.editing.set(on),
                UiMsg::FocusPage => drop(tab.map(|t| t.view.focus())),
                UiMsg::Recents => {
                    let items = json!({ "t": "recents", "items": &*self.recents.borrow() });
                    self.to_ui(items);
                }
                UiMsg::ClearRecents => {
                    self.recents.borrow_mut().clear();
                    self.store.save_recents(&[]);
                }
                UiMsg::Guard { scope, on } => {
                    if scope == "all" {
                        self.guard.enabled.set(on);
                    } else if let Some(tab) = tab {
                        // The site comes from the tab itself, never from the message.
                        self.guard.set_site(&tab.url.borrow(), on);
                    }
                    self.store.save_settings(&Settings {
                        magic_guard_enabled: self.guard.enabled.get(),
                        site_exceptions: self.guard.exceptions.borrow().clone(),
                        search_url: self.search.clone(),
                        ..self.store.settings()
                    });
                    self.changed();
                }
                UiMsg::Logins => self.send_logins(),
                UiMsg::Fill { id } => self.fill(id),
                UiMsg::Copy { id } => self.use_secret(Secret::Copy(id)),
                UiMsg::Reveal { id } => self.use_secret(Secret::Reveal(id)),
                UiMsg::DeleteLogin { id } => self.post(Cmd::DeleteLogin(id)),
                UiMsg::AddLogin {
                    site,
                    username,
                    password,
                } => self.add_login(&site, &username, &password),
                UiMsg::Offer { answer, username } => self.answer_offer(answer, &username),
                UiMsg::ImportLogins => self.post(Cmd::ImportLogins),
                UiMsg::CheckDefault => {
                    self.to_ui(json!({ "t": "default", "on": system::is_default() }));
                }
                UiMsg::BeDefault => self.post(Cmd::BeDefault),
                UiMsg::CheckUpdate => self.check_for_update(true),
                UiMsg::DownloadUpdate => self.download_update(),
                UiMsg::Restart => self.post(Cmd::Restart),
                UiMsg::Downloads => self.send_downloads(),
                UiMsg::AllowAgents { on } => self.allow_agents(on),
                UiMsg::AnswerAgent { id, answer } => self.answer_agent(id, answer),
                UiMsg::PauseAgents { on } => self.pause_agents(on),
                UiMsg::StopAgents => self.stop_agents(),
                UiMsg::ResumeAgents => self.resume_agents(),
                UiMsg::ShowAgentTab => self.show_agent_tab(),
                UiMsg::ShareTab { on } => self.share_tab(on),
                UiMsg::ForgetAgentSite { host } => self.forget_agent_site(&host),
                UiMsg::CopyAgentSetup { program } => self.copy_agent_setup(&program),
                UiMsg::AgentsFolder => self.open_agents_folder(),
                UiMsg::OpenDownload { id } => self.post(Cmd::UseFile(id, FileAction::Open)),
                UiMsg::ShowDownload { id } => self.post(Cmd::UseFile(id, FileAction::Show)),
                UiMsg::CancelDownload { id } => self.cancel_download(id),
                UiMsg::ReviewDownload { id } => self.post(Cmd::ReviewDownload(id)),
                UiMsg::ClearDownloads => self.clear_downloads(),
                UiMsg::DownloadsFolder => self.post(Cmd::DownloadsFolder),
                UiMsg::Extensions => self.send_extensions(),
                UiMsg::OtherBrowsers => self.send_other_browsers(),
                UiMsg::OpenStore => self.open(WEB_STORE, true, None),
                UiMsg::AddFromStore => self.add_from_store(),
                UiMsg::AddFolder => self.post(Cmd::AddFolder),
                UiMsg::AddFromBrowser { browser, id } => {
                    self.post(Cmd::AddFromBrowser(browser, id));
                }
                UiMsg::SetExtension { id, on } => self.set_extension(&id, on),
                UiMsg::RemoveExtension { id } => self.post(Cmd::RemoveExtension(id)),
                UiMsg::ExtensionOptions { id } => self.open_extension_options(&id),
                UiMsg::ClickExtension { id, right, top } => {
                    self.click_extension(&id, (right, top));
                }
            }
        }
    }

    /// Queue one state push to the UI, however many things changed.
    pub fn changed(&self) {
        if !self.state_queued.replace(true) {
            // SAFETY: posting to our own window.
            unsafe {
                let _ = PostMessageW(Some(self.hwnd), WM_STATE, WPARAM(0), LPARAM(0));
            }
        }
    }

    pub fn push_state(&self) {
        self.state_queued.set(false);
        self.guard_queued.set(false);
        let tabs: Vec<_> = self
            .tabs
            .borrow()
            .iter()
            .map(|t| {
                let url = t.url.borrow();
                json!({
                    "id": t.id,
                    "url": if *url == START_URL { "" } else { url.as_str() },
                    "title": *t.title.borrow(),
                    "favicon": *t.favicon.borrow(),
                    "loading": t.loading.get(),
                    "canBack": t.can_back.get(),
                    "canForward": t.can_forward.get(),
                    "agent": t.agent.own,
                })
            })
            .collect();
        let tab = self.active_tab();
        let guard = match &tab {
            Some(t) if *t.url.borrow() != START_URL => {
                self.guard
                    .state(&t.url.borrow(), t.blocked_page.get(), t.blocked_tab.get())
            }
            Some(t) => self.guard.state("", 0, t.blocked_tab.get()),
            None => self.guard.state("", 0, 0),
        };
        let offer = tab.as_ref().and_then(|t| {
            let attempt = t.attempt.borrow();
            let a = attempt.as_ref()?;
            Some(json!({ "site": a.site, "username": a.username, "update": a.offer? }))
        });
        let store = tab
            .as_ref()
            .filter(|t| !t.agent.own)
            .and_then(|t| self.store_offer(&t.url.borrow()));
        let here = tab
            .as_ref()
            .map(|t| self.logins_for(&t.url.borrow()))
            .unwrap_or_default();
        self.to_ui(json!({
            "t": "state",
            "tabs": tabs,
            "active": self.active.get(),
            "guard": guard,
            "logins": { "here": here, "offer": offer },
            "store": store,
            "downloading": self.downloading.get(),
            "agents": self.agent_state(tab.as_ref()),
            "maximized": window::is_maximized(self.hwnd),
            "fullscreen": match self.fullscreen.get() {
                Fullscreen::Off => json!(false),
                Fullscreen::Window => json!("window"),
                Fullscreen::Page => json!("page"),
            },
        }));
        let title = tab
            .map(|t| t.title.borrow().clone())
            .filter(|t| !t.is_empty());
        let title = title.map_or("Pluto".into(), |t| format!("{t} - Pluto"));
        // SAFETY: the string outlives the call.
        unsafe {
            let _ = SetWindowTextW(self.hwnd, &HSTRING::from(title));
        }
    }

    // ── Tabs ────────────────────────────────────────────────────────────

    pub fn active_tab(&self) -> Option<Rc<Tab>> {
        self.tab(self.active.get())
    }

    fn tab(&self, id: u32) -> Option<Rc<Tab>> {
        self.tabs.borrow().iter().find(|t| t.id == id).cloned()
    }

    /// The webviews on screen: the UI and the active tab. Hidden tabs are left
    /// alone, so they can sleep; `show_tab` brings them up to date.
    pub fn each_shown_view(&self, f: impl Fn(&View)) {
        if let Some(ui) = self.ui.get() {
            f(ui);
        }
        if let Some(tab) = self.active_tab() {
            f(&tab.view);
        }
    }

    /// Open a tab. `popup` hands the new webview to the page that asked for it,
    /// which keeps `window.opener` working for sign-in flows.
    fn open(self: &Rc<Self>, url: &str, activate: bool, opener: Option<Opener>) {
        self.open_tab(url, activate, opener, false, |_| {});
    }

    /// The same, for the user or in the agents' profile. `then` gets the tab,
    /// or nothing if there is none.
    fn open_tab(
        self: &Rc<Self>,
        url: &str,
        activate: bool,
        opener: Option<Opener>,
        agent: bool,
        then: impl FnOnce(Option<&Rc<Tab>>) + 'static,
    ) {
        let Some(env) = self.env.get().cloned() else {
            return then(None);
        };
        let result = self.glass.new_page().and_then(|visual| {
            let (app, url, page) = (self.clone(), url.to_owned(), visual.clone());
            let profile = agent.then_some(agent::engine::PROFILE);
            logins::create_page(&env, self.hwnd, profile, &visual, move |view| {
                let tab = view.and_then(|v| app.tab_created(v, page.clone(), &url, agent));
                match &tab {
                    Ok(tab) => {
                        // Until the engine says so itself, a moment from now.
                        tab.loading.set(agent && opener.is_none());
                        match &opener {
                            // SAFETY: the deferral keeps the request alive for as
                            // long as the page that made it is open. Afterwards the
                            // engine crashes on it, so then just load the address.
                            Some(o) if (o.is_open)() => unsafe {
                                let _ = o.args.SetNewWindow(&tab.view.web);
                            },
                            _ => tab.view.navigate(&url),
                        }
                        if !app.extensions_started.replace(true) && !agent {
                            app.start_extensions();
                        }
                        if activate {
                            app.activate(tab.id);
                            // A new blank tab is for typing an address, but the
                            // window itself opens with every island hidden.
                            if url == START_URL && app.tabs.borrow().len() > 1 {
                                app.edit_address();
                            }
                        } else {
                            tab.show(false);
                        }
                        app.changed();
                    }
                    Err(e) => {
                        eprintln!("[tabs] could not open a tab: {e}");
                        let _ = app.glass.remove_page(&page);
                    }
                }
                if let Some(o) = opener.filter(|o| (o.is_open)()) {
                    // SAFETY: the page that asked is still open.
                    unsafe {
                        let _ = o.deferral.Complete();
                    }
                }
                then(tab.as_ref().ok());
            })
        });
        if let Err(e) = result {
            eprintln!("[tabs] could not open a tab: {e}");
        }
    }

    fn tab_created(
        self: &Rc<Self>,
        view: View,
        visual: ContainerVisual,
        url: &str,
        agent: bool,
    ) -> Result<Rc<Tab>> {
        let id = self.next_id.replace(self.next_id.get() + 1);
        let tab = self.make_tab(id, view, visual, url, agent)?;
        // Keep new tabs beside the one that opened them.
        let mut tabs = self.tabs.borrow_mut();
        let at = tabs
            .iter()
            .position(|t| t.id == self.active.get())
            .map_or(tabs.len(), |i| i + 1);
        tabs.insert(at, tab.clone());
        Ok(tab)
    }

    fn make_tab(
        self: &Rc<Self>,
        id: u32,
        view: View,
        visual: ContainerVisual,
        url: &str,
        agent: bool,
    ) -> Result<Rc<Tab>> {
        let tab = Rc::new(Tab {
            id,
            view,
            visual,
            url: RefCell::new(url.to_owned()),
            title: RefCell::default(),
            favicon: RefCell::default(),
            loading: Cell::new(false),
            can_back: Cell::new(false),
            can_forward: Cell::new(false),
            blocked_page: Cell::new(0),
            blocked_tab: Cell::new(0),
            crashed: Cell::new(false),
            attempt: RefCell::default(),
            prompted: Cell::new(false),
            hidden_since: Cell::new(None),
            last_sound: Cell::new(None),
            downloads: RefCell::default(),
            edited: Cell::new(false),
            discarded: Cell::new(false),
            reopening: Cell::new(false),
            agent: agent::TabState::new(agent),
        });
        self.wire(&tab)?;
        if agent {
            self.watch_dialogs(&tab)?;
        }
        self.add_shortcuts(&tab.view)?;
        let (w, h) = window::client_size(self.hwnd);
        tab.view.layout(w, h, self.scale.get());
        Ok(tab)
    }

    fn activate(self: &Rc<Self>, id: u32) {
        let Some(tab) = self.tab(id) else { return };
        if tab.discarded.get() {
            return self.revive(&tab, true);
        }
        self.reviving.set(None);
        if let Some(old) = self.active_tab().filter(|o| o.id != id) {
            let _ = old.visual.SetIsVisible(false);
            old.show(false);
        }
        self.active.set(id);
        let _ = tab.visual.SetIsVisible(true);
        self.show_tab(&tab);
        if self.editing.replace(false) {
            self.to_ui(json!({ "t": "outside" }));
        }
        self.focus_active();
        self.changed();
    }

    /// Give the keyboard to the page, or back to the address being typed.
    pub fn focus_active(&self) {
        match (self.active_tab(), self.ui.get()) {
            (_, Some(ui)) if self.editing.get() => ui.focus(),
            (Some(tab), _) => tab.view.focus(),
            _ => {}
        }
    }

    fn edit_address(&self) {
        if let Some(ui) = self.ui.get() {
            ui.focus();
            self.to_ui(json!({ "t": "edit" }));
        }
    }

    fn close(self: &Rc<Self>, id: u32) {
        let (tab, next) = {
            let mut tabs = self.tabs.borrow_mut();
            let Some(at) = tabs.iter().position(|t| t.id == id) else {
                return;
            };
            let tab = tabs.remove(at);
            let next = tabs.get(at).or(tabs.last()).map(|t| t.id);
            (tab, next)
        };
        let url = tab.url.borrow().clone();
        if url != START_URL && !tab.agent.own {
            let mut closed = self.closed.borrow_mut();
            closed.push(url);
            if closed.len() > 25 {
                closed.remove(0);
            }
        }
        window::forget(&tab.view);
        let _ = self.glass.remove_page(&tab.visual);
        if tab.downloading() {
            self.finish_downloads_of(tab);
        } else {
            // SAFETY: the tab is already out of the list, and closes are never run
            // from inside one of its own event handlers (see Cmd::Close).
            unsafe {
                let _ = tab.view.ctl.Close();
            }
        }
        match next {
            None => self.quit(),
            Some(next) if self.active.get() == id => self.activate(next),
            Some(_) => self.changed(),
        }
    }

    pub fn quit(&self) {
        self.stop_agents();
        self.clear_clipboard();
        self.close_popup(None);
        let mut tabs = std::mem::take(&mut *self.tabs.borrow_mut());
        tabs.append(&mut self.finishing.borrow_mut());
        // SAFETY: closing our own webviews, then our own window.
        unsafe {
            for tab in &tabs {
                let _ = tab.view.ctl.Close();
            }
            if let Some(ui) = self.ui.get() {
                let _ = ui.ctl.Close();
            }
            let _ = DestroyWindow(self.hwnd);
        }
    }

    // ── Page events ─────────────────────────────────────────────────────

    fn wire(self: &Rc<Self>, tab: &Rc<Tab>) -> Result<()> {
        let web = &tab.view.web;
        let ctx = || (Rc::downgrade(self), Rc::downgrade(tab));
        let both = |(a, t): &(Weak<App>, Weak<Tab>)| Some((a.upgrade()?, t.upgrade()?));
        // SAFETY: COM calls on the UI thread. Handlers hold weak references, so
        // a late event on a closed tab does nothing.
        unsafe {
            let settings = web.Settings()?;
            // Only for page-watch.js; `PageMsg` is all a page can say.
            settings.SetIsWebMessageEnabled(true)?;
            // F12, for the user. It is the default; the interface turns it off.
            settings.SetAreDevToolsEnabled(true)?;
            settings.SetAreHostObjectsAllowed(false)?;
            downloads::watch(self, tab)?;
            sleep::watch_sound(tab)?;
            let c = ctx();
            let h = WebMessageReceivedEventHandler::create(Box::new(move |_, args| {
                let (Some((app, tab)), Some(args)) = (both(&c), args) else {
                    return Ok(());
                };
                let source = text(|p| args.Source(p));
                app.page_message(&tab, &source, &text(|p| args.WebMessageAsJson(p)));
                Ok(())
            }));
            web.add_WebMessageReceived(&h, &mut 0)?;
            // Magic Guard sees every request this API reports, workers included.
            let all = HSTRING::from("*");
            match web.cast::<ICoreWebView2_22>() {
                Ok(w22) => w22.AddWebResourceRequestedFilterWithRequestSourceKinds(
                    &all,
                    COREWEBVIEW2_WEB_RESOURCE_CONTEXT_ALL,
                    COREWEBVIEW2_WEB_RESOURCE_REQUEST_SOURCE_KINDS_ALL,
                )?,
                Err(_) => {
                    web.AddWebResourceRequestedFilter(&all, COREWEBVIEW2_WEB_RESOURCE_CONTEXT_ALL)?
                }
            }
            let c = ctx();
            let h = WebResourceRequestedEventHandler::create(Box::new(move |_, args| {
                let (Some((app, tab)), Some(args)) = (both(&c), args) else {
                    return Ok(());
                };
                app.filter(&tab, &args)
            }));
            web.add_WebResourceRequested(&h, &mut 0)?;

            // Frames are cancelled here, where they can be told apart from the
            // top-level document (both arrive above as "document").
            let c = ctx();
            let h = NavigationStartingEventHandler::create(Box::new(move |_, args| {
                let (Some((app, tab)), Some(args)) = (both(&c), args) else {
                    return Ok(());
                };
                let url = text(|p| args.Uri(p));
                let referrer = args
                    .RequestHeaders()
                    .map(|h| header(&h, "Referer"))
                    .unwrap_or_default();
                let blocked = app
                    .guard
                    .blocks(&url, &referrer, &tab.url.borrow(), "subdocument");
                if blocked {
                    args.SetCancel(true)?;
                    app.count_block(&tab);
                }
                Ok(())
            }));
            web.add_FrameNavigationStarting(&h, &mut 0)?;

            let c = ctx();
            let h = NavigationStartingEventHandler::create(Box::new(move |_, args| {
                let (Some((app, tab)), Some(args)) = (both(&c), args) else {
                    return Ok(());
                };
                let url = text(|p| args.Uri(p));
                let host = site_host(&url).unwrap_or_default();
                if is_phishing(&url) && !app.trusted.borrow().contains(&host) {
                    args.SetCancel(true)?;
                    if tab.agent.own {
                        tab.loading.set(false);
                        tab.agent.note(format!(
                            "Pluto did not open {host}: it is a known phishing site."
                        ));
                    } else {
                        app.post(Cmd::Phishing(tab.id, url));
                    }
                    return Ok(());
                }
                tab.loading.set(true);
                tab.blocked_page.set(0);
                tab.prompted.set(false);
                app.changed();
                Ok(())
            }));
            web.add_NavigationStarting(&h, &mut 0)?;

            let c = ctx();
            let h = SourceChangedEventHandler::create(Box::new(move |web, _| {
                let (Some((app, tab)), Some(web)) = (both(&c), web) else {
                    return Ok(());
                };
                let url = text(|p| web.Source(p));
                if site_host(&url) != site_host(&tab.url.borrow()) {
                    tab.favicon.borrow_mut().clear();
                }
                tab.url.replace(url);
                app.changed();
                Ok(())
            }));
            web.add_SourceChanged(&h, &mut 0)?;

            let c = ctx();
            let h = HistoryChangedEventHandler::create(Box::new(move |web, _| {
                let (Some((app, tab)), Some(web)) = (both(&c), web) else {
                    return Ok(());
                };
                tab.can_back.set(flag(|p| web.CanGoBack(p)));
                tab.can_forward.set(flag(|p| web.CanGoForward(p)));
                app.changed();
                Ok(())
            }));
            web.add_HistoryChanged(&h, &mut 0)?;

            let c = ctx();
            let h = DocumentTitleChangedEventHandler::create(Box::new(move |web, _| {
                let (Some((app, tab)), Some(web)) = (both(&c), web) else {
                    return Ok(());
                };
                tab.title.replace(text(|p| web.DocumentTitle(p)));
                app.changed();
                Ok(())
            }));
            web.add_DocumentTitleChanged(&h, &mut 0)?;

            let c = ctx();
            let h = NavigationCompletedEventHandler::create(Box::new(move |_, args| {
                let (Some((app, tab)), Some(args)) = (both(&c), args) else {
                    return Ok(());
                };
                tab.loading.set(false);
                if flag(|p| args.IsSuccess(p)) {
                    tab.crashed.set(false);
                    app.record_visit(&tab);
                } else {
                    tab.agent.load_failed(&args);
                }
                app.changed();
                Ok(())
            }));
            web.add_NavigationCompleted(&h, &mut 0)?;

            let c = ctx();
            let h = ContentLoadingEventHandler::create(Box::new(move |_, _| {
                if let Some((app, tab)) = both(&c) {
                    tab.edited.set(false);
                    app.agent_new_document(&tab);
                }
                Ok(())
            }));
            web.add_ContentLoading(&h, &mut 0)?;

            if let Ok(w15) = web.cast::<ICoreWebView2_15>() {
                let c = ctx();
                let h = FaviconChangedEventHandler::create(Box::new(move |web, _| {
                    let Some(w15) = web.and_then(|w| w.cast::<ICoreWebView2_15>().ok()) else {
                        return Ok(());
                    };
                    let c = c.clone();
                    let done = GetFaviconCompletedHandler::create(Box::new(move |_, stream| {
                        if let (Some((app, tab)), Some(stream)) = (both(&c), stream) {
                            tab.favicon.replace(png_data_uri(&stream));
                            app.changed();
                        }
                        Ok(())
                    }));
                    w15.GetFavicon(COREWEBVIEW2_FAVICON_IMAGE_FORMAT_PNG, &done)
                }));
                w15.add_FaviconChanged(&h, &mut 0)?;
            }

            let c = ctx();
            let h = NewWindowRequestedEventHandler::create(Box::new(move |_, args| {
                let (Some((app, tab)), Some(args)) = (both(&c), args) else {
                    return Ok(());
                };
                args.SetHandled(true)?;
                // Popup blocker: only a click or key press may open a tab.
                if flag(|p| args.IsUserInitiated(p)) {
                    let background = held(VK_CONTROL.0) && !held(VK_SHIFT.0);
                    let (weak, id) = (Rc::downgrade(&app), tab.id);
                    let opener = Opener {
                        deferral: args.GetDeferral()?,
                        is_open: Box::new(move || {
                            weak.upgrade().is_some_and(|app| app.tab(id).is_some())
                        }),
                        args: args.clone(),
                    };
                    // What an agent opens does not take over the screen.
                    let own = tab.agent.own;
                    let front = !background && (!own || tab.id == app.active.get());
                    let opening = agent::Opening::new(tab);
                    app.open_tab(
                        &text(|p| args.Uri(p)),
                        front,
                        Some(opener),
                        own,
                        move |_| drop(opening),
                    );
                }
                Ok(())
            }));
            web.add_NewWindowRequested(&h, &mut 0)?;

            let c = ctx();
            let h = WindowCloseRequestedEventHandler::create(Box::new(move |_, _| {
                if let Some((app, tab)) = both(&c) {
                    app.post(Cmd::Close(tab.id));
                }
                Ok(())
            }));
            web.add_WindowCloseRequested(&h, &mut 0)?;

            let c = ctx();
            let h =
                ContainsFullScreenElementChangedEventHandler::create(Box::new(move |web, _| {
                    let (Some((app, tab)), Some(web)) = (both(&c), web) else {
                        return Ok(());
                    };
                    let on = flag(|p| web.ContainsFullScreenElement(p));
                    if tab.id == app.active.get() {
                        window::set_fullscreen(
                            &app,
                            if on {
                                Fullscreen::Page
                            } else {
                                Fullscreen::Off
                            },
                        );
                    }
                    Ok(())
                }));
            web.add_ContainsFullScreenElementChanged(&h, &mut 0)?;

            let c = ctx();
            let h = ProcessFailedEventHandler::create(Box::new(move |_, args| {
                let (Some((app, tab)), Some(args)) = (both(&c), args) else {
                    return Ok(());
                };
                let mut kind = COREWEBVIEW2_PROCESS_FAILED_KIND::default();
                args.ProcessFailedKind(&mut kind)?;
                if kind == COREWEBVIEW2_PROCESS_FAILED_KIND_RENDER_PROCESS_EXITED {
                    app.post(Cmd::Crashed(tab.id));
                }
                Ok(())
            }));
            web.add_ProcessFailed(&h, &mut 0)?;
        }
        Ok(())
    }

    /// The Magic Guard hook: answer blocked requests before they leave.
    fn filter(&self, tab: &Tab, args: &ICoreWebView2WebResourceRequestedEventArgs) -> Result<()> {
        let Some(env) = self.env.get() else {
            return Ok(());
        };
        // SAFETY: COM calls on the UI thread with valid out-pointers.
        unsafe {
            let request = args.Request()?;
            let url = text(|p| request.Uri(p));
            if url.starts_with(START_URL) {
                let page = response(
                    env,
                    200,
                    "OK",
                    "Content-Type: text/html; charset=utf-8",
                    start::page().as_bytes(),
                )?;
                return args.SetResponse(&page);
            }
            let mut context = COREWEBVIEW2_WEB_RESOURCE_CONTEXT::default();
            args.ResourceContext(&mut context)?;
            let referrer = request
                .Headers()
                .map(|h| header(&h, "Referer"))
                .unwrap_or_default();
            let blocked =
                self.guard
                    .blocks(&url, &referrer, &tab.url.borrow(), request_kind(context));
            if blocked {
                args.SetResponse(&response(env, 403, "Blocked by Magic Guard", "", b"")?)?;
                self.count_block(tab);
            }
        }
        Ok(())
    }

    fn count_block(&self, tab: &Tab) {
        tab.blocked_page
            .set(tab.blocked_page.get().saturating_add(1));
        tab.blocked_tab.set(tab.blocked_tab.get().saturating_add(1));
        // Busy pages block many requests a second: publish at most every 100 ms.
        if !self.guard_queued.replace(true) {
            // SAFETY: a timer on our own window.
            unsafe {
                SetTimer(Some(self.hwnd), TIMER_GUARD, 100, None);
            }
        }
    }

    fn record_visit(&self, tab: &Tab) {
        let url = tab.url.borrow().clone();
        if url == START_URL || !url.starts_with("http") || tab.agent.own {
            return;
        }
        let mut recents = self.recents.borrow_mut();
        remember(&mut recents, &url, &tab.title.borrow());
        self.store.save_recents(&recents);
    }

    // ── Commands ────────────────────────────────────────────────────────

    /// A link from another program. False until there is somewhere to open it.
    pub fn open_from_outside(&self, url: &str) -> bool {
        if self.env.get().is_none() {
            return false;
        }
        let known =
            url::Url::parse(url).is_ok_and(|u| matches!(u.scheme(), "http" | "https" | "file"));
        self.post(Cmd::New(if known { url } else { START_URL }.into()));
        window::bring_forward(self.hwnd);
        true
    }

    /// A modal message; true when the answer is Yes. Only from `run_commands`.
    fn ask(&self, title: &str, text: &str, style: MESSAGEBOX_STYLE) -> bool {
        // SAFETY: strings outlive the modal call.
        unsafe {
            MessageBoxW(
                Some(self.hwnd),
                &HSTRING::from(text),
                &HSTRING::from(title),
                style,
            ) == IDYES
        }
    }

    pub fn post(&self, cmd: Cmd) {
        self.queue.borrow_mut().push_back(cmd);
        // SAFETY: posting to our own window.
        unsafe {
            let _ = PostMessageW(Some(self.hwnd), WM_COMMANDS, WPARAM(0), LPARAM(0));
        }
    }

    pub fn run_commands(self: &Rc<Self>) {
        loop {
            let Some(cmd) = self.queue.borrow_mut().pop_front() else {
                return;
            };
            match cmd {
                Cmd::New(url) => self.open(&url, true, None),
                Cmd::Close(id) => self.close(id),
                Cmd::Reopen => {
                    let url = self.closed.borrow_mut().pop();
                    if let Some(url) = url {
                        self.open(&url, true, None);
                    }
                }
                Cmd::Step(by) => {
                    let ids: Vec<u32> = self.tabs.borrow().iter().map(|t| t.id).collect();
                    if let Some(at) = ids.iter().position(|id| *id == self.active.get()) {
                        self.activate(
                            ids[(at as isize + by).rem_euclid(ids.len() as isize) as usize],
                        );
                    }
                }
                Cmd::Jump(n) => {
                    let id = {
                        let tabs = self.tabs.borrow();
                        (if n == 9 { tabs.last() } else { tabs.get(n - 1) }).map(|t| t.id)
                    };
                    if let Some(id) = id {
                        self.activate(id);
                    }
                }
                Cmd::Discard(id) => self.discard(id),
                Cmd::Edit => self.edit_address(),
                Cmd::Fullscreen => window::set_fullscreen(
                    self,
                    if self.fullscreen.get() == Fullscreen::Off {
                        Fullscreen::Window
                    } else {
                        Fullscreen::Off
                    },
                ),
                Cmd::Phishing(id, url) => {
                    let host = site_host(&url).unwrap_or_default();
                    let text = format!(
                        "{host} is on the list of known phishing sites.\n\nVisit it anyway?"
                    );
                    // SAFETY: strings outlive the modal call.
                    let answer = unsafe {
                        MessageBoxW(
                            Some(self.hwnd),
                            &HSTRING::from(text),
                            &HSTRING::from("This site may be malicious"),
                            MB_YESNO | MB_ICONWARNING | MB_DEFBUTTON2,
                        )
                    };
                    if let (true, Some(tab)) = (answer == IDYES, self.tab(id)) {
                        self.trusted.borrow_mut().insert(host);
                        tab.view.navigate(&url);
                    }
                }
                Cmd::ImportLogins => self.import_logins(),
                Cmd::DeleteLogin(id) => self.delete_login(id),
                Cmd::BeDefault => {
                    if let Err(e) = system::ask_to_be_default(self.hwnd) {
                        let text = format!(
                            "Pluto could not be offered as a default browser.\n\n{}",
                            e.message()
                        );
                        self.ask("Default browser", &text, MB_ICONWARNING);
                    }
                }
                Cmd::Restart => self.restart_to_update(),
                Cmd::UseFile(id, action) => self.use_file(id, action),
                Cmd::ReviewDownload(id) => self.review_download(id),
                Cmd::DownloadsFolder => self.open_downloads_folder(),
                Cmd::AddFolder => self.add_folder(),
                Cmd::AddFromBrowser(browser, id) => self.add_from_browser(&browser, &id),
                Cmd::ExtensionReady(id, update) => self.extension_ready(&id, update),
                Cmd::ExtensionCopied(id) => self.settle_staged(&id, true),
                Cmd::RemoveExtension(id) => self.remove_extension(&id),
                Cmd::ClosePopup(window) => self.close_popup(Some(window)),
                Cmd::Say(text) => drop(self.ask("Pluto", &text, MB_ICONWARNING)),
                Cmd::Crashed(id) => {
                    // Reload once; a page that crashes again stays down.
                    if let Some(tab) = self.tab(id) {
                        tab.loading.set(false);
                        if !tab.crashed.replace(true) {
                            // SAFETY: COM call on the UI thread.
                            unsafe {
                                let _ = tab.view.web.Reload();
                            }
                        }
                        self.changed();
                    }
                }
            }
        }
    }

    fn add_shortcuts(self: &Rc<Self>, view: &View) -> Result<()> {
        let app = Rc::downgrade(self);
        let handler = AcceleratorKeyPressedEventHandler::create(Box::new(move |_, args| {
            let (Some(app), Some(args)) = (app.upgrade(), args) else {
                return Ok(());
            };
            let (mut kind, mut key) = (COREWEBVIEW2_KEY_EVENT_KIND::default(), 0u32);
            // SAFETY: valid out-pointers; keyboard state is this thread's.
            unsafe {
                args.KeyEventKind(&mut kind)?;
                args.VirtualKey(&mut key)?;
                if kind != COREWEBVIEW2_KEY_EVENT_KIND_KEY_DOWN
                    && kind != COREWEBVIEW2_KEY_EVENT_KIND_SYSTEM_KEY_DOWN
                {
                    return Ok(());
                }
                let mods = (held(VK_CONTROL.0), held(VK_SHIFT.0), held(VK_MENU.0));
                if let Some(cmd) = shortcut(key, mods, app.active.get()) {
                    args.SetHandled(true)?;
                    app.post(cmd);
                }
            }
            Ok(())
        }));
        // SAFETY: COM call on the UI thread.
        unsafe { view.ctl.add_AcceleratorKeyPressed(&handler, &mut 0) }
    }
}

fn shortcut(key: u32, (ctrl, shift, alt): (bool, bool, bool), active: u32) -> Option<Cmd> {
    const F4: u32 = 0x73;
    const F6: u32 = 0x75;
    const F11: u32 = 0x7a;
    const TAB: u32 = 0x09;
    let letter = char::from_u32(key).unwrap_or('\0');
    Some(match (ctrl, shift, alt) {
        (true, false, false) => match letter {
            'T' | 'N' => Cmd::New(START_URL.into()),
            'W' => Cmd::Close(active),
            'L' => Cmd::Edit,
            '1'..='9' => Cmd::Jump((key - '0' as u32) as usize),
            _ if key == F4 => Cmd::Close(active),
            _ if key == TAB => Cmd::Step(1),
            _ => return None,
        },
        (true, true, false) if letter == 'T' => Cmd::Reopen,
        (true, true, false) if key == TAB => Cmd::Step(-1),
        (false, false, true) if letter == 'D' => Cmd::Edit,
        (false, false, false) if key == F6 => Cmd::Edit,
        (false, false, false) if key == F11 => Cmd::Fullscreen,
        _ => return None,
    })
}

fn held(key: u16) -> bool {
    // SAFETY: no preconditions.
    unsafe { GetKeyState(key as i32) < 0 }
}

fn header(headers: &ICoreWebView2HttpRequestHeaders, name: &str) -> String {
    // SAFETY: the name outlives the call.
    text(|p| unsafe { headers.GetHeader(&HSTRING::from(name), p) })
}

/// WebView2 resource context → adblock request type, as in magic-guard.ts.
fn request_kind(context: COREWEBVIEW2_WEB_RESOURCE_CONTEXT) -> &'static str {
    match context {
        COREWEBVIEW2_WEB_RESOURCE_CONTEXT_DOCUMENT => "document",
        COREWEBVIEW2_WEB_RESOURCE_CONTEXT_STYLESHEET => "stylesheet",
        COREWEBVIEW2_WEB_RESOURCE_CONTEXT_SCRIPT => "script",
        COREWEBVIEW2_WEB_RESOURCE_CONTEXT_IMAGE => "image",
        COREWEBVIEW2_WEB_RESOURCE_CONTEXT_FONT => "font",
        COREWEBVIEW2_WEB_RESOURCE_CONTEXT_MEDIA => "media",
        COREWEBVIEW2_WEB_RESOURCE_CONTEXT_PING => "ping",
        COREWEBVIEW2_WEB_RESOURCE_CONTEXT_CSP_VIOLATION_REPORT => "csp_report",
        COREWEBVIEW2_WEB_RESOURCE_CONTEXT_WEBSOCKET => "websocket",
        COREWEBVIEW2_WEB_RESOURCE_CONTEXT_XML_HTTP_REQUEST
        | COREWEBVIEW2_WEB_RESOURCE_CONTEXT_FETCH
        | COREWEBVIEW2_WEB_RESOURCE_CONTEXT_EVENT_SOURCE => "xmlhttprequest",
        _ => "other",
    }
}

/// Site icons go to the UI as data, so drawing a tab never touches the network.
fn png_data_uri(stream: &IStream) -> String {
    const MAX: usize = 256 * 1024;
    let mut bytes = Vec::new();
    let mut chunk = [0u8; 8192];
    // SAFETY: reads at most `chunk.len()` bytes into `chunk`.
    unsafe {
        let _ = stream.Seek(0, STREAM_SEEK_SET, None);
        loop {
            let mut got = 0u32;
            let hr = stream.Read(
                chunk.as_mut_ptr().cast(),
                chunk.len() as u32,
                Some(&mut got),
            );
            if hr.is_err() || got == 0 {
                break;
            }
            bytes.extend_from_slice(&chunk[..got as usize]);
            if bytes.len() > MAX {
                return String::new();
            }
        }
    }
    if bytes.is_empty() {
        String::new()
    } else {
        format!("data:image/png;base64,{}", base64(&bytes))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shortcuts_leave_page_keys_alone() {
        assert!(matches!(
            shortcut('T' as u32, (true, false, false), 1),
            Some(Cmd::New(_))
        ));
        assert!(matches!(
            shortcut('T' as u32, (true, true, false), 1),
            Some(Cmd::Reopen)
        ));
        assert!(matches!(
            shortcut('W' as u32, (true, false, false), 7),
            Some(Cmd::Close(7))
        ));
        assert!(shortcut('T' as u32, (false, false, false), 1).is_none());
        assert!(shortcut('C' as u32, (true, false, false), 1).is_none());
    }

    #[test]
    fn ui_messages_parse() {
        let ok = |s| serde_json::from_str::<UiMsg>(s).is_ok();
        assert!(ok(r#"{"t":"close-window"}"#));
        assert!(ok(r#"{"t":"guard","scope":"site","on":false}"#));
        assert!(ok(
            r#"{"t":"glass","islands":[{"id":"a","x":0,"y":1,"w":2,"h":3,"r":4,"o":1}],"hits":[[0,0,1,1]],"max":null}"#
        ));
        assert!(!ok(r#"{"t":"run"}"#));
        assert!(ok(r#"{"t":"offer","answer":"save","username":"a"}"#));
        assert!(ok(r#"{"t":"check-default"}"#));
    }
}
