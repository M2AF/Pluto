//! Browser state: tabs, the islands' behaviour, and WebKit's events.
//!
//! Everything runs on GTK's main thread. Signal handlers hold weak references,
//! and no `RefCell` borrow is held across a GTK or WebKit call that can emit.

#[path = "../../../src/app/agent.rs"]
mod agent;
#[path = "agent_ui.rs"]
mod agent_ui;
#[path = "downloads.rs"]
mod downloads;
#[path = "logins.rs"]
mod logins;
#[path = "sleep.rs"]
mod sleep;
#[path = "updates.rs"]
mod updates;

use std::cell::{Cell, OnceCell, RefCell};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::rc::{Rc, Weak};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use gtk::prelude::*;
use gtk::{gdk, gio, glib};
use webkit::prelude::*;

use crate::address;
use crate::chrome::{button, label, name_for_readers, row_box, Chrome, STRIP};
use crate::guard::{is_phishing, site_host};
use crate::icon::{self, Icon};
use crate::pages::Pages;
use crate::stage::{Layer, Stage};
use crate::store::{remember, Recent, Settings, Store};
use crate::vault::{LoginInfo, Vault};

const APP_ID: &str = "dev.pluto.Browser";
const START_SCHEME: &str = "pluto";
const START_URL: &str = "pluto:start";
const PLUGIN: &str = "libpluto_guard.so";
const INSTALLED_PLUGIN_DIR: &str = "/usr/lib/pluto";

const HIDE_AFTER: u64 = 550;
const PANEL_OPENS_AFTER: u64 = 110;
const PANEL_CLOSES_AFTER: u64 = 260;

/// Loading until the plugin reports in from the tab's page process.
#[derive(Clone, Copy, PartialEq)]
enum GuardStatus {
    Loading,
    Ready,
    Degraded,
}

struct Tab {
    id: u32,
    view: webkit::WebView,
    agent: agent::TabState,
    /// The address of the page that is there, not of one still being asked for.
    url: RefCell<String>,
    title: RefCell<String>,
    loading: Cell<bool>,
    can_back: Cell<bool>,
    can_forward: Cell<bool>,
    hidden_since: Cell<Option<Instant>>,
    last_sound: Cell<Option<Instant>>,
    /// Something was typed into the page.
    edited: Cell<bool>,
    /// Its page was closed to save memory, and loads again when shown.
    discarded: Cell<bool>,
    /// Shares its process with the tab that opened it, or one it opened.
    related: Cell<bool>,
    /// The saved logins were already offered on this page.
    prompted: Cell<bool>,
    attempt: RefCell<Option<logins::Attempt>>,
    guard: Cell<GuardStatus>,
    /// Addresses blocked on this page. WebKit may ask about one twice.
    blocked: RefCell<HashSet<String>>,
    blocked_tab: Cell<u32>,
    crashed: Cell<bool>,
}

impl Tab {
    fn url(&self) -> String {
        // The view forgets it along with the page.
        if self.discarded.get() {
            return self.url.borrow().clone();
        }
        self.view.uri().map(Into::into).unwrap_or_default()
    }

    /// The address as people see it: blank on the start page.
    fn shown_url(&self) -> String {
        Some(self.url())
            .filter(|u| u != START_URL)
            .unwrap_or_default()
    }

    fn title(&self) -> String {
        self.title.borrow().clone()
    }

    /// Take over what the view says about itself. While another page is being
    /// asked for, the view already gives that one's address.
    fn refresh(&self, arrived: bool) {
        // It keeps its name in the list.
        if self.discarded.get() {
            return;
        }
        let view = &self.view;
        self.title
            .replace(view.title().map(Into::into).unwrap_or_default());
        self.can_back.set(view.can_go_back());
        self.can_forward.set(view.can_go_forward());
        if arrived || !view.is_loading() {
            self.url.replace(self.url());
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Panel {
    Tabs,
    Guard,
    Keys,
    Down,
    Agent,
    Suggest,
}

/// What the pointer is over, as far as dropdowns care.
#[derive(Clone, Copy, PartialEq)]
enum Hover {
    Nothing,
    Opener(Panel),
    Inside,
}

#[derive(Clone)]
enum Choice {
    Tab(u32),
    Url(String),
}

struct App {
    window: gtk::ApplicationWindow,
    stage: Stage,
    pages: Pages,
    ui: Chrome,
    nub: Rc<Layer>,
    bar: Rc<Layer>,
    tabs_layer: Rc<Layer>,
    suggest_layer: Rc<Layer>,
    guard_layer: Rc<Layer>,
    find_layer: Rc<Layer>,
    toast_layer: Rc<Layer>,
    keys: logins::Ui,
    down: downloads::Ui,
    agent_ui: agent_ui::Ui,
    update_ui: updates::Ui,

    /// This, for what only has `&self`.
    me: OnceCell<Weak<App>>,
    agents: agent::Agents,
    /// Agents' tabs have cookies and logins of their own.
    agents_session: OnceCell<webkit::NetworkSession>,
    agent_timer: RefCell<Option<glib::SourceId>>,
    vault: Vault,
    logins: RefCell<Vec<LoginInfo>>,
    logins_error: RefCell<Option<String>>,
    verified_at: Cell<Option<Instant>>,
    downloads: RefCell<Vec<Rc<downloads::Item>>>,
    updater: updates::Updater,

    context: webkit::WebContext,
    session: webkit::NetworkSession,
    web_settings: webkit::Settings,
    store: Store,
    settings: RefCell<Settings>,
    recents: RefCell<Vec<Recent>>,
    tabs: RefCell<Vec<Rc<Tab>>>,
    active: Cell<u32>,
    next_id: Cell<u32>,
    closed: RefCell<Vec<String>>,
    trusted: RefCell<HashSet<String>>,

    inside: Cell<bool>,
    editing: Cell<bool>,
    page_fullscreen: Cell<bool>,
    panel: Cell<Option<Panel>>,
    hover: Cell<Hover>,
    /// Bumped to cancel a pending timer.
    hide_turn: Cell<u32>,
    hover_turn: Cell<u32>,
    toast_turn: Cell<u32>,
    choices: RefCell<Vec<Choice>>,
    choice: Cell<Option<usize>>,
    drawn_tabs: RefCell<String>,
    drawing: Cell<bool>,
    queued: Cell<bool>,
}

// ── Starting ────────────────────────────────────────────────────────────

pub fn run() -> glib::ExitCode {
    let mut flags = gio::ApplicationFlags::HANDLES_COMMAND_LINE;
    if std::env::var_os("PLUTO_DATA").is_some() {
        // A separate profile must not be answered by the running Pluto.
        flags |= gio::ApplicationFlags::NON_UNIQUE;
    }
    // Before an update can put another program in this one's place.
    updates::remember_self();
    let application = gtk::Application::new(Some(APP_ID), flags);
    let running: Rc<RefCell<Option<Rc<App>>>> = Rc::default();
    application.connect_command_line(move |application, line| {
        let args: Vec<String> = line
            .arguments()
            .iter()
            .skip(1)
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        let show_bar = args.iter().any(|a| a == "--show-bar");
        let urls: Vec<&String> = args
            .iter()
            .filter(|a| {
                let a = a.to_ascii_lowercase();
                a.starts_with("https://") || a.starts_with("http://")
            })
            .collect();
        let existing = running.borrow().clone();
        match existing {
            Some(app) => {
                urls.iter().for_each(|u| drop(app.open(u, true)));
                app.window.present();
            }
            None => match App::new(application) {
                Ok(app) => {
                    if show_bar {
                        app.settings.borrow_mut().always_show_bar = true;
                    }
                    running.replace(Some(app.clone()));
                    let running = running.clone();
                    app.window
                        .connect_destroy(move |_| drop(running.borrow_mut().take()));
                    app.start(&urls);
                }
                Err(e) => {
                    eprintln!("Pluto could not start: {e}");
                    return glib::ExitCode::FAILURE;
                }
            },
        }
        glib::ExitCode::SUCCESS
    });
    let code = application.run();
    updates::restart_if_asked();
    code
}

pub fn data_dirs() -> (PathBuf, PathBuf) {
    match std::env::var_os("PLUTO_DATA").map(PathBuf::from) {
        Some(dir) => (dir.clone(), dir.join("cache")),
        None => (
            glib::user_data_dir().join("pluto"),
            glib::user_cache_dir().join("pluto"),
        ),
    }
}

/// Beside the executable when run from the build folder, else where the
/// package puts it.
fn plugin_dir() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|exe| Some(exe.parent()?.to_owned()))
        .filter(|dir| dir.join(PLUGIN).is_file())
        .unwrap_or_else(|| INSTALLED_PLUGIN_DIR.into())
}

fn web_context(settings: &Settings) -> webkit::WebContext {
    let context = webkit::WebContext::new();
    let dir = plugin_dir();
    if dir.is_dir() {
        // Page processes are sandboxed and see only what they are given.
        context.add_path_to_sandbox(&dir, true);
    }
    context.set_web_process_extensions_directory(&dir.to_string_lossy());
    context.set_web_process_extensions_initialization_user_data(&guard_settings(settings));
    context.register_uri_scheme(START_SCHEME, |request| {
        let page = glib::Bytes::from_owned(crate::start::page().into_bytes());
        let stream = gio::MemoryInputStream::from_bytes(&page);
        request.finish(&stream, page.len() as i64, Some("text/html; charset=utf-8"));
    });
    context
}

fn network_session(data: &Path, cache: &Path) -> webkit::NetworkSession {
    let session = webkit::NetworkSession::new(
        Some(&data.join("web").to_string_lossy()),
        Some(&cache.to_string_lossy()),
    );
    if let Some(cookies) = session.cookie_manager() {
        cookies.set_persistent_storage(
            &data.join("cookies.sqlite").to_string_lossy(),
            webkit::CookiePersistentStorage::Sqlite,
        );
    }
    if let Some(manager) = session.website_data_manager() {
        manager.set_favicons_enabled(true);
    }
    session
}

/// Without the page cache, going back loads a page anew. With it, the page comes
/// back as it was left, with the password that was filled in.
fn web_settings(page_cache: bool) -> webkit::Settings {
    let settings = webkit::Settings::new();
    settings.set_enable_developer_extras(true);
    settings.set_enable_smooth_scrolling(true);
    settings.set_enable_page_cache(page_cache);
    settings
}

fn guard_settings(settings: &Settings) -> glib::Variant {
    let sites: Vec<&str> = settings
        .site_exceptions
        .iter()
        .map(String::as_str)
        .collect();
    (settings.magic_guard_enabled, sites).to_variant()
}

thread_local! {
    static RUNNING: RefCell<Weak<App>> = const { RefCell::new(Weak::new()) };
}

/// Has `run` called on the running app soon, from the main loop. For any thread.
fn nudge(run: fn(&Rc<App>)) -> impl Fn() + Send + Sync + 'static {
    let asked = Arc::new(AtomicBool::new(false));
    move || {
        if asked.swap(true, Ordering::SeqCst) {
            return;
        }
        let asked = asked.clone();
        glib::idle_add_full(glib::Priority::DEFAULT, move || {
            // First, so that what comes in from now on is not missed.
            asked.store(false, Ordering::SeqCst);
            if let Some(app) = RUNNING.with(|r| r.borrow().upgrade()) {
                run(&app);
            }
            glib::ControlFlow::Break
        });
    }
}

