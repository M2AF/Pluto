//! The update button, the default-browser button, and bringing the open tabs
//! back after a restart. An update is the release's own package: checked here,
//! then installed by the system, which asks for the user's password.

use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::OnceLock;
use std::time::Duration;

use gtk::prelude::*;
use gtk::{gio, glib};
use serde::{Deserialize, Serialize};
use webkit::soup;
use webkit::soup::prelude::*;

use super::{after, App, START_URL};
use crate::chrome::{label, note, row_box, text_button};
use crate::release::{newer, source, Outcome, Release, BY_HAND, MAX_PROGRAM, MAX_REPLY, VERSION};
use crate::stage::{Layer, Stage};

/// Late enough not to slow the start down.
const FIRST_CHECK_MS: u64 = 10_000;
const CHECK_EVERY: Duration = Duration::from_secs(24 * 60 * 60);
const DESKTOP_FILE: &str = "dev.pluto.Browser.desktop";
const INSTALLED: &str = "/usr/bin/pluto";
/// Installs the update. Fedora and Bazzite have none, so there it is by hand.
const APT: &str = "/usr/bin/apt-get";

#[derive(Clone, Default)]
enum Step {
    #[default]
    Idle,
    Checking,
    Latest,
    Available(Release),
    Downloading(Release, usize),
    Installing(Release),
    /// In place; the next start runs it.
    Ready(Release),
    /// With the release that could not be installed, or none if checking failed.
    Failed(Option<Release>, String),
}

#[derive(Default)]
pub struct Updater {
    stage: RefCell<Step>,
    /// "Later" lasts until the next look for updates.
    later: Cell<bool>,
}

pub struct Ui {
    update: gtk::Button,
    note: gtk::Label,
    default: gtk::Button,
    pub card_layer: Rc<Layer>,
    card_text: gtk::Label,
    card_go: gtk::Button,
    card_later: gtk::Button,
}

impl Ui {
    pub fn new(stage: &Stage, tabs_panel: &gtk::Box) -> Self {
        let update = text_button("", &["quiet"]);
        let note = note("");
        note.set_visible(false);
        let default = text_button("Make Pluto the default browser", &["quiet"]);
        default.set_visible(false);
        tabs_panel.append(&update);
        tabs_panel.append(&note);
        tabs_panel.append(&default);

        let card = super::agent_ui::card();
        let card_text = label("", &["strong"]);
        card_text.set_max_width_chars(60);
        card_text.set_margin_end(8);
        let card_go = text_button("", &["action", "go"]);
        let card_later = text_button("Later", &["action"]);
        card.append(&card_text);
        let buttons = row_box(6);
        for b in [&card_go, &card_later] {
            b.set_focus_on_click(false);
            buttons.append(b);
        }
        card.append(&buttons);
        let card_layer = stage.add_layer(&card, vec![(card.clone().upcast(), 16.0)], 0.2);
        Self {
            update,
            note,
            default,
            card_layer,
            card_text,
            card_go,
            card_later,
        }
    }
}

/// `reopen.json`: the tabs to bring back after an update.
#[derive(Default, Serialize, Deserialize)]
struct Reopen {
    urls: Vec<String>,
    active: usize,
}

/// The release's file for this system.
fn ours(name: &str, version: &str) -> bool {
    let arch = match std::env::consts::ARCH {
        "x86_64" => "amd64",
        "aarch64" => "arm64",
        other => other,
    };
    name == format!("pluto_{version}_{arch}.deb")
}

/// Fetch `url`, no more than `most` bytes. `progress` hears how many arrived.
async fn get(url: &str, most: usize, progress: impl Fn(usize)) -> Outcome<(u32, Vec<u8>)> {
    let offline = |e: glib::Error| format!("GitHub could not be reached. ({})", e.message());
    let session = soup::Session::new();
    session.set_user_agent("Pluto");
    session.set_timeout(60);
    let message = soup::Message::new("GET", url).map_err(|e| e.to_string())?;
    let stream = session
        .send_future(&message, glib::Priority::DEFAULT)
        .await
        .map_err(offline)?;
    let mut all = Vec::new();
    loop {
        let part = stream
            .read_bytes_future(256 * 1024, glib::Priority::DEFAULT)
            .await
            .map_err(offline)?;
        if part.is_empty() {
            return Ok((message.status_code(), all));
        }
        all.extend_from_slice(&part);
        if all.len() > most {
            return Err("The update is too large to be right.".into());
        }
        progress(all.len());
    }
}

