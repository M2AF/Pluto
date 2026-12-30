//! What the agents' side needs from WebKitGTK and the desktop. The Windows build
//! has its own file with the same functions, `src/app/agent/webview2.rs`.
//!
//! WebKitGTK offers no developer tools in-process, only over a port that any
//! program could use. So pages are read and worked by a script of ours in a
//! world of its own (`page.js`), which the page can neither see nor change.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, Instant};

use gtk::glib::translate::ToGlibPtr;
use gtk::prelude::*;
use gtk::{gdk, gdk_pixbuf, gio, glib};
use serde_json::{json, Value};
use webkit::javascriptcore as jsc;
use webkit::prelude::*;

use super::debug::{keep, measured, Message, Recorder, Request, MOST_MESSAGES, MOST_REQUESTS};
use super::page::{fenced, GONE, LONGEST_SHOT};
use super::{host_of, plain, Answer, Call, InUse, Kind, Outcome, TabState};
use crate::app::{after, App, Tab};
use crate::pages::Pages;
use crate::task::{oneshot, Receiver, Sender};

const SCRIPT: &str = concat!(
    "globalThis.pluto ??= Object.setPrototypeOf(\n",
    include_str!("page.js"),
    ",\n",
    include_str!("../../../ui/agent-page.js"),
    ")\n"
);
const WORLD: &str = "PlutoAgents";
const CONSOLE: &str = "plutoConsole";
const LIMIT: Duration = Duration::from_secs(30);
/// A message box the page opens holds the answer back until it is closed.
const ACT_LIMIT: Duration = Duration::from_secs(310);
const HIDDEN: &str =
    "It is not visible, so it cannot be used. Something may have to be opened first.";

/// For a new webview. WebKitGTK forgets a world, and with it what page.js knows
/// of the page, unless something is registered in it.
pub fn keep_world(content: &webkit::UserContentManager) {
    content.register_script_message_handler("plutoAgents", Some(WORLD));
}

/// Kept with each tab.
#[derive(Default)]
pub struct State {
    /// What to answer the next file picker with, and whom to tell.
    file: RefCell<Option<(PathBuf, Sender<()>)>>,
}

/// Kept with what is recorded of a tab.
pub struct Recording {
    start: Instant,
    next: Cell<u32>,
    resources: RefCell<HashMap<String, webkit::WebResource>>,
    /// What scripts were answered, which WebKitGTK does not keep.
    answers: RefCell<HashMap<String, String>>,
}

impl Default for Recording {
    fn default() -> Self {
        Self {
            start: Instant::now(),
            next: Cell::new(1),
            resources: RefCell::default(),
            answers: RefCell::default(),
        }
    }
}

/// Year, month, day, hour, minute, second.
pub fn local_time() -> [u16; 6] {
    glib::DateTime::now_local().map_or([0; 6], |t| {
        [
            t.year(),
            t.month(),
            t.day_of_month(),
            t.hour(),
            t.minute(),
            t.second(),
        ]
        .map(|n| n as u16)
    })
}

impl TabState {
    /// Remember why a page did not load, for whoever asked for it.
    pub fn load_failed(&self, error: &glib::Error) {
        // A download or a newer navigation takes over from this one.
        let replaced = error.matches(webkit::NetworkError::Cancelled)
            || error.matches(webkit::PolicyError::FrameLoadInterruptedByPolicyChange);
        if self.own && !replaced {
            self.note(format!(
                "The page did not load properly ({}).",
                plain(error.message(), 200)
            ));
        }
    }

    /// Answer a file picker the page opened. False leaves it to the user.
    pub fn file_picker(&self, request: &webkit::FileChooserRequest) -> bool {
        if let Some((path, done)) = self.engine.file.take() {
            request.select_files(&[&*path.to_string_lossy()]);
            done.send(());
            return true;
        }
        if self.in_use() {
            request.cancel();
            self.note("The page opened a file picker. Use the upload tool instead.".into());
            return true;
        }
        false
    }
}

/// Closes a page's question when its answer never comes, so the page goes on.
struct Held(webkit::ScriptDialog);

impl Drop for Held {
    fn drop(&mut self) {
        self.0.close();
    }
}

impl Tab {
    /// Where the tab is. Not what the view says while it asks for another page.
    pub(super) fn source(&self) -> String {
        self.url.borrow().clone()
    }

