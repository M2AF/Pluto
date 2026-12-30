//! The password manager's behaviour: offers to save, filling, and handing out
//! passwords. Storage is in `vault.rs`; the page side in `ui/page-*.js`.

use std::cell::Cell;
use std::rc::Rc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use serde::Deserialize;
use serde_json::json;
use webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2Environment;
use webview2_com::{
    AddScriptToExecuteOnDocumentCreatedCompletedHandler, ExecuteScriptCompletedHandler,
};
use windows::core::{Result, HSTRING};
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::WindowsAndMessaging::{
    KillTimer, SetTimer, MB_DEFBUTTON2, MB_ICONINFORMATION, MB_ICONWARNING, MB_YESNO,
};
use windows::UI::Composition::ContainerVisual;

use super::{App, Cmd, Tab, TIMER_CLIPBOARD, WM_VERIFIED};
use crate::system;
use crate::vault::{self, LoginInfo};
use crate::view::{text, View};
use crate::window::Fullscreen;

/// A copied password stays on the clipboard this long.
const CLIPBOARD_MS: u32 = 45_000;
/// Windows Hello is not asked for again within this time.
const VERIFIED_FOR: Duration = Duration::from_secs(120);
/// How long after typing a password its login may still turn out to have worked.
const ATTEMPT_FOR: Duration = Duration::from_secs(180);
/// Longest page message worth reading; a login is far smaller.
const MAX_PAGE_MESSAGE: usize = 16 * 1024;

const WATCH_SCRIPT: &str = concat!(
    "(() => { 'use strict';\n",
    include_str!("../../ui/page-fields.js"),
    include_str!("../../ui/page-watch.js"),
    "})()"
);
const FILL_SCRIPT: &str = concat!(
    "(login => { 'use strict';\n",
    include_str!("../../ui/page-fields.js"),
    include_str!("../../ui/page-fill.js"),
    "})"
);

/// A login typed into a page, held until it seems to have worked.
pub(super) struct Attempt {
    pub site: String,
    pub username: String,
    password: String,
    at: Instant,
    /// Set once the user is being asked; true when it changes a saved login.
    pub offer: Option<bool>,
}

/// What to do with a password once the user has proven who they are.
#[derive(Clone, Copy)]
pub(super) enum Secret {
    Copy(u32),
    Reveal(u32),
    /// An agent asked to have a login filled in, and is waiting.
    Agent,
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
pub(super) enum OfferAnswer {
    Save,
    Later,
    Never,
}

/// Everything a web page can tell the browser. Pages are untrusted: these may
/// only ever lead to a question for the user, about the page's own site.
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

/// Create the webview of a tab, ready to load a page: one that loads before the
/// script is in place never says what is typed into it.
pub(super) fn create_page(
    env: &ICoreWebView2Environment,
    hwnd: HWND,
    profile: Option<&str>,
    visual: &ContainerVisual,
    done: impl FnOnce(Result<View>) + 'static,
) -> Result<()> {
    View::create(env, hwnd, profile, visual, move |view| {
        let view = match view {
            Ok(view) => view,
            Err(e) => return done(Err(e)),
        };
        let web = view.web.clone();
        // Shared, because the handler is lost if the call itself fails.
        let rest = Rc::new(Cell::new(Some((view, done))));
        let ready = rest.clone();
        let handler = AddScriptToExecuteOnDocumentCreatedCompletedHandler::create(Box::new(
            move |status, _| {
                if let Some((view, done)) = ready.take() {
                    done(status.map(|()| view));
                }
                Ok(())
            },
        ));
        // SAFETY: COM call on the UI thread; the string outlives it.
        let asked = unsafe {
            web.AddScriptToExecuteOnDocumentCreated(&HSTRING::from(WATCH_SCRIPT), &handler)
        };
        if let Err(e) = asked {
            if let Some((_, done)) = rest.take() {
                done(Err(e));
            }
        }
    })
}

impl App {
    pub(super) fn reload_logins(&self) {
        let (logins, error) = match self.vault.read() {
            Ok(l) => (l.infos(), None),
            Err(e) => (
                vec![],
                Some(format!(
                    "Your saved passwords could not be opened, so nothing will be changed. ({e})"
                )),
            ),
        };
        self.logins.replace(logins);
        self.logins_error.replace(error);
    }

