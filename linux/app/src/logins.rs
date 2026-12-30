//! The password manager: its panel, offers to save, filling, and handing out
//! passwords. The rules are those of the Windows build's `src/app/logins.rs`;
//! storage is in `vault.rs` and `keyring.rs`, the page side in `ui/page-*.js`.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::io::ErrorKind;
use std::rc::Rc;
use std::time::{Duration, Instant};

use gtk::prelude::*;
use gtk::{gdk, gio, glib};
use serde::Deserialize;
use serde_json::json;
use webkit::prelude::*;

use super::{after, web_settings, App, Panel, Tab};
use crate::chrome::{
    actions, column, empty, field, label, name_for_readers, note, panel, row_box, row_button,
    scroller, text_button, text_field,
};
use crate::icon::{self, Icon};
use crate::stage::{Layer, Stage};
use crate::vault::{self, LoginInfo};

/// A copied password stays on the clipboard this long.
const CLIPBOARD_MS: u64 = 45_000;
/// The system is not asked again who the user is within this time.
const VERIFIED_FOR: Duration = Duration::from_secs(120);
/// How long after typing a password its login may still turn out to have worked.
const ATTEMPT_FOR: Duration = Duration::from_secs(180);
/// Longest page message worth reading; a login is far smaller.
const MAX_PAGE_MESSAGE: usize = 16 * 1024;
/// Rows of the list drawn at once.
const MAX_ROWS: usize = 200;
/// Installed by the package; says that the user's own password will do.
const POLICY: &str = "dev.pluto.browser.passwords";

/// Scripts here run apart from the page's own, which can neither see nor change
/// them, nor send messages in their name.
const WORLD: &str = "PlutoLogins";
const HANDLER: &str = "pluto";
const WATCH_SCRIPT: &str = concat!(
    "(() => { 'use strict';\n",
    include_str!("../../../ui/page-fields.js"),
    include_str!("../../../ui/page-watch.js"),
    "})()"
);
const FILL_SCRIPT: &str = concat!(
    "(login => { 'use strict';\n",
    include_str!("../../../ui/page-fields.js"),
    include_str!("../../../ui/page-fill.js"),
    "})"
);

/// A login typed into a page, held until it seems to have worked.
pub struct Attempt {
    site: String,
    username: String,
    password: String,
    at: Instant,
    /// Set once the user is being asked; true when it changes a saved login.
    offer: Option<bool>,
}

/// What to do with a password once the user has proven who they are.
#[derive(Clone, Copy)]
pub(super) enum Secret {
    Copy(u32),
    Reveal(u32),
    /// An agent asked to have a login filled in, and is waiting.
    Agent,
}

#[derive(Clone, Copy)]
enum OfferAnswer {
    Save,
    Later,
    Never,
}

/// Everything a web page can tell the browser. These may only ever lead to a
/// question for the user, about the page's own site.
#[derive(Deserialize)]
#[serde(tag = "t", rename_all = "lowercase")]
enum PageMsg {
    /// A login box got the keyboard.
    Field,
    Login {
        username: String,
        password: String,
    },
    /// No password box is showing any more.
    Settled,
    /// Something was typed, so closing the page could lose it.
    Edited,
}

#[derive(Deserialize)]
struct FromPage {
    origin: String,
    #[serde(flatten)]
    message: PageMsg,
}

/// For a new webview: what the page says about logins comes to [`on_message`].
pub fn watched_content() -> webkit::UserContentManager {
    let content = webkit::UserContentManager::new();
    content.register_script_message_handler(HANDLER, Some(WORLD));
    content.add_script(&webkit::UserScript::for_world(
        WATCH_SCRIPT,
        webkit::UserContentInjectedFrames::TopFrame,
        webkit::UserScriptInjectionTime::Start,
        WORLD,
        &[],
        &[],
    ));
    content
}

pub fn on_message(content: &webkit::UserContentManager, then: impl Fn(&str) + 'static) {
    content.connect_script_message_received(Some(HANDLER), move |_, message| {
        if let Some(json) = message.to_json(0) {
            then(&json);
        }
    });
}

pub struct Ui {
    pub panel: gtk::Box,
    pub layer: Rc<Layer>,

    offer: gtk::Box,
    offer_title: gtk::Label,
    offer_site: gtk::Label,
    offer_name: gtk::Text,
    offer_buttons: [(gtk::Button, OfferAnswer); 3],
    offered: RefCell<String>,