    /// Goes before every script. What an agent may do depends on the site, so the
    /// page itself must be of the site it is taken for when the script gets there.
    fn only_here(&self) -> String {
        match host_of(&self.url.borrow()) {
            Some(host) => format!(
                "if (location.hostname.replace(/\\.$/, '') !== {}) throw new Error('Another page is loading. Try again.');\n",
                json!(host)
            ),
            None => String::new(),
        }
    }

    fn pages(&self) -> Option<Pages> {
        self.view.parent().and_downcast()
    }

    pub(super) fn draw(&self, on: bool) {
        if let Some(pages) = self.pages() {
            pages.set_working(&self.view, on);
        }
    }

    pub(super) fn go_to(&self, url: &str) {
        self.view.load_uri(url);
    }

    /// Back, forward or reload.
    pub(super) fn travel(&self, action: &str) -> Outcome<()> {
        match action {
            "back" => self.view.go_back(),
            "forward" => self.view.go_forward(),
            "reload" => self.view.reload(),
            _ => return Err("`action` is back, forward or reload.".into()),
        }
        Ok(())
    }
}

/// Whether this is a complete script. The function of the crate panics when there
/// is nothing wrong with it (javascriptcore6 0.6.0).
fn fits(code: &str) -> bool {
    let context = jsc::Context::new();
    // SAFETY: the pointers are valid during the call, and it takes no address for
    // the exception when it is given none.
    let result = unsafe {
        jsc::ffi::jsc_context_check_syntax(
            context.to_glib_none().0,
            code.as_ptr().cast(),
            code.len() as isize,
            jsc::ffi::JSC_CHECK_SYNTAX_MODE_SCRIPT,
            c"".as_ptr(),
            1,
            std::ptr::null_mut(),
        )
    };
    result == jsc::ffi::JSC_CHECK_SYNTAX_RESULT_SUCCESS
}

/// What a script gave, or what it threw.
fn value_of(result: Result<jsc::Value, glib::Error>) -> Outcome<Value> {
    let value = result.map_err(|e| e.message().to_owned())?;
    Ok(value
        .to_json(0)
        .and_then(|j| serde_json::from_str(&j).ok())
        .unwrap_or_default())
}

impl App {
    pub(super) fn agents_dir(&self) -> PathBuf {
        self.store.dir().join("Agents")
    }

    pub(super) fn agents_allowed(&self) -> bool {
        self.settings.borrow().allow_agents
    }

    pub(super) fn agents_ask_in_app(&self) -> bool {
        self.settings.borrow().agents_ask_in_app
    }

    pub(super) fn save_agents_allowed(&self, on: bool) {
        self.settings.borrow_mut().allow_agents = on;
        self.store.save_settings(&self.settings.borrow());
    }

    pub(super) fn tell_user(&self, text: String) {
        self.say("AI agents", &text);
    }

    pub(super) fn copy_text(&self, text: &str) {
        self.window.clipboard().set_text(text);
    }

    pub(super) fn open_folder(&self, dir: &Path) {
        self.open_path(dir);
    }

    /// The user is looking at something else, so let the desktop tell them.
    pub(super) fn call_attention(&self) {
        let ask = self.agents.asks.borrow().back().cloned();
        let (Some(ask), Some(application), false) =
            (ask, self.window.application(), self.window.is_active())
        else {
            return;
        };
        let note = gio::Notification::new("Pluto");
        note.set_body(Some(&ask.text));
        application.send_notification(Some("agent"), &note);
    }

    pub(super) fn set_agent_timer(&self) {
        if let Some(old) = self.agent_timer.take() {
            old.remove();
        }
        let Some(due) = self.agents.tasks.next_due() else {
            return;
        };
        let weak = self.weak();
        // Rounded up, or it would come a moment too early and be set again.
        let due = due + Duration::from_millis(1);
        self.agent_timer
            .replace(Some(glib::timeout_add_local_once(due, move || {
                if let Some(app) = weak.upgrade() {
                    app.agent_timer.take();
                    app.agent_timer();
                }
            })));
    }

    pub(super) async fn new_agent_tab(self: &Rc<Self>, url: &str) -> Option<u32> {
        let tab = self.open_as(url, false, true);
        tab.loading.set(true);
        Some(tab.id)
    }

    pub(super) fn close_soon(self: &Rc<Self>, id: u32) {
        after(0, self, move |app| app.close(id));
    }