async fn check() -> Outcome<Option<Release>> {
    let (latest, downloads) = source();
    match get(&latest, MAX_REPLY, |_| ()).await? {
        (200, reply) => newer(&reply, VERSION, &downloads, ours),
        // Nothing released yet.
        (404, _) => Ok(None),
        (status, _) => Err(format!(
            "GitHub did not answer as expected. (HTTP {status})"
        )),
    }
}

/// Download the package and check it. Into a folder only this user can change.
async fn download(release: &Release, progress: impl Fn(usize)) -> Outcome<PathBuf> {
    let size = release.size.max(1);
    let (status, package) = get(&release.url, MAX_PROGRAM, move |got| {
        progress((got * 100 / size).min(100));
    })
    .await?;
    if status != 200 {
        return Err(format!(
            "GitHub did not answer as expected. (HTTP {status})"
        ));
    }
    let package = glib::Bytes::from_owned(package);
    let hash = glib::compute_checksum_for_bytes(glib::ChecksumType::Sha256, &package);
    if hash.as_deref() != Some(release.sha256.as_str()) {
        return Err("The download was damaged, so nothing was changed. Try again.".into());
    }
    let dir = glib::mkdtemp(std::env::temp_dir().join("pluto-update-XXXXXX"))
        .ok_or("The update could not be saved.")?;
    let file = dir.join(format!("pluto_{}.deb", release.version));
    std::fs::write(&file, &package).map_err(|e| format!("The update could not be saved. ({e})"))?;
    Ok(file)
}

/// Have the system install the package, which asks the user for a password.
async fn install(package: &std::path::Path) -> Outcome<()> {
    let by_hand = format!("Download it by hand: {BY_HAND}");
    let command = ["pkexec", "apt-get", "install", "--yes"].map(std::ffi::OsStr::new);
    let command: Vec<_> = command.into_iter().chain([package.as_os_str()]).collect();
    let child =
        gio::Subprocess::newv(&command, gio::SubprocessFlags::STDOUT_SILENCE).map_err(|e| {
            format!(
                "The update could not be installed ({}). {by_hand}",
                e.message()
            )
        })?;
    child
        .wait_future()
        .await
        .map_err(|e| e.message().to_owned())?;
    match child.has_exited().then(|| child.exit_status()) {
        Some(0) => Ok(()),
        Some(126) => Err("The update was not installed, because you did not allow it.".into()),
        Some(127) => Err(format!(
            "The system could not ask for your permission. {by_hand}"
        )),
        code => Err(format!(
            "The update could not be installed ({}). {by_hand}",
            code.map_or("stopped".into(), |c| format!("error {c}"))
        )),
    }
}

// ── Restarting ──────────────────────────────────────────────────────────

static PROGRAM: OnceLock<PathBuf> = OnceLock::new();
static RESTART: OnceLock<()> = OnceLock::new();

/// Once replaced, a program no longer knows where it was.
pub fn remember_self() {
    if let Ok(exe) = std::env::current_exe() {
        let _ = PROGRAM.set(exe);
    }
}

pub fn restart_if_asked() {
    use std::os::unix::process::CommandExt;
    if let (Some(()), Some(program)) = (RESTART.get(), PROGRAM.get()) {
        // In this process's place, so that it is gone when the new one looks for
        // a Pluto that is already running.
        let e = std::process::Command::new(program).exec();
        eprintln!("[update] could not start {}: {e}", program.display());
    }
}

/// The package system only takes care of the program it installed.
fn updatable() -> bool {
    let test = cfg!(debug_assertions) && std::env::var_os("PLUTO_UPDATE_SERVER").is_some();
    let packaged = PROGRAM.get().is_some_and(|p| p.as_os_str() == INSTALLED);
    test || packaged && std::path::Path::new(APT).exists()
}

/// Pluto as the desktop knows it, if it is installed.
fn as_installed() -> Option<gio::AppInfo> {
    gio::AppInfo::all_for_type("x-scheme-handler/https")
        .into_iter()
        .find(|a| a.id().as_deref() == Some(DESKTOP_FILE))
}

impl App {
    pub(super) fn wire_updates(self: &Rc<Self>) {
        self.on(&self.update_ui.update, |a| a.click_update());
        self.on(&self.update_ui.card_go, |a| a.click_update());
        self.on(&self.update_ui.card_later, |a| {
            a.updater.later.set(true);
            a.draw_cards();
        });
        self.on(&self.update_ui.default, |a| a.become_default());
        self.draw_update();
    }