fn after(ms: u64, app: &Rc<App>, run: impl FnOnce(&Rc<App>) + 'static) {
    let app = Rc::downgrade(app);
    glib::timeout_add_local_once(Duration::from_millis(ms), move || {
        if let Some(app) = app.upgrade() {
            run(&app);
        }
    });
}

impl App {
    fn new(application: &gtk::Application) -> std::io::Result<Rc<Self>> {
        let (data, cache) = data_dirs();
        let store = Store::new(data.clone())?;
        std::fs::create_dir_all(&cache)?;
        let settings = store.settings();
        let context = web_context(&settings);
        let session = network_session(&data, &cache);
        let web_settings = web_settings(true);

        let css = gtk::CssProvider::new();
        css.load_from_string(include_str!("style.css"));
        if let Some(display) = gdk::Display::default() {
            gtk::style_context_add_provider_for_display(
                &display,
                &css,
                gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
            );
        }

        let pages = Pages::new();
        let stage = Stage::new(&pages);
        let ui = Chrome::new();
        let one = |w: &gtk::Box, r| vec![(w.clone().upcast::<gtk::Widget>(), r)];
        let nub = stage.add_layer(&ui.nub, one(&ui.nub, 3.0), 0.2);
        let tabs_layer = stage.add_layer(&ui.tabs_panel, one(&ui.tabs_panel, 16.0), 0.2);
        let guard_layer = stage.add_layer(&ui.guard_panel, one(&ui.guard_panel, 16.0), 0.2);
        let find_layer = stage.add_layer(&ui.find_panel, one(&ui.find_panel, 16.0), 0.2);
        let suggest_layer = stage.add_layer(&ui.suggest_panel, one(&ui.suggest_panel, 16.0), 0.2);
        let keys = logins::Ui::new(&stage);
        let down = downloads::Ui::new(&stage);
        let update_ui = updates::Ui::new(&stage, &ui.tabs_panel);
        let agent_ui = agent_ui::Ui::new(&stage, &ui.tabs_panel);
        let islands = ui.islands.iter().map(|i| (i.clone(), 13.0)).collect();
        let bar = stage.add_layer(&ui.bar, islands, 0.25);
        let toast_layer = stage.add_layer(&ui.toast, one(&ui.toast, 14.0), 0.2);

        let window = gtk::ApplicationWindow::builder()
            .application(application)
            .title("Pluto")
            .icon_name("pluto")
            .default_width(1280)
            .default_height(800)
            .child(&stage)
            .css_classes(["pluto"])
            .build();
        // An empty title bar: GTK then draws no bar of its own but still gives
        // the window a shadow and edges that can be dragged to resize it.
        let no_title = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        no_title.set_visible(false);
        window.set_titlebar(Some(&no_title));
        window.set_overflow(gtk::Overflow::Hidden);

        let recents = store.recents();
        let app = Rc::new(Self {
            window,
            stage,
            pages,
            ui,
            nub,
            bar,
            tabs_layer,
            suggest_layer,
            guard_layer,
            find_layer,
            toast_layer,
            keys,
            down,
            agent_ui,
            update_ui,
            me: OnceCell::new(),
            agents: agent::Agents::new(nudge(|app| app.agent_events())),
            agents_session: OnceCell::new(),
            agent_timer: RefCell::default(),
            vault: Vault::new(data.clone()),
            logins: RefCell::default(),
            logins_error: RefCell::default(),
            verified_at: Cell::new(None),
            downloads: RefCell::default(),
            updater: updates::Updater::default(),
            context,
            session,
            web_settings,
            store,
            settings: RefCell::new(settings),
            recents: RefCell::new(recents),
            tabs: RefCell::default(),
            active: Cell::new(0),
            next_id: Cell::new(1),
            closed: RefCell::default(),
            trusted: RefCell::default(),
            inside: Cell::new(false),
            editing: Cell::new(false),
            page_fullscreen: Cell::new(false),
            panel: Cell::new(None),
            hover: Cell::new(Hover::Nothing),
            hide_turn: Cell::new(0),
            hover_turn: Cell::new(0),
            toast_turn: Cell::new(0),
            choices: RefCell::default(),
            choice: Cell::new(None),
            drawn_tabs: RefCell::default(),
            drawing: Cell::new(false),
            queued: Cell::new(false),
        });
        app.wire_buttons();
        app.wire_address();
        app.wire_find();
        app.wire_pointer();
        app.wire_keys();
        app.wire_window();
        app.watch_downloads(&app.session);
        app.wire_logins();
        app.wire_downloads_panel();
        app.wire_agents();
        app.wire_updates();
        let me = Rc::downgrade(&app);
        RUNNING.with(|r| r.replace(me.clone()));
        let _ = app.me.set(me);
        Ok(app)
    }

    fn weak(&self) -> Weak<App> {
        self.me.get().cloned().unwrap_or_default()
    }

    /// The session agents browse in: nothing the user is signed in to.
    fn agents_session(self: &Rc<Self>) -> &webkit::NetworkSession {
        self.agents_session.get_or_init(|| {
            let (data, cache) = data_dirs();
            let session = network_session(&data.join("agents"), &cache.join("agents"));
            session.set_persistent_credential_storage_enabled(false);
            self.watch_downloads(&session);
            session
        })
    }

    /// Tell the user something that went wrong.
    fn say(&self, title: &str, text: &str) {
        gtk::AlertDialog::builder()
            .modal(true)
            .message(title)
            .detail(text.trim())
            .buttons(["OK"])
            .build()
            .show(Some(&self.window));
    }