    /// Have a tab that is out of sight work as if it were in view.
    pub(super) fn draw_unseen(&self, tab: &Tab) {
        tab.draw(true);
    }

    /// A question or message from a page. False leaves it to WebKit, which shows
    /// it to the user over the page.
    pub(in crate::app) fn page_asks(
        self: &Rc<Self>,
        tab: &Rc<Tab>,
        dialog: &webkit::ScriptDialog,
    ) -> bool {
        use webkit::ScriptDialogType::{Alert, BeforeUnloadConfirm};
        if !tab.agent.own && !tab.agent.in_use() {
            return false;
        }
        let kind = dialog.dialog_type();
        if kind == BeforeUnloadConfirm {
            dialog.confirm_set_confirmed(true);
            return true;
        }
        let message = plain(&dialog.message().unwrap_or_default(), 300);
        if kind == Alert && tab.agent.in_use() {
            tab.agent
                .note(format!("The page showed a message: {message}"));
            return true;
        }
        let held = Held(dialog.clone());
        let host = host_of(&tab.url.borrow()).unwrap_or_default();
        let (app, tab) = (self.clone(), tab.clone());
        self.agents.tasks.spawn(async move {
            let who = format!("{host} asks");
            let limit = Duration::from_secs(300);
            let ask = app.ask_user(Kind::Dialog, &host, &message, &who, false, tab.id, limit);
            let yes = matches!(ask.await, Some(Answer::Yes | Answer::Always));
            match kind {
                webkit::ScriptDialogType::Confirm => held.0.confirm_set_confirmed(yes),
                webkit::ScriptDialogType::Prompt if yes => {
                    let text = held.0.prompt_get_default_text().unwrap_or_default();
                    held.0.prompt_set_text(&text);
                }
                _ => {}
            }
            let how = if yes { "agreed" } else { "said no" };
            tab.agent
                .note(format!("The page asked: {message} The user {how}."));
        });
        true
    }

    // ── Scripts ─────────────────────────────────────────────────────────

    async fn answer_in<T>(
        &self,
        limit: Duration,
        ask: impl FnOnce(Sender<Result<T, glib::Error>>),
    ) -> Outcome<Result<T, glib::Error>> {
        let (answer, waiting): (_, Receiver<_>) = oneshot();
        ask(answer);
        match self.agents.tasks.within(limit, waiting).await {
            Some(Some(result)) => Ok(result),
            Some(None) => Err("The page went away.".into()),
            None => Err("The page did not respond.".into()),
        }
    }

    /// Run a function of page.js or agent-page.js, such as `text()`.
    pub(super) async fn page(&self, tab: &Tab, call: &str) -> Outcome<Value> {
        self.page_within(tab, call, LIMIT).await
    }

    async fn page_within(&self, tab: &Tab, call: &str, limit: Duration) -> Outcome<Value> {
        let body = format!(
            "try {{ {} {SCRIPT}\nreturn {{ ok: (await pluto.{call}) ?? null }} }} catch (e) {{ return {{ error: String(e?.message ?? e) }} }}",
            tab.only_here()
        );
        let result = self
            .answer_in(limit, |answer| {
                tab.view.call_async_javascript_function(
                    &body,
                    None,
                    Some(WORLD),
                    None,
                    gio::Cancellable::NONE,
                    move |r| answer.send(r),
                );
            })
            .await?;
        let mut value = value_of(result)?;
        match value["error"].as_str() {
            Some("GONE") => Err(GONE.into()),
            Some(e) => Err(e.into()),
            None => Ok(value["ok"].take()),
        }
    }

    /// The same for a function about one element.
    pub(super) async fn on_node(
        &self,
        tab: &Tab,
        node: i64,
        function: &str,
        args: Vec<Value>,
    ) -> Outcome<Value> {
        let args: String = args.iter().map(|a| format!(", {a}")).collect();
        self.page(tab, &format!("{function}(pluto.node({node}){args})"))
            .await
    }

    /// For what makes the page do something, which may end it before it answers.
    async fn act(&self, tab: &Tab, call: &str) -> Outcome<()> {
        let doc = tab.agent.doc.get();
        match self.page_within(tab, call, ACT_LIMIT).await {
            Ok(done) => match done["error"].as_str() {
                Some(error) => Err(error.into()),
                None => Ok(()),
            },
            Err(_) if tab.agent.doc.get() != doc || self.tab(tab.id).is_none() => Ok(()),
            Err(e) => Err(e),
        }
    }