    pub(super) fn send_logins(&self) {
        let msg = json!({
            "t": "logins",
            "items": &*self.logins.borrow(),
            "error": &*self.logins_error.borrow(),
        });
        self.to_ui(msg);
    }

    /// Change the vault and show the result, or say why it could not be saved.
    fn edit_logins<T>(&self, change: impl FnOnce(&mut vault::Logins) -> T) -> Option<T> {
        let result = self.vault.edit(change);
        self.reload_logins();
        self.send_logins();
        self.changed();
        result
            .map_err(|e| {
                self.post(Cmd::Say(format!(
                    "Your passwords could not be saved.\n\n{e}"
                )))
            })
            .ok()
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

    pub(super) fn add_login(&self, site: &str, username: &str, password: &str) {
        let site = vault::site(site);
        if !site.is_empty() && !password.is_empty() {
            self.edit_logins(|l| l.save(&site, username.trim(), password));
        }
    }

    pub(super) fn fill(&self, id: u32) {
        if let Some(tab) = self.active_tab() {
            self.fill_in(&tab, id);
        }
    }

    /// False when this login does not belong on the page.
    pub(super) fn fill_in(&self, tab: &Tab, id: u32) -> bool {
        // SAFETY: COM call on the UI thread.
        let url = text(|p| unsafe { tab.view.web.Source(p) });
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
        tab.view.focus();
        let data = json!({
            "origin": origin,
            "username": login.username,
            "password": login.password,
        });
        let done = ExecuteScriptCompletedHandler::create(Box::new(|status, _| status));
        // SAFETY: the script outlives the call. It runs in the top document only
        // and checks the origin again itself.
        unsafe {
            tab.view
                .web
                .ExecuteScript(&HSTRING::from(format!("{FILL_SCRIPT}({data})")), &done)
                .is_ok()
        }
    }

    // ── Offering to save ────────────────────────────────────────────────

    pub(super) fn page_message(&self, tab: &Tab, source: &str, message: &str) {
        if message.len() > MAX_PAGE_MESSAGE {
            return;
        }
        let (Some(site), Ok(msg)) = (vault::origin(source), serde_json::from_str(message)) else {
            return;
        };
        // An agent's typing is no reason to offer anything.
        if tab.agent.in_use() && !matches!(msg, PageMsg::Edited) {
            return;
        }
        let active = tab.id == self.active.get() && self.fullscreen.get() != Fullscreen::Page;
        match msg {
            PageMsg::Field => {
                if active && !tab.prompted.replace(true) && !self.logins_for(source).is_empty() {
                    self.to_ui(json!({ "t": "show-logins" }));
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
    fn settle(&self, tab: &Tab, active: bool) {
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
        self.push_state();
        if active {
            self.to_ui(json!({ "t": "show-logins" }));
        }
    }

    pub(super) fn answer_offer(&self, answer: OfferAnswer, username: &str) {
        let Some(tab) = self.active_tab() else { return };
        // Only what the user was asked about, not something typed since.
        if tab
            .attempt
            .borrow()
            .as_ref()
            .is_none_or(|a| a.offer.is_none())
        {
            return;
        }
        let Some(attempt) = tab.attempt.take() else {
            return;
        };
        match answer {
            OfferAnswer::Save => {
                self.edit_logins(|l| l.save(&attempt.site, username.trim(), &attempt.password));
            }
            OfferAnswer::Never => {
                self.edit_logins(|l| l.never.insert(attempt.site));
            }
            OfferAnswer::Later => self.changed(),
        }
    }

    // ── Copying and showing ─────────────────────────────────────────────

    /// Copy or show a password, after Windows Hello.
    pub(super) fn use_secret(&self, secret: Secret) {
        if !matches!(secret, Secret::Agent) {
            self.agents.hello_passed(false);
        }
        self.secret.set(Some(secret));
        let recent = self
            .verified_at
            .get()
            .is_some_and(|at| at.elapsed() < VERIFIED_FOR);
        if recent {
            self.release_secret();
        } else if let Err(e) = system::verify_user(self.hwnd, &self.verify_passed, WM_VERIFIED) {
            self.secret.set(None);
            self.agents.hello_passed(false);
            self.post(Cmd::Say(format!(
                "Windows could not check that it's you.\n\n{}",
                e.message()
            )));
        }
    }

    pub fn verified(&self) {
        if self.verify_passed.swap(false, Ordering::SeqCst) {
            self.verified_at.set(Some(Instant::now()));
            self.release_secret();
        } else {
            self.secret.set(None);
            self.agents.hello_passed(false);
        }
    }

    fn release_secret(&self) {
        let Some(secret) = self.secret.take() else {
            return;
        };
        let (Secret::Copy(id) | Secret::Reveal(id)) = secret else {
            return self.agents.hello_passed(true);
        };
        let Some(login) = self.vault.read().ok().and_then(|l| l.get(id).cloned()) else {
            return;
        };
        if matches!(secret, Secret::Reveal(_)) {
            self.to_ui(json!({
                "t": "secret", "id": id, "password": login.password, "note": login.note,
            }));
            return;
        }
        match system::copy_secret(self.hwnd, &login.password) {
            Ok(counter) => {
                self.copied.set(Some(counter));
                // SAFETY: a timer on our own window.
                unsafe {
                    SetTimer(Some(self.hwnd), TIMER_CLIPBOARD, CLIPBOARD_MS, None);
                }
                self.to_ui(json!({ "t": "copied", "id": id }));
            }
            Err(e) => self.post(Cmd::Say(format!(
                "The password could not be copied.\n\n{}",
                e.message()
            ))),
        }
    }

    /// Take our password off the clipboard, if it is still there.
    pub fn clear_clipboard(&self) {
        if let Some(counter) = self.copied.take() {
            // SAFETY: our own window's timer.
            unsafe {
                let _ = KillTimer(Some(self.hwnd), TIMER_CLIPBOARD);
            }
            system::clear_secret(self.hwnd, counter);
        }
    }

    // ── Modal parts, only from `run_commands` ───────────────────────────

    pub(super) fn delete_login(&self, id: u32) {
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
        let style = MB_YESNO | MB_ICONWARNING | MB_DEFBUTTON2;
        if self.ask("Delete password", &text, style) {
            self.edit_logins(|v| v.items.retain(|l| l.id != id));
        }
    }

    pub(super) fn import_logins(&self) {
        const TITLE: &str = "Import passwords";
        let Some(path) = system::pick_export(self.hwnd) else {
            return;
        };
        let parsed = std::fs::read(&path)
            .map_err(|e| e.to_string())
            .and_then(|bytes| vault::parse_export(&bytes));
        let (rows, skipped) = match parsed {
            Ok(parsed) => parsed,
            Err(e) => {
                self.ask(
                    TITLE,
                    &format!("Nothing was imported.\n\n{e}"),
                    MB_ICONWARNING,
                );
                return;
            }
        };
        let Some(done) = self.edit_logins(|l| l.import(rows, skipped)) else {
            return;
        };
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
            "\n\nThe file you imported holds these passwords in plain text, where any program \
             can read them:\n{}\n\nPermanently delete that file now?",
            path.display()
        );
        if self.ask(TITLE, &text, MB_YESNO | MB_ICONINFORMATION) {
            if let Err(e) = std::fs::remove_file(&path) {
                let text =
                    format!("The file could not be deleted. Please delete it yourself.\n\n{e}");
                self.ask(TITLE, &text, MB_ICONWARNING);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pages_can_say_very_little() {
        let ok = |s: &str| serde_json::from_str::<PageMsg>(s).is_ok();
        assert!(ok(r#"{"t":"login","username":"a","password":"b"}"#));
        assert!(ok(r#"{"t":"settled"}"#));
        assert!(ok(r#"{"t":"edited"}"#));
        for s in [
            "close-window",
            "reveal",
            "fill",
            "logins",
            "copy",
            "navigate",
        ] {
            assert!(!ok(&format!(r#"{{"t":"{s}","id":1,"text":"x"}}"#)), "{s}");
        }
    }
}