    /// Ask before `then`. The safe answer is the one that is ready to be given.
    fn ask(
        self: &Rc<Self>,
        title: &str,
        text: &str,
        yes: &str,
        then: impl FnOnce(&Rc<App>) + 'static,
    ) {
        let app = Rc::downgrade(self);
        gtk::AlertDialog::builder()
            .modal(true)
            .message(title)
            .detail(text)
            .buttons(["Cancel", yes])
            .cancel_button(0)
            .default_button(0)
            .build()
            .choose(Some(&self.window), gio::Cancellable::NONE, move |answer| {
                if let (Ok(1), Some(app)) = (answer, app.upgrade()) {
                    then(&app);
                }
            });
    }

    fn open_path(&self, path: &Path) {
        let shown = path.display().to_string();
        let app = self.weak();
        gtk::FileLauncher::new(Some(&gio::File::for_path(path))).launch(
            Some(&self.window),
            gio::Cancellable::NONE,
            move |result| {
                let dismissed = |e: &glib::Error| e.matches(gtk::DialogError::Dismissed);
                if let (Some(app), Err(e)) = (app.upgrade(), result) {
                    if !dismissed(&e) {
                        app.say(
                            "It could not be opened",
                            &format!("{shown}\n\n{}", e.message()),
                        );
                    }
                }
            },
        );
    }

    fn start(self: &Rc<Self>, urls: &[&String]) {
        self.open_first(urls);
        self.stage.set_open(&self.nub, true);
        self.apply_bar();
        // On a screen no larger than the window, part of it would end up out of reach.
        let small = gdk::Display::default()
            .and_then(|d| d.monitors().item(0).and_downcast::<gdk::Monitor>())
            .is_some_and(|m| {
                let (screen, (width, height)) = (m.geometry(), self.window.default_size());
                screen.width() <= width || screen.height() <= height
            });
        if small {
            self.window.maximize();
        }
        self.window.present();
        self.start_agents();
        self.start_sleeping();
        self.start_updates();
        // Once the window is up: the keyring may take a moment to answer.
        after(300, self, |app| app.reload_logins());
    }

    fn on(self: &Rc<Self>, button: &gtk::Button, run: impl Fn(&Rc<App>) + 'static) {
        let app = Rc::downgrade(self);
        button.connect_clicked(move |_| {
            if let Some(app) = app.upgrade() {
                run(&app);
            }
        });
    }

    fn wire_buttons(self: &Rc<Self>) {
        let ui = &self.ui;
        self.on(&ui.new_tab, |a| a.new_tab());
        self.on(&ui.back, |a| a.on_view(|v| v.go_back()));
        self.on(&ui.forward, |a| a.on_view(|v| v.go_forward()));
        self.on(&ui.reload, |a| {
            a.on_view(|v| {
                if v.is_loading() {
                    v.stop_loading()
                } else {
                    v.reload()
                }
            })
        });
        self.on(&ui.minimize, |a| a.window.minimize());
        self.on(&ui.maximize, |a| a.toggle_maximize());
        self.on(&ui.close, |a| a.window.close());
        self.on(&ui.tabs, |a| a.click_panel(Panel::Tabs));
        self.on(&ui.guard, |a| a.click_panel(Panel::Guard));
        self.on(&ui.keys, |a| a.click_panel(Panel::Keys));
        self.on(&ui.down, |a| a.click_panel(Panel::Down));
        self.on(&ui.agent, |a| a.click_panel(Panel::Agent));
        self.on(&ui.guard_reload, |a| {
            a.ui.guard_reload.set_visible(false);
            a.on_view(|v| v.reload());
        });
        self.on(&ui.clear_recents, |a| {
            a.recents.borrow_mut().clear();
            a.store.save_recents(&[]);
            a.suggest();
        });
        self.on_switch(&ui.guard_site, |a, on| {
            let host = a.active_tab().and_then(|t| site_host(&t.url()));
            if let Some(host) = host {
                let mut s = a.settings.borrow_mut();
                if on {
                    s.site_exceptions.remove(&host);
                } else {
                    s.site_exceptions.insert(host);
                }
            }
            a.guard_changed();
        });
        self.on_switch(&ui.guard_all, |a, on| {
            a.settings.borrow_mut().magic_guard_enabled = on;
            a.guard_changed();
        });
        self.on_switch(&ui.show_bar, |a, on| {
            a.settings.borrow_mut().always_show_bar = on;
            a.store.save_settings(&a.settings.borrow());
            a.apply_bar();
        });
    }

    fn on_switch(self: &Rc<Self>, switch: &gtk::Switch, run: impl Fn(&Rc<App>, bool) + 'static) {
        let app = Rc::downgrade(self);
        switch.connect_active_notify(move |switch| {
            // Only a person's change counts, not `draw` updating the switch.
            if let Some(app) = app.upgrade().filter(|a| !a.drawing.get()) {
                run(&app, switch.is_active());
            }
        });
    }

    fn guard_changed(&self) {
        let settings = self.settings.borrow();
        self.store.save_settings(&settings);
        let packed = guard_settings(&settings);
        drop(settings);
        // For page processes yet to start, then for those running now.
        self.context
            .set_web_process_extensions_initialization_user_data(&packed);
        self.context
            .send_message_to_all_extensions(&webkit::UserMessage::new("guard", Some(&packed)));
        let has_site = self.active_tab().is_some_and(|t| !t.shown_url().is_empty());
        self.ui.guard_reload.set_visible(has_site);
        self.changed();
    }

    // ── Showing and hiding ──────────────────────────────────────────────

    fn docked(&self) -> bool {
        self.settings.borrow().always_show_bar
    }

    /// Follow the "always show the bar" switch: docked, the page starts below
    /// the islands instead of under them.
    fn apply_bar(self: &Rc<Self>) {
        let docked = self.docked() && !self.page_fullscreen.get();
        self.pages.set_margin_top(if docked { STRIP } else { 0 });
        self.drawing.set(true);
        self.ui.show_bar.set_active(self.docked());
        self.drawing.set(false);
        if docked {
            self.reveal();
        } else {
            self.hide_soon(HIDE_AFTER);
        }
    }

    fn pinned(&self) -> bool {
        self.docked() || self.inside.get() || self.editing.get() || self.panel.get().is_some()
    }

    fn reveal(&self) {
        self.hide_turn.set(self.hide_turn.get() + 1);
        if !self.page_fullscreen.get() {
            self.stage.set_open(&self.bar, true);
            self.stage.set_open(&self.nub, false);
        }
        self.draw_cards();
    }

    fn hide_soon(self: &Rc<Self>, delay: u64) {
        let turn = self.hide_turn.get() + 1;
        self.hide_turn.set(turn);
        after(delay, self, move |app| {
            if app.hide_turn.get() == turn && !app.pinned() {
                app.hide_now();
            }
        });
    }

    fn hide_now(&self) {
        self.stage.set_open(&self.bar, false);
        self.stage.set_open(&self.nub, !self.page_fullscreen.get());
        self.draw_cards();
    }

    fn click_panel(self: &Rc<Self>, panel: Panel) {
        self.hover_turn.set(self.hover_turn.get() + 1);
        self.stop_editing();
        self.set_panel(Some(panel));
    }

    fn set_panel(self: &Rc<Self>, panel: Option<Panel>) {
        let old = self.panel.replace(panel);
        if old == panel {
            return;
        }
        if old == Some(Panel::Keys) {
            self.leave_keys();
        }
        if panel.is_some() {
            self.reveal();
        }
        for (name, layer) in [
            (Panel::Tabs, &self.tabs_layer),
            (Panel::Guard, &self.guard_layer),
            (Panel::Keys, &self.keys.layer),
            (Panel::Down, &self.down.layer),
            (Panel::Agent, &self.agent_ui.layer),
            (Panel::Suggest, &self.suggest_layer),
        ] {
            self.stage.set_open(layer, panel == Some(name));
        }
        if panel.is_some() {
            self.place_panels();
            // A bar that was hidden has its places only after the next frame.
            let (weak, drawn) = (Rc::downgrade(self), Cell::new(false));
            self.stage.add_tick_callback(move |_, _| {
                if !drawn.replace(true) {
                    return glib::ControlFlow::Continue;
                }
                if let Some(app) = weak.upgrade() {
                    app.place_panels();
                }
                glib::ControlFlow::Break
            });
        }
        for (name, button) in self.openers() {
            let open = panel == Some(name);
            if open {
                button.add_css_class("open");
            } else {
                button.remove_css_class("open");
            }
            button.update_state(&[gtk::accessible::State::Expanded(Some(open))]);
        }
        match panel {
            Some(Panel::Tabs) => self.check_default(),
            Some(Panel::Keys) => self.open_keys(),
            Some(Panel::Down) => self.seen_downloads(),
            None => self.hide_soon(HIDE_AFTER),
            _ => {}
        }
        self.draw_cards();
    }