    pub(super) fn start_updates(self: &Rc<Self>) {
        fn look(app: &Rc<App>) {
            if app.settings.borrow().check_for_updates {
                app.check_for_update(false);
            }
        }
        if !updatable() {
            return;
        }
        let app = Rc::downgrade(self);
        after(FIRST_CHECK_MS, self, move |a| {
            look(a);
            glib::timeout_add_local(CHECK_EVERY, move || match app.upgrade() {
                Some(app) => {
                    look(&app);
                    glib::ControlFlow::Continue
                }
                None => glib::ControlFlow::Break,
            });
        });
    }

    fn set_stage(self: &Rc<Self>, stage: Step) {
        self.updater.stage.replace(stage);
        self.draw_update();
    }

    fn click_update(self: &Rc<Self>) {
        let stage = self.updater.stage.borrow().clone();
        match stage {
            Step::Available(release) | Step::Failed(Some(release), _) => {
                self.download_update(release);
            }
            Step::Ready(_) => self.restart_to_update(),
            Step::Idle | Step::Latest | Step::Failed(None, _) => self.check_for_update(true),
            _ => {}
        }
    }

    /// `asked`: the user wants to see the answer, even a failure.
    fn check_for_update(self: &Rc<Self>, asked: bool) {
        let before = self.updater.stage.borrow().clone();
        if matches!(
            before,
            Step::Checking | Step::Downloading(..) | Step::Installing(_) | Step::Ready(_)
        ) {
            return;
        }
        self.updater.later.set(false);
        self.set_stage(Step::Checking);
        let app = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let result = check().await;
            let Some(app) = app.upgrade() else { return };
            app.set_stage(match result {
                Ok(Some(_)) if !updatable() => Step::Failed(
                    None,
                    format!("A newer Pluto is out. This one cannot update itself, so get it by hand: {BY_HAND}"),
                ),
                Ok(Some(release)) => Step::Available(release),
                Ok(None) if asked => Step::Latest,
                Ok(None) => Step::Idle,
                Err(why) if asked => Step::Failed(None, why),
                Err(why) => {
                    eprintln!("[update] {why}");
                    before
                }
            });
        });
    }

    fn download_update(self: &Rc<Self>, release: Release) {
        self.set_stage(Step::Downloading(release.clone(), 0));
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let (app, of) = (weak.clone(), release.clone());
            let last = Cell::new(0);
            let result = download(&release, move |percent| {
                if last.replace(percent) != percent {
                    if let Some(app) = app.upgrade() {
                        app.set_stage(Step::Downloading(of.clone(), percent));
                    }
                }
            })
            .await;
            let result = match result {
                Ok(package) => {
                    if let Some(app) = weak.upgrade() {
                        app.set_stage(Step::Installing(release.clone()));
                    }
                    let result = install(&package).await;
                    if let Some(dir) = package.parent() {
                        let _ = std::fs::remove_dir_all(dir);
                    }
                    result
                }
                Err(e) => Err(e),
            };
            if let Some(app) = weak.upgrade() {
                app.set_stage(match result {
                    Ok(()) => Step::Ready(release),
                    Err(why) => Step::Failed(Some(release), why),
                });
            }
        });
    }

    fn draw_update(self: &Rc<Self>) {
        let ui = &self.update_ui;
        let stage = self.updater.stage.borrow().clone();
        let (text, clickable) = match &stage {
            Step::Idle => (format!("Pluto {VERSION} · Check for updates"), true),
            Step::Checking => ("Checking for updates…".into(), false),
            Step::Latest => (format!("Pluto {VERSION} is up to date"), true),
            Step::Available(r) => (format!("Update to Pluto {}", r.version), true),
            Step::Downloading(r, percent) => (
                format!("Downloading Pluto {} · {percent}%", r.version),
                false,
            ),
            Step::Installing(r) => (format!("Installing Pluto {}…", r.version), false),
            Step::Ready(_) => ("Restart to finish updating".into(), true),
            Step::Failed(Some(r), _) => (format!("Try again to update to {}", r.version), true),
            Step::Failed(None, _) => ("Check for updates again".into(), true),
        };
        ui.update.set_label(&text);
        ui.update.set_sensitive(clickable);
        let wanted = matches!(stage, Step::Available(_) | Step::Ready(_));
        for widget in [&ui.update, &self.ui.tabs] {
            if wanted {
                widget.add_css_class("wanted");
            } else {
                widget.remove_css_class("wanted");
            }
        }
        let why = match &stage {
            Step::Failed(_, why) => why.as_str(),
            _ => "",
        };
        ui.note.set_label(why);
        ui.note.set_visible(!why.is_empty());

        let (line, action) = match &stage {
            Step::Available(r) => (format!("Pluto {} is available", r.version), "Update"),
            Step::Downloading(..) | Step::Installing(_) => (text, ""),
            Step::Ready(r) => (format!("Pluto {} is ready", r.version), "Restart"),
            Step::Failed(Some(_), why) => (why.clone(), "Try again"),
            _ => (String::new(), ""),
        };
        ui.card_text.set_label(&line);
        ui.card_text.set_tooltip_text(Some(&line));
        ui.card_go.set_label(action);
        ui.card_go.set_visible(!action.is_empty());
        self.draw_cards();
    }

    pub(super) fn update_card_wanted(&self) -> bool {
        !self.updater.later.get() && !self.update_ui.card_text.label().is_empty()
    }

    // ── Default browser ─────────────────────────────────────────────────

    pub(super) fn check_default(&self) {
        let is_default = |kind: &str| {
            gio::AppInfo::default_for_type(kind, false)
                .is_some_and(|a| a.id().as_deref() == Some(DESKTOP_FILE))
        };
        let done = is_default("x-scheme-handler/http") && is_default("x-scheme-handler/https");
        self.update_ui
            .default
            .set_visible(!done && as_installed().is_some());
    }

    fn become_default(self: &Rc<Self>) {
        let Some(pluto) = as_installed() else { return };
        for kind in ["x-scheme-handler/http", "x-scheme-handler/https"] {
            if let Err(e) = pluto.set_as_default_for_type(kind) {
                return self.say("Pluto is not the default browser", e.message());
            }
        }
        self.check_default();
        self.toast("Pluto is now your default browser.");
    }

    // ── Restarting ──────────────────────────────────────────────────────

    fn reopen_file(&self) -> PathBuf {
        self.store.dir().join("reopen.json")
    }

    fn restart_to_update(self: &Rc<Self>) {
        // Agents' tabs belong to another profile, and to work that ends here.
        let edited = |t: &Rc<super::Tab>| !t.agent.own && t.edited.get();
        if self.is_downloading() || self.tabs.borrow().iter().any(edited) {
            self.ask(
                "Restart to update",
                "Something you typed into a page, or a download that is still running, will be lost.\n\nRestart Pluto now?",
                "Restart",
                |app| app.restart_now(),
            );
        } else {
            self.restart_now();
        }
    }

    fn restart_now(&self) {
        let mut tabs = self.tabs.borrow().clone();
        tabs.retain(|t| !t.agent.own);
        let url = |t: &Rc<super::Tab>| match t.url.borrow().clone() {
            url if url.is_empty() => START_URL.into(),
            url => url,
        };
        let reopen = Reopen {
            urls: tabs.iter().map(url).collect(),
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
            return self.say("Restart to update", &text);
        }
        let _ = RESTART.set(());
        self.window.close();
    }

    /// Open the tabs asked for, after those that were open before an update.
    pub(super) fn open_first(self: &Rc<Self>, urls: &[&String]) {
        let file = self.reopen_file();
        let mut reopen: Reopen = std::fs::read(&file)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();
        // Gone before anything opens, so a page that crashes is not brought back.
        let _ = std::fs::remove_file(file);
        if !urls.is_empty() {
            reopen.urls.extend(urls.iter().map(|u| u.to_string()));
            reopen.active = reopen.urls.len() - 1;
        }
        if reopen.urls.is_empty() {
            reopen.urls.push(START_URL.into());
        }
        let last = reopen.active.min(reopen.urls.len() - 1);
        // A tab opens right after the active one, so those behind it go in reverse.
        let (before, after) = reopen.urls.split_at(last + 1);
        for url in before {
            self.open(url, true);
        }
        for url in after.iter().rev() {
            self.open(url, false);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_this_systems_package_will_do() {
        assert!(!ours("Pluto.exe", "1.2.3"));
        assert!(!ours("pluto_1.2.4_amd64.deb", "1.2.3"));
        #[cfg(target_arch = "x86_64")]
        assert!(ours("pluto_1.2.3_amd64.deb", "1.2.3"));
    }
}