    // ── Looking ─────────────────────────────────────────────────────────

    /// The accessibility nodes of the page, and of the frames in it by the element
    /// that holds them.
    pub(super) async fn outline(
        &self,
        tab: &Tab,
    ) -> Outcome<(Vec<Value>, HashMap<i64, Vec<Value>>)> {
        let mut all = self.page(tab, "outline()").await?;
        let list = |v: Value| match v {
            Value::Array(nodes) => nodes,
            _ => vec![],
        };
        let nodes = list(all["nodes"].take());
        let mut frames = HashMap::new();
        if let Value::Object(inner) = all["frames"].take() {
            for (id, nodes) in inner {
                frames.insert(id.parse().unwrap_or_default(), list(nodes));
            }
        }
        Ok((nodes, frames))
    }

    /// The page as a JPEG in base64, one pixel per CSS pixel.
    pub(super) async fn draw_page(&self, tab: &Tab, full: bool) -> Outcome<String> {
        let size = self.page(tab, "size()").await?;
        let region = if full {
            webkit::SnapshotRegion::FullDocument
        } else {
            webkit::SnapshotRegion::Visible
        };
        let picture = self
            .answer_in(LIMIT, |answer| {
                tab.view.snapshot(
                    region,
                    webkit::SnapshotOptions::empty(),
                    gio::Cancellable::NONE,
                    move |r| answer.send(r),
                );
            })
            .await?
            .map_err(|e| format!("The page could not be drawn ({}).", e.message()))?;
        jpeg(&picture, size[0].as_i64().unwrap_or(0) as i32)
            .map(|bytes| glib::base64_encode(&bytes).into())
            .ok_or("The page could not be drawn.".into())
    }

    // ── Acting ──────────────────────────────────────────────────────────

    /// Scroll an element into view and say where its middle is.
    pub(super) async fn place(&self, tab: &Tab, node: i64) -> Outcome<(f64, f64)> {
        let at = self.page(tab, &format!("place({node})")).await?;
        at[0].as_f64().zip(at[1].as_f64()).ok_or(HIDDEN.into())
    }

    /// Outline what is about to be used, if the user can see it.
    pub(super) async fn point_out(&self, tab: &Tab, node: i64) {
        if tab.id == self.active.get() && tab.hidden_since.get().is_none() {
            let _ = self.page(tab, &format!("pointOut({node})")).await;
            self.nap(350).await;
        }
    }

    /// What a click would land on: something covering the element that is meant,
    /// and why the user should be asked first, or null.
    pub(super) async fn aim(
        &self,
        tab: &Tab,
        node: Option<i64>,
        (x, y): (f64, f64),
    ) -> Outcome<(Option<String>, Value)> {
        let mut aim = self
            .page(tab, &format!("aim({}, {x}, {y})", node.unwrap_or(0)))
            .await?;
        if let Some(by) = aim["by"].as_str() {
            return Ok((Some(by.to_owned()), Value::Null));
        }
        let risk = aim["risk"].take();
        if risk["kind"] == "frame" {
            return Err(format!(
                "That part of the page comes from {}. Pluto for Linux cannot click in there. Use ask_user to have the user do it.",
                risk["label"].as_str().filter(|l| !l.is_empty()).unwrap_or("another site")
            ));
        }
        Ok((None, risk))
    }

    pub(super) async fn point_at(&self, tab: &Tab, (x, y): (f64, f64)) -> Outcome<()> {
        self.page(tab, &format!("point({x}, {y}) && null"))
            .await
            .map(drop)
    }

    pub(super) async fn click_at(
        &self,
        tab: &Tab,
        (x, y): (f64, f64),
        button: &str,
        double: bool,
    ) -> Outcome<()> {
        if !matches!(button, "left" | "right") {
            return Err(
                "Only the left and right button work here. Use `open` for a link's address.".into(),
            );
        }
        self.act(tab, &format!("press({x}, {y}, '{button}', {double})"))
            .await
    }

    /// Type into what has the keyboard.
    pub(super) async fn insert_text(&self, tab: &Tab, text: &str) -> Outcome<()> {
        self.act(tab, &format!("insert({})", json!(text))).await
    }