    main: gtk::Box,
    here: gtk::Box,
    here_list: gtk::Box,
    find: gtk::Text,
    list: gtk::Box,
    note: gtk::Label,
    show_add: gtk::Button,
    show_import: gtk::Button,

    add: gtk::Box,
    add_site: gtk::Text,
    add_name: gtk::Text,
    add_password: gtk::Text,
    generate: gtk::Button,
    add_save: gtk::Button,

    import: gtk::Box,
    choose: gtk::Button,
    backs: [gtk::Button; 2],

    /// Passwords on show, with their notes.
    secrets: RefCell<HashMap<u32, (String, String)>>,
    copied: Cell<u32>,
    /// What is on the clipboard because of us.
    clip: RefCell<Option<gdk::ContentProvider>>,
    verifying: Cell<bool>,
    drawn_here: RefCell<String>,
}

impl Ui {
    pub fn new(stage: &Stage) -> Self {
        let panel = panel("keys");
        panel.set_width_request(340);

        let offer = column();
        let offer_title = label("", &["title"]);
        let offer_site = label("", &["dim", "small"]);
        let (offer_field, offer_name) = field("Username");
        let offer_buttons = [
            (text_button("Save", &["go"]), OfferAnswer::Save),
            (text_button("Not now", &[]), OfferAnswer::Later),
            (text_button("Never here", &[]), OfferAnswer::Never),
        ];
        offer.append(&offer_title);
        offer.append(&offer_site);
        offer.append(&offer_field);
        let [a, b, c] = &offer_buttons;
        offer.append(&actions(&[&a.0, &b.0, &c.0]));
        offer.set_margin_bottom(12);
        offer.set_visible(false);

        let main = column();
        let here = column();
        here.append(&label("Fill in on this page", &["heading"]));
        let here_list = column();
        here.append(&here_list);
        here.set_margin_bottom(10);
        let find = text_field()
            .css_classes(["field"])
            .placeholder_text("Search passwords")
            .build();
        name_for_readers(&find, "Search passwords");
        let list = column();
        let said = note("");
        let show_add = text_button("Add password", &[]);
        let show_import = text_button("Import from a browser", &[]);
        main.append(&here);
        main.append(&find);
        let scroller = scroller(&list, 320);
        // Even an empty list takes up room.
        find.bind_property("visible", &scroller, "visible")
            .sync_create()
            .build();
        main.append(&scroller);
        main.append(&said);
        main.append(&actions(&[&show_add, &show_import]));

        let add = column();
        let (site_field, add_site) = field("Website");
        add_site.set_placeholder_text(Some("example.com"));
        let (name_field, add_name) = field("Username");
        let (password_field, add_password) = field("Password");
        let generate = text_button("Generate a strong password", &["quiet"]);
        let add_save = text_button("Save", &["go"]);
        let add_back = text_button("Cancel", &[]);
        add.append(&label("Add password", &["title"]));
        add.append(&site_field);
        add.append(&name_field);
        add.append(&password_field);
        add.append(&generate);
        add.append(&actions(&[&add_save, &add_back]));

        let import = column();
        import.append(&label("Import from a browser", &["title"]));
        import.append(&note("1. In your old browser, open its password settings:"));
        let places = gtk::Grid::builder()
            .column_spacing(10)
            .row_spacing(2)
            .margin_start(16)
            .margin_top(6)
            .margin_bottom(6)
            .build();
        for (i, (name, place)) in [
            ("Brave", "brave://password-manager/settings"),
            ("Chrome", "chrome://password-manager/settings"),
            ("Edge", "edge://wallet/passwords"),
            ("Firefox", "about:logins"),
        ]
        .into_iter()
        .enumerate()
        {
            let place = label(place, &["small"]);
            place.set_selectable(true);
            place.set_can_focus(false);
            places.attach(&label(name, &["dim", "small"]), 0, i as i32, 1, 1);
            places.attach(&place, 1, i as i32, 1, 1);
        }
        import.append(&places);
        import.append(&note("2. Export the passwords. You get a CSV file."));
        import.append(&note(
            "3. Choose that file here. Pluto then offers to delete it.",
        ));
        let choose = text_button("Choose file", &["go"]);
        let import_back = text_button("Cancel", &[]);
        import.append(&actions(&[&choose, &import_back]));

        panel.append(&offer);
        panel.append(&main);
        panel.append(&add);
        panel.append(&import);
        let layer = stage.add_layer(&panel, vec![(panel.clone().upcast(), 16.0)], 0.2);
        let ui = Self {
            panel,
            layer,
            offer,
            offer_title,
            offer_site,
            offer_name,
            offer_buttons,
            offered: RefCell::default(),
            main,
            here,
            here_list,
            find,
            list,
            note: said,
            show_add,
            show_import,
            add,
            add_site,
            add_name,
            add_password,
            generate,
            add_save,
            import,
            choose,
            backs: [add_back, import_back],
            secrets: RefCell::default(),
            copied: Cell::new(0),
            clip: RefCell::default(),
            verifying: Cell::new(false),
            drawn_here: RefCell::default(),
        };
        ui.view(&ui.main);
        ui
    }