    fn openers(&self) -> [(Panel, &gtk::Button); 5] {
        [
            (Panel::Tabs, &self.ui.tabs),
            (Panel::Guard, &self.ui.guard),
            (Panel::Keys, &self.ui.keys),
            (Panel::Down, &self.ui.down),
            (Panel::Agent, &self.ui.agent),
        ]
    }

    fn panel_widget(&self, panel: Panel) -> &gtk::Box {
        match panel {
            Panel::Tabs => &self.ui.tabs_panel,
            Panel::Guard => &self.ui.guard_panel,
            Panel::Keys => &self.keys.panel,
            Panel::Down => &self.down.panel,
            Panel::Agent => &self.agent_ui.panel,
            Panel::Suggest => &self.ui.suggest_panel,
        }
    }

    fn place_panels(&self) {
        if let Some(a) = self.ui.address.compute_bounds(&self.stage) {
            self.ui
                .suggest_panel
                .set_margin_start((a.x() as i32).max(0));
            self.ui.suggest_panel.set_width_request(a.width() as i32);
        }
        for (panel, opener) in self.openers() {
            let widget = self.panel_widget(panel);
            if let Some(o) = opener.compute_bounds(&self.stage) {
                let natural = widget.measure(gtk::Orientation::Horizontal, -1).1;
                // Nothing while it is hidden.
                let width = (natural - widget.margin_start()).max(widget.width_request());
                let most = (self.stage.width() - width - 10).max(10);
                // Tabs opens rightwards from its island, the others leftwards.
                let start = match panel {
                    Panel::Tabs => o.x() as i32 - 4,
                    _ => (o.x() + o.width()) as i32 + 4 - width,
                };
                widget.set_margin_start(start.clamp(10, most));
            }
        }
    }

    fn over(&self, widget: &impl IsA<gtk::Widget>, x: f32, y: f32, reach: f32) -> bool {
        widget.is_mapped()
            && widget.compute_bounds(&self.stage).is_some_and(|b| {
                x >= b.x() && x < b.x() + b.width() && y >= b.y() - reach && y < b.y() + b.height()
            })
    }

    fn pointer(self: &Rc<Self>, at: Option<(f32, f32)>) {
        let shown = self.bar.is_open();
        let panel_widget = self.panel.get().map(|p| self.panel_widget(p));
        // A dropdown reaches up to its island so the pointer can cross the gap.
        let in_panel =
            at.is_some_and(|(x, y)| panel_widget.is_some_and(|p| self.over(p, x, y, 10.0)));
        let edge = if shown { STRIP as f32 } else { 5.0 };
        let inside = in_panel || at.is_some_and(|(_, y)| y < edge);
        if self.inside.replace(inside) != inside {
            if inside {
                self.reveal();
            } else {
                self.hide_soon(HIDE_AFTER);
            }
        }

        let hover = match at {
            Some((x, y)) if shown => self
                .openers()
                .into_iter()
                .find(|(_, button)| self.over(*button, x, y, 0.0))
                .map_or(
                    if in_panel {
                        Hover::Inside
                    } else {
                        Hover::Nothing
                    },
                    |(panel, _)| Hover::Opener(panel),
                ),
            _ if in_panel => Hover::Inside,
            _ => Hover::Nothing,
        };
        if self.hover.replace(hover) == hover {
            return;
        }
        let turn = self.hover_turn.get() + 1;
        self.hover_turn.set(turn);
        let open = self.panel.get();
        match hover {
            Hover::Opener(panel)
                if !self.editing.get() && open != Some(panel) && !self.keys_busy() =>
            {
                let delay = if open.is_some() { 0 } else { PANEL_OPENS_AFTER };
                after(delay, self, move |app| {
                    if app.hover_turn.get() == turn && !app.editing.get() && !app.keys_busy() {
                        app.set_panel(Some(panel));
                    }
                });
            }
            Hover::Nothing if open.is_some() && open != Some(Panel::Suggest) => {
                after(PANEL_CLOSES_AFTER, self, move |app| {
                    if app.hover_turn.get() == turn
                        && app.panel.get() != Some(Panel::Suggest)
                        && !app.keys_busy()
                    {
                        app.set_panel(None);
                    }
                });
            }
            _ => {}
        }
    }

    fn wire_pointer(self: &Rc<Self>) {
        let motion = gtk::EventControllerMotion::new();
        motion.set_propagation_phase(gtk::PropagationPhase::Capture);
        let app = Rc::downgrade(self);
        let moved = move |_: &gtk::EventControllerMotion, x: f64, y: f64| {
            let Some(app) = app.upgrade() else { return };
            // Watched on the window, so its resize border counts as the edge too.
            let at = gtk::graphene::Point::new(x as f32, y as f32);
            let at = app.window.compute_point(&app.stage, &at);
            app.pointer(at.map(|p| (p.x(), p.y())));
        };
        motion.connect_enter(moved.clone());
        motion.connect_motion(moved);
        let app = Rc::downgrade(self);
        motion.connect_leave(move |_| {
            if let Some(app) = app.upgrade() {
                app.pointer(None);
            }
        });
        self.window.add_controller(motion);

        // Clicking the page puts dropdowns and the address box away.
        let press = gtk::GestureClick::new();
        press.set_button(0);
        press.set_propagation_phase(gtk::PropagationPhase::Capture);
        let app = Rc::downgrade(self);
        press.connect_pressed(move |_, _, _, _| {
            if let Some(app) = app.upgrade() {
                app.stop_editing();
                app.set_panel(None);
            }
        });
        self.pages.add_controller(press);

        // The whole strip moves the window: gaps at once, islands once the
        // pointer has clearly dragged rather than clicked.
        let double = gtk::GestureClick::new();
        let drag = gtk::GestureDrag::new();
        drag.set_propagation_phase(gtk::PropagationPhase::Capture);
        let (app, clicks) = (Rc::downgrade(self), double.downgrade());
        drag.connect_drag_update(move |drag, dx, dy| {
            let Some(app) = app.upgrade() else { return };
            if dx.hypot(dy) < 5.0 {
                return;
            }
            let Some((x, y)) = drag.start_point() else {
                return;
            };
            if app.editing.get() && app.over(&app.ui.url, x as f32, y as f32, 0.0) {
                drag.set_state(gtk::EventSequenceState::Denied);
                return;
            }
            let toplevel = app
                .window
                .surface()
                .and_then(|s| s.downcast::<gdk::Toplevel>().ok());
            let (Some(toplevel), Some(device)) = (toplevel, drag.device()) else {
                return;
            };
            drag.set_state(gtk::EventSequenceState::Claimed);
            app.set_panel(None);
            let (sx, sy) = app.window.surface_transform();
            toplevel.begin_move(
                &device,
                drag.current_button() as i32,
                x + sx,
                y + sy,
                drag.current_event_time(),
            );
            // The window manager takes the button release, so neither gesture
            // would otherwise learn that this press is over.
            drag.reset();
            if let Some(clicks) = clicks.upgrade() {
                clicks.reset();
            }
        });
        self.ui.bar.add_controller(drag);

        let app = Rc::downgrade(self);
        double.connect_pressed(move |_, presses, x, y| {
            let Some(app) = app.upgrade() else { return };
            let gap = app
                .ui
                .bar
                .pick(x, y, gtk::PickFlags::DEFAULT)
                .is_some_and(|w| w == *app.ui.bar.upcast_ref::<gtk::Widget>());
            if presses == 2 && gap {
                app.toggle_maximize();
            }
        });
        self.ui.bar.add_controller(double);
    }

    fn toggle_maximize(&self) {
        if self.window.is_maximized() {
            self.window.unmaximize();
        } else {
            self.window.maximize();
        }
    }