    /// `modifiers`: 1 Alt, 2 Ctrl, 4 Win, 8 Shift.
    pub(super) async fn key(&self, tab: &Tab, key: &str, modifiers: u32) -> Outcome<()> {
        let (key, code, vk, mut text) = super::page::key_code(key).ok_or_else(|| {
            format!("Unknown key: {key}. Use names such as Enter, ArrowDown or a.")
        })?;
        // With Ctrl, Alt or Win a letter is a command, not text.
        if modifiers & 7 != 0 {
            text.clear();
        }
        let press = json!({
            "key": key, "code": code, "vk": vk, "text": text,
            "alt": modifiers & 1 != 0, "ctrl": modifiers & 2 != 0,
            "meta": modifiers & 4 != 0, "shift": modifiers & 8 != 0,
        });
        self.act(tab, &format!("strike({press})")).await
    }

    /// The file field an element is or belongs to.
    pub(super) async fn file_field(&self, tab: &Tab, node: i64) -> Outcome<Option<String>> {
        let field = self.page(tab, &format!("fileOf({node})")).await?;
        Ok(field.as_str().map(str::to_owned))
    }

    /// Have the page open its file picker, and answer that.
    pub(super) async fn put_file(&self, tab: &Tab, field: String, path: &Path) -> Outcome<()> {
        let (done, picked) = oneshot();
        tab.agent.engine.file.replace(Some((path.to_owned(), done)));
        let asked = self.act(tab, &format!("pickFile({field})")).await;
        let wait = Duration::from_secs(5);
        let picked = self.agents.tasks.within(wait, picked).await.flatten();
        // Never left behind for a picker the user opens later.
        tab.agent.engine.file.take();
        asked?;
        picked.ok_or("The page did not take a file there.".into())
    }

    // ── Developer tools ─────────────────────────────────────────────────

    /// Start recording what a tab logs and asks for, once.
    pub(super) async fn recorder(self: &Rc<Self>, tab: &InUse) -> Outcome<(Rc<Recorder>, bool)> {
        if let Some(r) = tab.agent.recorder.borrow().clone() {
            return Ok((r, false));
        }
        let recorder = Rc::new(Recorder::default());
        let content = tab
            .view
            .user_content_manager()
            .ok_or("The console cannot be read here.")?;
        let (to, of) = (Rc::downgrade(&recorder), Rc::downgrade(&tab.tab));
        content.connect_script_message_received(Some(CONSOLE), move |_, message| {
            if let (Some(to), Some(of)) = (to.upgrade(), of.upgrade()) {
                if message.is_object() {
                    to.answered(&of, &value_of(Ok(message.clone())).unwrap_or_default());
                } else {
                    to.log(&of, &message.to_str());
                }
            }
        });
        content.register_script_message_handler(CONSOLE, None);
        let watch = include_str!("console.js");
        content.add_script(&webkit::UserScript::new(
            watch,
            webkit::UserContentInjectedFrames::AllFrames,
            webkit::UserScriptInjectionTime::Start,
            &[],
            &[],
        ));
        let (to, of) = (Rc::downgrade(&recorder), Rc::downgrade(&tab.tab));
        tab.view
            .connect_resource_load_started(move |_, resource, request| {
                if let (Some(to), Some(of)) = (to.upgrade(), of.upgrade()) {
                    to.request(&of, resource, request);
                }
            });
        tab.agent.recorder.replace(Some(recorder.clone()));
        // For the page that is there already.
        let _ = self.evaluate(tab, watch).await;
        Ok((recorder, true))
    }

    async fn evaluate(&self, tab: &Tab, script: &str) -> Outcome<Value> {
        let result = self
            .answer_in(LIMIT, |answer| {
                tab.view.evaluate_javascript(
                    script,
                    None,
                    None,
                    gio::Cancellable::NONE,
                    move |r| answer.send(r),
                );
            })
            .await?;
        value_of(result)
    }

    pub(super) async fn response_body(
        &self,
        _: &Tab,
        recorder: &Recorder,
        id: &str,
    ) -> Option<String> {
        if let Some(answer) = recorder.engine.answers.borrow().get(id) {
            return Some(answer.clone());
        }
        let resource = recorder.engine.resources.borrow().get(id).cloned()?;
        let data = self
            .answer_in(LIMIT, |answer| {
                resource.data(gio::Cancellable::NONE, move |r| answer.send(r));
            })
            .await
            .ok()?
            .ok()?;
        let empty = resource.response().is_none_or(|r| r.content_length() == 0);
        if data.is_empty() && !empty {
            return None;
        }
        Some(String::from_utf8(data).unwrap_or_else(|_| "(binary)".into()))
    }