    /// Show one of the three parts below an offer.
    fn view(&self, part: &gtk::Box) {
        for p in [&self.main, &self.add, &self.import] {
            p.set_visible(p == part);
        }
    }

    fn reset(&self) {
        self.secrets.borrow_mut().clear();
        for text in [
            &self.find,
            &self.add_site,
            &self.add_name,
            &self.add_password,
        ] {
            text.set_text("");
        }
        self.view(&self.main);
    }
}

fn short_site(site: &str) -> &str {
    let site = site.strip_prefix("https://").unwrap_or(site);
    site.strip_prefix("www.").unwrap_or(site)
}

/// 20 characters, evenly drawn, with every kind that sites tend to demand.
fn generate() -> std::io::Result<String> {
    use std::io::Read;
    const KINDS: [&str; 4] = [
        "abcdefghijkmnopqrstuvwxyz",
        "ABCDEFGHJKLMNPQRSTUVWXYZ",
        "23456789",
        "!#$%&*+-=?@_",
    ];
    let all = KINDS.concat();
    let limit = 256 - 256 % all.len();
    let mut random = std::fs::File::open("/dev/urandom")?;
    loop {
        let mut out = String::new();
        while out.len() < 20 {
            let mut n = [0];
            random.read_exact(&mut n)?;
            let n = usize::from(n[0]);
            if n < limit {
                out.push(all.as_bytes()[n % all.len()] as char);
            }
        }
        if KINDS.iter().all(|k| out.contains(|c| k.contains(c))) {
            return Ok(out);
        }
    }
}

/// Have the system check that it is the user who sits there, with a password or
/// a finger. `Err` says why it could not even ask.
async fn verify() -> Result<bool, String> {
    let explain = |e: glib::Error| e.message().to_owned();
    let bus = gio::bus_get_future(gio::BusType::System)
        .await
        .map_err(explain)?;
    let name = bus.unique_name().ok_or("There is no system bus.")?;
    let me: HashMap<String, glib::Variant> =
        HashMap::from([("name".into(), name.as_str().to_variant())]);
    const ASK_THE_USER: u32 = 1;
    let args = (
        ("system-bus-name", me),
        POLICY,
        HashMap::<String, String>::new(),
        ASK_THE_USER,
        "",
    )
        .to_variant();
    let answer = bus
        .call_future(
            Some("org.freedesktop.PolicyKit1"),
            "/org/freedesktop/PolicyKit1/Authority",
            "org.freedesktop.PolicyKit1.Authority",
            "CheckAuthorization",
            Some(&args),
            None,
            gio::DBusCallFlags::NONE,
            120_000,
        )
        .await
        .map_err(explain)?;
    let ((passed, possible, details),): ((bool, bool, HashMap<String, String>),) =
        answer.get().ok_or("The answer made no sense.")?;
    if !passed && possible && !details.contains_key("polkit.dismissed") {
        return Err("This desktop has no way to ask for your password.".into());
    }
    Ok(passed)
}