    fn wire_window(self: &Rc<Self>) {
        let app = Rc::downgrade(self);
        self.window.connect_maximized_notify(move |w| {
            if let Some(app) = app.upgrade() {
                let max = w.is_maximized();
                app.ui
                    .maximize_icon
                    .set(if max { icon::RESTORE } else { icon::MAXIMIZE });
                name_for_readers(&app.ui.maximize, if max { "Restore" } else { "Maximize" });
            }
        });
    }

    // ── Address ─────────────────────────────────────────────────────────

    fn wire_address(self: &Rc<Self>) {
        self.on(&self.ui.site, |a| a.start_editing());
        let weak = Rc::downgrade(self);
        let app = weak.clone();
        self.ui.url.connect_changed(move |_| {
            if let Some(app) = app.upgrade().filter(|a| a.editing.get()) {
                app.suggest();
            }
        });
        let app = weak.clone();
        self.ui.url.connect_activate(move |url| {
            let Some(app) = app.upgrade() else { return };
            let chosen = app
                .choice
                .get()
                .and_then(|i| app.choices.borrow().get(i).cloned());
            match chosen {
                Some(choice) => app.accept(choice),
                None => {
                    let search = app.settings.borrow().search_url.clone();
                    let target = address::resolve(&url.text(), &search);
                    app.stop_editing();
                    if let Some(target) = target {
                        app.on_view(|v| v.load_uri(&target));
                    }
                    app.focus_page();
                }
            }
        });
        let keys = gtk::EventControllerKey::new();
        let app = weak.clone();
        keys.connect_key_pressed(move |_, key, _, _| {
            let step = match key {
                gdk::Key::Down => 1,
                gdk::Key::Up => -1,
                _ => return glib::Propagation::Proceed,
            };
            if let Some(app) = app.upgrade() {
                app.step_choice(step);
            }
            glib::Propagation::Stop
        });
        self.ui.url.add_controller(keys);
        let focus = gtk::EventControllerFocus::new();
        focus.connect_leave(move |_| {
            // Not when the whole window loses focus: coming back resumes typing.
            if let Some(app) = weak.upgrade().filter(|a| a.window.is_active()) {
                app.stop_editing();
            }
        });
        self.ui.url.add_controller(focus);
    }

    fn start_editing(self: &Rc<Self>) {
        let url = self.active_tab().map(|t| t.shown_url()).unwrap_or_default();
        self.set_panel(None);
        self.editing.set(true);
        self.reveal();
        self.ui.address.add_css_class("editing");
        self.ui.site.set_visible(false);
        self.ui.url.set_visible(true);
        self.ui.url.set_text(&url);
        self.ui.url.grab_focus();
        self.ui.url.select_region(0, -1);
        self.fill_suggestions("");
    }

    fn stop_editing(self: &Rc<Self>) {
        if !self.editing.replace(false) {
            return;
        }
        self.ui.address.remove_css_class("editing");
        self.ui.url.set_visible(false);
        self.ui.site.set_visible(true);
        if self.panel.get() == Some(Panel::Suggest) {
            self.set_panel(None);
        }
        self.hide_soon(HIDE_AFTER);
    }

    fn suggest(self: &Rc<Self>) {
        let typed = self.ui.url.text();
        self.fill_suggestions(&typed);
    }

    fn fill_suggestions(self: &Rc<Self>, typed: &str) {
        let q = typed.trim().to_lowercase();
        let hit = |title: &str, url: &str| {
            title.to_lowercase().contains(&q) || url.to_lowercase().contains(&q)
        };
        let host = |url: &str| {
            let host = url::Url::parse(url)
                .ok()
                .and_then(|u| u.host_str().map(str::to_owned));
            host.map(|h| h.trim_start_matches("www.").to_owned())
                .unwrap_or_default()
        };
        let mut rows: Vec<(Choice, String, String, Option<gdk::Texture>)> = Vec::new();
        let mut open = HashSet::new();
        if !q.is_empty() {
            for tab in self.tabs.borrow().iter() {
                let (title, url) = (tab.title(), tab.shown_url());
                let other = tab.id != self.active.get() && !url.is_empty() && !tab.agent.own;
                if rows.len() < 3 && other && hit(&title, &url) {
                    let icon = tab.view.favicon();
                    rows.push((Choice::Tab(tab.id), title, "Switch to tab".into(), icon));
                    open.insert(url);
                }
            }
        }
        for r in self.recents.borrow().iter() {
            if rows.len() >= 7 {
                break;
            }
            if !open.contains(&r.url) && hit(&r.title, &r.url) {
                let name = host(&r.url);
                let title = if r.title.is_empty() { &name } else { &r.title };
                rows.push((
                    Choice::Url(r.url.clone()),
                    title.clone(),
                    name.clone(),
                    None,
                ));
            }
        }
        let list = &self.ui.suggest_list;
        while let Some(row) = list.first_child() {
            list.remove(&row);
        }
        for (choice, title, note, favicon) in &rows {
            let row = row_box(0);
            row.add_css_class("row");
            let pick = pick_button(site_image(favicon.as_ref(), icon::GLOBE), title, note);
            pick.set_focus_on_click(false);
            let choice = choice.clone();
            self.on(&pick, move |a| a.accept(choice.clone()));
            row.append(&pick);
            list.append(&row);
        }
        let any = !rows.is_empty();
        self.ui
            .clear_recents
            .set_visible(q.is_empty() && !self.recents.borrow().is_empty());
        self.choices
            .replace(rows.into_iter().map(|r| r.0).collect());
        self.choice.set(None);
        self.set_panel(any.then_some(Panel::Suggest));
    }

    fn step_choice(&self, by: isize) {
        let n = self.choices.borrow().len() as isize;
        if n == 0 {
            return;
        }
        // One extra stop: back to what was typed.
        let now = self.choice.get().map_or(0, |i| i as isize + 1);
        let next = (now + by).rem_euclid(n + 1);
        self.choice.set((next > 0).then(|| next as usize - 1));
        let mut row = self.ui.suggest_list.first_child();
        let mut i = 1;
        while let Some(r) = row {
            if i == next {
                r.add_css_class("at");
            } else {
                r.remove_css_class("at");
            }
            i += 1;
            row = r.next_sibling();
        }
    }

    fn accept(self: &Rc<Self>, choice: Choice) {
        self.stop_editing();
        match choice {
            Choice::Tab(id) => self.activate(id),
            Choice::Url(url) => {
                self.on_view(|v| v.load_uri(&url));
                self.focus_page();
            }
        }
    }

    // ── Find ────────────────────────────────────────────────────────────

    fn wire_find(self: &Rc<Self>) {
        let app = Rc::downgrade(self);
        self.ui.find_text.connect_changed(move |text| {
            let Some(app) = app.upgrade() else { return };
            let typed = text.text();
            app.on_finder(|f| {
                if typed.is_empty() {
                    f.search_finish();
                    app.ui.find_count.set_label("");
                } else {
                    let how =
                        webkit::FindOptions::CASE_INSENSITIVE | webkit::FindOptions::WRAP_AROUND;
                    f.search(&typed, how.bits(), 1000);
                }
            });
        });
        let app = Rc::downgrade(self);
        self.ui.find_text.connect_activate(move |_| {
            if let Some(app) = app.upgrade() {
                app.on_finder(|f| f.search_next());
            }
        });
        self.on(&self.ui.find_next, |a| a.on_finder(|f| f.search_next()));
        self.on(&self.ui.find_previous, |a| {
            a.on_finder(|f| f.search_previous())
        });
        self.on(&self.ui.find_close, |a| a.close_find());
    }

    fn on_finder(&self, run: impl FnOnce(&webkit::FindController)) {
        if let Some(finder) = self.active_tab().and_then(|t| t.view.find_controller()) {
            run(&finder);
        }
    }

    fn open_find(&self) {
        self.stage.set_open(&self.find_layer, true);
        self.ui.find_text.grab_focus();
        self.ui.find_text.select_region(0, -1);
    }

    fn close_find(&self) {
        if self.find_layer.is_open() {
            self.on_finder(|f| f.search_finish());
            self.ui.find_count.set_label("");
            self.stage.set_open(&self.find_layer, false);
            self.focus_page();
        }
    }

    // ── Keyboard ────────────────────────────────────────────────────────

    fn wire_keys(self: &Rc<Self>) {
        let keys = gtk::EventControllerKey::new();
        keys.set_propagation_phase(gtk::PropagationPhase::Capture);
        let app = Rc::downgrade(self);
        keys.connect_key_pressed(move |_, key, _, mods| match app.upgrade() {
            Some(app) if app.shortcut(key, mods) => glib::Propagation::Stop,
            _ => glib::Propagation::Proceed,
        });
        self.window.add_controller(keys);
    }