    /// The value of the last expression. Promises are awaited.
    pub(super) async fn run_code(&self, tab: &Tab, script: &str) -> Outcome<Value> {
        let body = if fits(&format!("(async () => {{ return (\n{script}\n) }})")) {
            format!("return (\n{script}\n)")
        } else if fits(script) {
            return self
                .evaluate(tab, &format!("{}{script}", tab.only_here()))
                .await;
        } else {
            // `await` or `return` outside of a function.
            script.to_owned()
        };
        let body = format!("{}{body}", tab.only_here());
        let result = self
            .answer_in(LIMIT, |answer| {
                tab.view.call_async_javascript_function(
                    &body,
                    None,
                    None,
                    None,
                    gio::Cancellable::NONE,
                    move |r| answer.send(r),
                );
            })
            .await?;
        value_of(result)
    }

    pub(super) async fn agent_emulate(self: &Rc<Self>, call: &Call) -> Outcome<String> {
        for missing in ["color_scheme", "network"] {
            if call.args[missing].is_string() {
                return Err(format!(
                    "Pluto for Linux can only change the size, not `{missing}`."
                ));
            }
        }
        let (tab, host, ..) = self.debug(call, "Changing the view of").await?;
        let (w, h) = (call.args["width"].as_i64(), call.args["height"].as_i64());
        let mobile = call.flag("mobile");
        let pages = tab.pages().ok_or("The tab is not ready.")?;
        if w.is_none() && h.is_none() && !mobile {
            pages.set_page_size(&tab.view, None);
            return Ok(format!("{host} is shown normally again."));
        }
        let w = w.unwrap_or(if mobile { 390 } else { 1280 });
        let h = h.unwrap_or(if mobile { 844 } else { 800 });
        let size = (w.clamp(200, 4000) as i32, h.clamp(200, 4000) as i32);
        pages.set_page_size(&tab.view, Some(size));
        self.nap(150).await;
        Ok(format!(
            "{host} is now shown at {} × {}.{} Reload if the site decides this when it loads.",
            size.0,
            size.1,
            if mobile {
                " On Linux only the size changes: the site still sees a computer with a mouse."
            } else {
                ""
            }
        ))
    }

    pub(super) async fn agent_performance(self: &Rc<Self>, call: &Call) -> Outcome<String> {
        let (tab, host, recorder, _) = self.debug(call, "Measuring").await?;
        let long = call.seconds("seconds", 5.0, 1.0..=30.0);
        recorder.requests.borrow_mut().clear();
        tab.loading.set(true);
        tab.view.reload();
        let start = Instant::now();
        self.come_to_rest(&tab).await;
        let left = long.saturating_sub(start.elapsed());
        self.nap(left.as_millis() as u64).await;
        let vitals = self.page(&tab, "vitals()").await?;
        Ok(format!(
            "{}\nPluto for Linux saves no trace and cannot say which functions took the time.",
            fenced(&host, &measured(&vitals, &recorder))
        ))
    }
}

impl Recorder {
    fn log(&self, tab: &Tab, text: &str) {
        // Nothing of a page that a saved password was put into.
        if !tab.agent.sealed.get() {
            let message = Message {
                site: host_of(&tab.url.borrow()),
                text: text.chars().take(4000).collect(),
            };
            keep(&self.messages, message, MOST_MESSAGES);
        }
    }

    /// What a script of the page sent and was answered.
    fn answered(&self, tab: &Tab, about: &Value) {
        if tab.agent.sealed.get() {
            return;
        }
        let text = |name: &str| about[name].as_str().unwrap_or_default().to_owned();
        let (method, url) = (text("method"), text("url"));
        let mut requests = self.requests.borrow_mut();
        let mut answers = self.engine.answers.borrow_mut();
        let asked = requests
            .iter_mut()
            .rev()
            .find(|r| r.url == url && r.method == method && !answers.contains_key(&r.id));
        if let Some(r) = asked {
            r.body = text("sent");
            answers.insert(r.id.clone(), text("got"));
        }
    }