impl App {
    pub(super) fn wire_logins(self: &Rc<Self>) {
        let ui = &self.keys;
        for (button, answer) in &ui.offer_buttons {
            let answer = *answer;
            self.on(button, move |a| {
                a.answer_offer(answer);
                a.set_panel(None);
            });
        }
        let app = Rc::downgrade(self);
        ui.find.connect_changed(move |_| {
            if let Some(app) = app.upgrade() {
                app.draw_key_list();
            }
        });
        self.on(&ui.show_add, |a| {
            let url = a.active_tab().map(|t| t.url.borrow().clone());
            let site = url.and_then(|u| vault::origin(&u)).unwrap_or_default();
            a.keys.add_site.set_text(&site);
            a.keys.view(&a.keys.add);
            a.keys.add_site.grab_focus();
        });
        self.on(&ui.show_import, |a| a.keys.view(&a.keys.import));
        for back in &ui.backs {
            self.on(back, |a| a.keys.reset());
        }
        self.on(&ui.generate, |a| match generate() {
            Ok(password) => a.keys.add_password.set_text(&password),
            Err(e) => a.say("No password was made", &e.to_string()),
        });
        self.on(&ui.add_save, |a| a.save_added());
        for text in [&ui.add_site, &ui.add_name, &ui.add_password] {
            let app = Rc::downgrade(self);
            text.connect_activate(move |_| {
                if let Some(app) = app.upgrade() {
                    app.save_added();
                }
            });
        }
        let app = Rc::downgrade(self);
        ui.offer_name.connect_activate(move |_| {
            if let Some(app) = app.upgrade() {
                app.answer_offer(OfferAnswer::Save);
                app.set_panel(None);
            }
        });
        self.on(&ui.choose, |a| a.choose_import());
        let app = Rc::downgrade(self);
        self.window.connect_close_request(move |_| {
            if let Some(app) = app.upgrade() {
                app.clear_clipboard();
            }
            glib::Propagation::Proceed
        });
    }

    // ── The panel ───────────────────────────────────────────────────────

    /// Typing in the panel, so the pointer may not put it away.
    pub(super) fn keys_busy(&self) -> bool {
        self.panel.get() == Some(Panel::Keys)
            && gtk::prelude::GtkWindowExt::focus(&self.window)
                .is_some_and(|w| w.is::<gtk::Text>() && w.is_ancestor(&self.keys.panel))
    }

    pub(super) fn open_keys(self: &Rc<Self>) {
        if self.logins_error.borrow().is_some() {
            self.reload_logins();
        }
        self.draw_key_list();
    }

    pub(super) fn leave_keys(&self) {
        let inside = gtk::prelude::GtkWindowExt::focus(&self.window)
            .is_some_and(|w| w.is_ancestor(&self.keys.panel));
        self.keys.reset();
        if inside {
            self.focus_page();
        }
    }

    fn show_logins(self: &Rc<Self>) {
        if !self.editing.get() {
            self.keys.view(&self.keys.main);
            self.set_panel(Some(Panel::Keys));
        }
    }

    pub(super) fn draw_keys(self: &Rc<Self>, tab: &Tab) {
        let ui = &self.keys;
        let here = self.logins_for(&tab.url.borrow());
        let offer = tab.attempt.borrow().as_ref().and_then(|a| {
            let update = a.offer?;
            Some((update, a.site.clone(), a.username.clone()))
        });
        self.ui
            .keys_badge
            .set_visible(offer.is_some() || !here.is_empty());
        self.ui.keys_badge.set_label(&if offer.is_some() {
            "!".to_owned()
        } else {
            here.len().to_string()
        });

        ui.offer.set_visible(offer.is_some());
        let key = format!("{offer:?}");
        if ui.offered.replace(key.clone()) != key {
            if let Some((update, site, username)) = &offer {
                ui.offer_title.set_label(if *update {
                    "Update this password?"
                } else {
                    "Save this password?"
                });
                ui.offer_site.set_label(short_site(site));
                ui.offer_name.set_text(username);
                ui.offer_name.set_editable(!update);
            }
        }

        ui.here.set_visible(!here.is_empty());
        let key = format!("{here:?}");
        if ui.drawn_here.replace(key.clone()) != key {
            empty(&ui.here_list);
            for login in here {
                let name = if login.username.is_empty() {
                    "No username"
                } else {
                    &login.username
                };
                let image = Icon::new(icon::KEY).upcast();
                let pick = super::pick_button(image, name, short_site(&login.site));
                self.on(&pick, move |a| {
                    a.set_panel(None);
                    if let Some(tab) = a.active_tab() {
                        a.fill_in(&tab, login.id);
                    }
                });
                let row = row_box(0);
                row.add_css_class("row");
                row.append(&pick);
                ui.here_list.append(&row);
            }
        }
    }