    /// Returns false for anything the page or a text box should have instead.
    fn shortcut(self: &Rc<Self>, key: gdk::Key, mods: gdk::ModifierType) -> bool {
        use gdk::Key;
        let ctrl = mods.contains(gdk::ModifierType::CONTROL_MASK);
        let shift = mods.contains(gdk::ModifierType::SHIFT_MASK);
        let alt = mods.contains(gdk::ModifierType::ALT_MASK);
        match (ctrl, shift, alt, key.to_lower()) {
            (true, false, false, Key::t | Key::n) => self.new_tab(),
            (true, false, false, Key::w | Key::F4) => self.close(self.active.get()),
            (true, true, false, Key::t) => {
                let url = self.closed.borrow_mut().pop();
                if let Some(url) = url {
                    self.open(&url, true);
                }
            }
            (true, false, false, Key::Tab | Key::Page_Down) => self.step_tab(1),
            (true, true, false, Key::Tab | Key::ISO_Left_Tab)
            | (true, false, false, Key::Page_Up) => self.step_tab(-1),
            (true, false, false, Key::l) | (false, false, true, Key::d) => self.start_editing(),
            (false, false, false, Key::F6) => self.start_editing(),
            (true, false, false, Key::r) | (false, false, false, Key::F5) => {
                self.on_view(|v| v.reload())
            }
            (true, true, false, Key::r) => self.on_view(|v| v.reload_bypass_cache()),
            (false, false, true, Key::Left) => self.on_view(|v| v.go_back()),
            (false, false, true, Key::Right) => self.on_view(|v| v.go_forward()),
            (true, false, false, Key::f) => self.open_find(),
            (true, false, false, Key::p) => self.on_view(|v| {
                webkit::PrintOperation::new(v).run_dialog(Some(&self.window));
            }),
            (true, _, false, Key::plus | Key::equal | Key::KP_Add) => self.zoom(1.1),
            (true, false, false, Key::minus | Key::KP_Subtract) => self.zoom(1.0 / 1.1),
            (true, false, false, Key::_0 | Key::KP_0) => self.on_view(|v| v.set_zoom_level(1.0)),
            (true, false, false, k) if (Key::_1..=Key::_9).contains(&k) => {
                let n = k.to_unicode().and_then(|c| c.to_digit(10)).unwrap_or(1) as usize;
                let id = {
                    let tabs = self.tabs.borrow();
                    (if n == 9 { tabs.last() } else { tabs.get(n - 1) }).map(|t| t.id)
                };
                if let Some(id) = id {
                    self.activate(id);
                }
            }
            (false, false, false, Key::F11) => {
                if self.window.is_fullscreen() {
                    self.window.unfullscreen();
                } else {
                    self.window.fullscreen();
                }
            }
            (false, false, false, Key::F12) => self.on_view(|v| {
                if let Some(inspector) = v.inspector() {
                    inspector.show();
                }
            }),
            (false, false, false, Key::Escape)
                if self.editing.get()
                    || self.panel.get().is_some()
                    || self.find_layer.is_open() =>
            {
                self.stop_editing();
                self.set_panel(None);
                self.close_find();
                self.focus_page();
            }
            _ => return false,
        }
        true
    }

    fn zoom(&self, by: f64) {
        self.on_view(|v| v.set_zoom_level((v.zoom_level() * by).clamp(0.3, 5.0)));
    }

    // ── Tabs ────────────────────────────────────────────────────────────

    fn active_tab(&self) -> Option<Rc<Tab>> {
        self.tab(self.active.get())
    }

    fn tab(&self, id: u32) -> Option<Rc<Tab>> {
        self.tabs.borrow().iter().find(|t| t.id == id).cloned()
    }

    fn on_view(&self, run: impl FnOnce(&webkit::WebView)) {
        if let Some(tab) = self.active_tab() {
            run(&tab.view);
        }
    }

    fn focus_page(&self) {
        self.on_view(|v| {
            v.grab_focus();
        });
    }

    fn new_tab(self: &Rc<Self>) {
        self.open(START_URL, true);
        self.start_editing();
    }

    fn open(self: &Rc<Self>, url: &str, activate: bool) -> Rc<Tab> {
        self.open_as(url, activate, false)
    }

    /// The same, for the user or, with `own`, for an agent.
    fn open_as(self: &Rc<Self>, url: &str, activate: bool, own: bool) -> Rc<Tab> {
        let session = if own {
            self.agents_session()
        } else {
            &self.session
        };
        let view = webkit::WebView::builder()
            .web_context(&self.context)
            .network_session(session)
            .settings(&self.web_settings)
            .user_content_manager(&logins::watched_content())
            .build();
        let tab = self.add_tab(view, activate, own);
        tab.view.load_uri(url);
        tab
    }

    fn add_tab(self: &Rc<Self>, view: webkit::WebView, activate: bool, own: bool) -> Rc<Tab> {
        if own {
            view.set_settings(&web_settings(false));
        }
        let id = self.next_id.replace(self.next_id.get() + 1);
        let tab = Rc::new(Tab {
            id,
            view,
            agent: agent::TabState::new(own),
            url: RefCell::default(),
            title: RefCell::default(),
            loading: Cell::new(false),
            can_back: Cell::new(false),
            can_forward: Cell::new(false),
            hidden_since: Cell::new(Some(Instant::now())),
            last_sound: Cell::new(None),
            edited: Cell::new(false),
            discarded: Cell::new(false),
            related: Cell::new(false),
            prompted: Cell::new(false),
            attempt: RefCell::default(),
            guard: Cell::new(GuardStatus::Loading),
            blocked: RefCell::default(),
            blocked_tab: Cell::new(0),
            crashed: Cell::new(false),
        });
        self.wire(&tab);
        self.pages.add(&tab.view);
        {
            // Keep new tabs beside the one that opened them.
            let mut tabs = self.tabs.borrow_mut();
            let at = tabs
                .iter()
                .position(|t| t.id == self.active.get())
                .map_or(tabs.len(), |i| i + 1);
            tabs.insert(at, tab.clone());
        }
        if activate {
            self.activate(id);
        }
        self.changed();
        tab
    }

    fn activate(self: &Rc<Self>, id: u32) {
        let Some(tab) = self.tab(id) else { return };
        self.stop_editing();
        let old = self.active.replace(id);
        if old != id {
            self.close_find();
            self.ui.guard_reload.set_visible(false);
            if let Some(old) = self.tab(old) {
                old.hidden_since.set(Some(Instant::now()));
            }
        }
        tab.hidden_since.set(None);
        self.pages.show(&tab.view);
        if tab.discarded.get() {
            self.revive(&tab, true);
        }
        self.focus_page();
        self.changed();
    }