    fn request(
        self: &Rc<Self>,
        tab: &Rc<Tab>,
        resource: &webkit::WebResource,
        request: &webkit::URIRequest,
    ) {
        let url: String = request.uri().map(Into::into).unwrap_or_default();
        if tab.agent.sealed.get() || url.starts_with("data:") {
            return;
        }
        let main = tab.view.main_resource().as_ref() == Some(resource);
        let mine = &self.engine;
        let id = mine.next.replace(mine.next.get() + 1).to_string();
        let entry = Request {
            // The address bar still shows the old page when a new one is asked for.
            site: if main {
                host_of(&url)
            } else {
                host_of(&tab.url.borrow())
            },
            id: id.clone(),
            method: request.http_method().map(Into::into).unwrap_or_default(),
            url,
            kind: if main { "document" } else { "resource" }.into(),
            sent: header_list(request.http_headers()),
            body: String::new(),
            started: mine.start.elapsed().as_secs_f64(),
            status: "pending".into(),
            mime: String::new(),
            received: Value::Null,
            took: None,
            size: 0.0,
        };
        keep(&self.requests, entry, MOST_REQUESTS);
        {
            let kept = self.requests.borrow();
            let mut resources = mine.resources.borrow_mut();
            resources.insert(id.clone(), resource.clone());
            if resources.len() > MOST_REQUESTS {
                let known = |id: &String| kept.iter().any(|r| r.id == *id);
                resources.retain(|id, _| known(id));
                mine.answers.borrow_mut().retain(|id, _| known(id));
            }
        }
        let (me, key) = (Rc::downgrade(self), id.clone());
        resource.connect_response_notify(move |resource| {
            if let (Some(me), Some(got)) = (me.upgrade(), resource.response()) {
                me.update(&key, |r| {
                    r.status = got.status_code().to_string();
                    r.mime = got.mime_type().map(Into::into).unwrap_or_default();
                    r.received = header_list(got.http_headers());
                    r.size = got.content_length() as f64;
                });
            }
        });
        let (me, key) = (Rc::downgrade(self), id.clone());
        resource.connect_finished(move |_| {
            if let Some(me) = me.upgrade() {
                me.finished(&key, None);
            }
        });
        let (me, key) = (Rc::downgrade(self), id);
        resource.connect_failed(move |_, error| {
            if let Some(me) = me.upgrade() {
                me.finished(&key, Some(error.message()));
            }
        });
    }

    fn finished(&self, id: &str, failed: Option<&str>) {
        let now = self.engine.start.elapsed().as_secs_f64();
        self.update(id, |r| {
            r.took = r.took.or(Some((now - r.started) * 1000.0));
            if let Some(why) = failed {
                r.status = format!("failed: {why}");
            }
        });
    }

    fn update(&self, id: &str, change: impl FnOnce(&mut Request)) {
        let mut requests = self.requests.borrow_mut();
        if let Some(r) = requests.iter_mut().rev().find(|r| r.id == id) {
            change(r);
        }
    }
}

fn header_list(headers: Option<webkit::soup::MessageHeaders>) -> Value {
    let mut out = serde_json::Map::new();
    if let Some(headers) = headers {
        headers.foreach(|name, value| {
            out.insert(name.into(), value.into());
        });
    }
    Value::Object(out)
}

/// A picture scaled to `width`, without its transparency.
fn jpeg(picture: &gdk::Texture, width: i32) -> Option<Vec<u8>> {
    let (w, h) = (picture.width(), picture.height());
    if w < 1 || h < 1 {
        return None;
    }
    let mut reader = gdk::TextureDownloader::new(picture);
    reader.set_format(gdk::MemoryFormat::R8g8b8);
    let (bytes, stride) = reader.download_bytes();
    let all = gdk_pixbuf::Pixbuf::from_bytes(
        &bytes,
        gdk_pixbuf::Colorspace::Rgb,
        false,
        8,
        w,
        h,
        stride as i32,
    );
    let scale = if width > 0 {
        f64::from(width) / f64::from(w)
    } else {
        1.0
    };
    let most = ((LONGEST_SHOT / scale) as i32).min(h);
    let part = all.new_subpixbuf(0, 0, w, most);
    let part = if (scale - 1.0).abs() > 0.01 {
        let tall = (f64::from(most) * scale).round().max(1.0) as i32;
        part.scale_simple(width, tall, gdk_pixbuf::InterpType::Bilinear)?
    } else {
        part
    };
    part.save_to_bufferv("jpeg", &[("quality", "80")]).ok()
}