    fn draw_key_list(self: &Rc<Self>) {
        let ui = &self.keys;
        empty(&ui.list);
        let all = self.logins.borrow().clone();
        let q = ui.find.text().trim().to_lowercase();
        let hit = |text: &str| text.to_lowercase().contains(&q);
        let mut found: Vec<&LoginInfo> = all
            .iter()
            .filter(|l| hit(&l.site) || hit(&l.username))
            .collect();
        found.sort_by_key(|l| short_site(&l.site).to_lowercase());
        for login in found.iter().take(MAX_ROWS) {
            let id = login.id;
            let secret = ui.secrets.borrow().get(&id).cloned();
            let words = row_box(8);
            words.set_hexpand(true);
            words.set_margin_start(10);
            words.append(&label(short_site(&login.site), &[]));
            words.append(&label(&login.username, &["dim", "small"]));
            let copy = row_button(
                if ui.copied.get() == id {
                    icon::CHECK
                } else {
                    icon::COPY
                },
                "Copy password",
            );
            self.on(&copy, move |a| a.use_secret(Secret::Copy(id)));
            let eye = row_button(
                icon::EYE,
                if secret.is_some() {
                    "Hide password"
                } else {
                    "Show password"
                },
            );
            self.on(&eye, move |a| {
                let shown = a.keys.secrets.borrow_mut().remove(&id).is_some();
                if shown {
                    a.draw_key_list();
                } else {
                    a.use_secret(Secret::Reveal(id));
                }
            });
            let delete = row_button(icon::CLOSE, "Delete");
            self.on(&delete, move |a| a.delete_login(id));
            let row = row_box(0);
            row.add_css_class("row");
            for part in [
                words.upcast_ref::<gtk::Widget>(),
                copy.upcast_ref(),
                eye.upcast_ref(),
                delete.upcast_ref(),
            ] {
                row.append(part);
            }
            ui.list.append(&row);
            if let Some((password, about)) = secret {
                let shown = column();
                shown.add_css_class("secret");
                let text = note(&password);
                text.set_css_classes(&["code"]);
                text.set_selectable(true);
                shown.append(&text);
                if !about.is_empty() {
                    shown.append(&note(&about));
                }
                ui.list.append(&shown);
            }
        }
        ui.find.set_visible(!all.is_empty());
        let error = self.logins_error.borrow().clone();
        let text = match &error {
            Some(e) => e.clone(),
            None if all.is_empty() => {
                "No passwords yet. Import them from your old browser, or add one.".into()
            }
            None if found.is_empty() => "No matches.".into(),
            None if found.len() > MAX_ROWS => format!(
                "Showing {MAX_ROWS} of {}. Search to narrow the list.",
                found.len()
            ),
            None => String::new(),
        };
        ui.note.set_label(&text);
        ui.note.set_visible(!text.is_empty());
        for button in [&ui.show_add, &ui.show_import] {
            button.set_sensitive(error.is_none());
        }
    }

    // ── The vault ───────────────────────────────────────────────────────

    /// Read the list again. A locked keyring is asked to open, once.
    pub(super) fn reload_logins(self: &Rc<Self>) {
        if self.read_logins() == Some(ErrorKind::PermissionDenied) {
            let app = Rc::downgrade(self);
            self.vault.unlock(move |open| {
                if let Some(app) = app.upgrade().filter(|_| open) {
                    app.read_logins();
                }
            });
        }
    }

    fn read_logins(self: &Rc<Self>) -> Option<ErrorKind> {
        let (logins, error, kind) = match self.vault.read() {
            Ok(l) => (l.infos(), None, None),
            Err(e) => (
                vec![],
                Some(format!(
                    "Your saved passwords could not be opened, so nothing will be changed. ({e})"
                )),
                Some(e.kind()),
            ),
        };
        self.logins.replace(logins);
        self.logins_error.replace(error);
        self.draw_key_list();
        self.changed();
        kind
    }