    fn step_tab(self: &Rc<Self>, by: isize) {
        let ids: Vec<u32> = self.tabs.borrow().iter().map(|t| t.id).collect();
        if let Some(at) = ids.iter().position(|id| *id == self.active.get()) {
            self.activate(ids[(at as isize + by).rem_euclid(ids.len() as isize) as usize]);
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
        let url = tab.shown_url();
        if !url.is_empty() && !tab.agent.own {
            let mut closed = self.closed.borrow_mut();
            closed.push(url);
            if closed.len() > 25 {
                closed.remove(0);
            }
        }
        match next {
            None => return self.window.close(),
            Some(next) if self.active.get() == id => self.activate(next),
            Some(_) => self.changed(),
        }
        self.pages.remove(&tab.view);
    }

    // ── Page events ─────────────────────────────────────────────────────

    fn wire(self: &Rc<Self>, tab: &Rc<Tab>) {
        let ctx = || (Rc::downgrade(self), Rc::downgrade(tab));
        fn both((app, tab): &(Weak<App>, Weak<Tab>)) -> Option<(Rc<App>, Rc<Tab>)> {
            Some((app.upgrade()?, tab.upgrade()?))
        }
        let view = &tab.view;

        let c = ctx();
        view.connect_user_message_received(move |_, message| {
            let (Some((app, tab)), Some(value)) = (both(&c), message.parameters()) else {
                return false;
            };
            match message.name().as_deref() {
                // The page process a sleeping tab had is gone.
                _ if tab.discarded.get() => {}
                Some("guard-ready") => tab.guard.set(if value.get() == Some(true) {
                    GuardStatus::Ready
                } else {
                    GuardStatus::Degraded
                }),
                Some("blocked") => {
                    let new = value
                        .get::<String>()
                        .is_some_and(|url| tab.blocked.borrow_mut().insert(url));
                    if new {
                        tab.blocked_tab.set(tab.blocked_tab.get().saturating_add(1));
                    }
                }
                _ => return false,
            }
            app.changed();
            true
        });

        let c = ctx();
        view.connect_load_changed(move |_, event| {
            let Some((app, tab)) = both(&c) else { return };
            match event {
                // Not on `Started`: a link that turns into a download starts too.
                webkit::LoadEvent::Committed => {
                    tab.blocked.borrow_mut().clear();
                    tab.edited.set(false);
                    tab.prompted.set(false);
                    tab.refresh(true);
                    app.agent_new_document(&tab);
                }
                webkit::LoadEvent::Finished => {
                    tab.refresh(false);
                    if tab.guard.get() == GuardStatus::Loading {
                        // The plugin reports before any page loads, so it is missing.
                        tab.guard.set(GuardStatus::Degraded);
                    }
                    app.record_visit(&tab);
                }
                _ => {}
            }
            if app.active.get() == tab.id && event == webkit::LoadEvent::Committed {
                app.ui.guard_reload.set_visible(false);
            }
            app.changed();
        });

        let c = ctx();
        view.connect_decide_policy(move |_, decision, kind| {
            both(&c).is_some_and(|(app, tab)| app.decide(&tab, decision, kind))
        });

        let c = ctx();
        view.connect_create(move |view, action| {
            let (app, opener) = both(&c)?;
            // Popup blocker: only a click or key press may open a tab.
            if !action.is_user_gesture() {
                return None;
            }
            let mods = gdk::ModifierType::from_bits_truncate(action.modifiers());
            let background = action.mouse_button() == 2
                || (mods.contains(gdk::ModifierType::CONTROL_MASK)
                    && !mods.contains(gdk::ModifierType::SHIFT_MASK));
            // A related view keeps `window.opener`, which sign-in flows need.
            let popup = webkit::WebView::builder()
                .related_view(view)
                .settings(&app.web_settings)
                .user_content_manager(&logins::watched_content())
                .build();
            // What an agent opens does not take over the screen.
            let own = opener.agent.own;
            let front = !background && (!own || opener.id == app.active.get());
            let tab = app.add_tab(popup, front, own);
            tab.loading.set(true);
            opener.related.set(true);
            tab.related.set(true);
            Some(tab.view.clone().upcast())
        });

        let c = ctx();
        view.connect_close(move |_| {
            if let Some((app, tab)) = both(&c) {
                // Not from inside the view's own signal.
                after(0, &app, move |app| app.close(tab.id));
            }
        });

        let c = ctx();
        view.connect_web_process_terminated(move |view, _| {
            if let Some((app, tab)) = both(&c).filter(|(_, t)| !t.discarded.get()) {
                // Reload once; a page that crashes again stays down.
                tab.guard.set(GuardStatus::Loading);
                if !tab.crashed.replace(true) {
                    view.reload();
                } else {
                    app.toast("This page keeps crashing. Reload to try again.");
                }
                app.changed();
            }
        });

        let c = ctx();
        view.connect_enter_fullscreen(move |_| {
            if let Some((app, _)) = both(&c) {
                app.page_fullscreen.set(true);
                app.stop_editing();
                app.set_panel(None);
                app.hide_now();
                app.apply_bar();
            }
            false
        });
        let c = ctx();
        view.connect_leave_fullscreen(move |_| {
            if let Some((app, _)) = both(&c) {
                app.page_fullscreen.set(false);
                app.hide_now();
                app.apply_bar();
            }
            false
        });

        let c = ctx();
        view.connect_load_failed(move |_, _, _, error| {
            if let Some((_, tab)) = both(&c) {
                tab.agent.load_failed(error);
            }
            false
        });
        let c = ctx();
        view.connect_is_loading_notify(move |view| {
            if let Some((app, tab)) = both(&c) {
                tab.loading.set(view.is_loading());
                tab.refresh(false);
                app.changed();
            }
        });
        let c = ctx();
        view.connect_script_dialog(move |_, dialog| {
            both(&c).is_some_and(|(app, tab)| app.page_asks(&tab, dialog))
        });
        let c = ctx();
        view.connect_run_file_chooser(move |_, request| {
            both(&c).is_some_and(|(_, tab)| tab.agent.file_picker(request))
        });
        let c = ctx();
        view.connect_is_playing_audio_notify(move |_| {
            if let Some((_, tab)) = both(&c) {
                tab.last_sound.set(Some(Instant::now()));
            }
        });
        if let Some(content) = view.user_content_manager() {
            agent::engine::keep_world(&content);
            let c = ctx();
            logins::on_message(&content, move |message| {
                if let Some((app, tab)) = both(&c) {
                    app.page_message(&tab, message);
                }
            });
        }

        let changed = {
            let c = ctx();
            move |_: &webkit::WebView| {
                if let Some((app, tab)) = both(&c).filter(|(_, t)| !t.discarded.get()) {
                    tab.refresh(false);
                    app.changed();
                }
            }
        };
        let c = ctx();
        view.connect_title_notify(move |view| {
            if let Some((app, tab)) = both(&c) {
                tab.refresh(false);
                // A quick page can finish loading before its title arrives.
                if !view.is_loading() {
                    app.record_visit(&tab);
                }
                app.changed();
            }
        });
        view.connect_uri_notify(changed.clone());
        view.connect_favicon_notify(changed.clone());
        view.connect_estimated_load_progress_notify(changed);
        if let Some(finder) = view.find_controller() {
            let app = Rc::downgrade(self);
            finder.connect_found_text(move |_, n| {
                if let Some(app) = app.upgrade() {
                    app.ui.find_count.set_label(&match n {
                        1 => "1 match".into(),
                        n => format!("{n} matches"),
                    });
                }
            });
            let app = Rc::downgrade(self);
            finder.connect_failed_to_find_text(move |_| {
                if let Some(app) = app.upgrade() {
                    app.ui.find_count.set_label("No matches");
                }
            });
        }
    }

    /// Navigation rules. Returning false leaves WebKit's default in place.
    fn decide(
        self: &Rc<Self>,
        tab: &Rc<Tab>,
        decision: &webkit::PolicyDecision,
        kind: webkit::PolicyDecisionType,
    ) -> bool {
        if let Some(response) = decision.downcast_ref::<webkit::ResponsePolicyDecision>() {
            let attachment = response
                .response()
                .and_then(|r| r.http_headers())
                .and_then(|h| h.one("Content-Disposition"))
                .is_some_and(|d| {
                    d.trim_start()
                        .to_ascii_lowercase()
                        .starts_with("attachment")
                });
            if !response.is_mime_type_supported()
                || (attachment && response.is_main_frame_main_resource())
            {
                decision.download();
                return true;
            }
            return false;
        }
        let Some(action) = decision
            .downcast_ref::<webkit::NavigationPolicyDecision>()
            .and_then(|d| d.navigation_action())
        else {
            return false;
        };
        let Some(url) = action.request().and_then(|r| r.uri()) else {
            return false;
        };
        let host = site_host(&url).unwrap_or_default();
        if is_phishing(&url) && !self.trusted.borrow().contains(&host) {
            decision.ignore();
            if tab.agent.own {
                tab.loading.set(false);
                tab.agent.note(format!(
                    "Pluto did not open {host}: it is a known phishing site."
                ));
                return true;
            }
            self.warn_phishing(tab.id, url.into(), host);
            return true;
        }
        let ctrl = action.modifiers() & gdk::ModifierType::CONTROL_MASK.bits() != 0;
        let clicked = action.navigation_type() == webkit::NavigationType::LinkClicked;
        if kind == webkit::PolicyDecisionType::NavigationAction
            && clicked
            && (action.mouse_button() == 2 || ctrl)
        {
            decision.ignore();
            self.open_as(&url, false, tab.agent.own);
            return true;
        }
        false
    }

    fn warn_phishing(self: &Rc<Self>, id: u32, url: String, host: String) {
        let ask = gtk::AlertDialog::builder()
            .modal(true)
            .message("This site may be malicious")
            .detail(format!(
                "{host} is on the list of known phishing sites.\n\nVisit it anyway?"
            ))
            .buttons(["Go back", "Visit anyway"])
            .cancel_button(0)
            .default_button(0)
            .build();
        let app = Rc::downgrade(self);
        ask.choose(Some(&self.window), gio::Cancellable::NONE, move |answer| {
            let Some(app) = app.upgrade() else { return };
            if let (Ok(1), Some(tab)) = (answer, app.tab(id)) {
                app.trusted.borrow_mut().insert(host);
                tab.view.load_uri(&url);
            }
        });
    }

    fn record_visit(&self, tab: &Tab) {
        let url = tab.url();
        if !url.starts_with("http") || tab.agent.own || tab.discarded.get() {
            return;
        }
        tab.crashed.set(false);
        let mut recents = self.recents.borrow_mut();
        remember(&mut recents, &url, &tab.title());
        self.store.save_recents(&recents);
    }

    // ── Notices ─────────────────────────────────────────────────────────

    fn toast(self: &Rc<Self>, text: &str) {
        self.ui.toast_text.set_label(text);
        self.stage.set_open(&self.toast_layer, true);
        let turn = self.toast_turn.get() + 1;
        self.toast_turn.set(turn);
        after(6000, self, move |app| {
            if app.toast_turn.get() == turn {
                app.stage.set_open(&app.toast_layer, false);
            }
        });
    }

    // ── Drawing ─────────────────────────────────────────────────────────

    /// Redraw the islands once, however many things changed.
    fn changed(&self) {
        let Some(me) = self.weak().upgrade() else {
            return;
        };
        if !self.queued.replace(true) {
            after(16, &me, |app| {
                app.queued.set(false);
                app.draw();
            });
        }
    }

    fn draw(self: &Rc<Self>) {
        let Some(tab) = self.active_tab() else { return };
        self.drawing.set(true);
        let ui = &self.ui;
        let (url, title, loading) = (tab.shown_url(), tab.title(), tab.view.is_loading());
        self.window
            .set_title(Some(&if url.is_empty() || title.is_empty() {
                "Pluto".into()
            } else {
                format!("{title} - Pluto")
            }));
        ui.tab_count
            .set_label(&self.tabs.borrow().len().to_string());
        for (button, on) in [
            (&ui.back, tab.view.can_go_back()),
            (&ui.forward, tab.view.can_go_forward()),
            (&ui.reload, !url.is_empty()),
        ] {
            button.set_sensitive(on);
            // GTK drops the mouse over a disabled button; let its island have it,
            // so the window can still be dragged from there.
            button.set_can_target(on);
        }
        ui.reload_icon
            .set(if loading { icon::CLOSE } else { icon::RELOAD });
        name_for_readers(&ui.reload, if loading { "Stop" } else { "Reload" });
        ui.progress.set_visible(loading && !url.is_empty());
        ui.progress.set_fraction(tab.view.estimated_load_progress());

        let host = url::Url::parse(&url)
            .ok()
            .and_then(|u| {
                let host = u.host_str()?.trim_start_matches("www.").to_owned();
                Some(match u.port() {
                    Some(port) => format!("{host}:{port}"),
                    None => host,
                })
            })
            .unwrap_or_default();
        ui.site_name.set_label(if host.is_empty() {
            "Search or enter address"
        } else {
            &host
        });
        ui.site_note.set_label(if url.starts_with("http:") {
            "Not secure"
        } else if host.is_empty() {
            ""
        } else {
            &title
        });
        while let Some(old) = ui.site_icon.first_child() {
            ui.site_icon.remove(&old);
        }
        let plain = if url.is_empty() {
            icon::SEARCH
        } else {
            icon::GLOBE
        };
        ui.site_icon
            .append(&site_image(tab.view.favicon().as_ref(), plain));

        self.draw_guard(&tab);
        self.draw_tabs();
        self.draw_keys(&tab);
        self.draw_agents(&tab);
        self.drawing.set(false);
    }

    fn draw_guard(&self, tab: &Tab) {
        let ui = &self.ui;
        let settings = self.settings.borrow();
        let host = site_host(&tab.url());
        let site_on = host
            .as_ref()
            .is_none_or(|h| !settings.site_exceptions.contains(h));
        let on = settings.magic_guard_enabled;
        if on && site_on && tab.guard.get() == GuardStatus::Ready {
            ui.shield.add_css_class("on");
        } else {
            ui.shield.remove_css_class("on");
        }
        let short = |n: u32| {
            if n > 99 {
                "99+".to_owned()
            } else {
                n.to_string()
            }
        };
        let page = tab.blocked.borrow().len() as u32;
        ui.badge.set_label(&short(page));
        ui.badge.set_visible(page > 0);
        ui.guard_page.set_label(&short(page));
        ui.guard_tab.set_label(&short(tab.blocked_tab.get()));
        ui.guard_host
            .set_label(host.as_deref().unwrap_or("No site loaded"));
        ui.guard_site.set_active(site_on);
        ui.guard_site.set_sensitive(host.is_some());
        ui.guard_all.set_active(on);
        ui.guard_note.set_label(match tab.guard.get() {
            _ if !on => "Magic Guard is off. Turn it on to block ads and trackers.",
            GuardStatus::Loading => "Filter lists are loading…",
            GuardStatus::Degraded => "Filter lists failed to load, so nothing is being blocked.",
            _ if !site_on => "Protection is paused for this site.",
            _ => "Ads and trackers are blocked on this site.",
        });
    }

    fn draw_tabs(self: &Rc<Self>) {
        let tabs = self.tabs.borrow().clone();
        // Rebuilding under the pointer would drop a click, so only on change.
        let mut key = self.active.get().to_string();
        for t in &tabs {
            let icon = t.view.favicon().map_or(0, |f| f.as_ptr() as usize);
            let own = t.agent.own;
            let loading = t.view.is_loading();
            key += &format!(
                "\n{}|{}|{}|{icon}|{loading}|{own}",
                t.id,
                t.url(),
                t.title()
            );
        }
        if *self.drawn_tabs.borrow() == key {
            return;
        }
        self.drawn_tabs.replace(key);
        let list = &self.ui.tab_list;
        while let Some(row) = list.first_child() {
            list.remove(&row);
        }
        for tab in &tabs {
            let url = tab.shown_url();
            let host = site_host(&url)
                .map(|h| h.trim_start_matches("www.").to_owned())
                .unwrap_or_default();
            let title = match tab.title() {
                _ if url.is_empty() => "New tab".to_owned(),
                t if t.is_empty() => host.clone(),
                t => t,
            };
            let image: gtk::Widget = if tab.view.is_loading() && !url.is_empty() {
                let spinner = gtk::Spinner::new();
                spinner.start();
                spinner.upcast()
            } else if url.is_empty() {
                Icon::new(icon::PLUS).upcast()
            } else {
                site_image(tab.view.favicon().as_ref(), icon::GLOBE)
            };
            let row = row_box(0);
            row.add_css_class("row");
            if tab.id == self.active.get() {
                row.add_css_class("active");
            }
            let id = tab.id;
            let note = if tab.agent.own {
                format!("{host} · agent")
            } else {
                host
            };
            let pick = pick_button(image, &title, &note);
            self.on(&pick, move |a| a.activate(id));
            let (x, _) = button(icon::CLOSE, &format!("Close {title}"), "");
            x.add_css_class("x");
            self.on(&x, move |a| a.close(id));
            row.append(&pick);
            row.append(&x);
            let middle = gtk::GestureClick::builder().button(2).build();
            let app = Rc::downgrade(self);
            middle.connect_released(move |_, _, _, _| {
                if let Some(app) = app.upgrade() {
                    app.close(id);
                }
            });
            row.add_controller(middle);
            list.append(&row);
        }
    }
}

/// A site's own icon, or a line icon in its place.
fn site_image(favicon: Option<&gdk::Texture>, plain: &str) -> gtk::Widget {
    match favicon {
        Some(texture) => {
            let image = gtk::Image::from_paintable(Some(texture));
            image.set_pixel_size(16);
            image.upcast()
        }
        None => Icon::new(plain).upcast(),
    }
}

fn pick_button(image: gtk::Widget, title: &str, note: &str) -> gtk::Button {
    let inner = row_box(10);
    inner.append(&image);
    let words = row_box(8);
    words.append(&label(title, &[]));
    words.append(&label(note, &["dim", "small"]));
    inner.append(&words);
    gtk::Button::builder()
        .child(&inner)
        .css_classes(["pick"])
        .hexpand(true)
        .build()
}