    /// Change the vault, then show the result, or say why it could not be saved.
    /// Opening a locked keyring may come in between.
    fn edit_logins<T: 'static>(
        self: &Rc<Self>,
        change: impl Fn(&mut vault::Logins) -> T + 'static,
        then: impl FnOnce(&Rc<App>, T) + 'static,
    ) {
        match self.vault.edit(&change) {
            Ok(result) => {
                self.read_logins();
                then(self, result);
            }
            Err(e) if e.kind() == ErrorKind::PermissionDenied => {
                let app = Rc::downgrade(self);
                self.vault.unlock(move |_| {
                    let Some(app) = app.upgrade() else { return };
                    let result = app.vault.edit(change);
                    app.read_logins();
                    match result {
                        Ok(result) => then(&app, result),
                        Err(e) => app.say("Your passwords could not be saved", &e.to_string()),
                    }
                });
            }
            Err(e) => {
                self.read_logins();
                self.say("Your passwords could not be saved", &e.to_string());
            }
        }
    }

    /// Logins usable on a page, those saved for exactly this address first.
    pub(super) fn logins_for(&self, url: &str) -> Vec<LoginInfo> {
        let origin = vault::origin(url);
        let mut found: Vec<LoginInfo> = self
            .logins
            .borrow()
            .iter()
            .filter(|l| vault::fits(&l.site, url))
            .cloned()
            .collect();
        found.sort_by_key(|l| Some(&l.site) != origin.as_ref());
        found
    }

    fn save_added(self: &Rc<Self>) {
        let ui = &self.keys;
        let site = vault::site(&ui.add_site.text());
        let username = ui.add_name.text().trim().to_owned();
        let password = ui.add_password.text().to_string();
        for (text, missing) in [
            (&ui.add_site, site.is_empty()),
            (&ui.add_password, password.is_empty()),
        ] {
            if missing {
                text.grab_focus();
                return;
            }
        }
        self.edit_logins(
            move |l| l.save(&site, &username, &password),
            |app, ()| app.keys.reset(),
        );
    }

    /// False when this login does not belong on the page.
    pub(super) fn fill_in(&self, tab: &Tab, id: u32) -> bool {
        let url = tab.url.borrow().clone();
        let Some(origin) = vault::origin(&url) else {
            return false;
        };
        let Some(login) = self.vault.read().ok().and_then(|l| l.get(id).cloned()) else {
            return false;
        };
        if !vault::fits(&login.site, &url) {
            return false;
        }
        tab.prompted.set(true);
        if tab.agent.in_use() {
            tab.view.set_settings(&web_settings(false));
        }
        tab.view.grab_focus();
        let data = json!({
            "origin": origin,
            "username": login.username,
            "password": login.password,
        });
        // It runs in the top document only and checks the origin again itself.
        tab.view.evaluate_javascript(
            &format!("{FILL_SCRIPT}({data})"),
            Some(WORLD),
            None,
            gio::Cancellable::NONE,
            |result| {
                if let Err(e) = result {
                    eprintln!("[logins] filling in: {}", e.message());
                }
            },
        );
        true
    }

    // ── Offering to save ────────────────────────────────────────────────

    pub(super) fn page_message(self: &Rc<Self>, tab: &Tab, message: &str) {
        if message.len() > MAX_PAGE_MESSAGE {
            return;
        }
        let Ok(FromPage {
            origin: site,
            message,
        }) = serde_json::from_str(message)
        else {
            return;
        };
        // From a page that is no longer there.
        let url = tab.url.borrow().clone();
        if vault::origin(&url).as_ref() != Some(&site) {
            return;
        }
        // An agent's typing is no reason to offer anything.
        if tab.agent.in_use() && !matches!(message, PageMsg::Edited) {
            return;
        }
        let active = tab.id == self.active.get() && !self.page_fullscreen.get();
        match message {
            PageMsg::Field => {
                if active && !tab.prompted.replace(true) && !self.logins_for(&url).is_empty() {
                    self.show_logins();
                }
            }
            PageMsg::Login { username, password } => {
                if !password.is_empty() {
                    tab.attempt.replace(Some(Attempt {
                        site,
                        username,
                        password,
                        at: Instant::now(),
                        offer: None,
                    }));
                }
            }
            PageMsg::Settled => self.settle(tab, active),
            PageMsg::Edited => tab.edited.set(true),
        }
    }

    /// The password box is gone, so the last attempt probably worked.
    fn settle(self: &Rc<Self>, tab: &Tab, active: bool) {
        let Some(mut attempt) = tab.attempt.take() else {
            return;
        };
        if attempt.offer.is_some() {
            tab.attempt.replace(Some(attempt));
            return;
        }
        let Ok(logins) = self.vault.read() else {
            return;
        };
        let known = logins.items.iter().any(|l| {
            vault::fits(&l.site, &attempt.site)
                && l.password == attempt.password
                && (l.username == attempt.username || attempt.username.is_empty())
        });
        if known || logins.never.contains(&attempt.site) || attempt.at.elapsed() > ATTEMPT_FOR {
            return;
        }
        let update = logins
            .items
            .iter()
            .any(|l| l.site == attempt.site && l.username == attempt.username);
        attempt.offer = Some(update);
        tab.attempt.replace(Some(attempt));
        self.changed();
        if active {
            self.show_logins();
        }
    }

    fn answer_offer(self: &Rc<Self>, answer: OfferAnswer) {
        let Some(tab) = self.active_tab() else { return };
        // Only what the user was asked about, not something typed since.
        let asked = tab
            .attempt
            .borrow()
            .as_ref()
            .is_some_and(|a| a.offer.is_some());
        if !asked {
            return;
        }
        let Some(attempt) = tab.attempt.take() else {
            return;
        };
        match answer {
            OfferAnswer::Save => {
                let username = self.keys.offer_name.text().trim().to_owned();
                self.edit_logins(
                    move |l| l.save(&attempt.site, &username, &attempt.password),
                    |_, ()| (),
                );
            }
            OfferAnswer::Never => {
                self.edit_logins(move |l| l.never.insert(attempt.site.clone()), |_, _| ())
            }
            OfferAnswer::Later => self.changed(),
        }
    }

    // ── Copying and showing ─────────────────────────────────────────────

    /// Copy or show a password, after the system checked who is asking.
    pub(super) fn use_secret(&self, secret: Secret) {
        let recent = self
            .verified_at
            .get()
            .is_some_and(|at| at.elapsed() < VERIFIED_FOR);
        // The end-to-end test has no password to give. Not in release builds.
        let test = cfg!(debug_assertions) && std::env::var_os("PLUTO_TEST_NO_HELLO").is_some();
        if recent || test {
            return self.release_secret(secret);
        }
        // One question at a time, so its answer is about what was asked.
        if self.keys.verifying.replace(true) {
            if matches!(secret, Secret::Agent) {
                self.agents.hello_passed(false);
            }
            return;
        }
        let app = self.weak();
        glib::spawn_future_local(async move {
            let result = verify().await;
            let Some(app) = app.upgrade() else { return };
            app.keys.verifying.set(false);
            if result == Ok(true) {
                app.verified_at.set(Some(Instant::now()));
                return app.release_secret(secret);
            }
            if matches!(secret, Secret::Agent) {
                app.agents.hello_passed(false);
            }
            if let Err(e) = result {
                app.say("Pluto could not check that it's you", &e);
            }
        });
    }

    fn release_secret(&self, secret: Secret) {
        let (Secret::Copy(id) | Secret::Reveal(id)) = secret else {
            return self.agents.hello_passed(true);
        };
        let Some(app) = self.weak().upgrade() else {
            return;
        };
        let Some(login) = self.vault.read().ok().and_then(|l| l.get(id).cloned()) else {
            return;
        };
        let ui = &self.keys;
        if matches!(secret, Secret::Reveal(_)) {
            // Not if the panel was left meanwhile.
            if self.panel.get() == Some(Panel::Keys) {
                ui.secrets
                    .borrow_mut()
                    .insert(id, (login.password, login.note));
                app.draw_key_list();
            }
            return;
        }
        // The second part asks clipboard histories to leave it out.
        let content = gdk::ContentProvider::new_union(&[
            gdk::ContentProvider::for_value(&login.password.to_value()),
            gdk::ContentProvider::for_bytes(
                "x-kde-passwordManagerHint",
                &glib::Bytes::from_static(b"secret"),
            ),
        ]);
        if let Err(e) = self.window.clipboard().set_content(Some(&content)) {
            return self.say("The password could not be copied", &e.message);
        }
        ui.clip.replace(Some(content.clone()));
        ui.copied.set(id);
        app.draw_key_list();
        after(1500, &app, move |app| {
            if app.keys.copied.get() == id {
                app.keys.copied.set(0);
                app.draw_key_list();
            }
        });
        after(CLIPBOARD_MS, &app, move |app| {
            if app.keys.clip.borrow().as_ref() == Some(&content) {
                app.clear_clipboard();
            }
        });
    }

    /// Take our password off the clipboard, if it is still there.
    fn clear_clipboard(&self) {
        let ours = self.keys.clip.take();
        let clipboard = self.window.clipboard();
        if ours.is_some() && clipboard.content() == ours {
            let _ = clipboard.set_content(None::<&gdk::ContentProvider>);
        }
    }

    // ── Deleting and importing ──────────────────────────────────────────

    fn delete_login(self: &Rc<Self>, id: u32) {
        let login = self.logins.borrow().iter().find(|l| l.id == id).cloned();
        let Some(login) = login else { return };
        let who = if login.username.is_empty() {
            "this login"
        } else {
            &login.username
        };
        let text = format!(
            "Delete the password for {who} on {}?\n\nThis cannot be undone.",
            login.site
        );
        self.ask("Delete password", &text, "Delete", move |app| {
            app.edit_logins(move |v| v.items.retain(|l| l.id != id), |_, ()| ());
        });
    }

    fn choose_import(self: &Rc<Self>) {
        self.keys.reset();
        let filter = gtk::FileFilter::new();
        filter.set_name(Some("Exported passwords (CSV)"));
        filter.add_suffix("csv");
        let filters = gio::ListStore::new::<gtk::FileFilter>();
        filters.append(&filter);
        let app = Rc::downgrade(self);
        gtk::FileDialog::builder()
            .title("Import passwords")
            .filters(&filters)
            .build()
            .open(Some(&self.window), gio::Cancellable::NONE, move |file| {
                if let (Some(app), Some(file)) = (app.upgrade(), file.ok().and_then(|f| f.path())) {
                    app.import_logins(file);
                }
            });
    }

    fn import_logins(self: &Rc<Self>, file: std::path::PathBuf) {
        let parsed = std::fs::read(&file)
            .map_err(|e| e.to_string())
            .and_then(|bytes| vault::parse_export(&bytes));
        let (rows, skipped) = match parsed {
            Ok(parsed) => parsed,
            Err(e) => return self.say("Nothing was imported", &e),
        };
        self.edit_logins(
            move |l| l.import(rows.clone(), skipped),
            move |app, done| {
                let mut text = format!("Passwords imported: {}", done.added);
                for (what, n) in [
                    ("Already in Pluto", done.known),
                    ("Differ from one you had, so both are kept", done.differing),
                    ("Left out because they have no password", done.skipped),
                ] {
                    if n > 0 {
                        text += &format!("\n{what}: {n}");
                    }
                }
                text += &format!(
                    "\n\nThe file you imported holds these passwords in plain text, where any program can read them:\n{}\n\nPermanently delete that file now?",
                    file.display()
                );
                app.ask("Passwords imported", &text, "Delete file", move |app| {
                    if let Err(e) = std::fs::remove_file(&file) {
                        app.say(
                            "The file could not be deleted",
                            &format!("Please delete it yourself.\n\n{e}"),
                        );
                    }
                });
            },
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pages_can_say_very_little() {
        let ok = |s: &str| {
            serde_json::from_str::<FromPage>(&s.replace('{', r#"{"origin":"https://a.test","#))
                .is_ok()
        };
        assert!(ok(r#"{"t":"login","username":"a","password":"b"}"#));
        assert!(ok(r#"{"t":"settled"}"#));
        assert!(ok(r#"{"t":"edited"}"#));
        for s in ["close-window", "reveal", "fill", "logins", "copy"] {
            assert!(!ok(&format!(r#"{{"t":"{s}","id":1,"text":"x"}}"#)), "{s}");
        }
        assert!(serde_json::from_str::<FromPage>(r#"{"t":"edited"}"#).is_err());
    }

    #[test]
    fn generated_passwords_are_long_and_mixed() {
        let (a, b) = (generate().unwrap(), generate().unwrap());
        assert_eq!(a.len(), 20);
        assert_ne!(a, b);
        assert!(a.contains(|c: char| c.is_ascii_digit()));
        assert!(a.contains(|c: char| c.is_ascii_uppercase()));
        assert!(a.contains(|c: char| c.is_ascii_punctuation()));
    }
}
