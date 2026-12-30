//! AI agents using the browser: who may do what, and the user's say in it.
//!
//! Agents reach us through `pluto --mcp` (mcp.rs) and a private pipe. They get
//! tabs in a profile of their own. The rules live here, not with the agent:
//! which tabs it may touch, what it may do on a site, and which steps the user
//! is asked about. `page.rs` looks and acts, `debug.rs` has the developer tools,
//! `record.rs` keeps tasks and evidence. The Linux build shares all of it.

// Written out because the Linux build includes this file from its own folder.
#[path = "agent/debug.rs"]
mod debug;
#[path = "agent/page.rs"]
mod page;
#[path = "agent/record.rs"]
mod record;

/// All that depends on the web engine and the system. Both have the same functions.
#[cfg(windows)]
#[path = "agent/webview2.rs"]
pub(super) mod engine;
#[cfg(not(windows))]
#[path = "../../linux/app/src/engine.rs"]
pub(super) mod engine;

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::io::Write;
use std::rc::{Rc, Weak};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};

use super::{App, Tab};
use crate::pipe;
use crate::task::{oneshot, Sender, Tasks};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use debug::Recorder;
use record::Step;

/// The card stays this long after an agent's last step: they think in between.
const LINGER: Duration = Duration::from_secs(90);
/// An agent's hidden tab keeps drawing this long after it was last used.
const DRAW_ON: Duration = Duration::from_secs(20);
/// After a no the same question is not asked again for this long.
const NO_MEANS_NO: Duration = Duration::from_secs(120);

type Outcome<T> = std::result::Result<T, String>;

#[derive(
    Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Debug, Serialize, Deserialize,
)]
#[serde(rename_all = "lowercase")]
pub enum Level {
    #[default]
    Read,
    Act,
    Debug,
}

/// What a tab knows about its use by agents.
#[derive(Default)]
pub struct TabState {
    /// Lives in the agents' profile.
    pub own: bool,
    /// The site the user shared this tab of theirs for.
    shared: RefCell<Option<String>>,
    /// What the user allowed on that site, in this tab.
    granted: Cell<Level>,
    /// Counts documents, so references into an old one are recognised.
    doc: Cell<u32>,
    calls: Cell<u32>,
    /// Tabs this page has asked for that are not there yet.
    opening: Cell<u32>,
    used: Cell<Option<Instant>>,
    /// A saved password was put into this document.
    sealed: Cell<bool>,
    /// An agent ran its own code in this document.
    tainted: Cell<bool>,
    /// What the engine keeps for itself.
    engine: engine::State,
    seen: RefCell<Vec<page::Line>>,
    /// Things to mention in the next answer, such as a dismissed message.
    notes: RefCell<Vec<String>>,
    recorder: RefCell<Option<Rc<Recorder>>>,
}

impl TabState {
    pub fn new(own: bool) -> Self {
        Self {
            own,
            ..Self::default()
        }
    }

    /// For the webview that takes over from a discarded one. WebKitGTK keeps it.
    #[cfg(windows)]
    pub fn carry_over(&self, old: &TabState) {
        self.doc.set(old.doc.get() + 1);
        self.shared.replace(old.shared.borrow().clone());
        self.granted.set(old.granted.get());
        self.used.set(old.used.get());
    }

    pub fn new_document(&self) {
        self.doc.set(self.doc.get() + 1);
        self.sealed.set(false);
        self.tainted.set(false);
        self.seen.borrow_mut().clear();
    }

    pub fn last_used(&self) -> Option<Instant> {
        self.used.get()
    }

    pub fn in_use(&self) -> bool {
        self.calls.get() > 0
    }

    pub fn note(&self, text: String) {
        self.notes.borrow_mut().push(text);
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Answer {
    Yes,
    Always,
    No,
}

/// From the program an agent runs in: what is being asked, or its user's answer.
#[derive(Deserialize)]
struct Relay {
    session: String,
    client: String,
    #[serde(default)]
    ask: u32,
    /// None when its user was not there to answer.
    answer: Option<Answer>,
}

#[derive(Clone, Copy, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
enum Kind {
    /// May an agent do this sort of thing here?
    Allow,
    /// May it take this one step?
    Confirm,
    /// The user has something to do.
    Hand,
    /// A message from the page.
    Dialog,
}

/// A question on the card.
struct Ask {
    id: u32,
    kind: Kind,
    who: String,
    text: String,
    note: String,
    always: bool,
    tab: u32,
    answer: RefCell<Option<Sender<Answer>>>,
}

struct Doing {
    who: String,
    text: String,
    tab: u32,
    at: Instant,
}

#[derive(Default)]
struct Session {
    tab: Option<u32>,
    steps: Vec<Step>,
    /// The tab the last of them was in.
    steps_in: Option<u32>,
}

enum Event {
    Call(u64, String, mpsc::Sender<String>),
    Gone(u64),
}

struct Running {
    call: String,
    job: u64,
}

/// One tool call.
#[derive(Clone, Deserialize)]
struct Call {
    id: String,
    session: String,
    client: String,
    tool: String,
    #[serde(default)]
    args: Value,
}

impl Call {
    fn str(&self, name: &str) -> Option<&str> {
        self.args[name].as_str()
    }
    fn need(&self, name: &str) -> Outcome<&str> {
        self.str(name).ok_or(format!("`{name}` is missing."))
    }
    fn flag(&self, name: &str) -> bool {
        self.args[name].as_bool().unwrap_or(false)
    }
    fn seconds(&self, name: &str, normal: f64, range: std::ops::RangeInclusive<f64>) -> Duration {
        let n = self.args[name].as_f64().unwrap_or(normal);
        Duration::from_secs_f64(n.clamp(*range.start(), *range.end()))
    }
}

/// Always answers, even when the call is cancelled half-way.
struct Reply(Option<mpsc::Sender<String>>);

impl Reply {
    fn send(mut self, result: &Value) {
        if let Some(to) = self.0.take() {
            let _ = to.send(result.to_string());
        }
    }
}

impl Drop for Reply {
    fn drop(&mut self) {
        if let Some(to) = self.0.take() {
            let _ = to.send(failure("This was stopped before it finished.").to_string());
        }
    }
}

fn failure(text: &str) -> Value {
    json!({ "content": [{ "type": "text", "text": text }], "isError": true })
}

pub struct Agents {
    on: Cell<bool>,
    server: RefCell<Option<pipe::Server>>,
    inbox: Arc<Mutex<Vec<Event>>>,
    tasks: Tasks,
    nudge: Arc<dyn Fn() + Send + Sync>,
    running: RefCell<HashMap<u64, Running>>,
    sessions: RefCell<HashMap<String, Session>>,
    /// Agents the user stopped. They stay stopped until the user says otherwise.
    stopped: RefCell<HashSet<String>>,
    paused: Cell<bool>,
    /// Allowed for good, by host; `once` until Pluto closes, by agent and host.
    always: RefCell<BTreeMap<String, Level>>,
    once: RefCell<HashMap<(String, String), Level>>,
    refused: RefCell<HashMap<(String, String), Instant>>,
    asks: RefCell<VecDeque<Rc<Ask>>>,
    next_ask: Cell<u32>,
    doing: RefCell<Option<Doing>>,
    /// Waiting for Windows Hello.
    hello: RefCell<Option<Sender<bool>>>,
}

impl Agents {
    /// `nudge` must get [`App::agent_events`] called soon, from the main loop.
    pub fn new(nudge: impl Fn() + Send + Sync + 'static) -> Self {
        let nudge: Arc<dyn Fn() + Send + Sync> = Arc::new(nudge);
        let wake = nudge.clone();
        Self {
            on: Cell::new(false),
            server: RefCell::default(),
            inbox: Arc::default(),
            tasks: Tasks::new(move || wake()),
            nudge,
            running: RefCell::default(),
            sessions: RefCell::default(),
            stopped: RefCell::default(),
            paused: Cell::new(false),
            always: RefCell::default(),
            once: RefCell::default(),
            refused: RefCell::default(),
            asks: RefCell::default(),
            next_ask: Cell::new(1),
            doing: RefCell::default(),
            hello: RefCell::default(),
        }
    }

    pub(super) fn hello_passed(&self, passed: bool) {
        if let Some(waiting) = self.hello.take().filter(|_| passed) {
            waiting.send(true);
        }
    }
}

/// The host a permission is for. Only web pages have one.
fn host_of(url: &str) -> Option<String> {
    let url = url::Url::parse(url).ok()?;
    if !matches!(url.scheme(), "http" | "https") || url.host_str()?.ends_with(".pluto.invalid") {
        return None;
    }
    Some(url.host_str()?.trim_end_matches('.').to_ascii_lowercase())
}

/// The user's own machine: an app being built, where nothing real is at stake.
fn is_local(host: &str) -> bool {
    host == "localhost" || host.ends_with(".localhost") || host == "127.0.0.1" || host == "[::1]"
}

/// Text from an agent or a page, made fit for one line of the card.
fn plain(text: &str, most: usize) -> String {
    let text: String = text
        .chars()
        .map(|c| if c.is_whitespace() { ' ' } else { c })
        .filter(|c| !c.is_control() && !matches!(*c as u32, 0x200b..=0x200f | 0x202a..=0x202e | 0x2060..=0x2069 | 0xfeff))
        .collect();
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if text.chars().count() > most {
        text.chars().take(most - 1).chain(['…']).collect()
    } else {
        text
    }
}

/// Marks a tab as in use, and as the only user of it, until dropped.
struct InUse {
    app: Weak<App>,
    tab: Rc<Tab>,
}

impl std::ops::Deref for InUse {
    type Target = Tab;
    fn deref(&self) -> &Tab {
        &self.tab
    }
}

impl Drop for InUse {
    fn drop(&mut self) {
        let state = &self.tab.agent;
        state.calls.set(state.calls.get().saturating_sub(1));
        state.used.set(Some(Instant::now()));
        let (Some(app), tab) = (self.app.upgrade(), Rc::downgrade(&self.tab)) else {
            return;
        };
        let weak = self.app.clone();
        app.agents.tasks.spawn(async move {
            let Some(app) = weak.upgrade() else { return };
            app.agents.tasks.until(Instant::now() + DRAW_ON).await;
            let Some(tab) = tab.upgrade() else { return };
            let idle = tab.agent.used.get().is_none_or(|u| u.elapsed() >= DRAW_ON);
            if idle && !tab.agent.in_use() && tab.hidden_since.get().is_some() {
                tab.draw(false);
            }
        });
    }
}

/// Counts a tab that a page asked for, until it is there or cannot be made.
/// WebKitGTK makes one at once, so only Windows needs this.
#[cfg_attr(not(windows), allow(dead_code))]
pub struct Opening(Rc<Tab>);

#[cfg_attr(not(windows), allow(dead_code))]
impl Opening {
    pub fn new(tab: Rc<Tab>) -> Self {
        tab.agent.opening.set(tab.agent.opening.get() + 1);
        Self(tab)
    }
}

impl Drop for Opening {
    fn drop(&mut self) {
        self.0.agent.opening.set(self.0.agent.opening.get() - 1);
    }
}

/// Takes a question off the card when nobody waits for the answer any more.
struct Asked(Weak<App>, u32);

impl Drop for Asked {
    fn drop(&mut self) {
        if let Some(app) = self.0.upgrade() {
            app.agents.asks.borrow_mut().retain(|a| a.id != self.1);
            app.changed();
        }
    }
}

impl App {
    // ── On and off ──────────────────────────────────────────────────────

    pub(super) fn start_agents(self: &Rc<Self>) {
        let sites = std::fs::read(self.agents_dir().join("sites.json"));
        let sites = sites.ok().and_then(|b| serde_json::from_slice(&b).ok());
        self.agents.always.replace(sites.unwrap_or_default());
        if self.agents_allowed() {
            self.listen_for_agents();
        }
    }

    fn listen_for_agents(self: &Rc<Self>) {
        let (nudge, nudge_too) = (self.agents.nudge.clone(), self.agents.nudge.clone());
        let (inbox, gone) = (self.agents.inbox.clone(), self.agents.inbox.clone());
        let next = std::sync::atomic::AtomicU64::new(1);
        let call = move |line| {
            let id = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let (answer, reply) = mpsc::channel();
            inbox.lock().unwrap().push(Event::Call(id, line, answer));
            nudge();
            (id, reply)
        };
        let gone = move |id| {
            gone.lock().unwrap().push(Event::Gone(id));
            nudge_too();
        };
        match pipe::serve(self.store.dir(), call, gone) {
            Ok(server) => {
                self.agents.server.replace(Some(server));
                self.agents.on.set(true);
            }
            Err(e) => {
                eprintln!("[agents] {e}");
                self.tell_user(format!("AI agents cannot reach Pluto.\n\n{e}"));
            }
        }
        self.changed();
    }

    pub(super) fn allow_agents(self: &Rc<Self>, on: bool) {
        self.save_agents_allowed(on);
        if on == self.agents.on.get() {
            return;
        }
        if on {
            self.agents.stopped.borrow_mut().clear();
            self.listen_for_agents();
        } else {
            self.stop_agents();
            self.agents.on.set(false);
            self.agents.server.take();
            for tab in self.tabs.borrow().iter() {
                tab.agent.shared.take();
                tab.agent.granted.set(Level::Read);
            }
        }
        self.changed();
    }

    // ── The user's side of the card and the panel ───────────────────────

    pub(super) fn agent_state(&self, active: Option<&Rc<Tab>>) -> Value {
        let a = &self.agents;
        if !a.on.get() {
            return json!({ "on": false });
        }
        let url = active.map(|t| t.url.borrow().clone()).unwrap_or_default();
        let host = host_of(&url);
        let own = active.is_some_and(|t| t.agent.own);
        let ask = a.asks.borrow().front().cloned();
        let doing = a.doing.borrow();
        let busy = !a.running.borrow().is_empty();
        let doing = doing
            .as_ref()
            .filter(|d| busy || a.paused.get() || d.at.elapsed() < LINGER);
        let here = |tab: u32| tab == self.active.get();
        let card = match (ask, doing) {
            (Some(q), _) => json!({
                "id": q.id, "kind": q.kind, "who": q.who, "text": q.text, "note": q.note,
                "always": q.always, "here": here(q.tab),
            }),
            (None, Some(d)) => json!({
                "id": 0, "kind": "doing", "who": d.who, "text": d.text,
                "here": here(d.tab), "paused": a.paused.get(),
            }),
            _ => Value::Null,
        };
        let sites: Vec<Value> = a
            .always
            .borrow()
            .iter()
            .map(|(host, level)| json!({ "host": host, "level": level }))
            .collect();
        json!({
            "on": true,
            "shareable": host.is_some() && !own,
            "shared": active.is_some_and(|t| host.is_some() && *t.agent.shared.borrow() == host),
            "sites": sites,
            "stopped": !a.stopped.borrow().is_empty(),
            "card": card,
        })
    }

    pub(super) fn answer_agent(&self, id: u32, answer: Answer) {
        let asks = self.agents.asks.borrow().clone();
        if let Some(ask) = asks.iter().find(|a| a.id == id) {
            if let Some(waiting) = ask.answer.take() {
                waiting.send(answer);
            }
        }
    }

    pub(super) fn pause_agents(&self, on: bool) {
        self.agents.paused.set(on);
        self.changed();
    }

    pub(super) fn stop_agents(&self) {
        let running = std::mem::take(&mut *self.agents.running.borrow_mut());
        let sessions = self
            .agents
            .sessions
            .borrow()
            .keys()
            .cloned()
            .collect::<Vec<_>>();
        self.agents.stopped.borrow_mut().extend(sessions);
        for call in running.values() {
            self.agents.tasks.cancel(call.job);
        }
        self.agents.doing.take();
        self.agents.paused.set(false);
        self.changed();
    }

    pub(super) fn resume_agents(&self) {
        self.agents.stopped.borrow_mut().clear();
        self.changed();
    }

    /// Bring up the tab the card is about.
    pub(super) fn show_agent_tab(self: &Rc<Self>) {
        let ask = self.agents.asks.borrow().front().map(|a| a.tab);
        let doing = self.agents.doing.borrow().as_ref().map(|d| d.tab);
        if let Some(tab) = ask.or(doing) {
            self.activate(tab);
        }
    }

    pub(super) fn share_tab(&self, on: bool) {
        let Some(tab) = self.active_tab().filter(|t| !t.agent.own) else {
            return;
        };
        let host = host_of(&tab.url.borrow()).filter(|_| on && self.agents.on.get());
        tab.agent.granted.set(Level::Read);
        tab.agent.shared.replace(host);
        self.changed();
    }

    pub(super) fn forget_agent_site(&self, host: &str) {
        self.agents.always.borrow_mut().remove(host);
        self.agents.once.borrow_mut().retain(|(_, h), _| h != host);
        self.save_agent_sites();
        self.changed();
    }

    fn save_agent_sites(&self) {
        let dir = self.agents_dir();
        let saved = std::fs::create_dir_all(&dir)
            .and_then(|()| Ok(serde_json::to_vec_pretty(&*self.agents.always.borrow())?))
            .and_then(|json| std::fs::write(dir.join("sites.json"), json));
        if let Err(e) = saved {
            eprintln!("[agents] could not save sites: {e}");
        }
    }

    /// The command that adds Pluto to an agent's program.
    pub(super) fn copy_agent_setup(&self, program: &str) {
        let program = if program == "codex" {
            "codex"
        } else {
            "claude"
        };
        let Ok(exe) = std::env::current_exe() else {
            return;
        };
        let scope = if program == "claude" {
            " --scope user"
        } else {
            ""
        };
        let command = format!(
            "{program} mcp add{scope} pluto -- \"{}\" --mcp",
            // What Linux adds once an update has replaced it.
            exe.display().to_string().trim_end_matches(" (deleted)")
        );
        self.copy_text(&command);
    }

    pub(super) fn open_agents_folder(&self) {
        let dir = self.agents_dir();
        let _ = std::fs::create_dir_all(&dir);
        self.open_folder(&dir);
    }

    // ── Calls ───────────────────────────────────────────────────────────

    /// Run whatever arrived or can go on. From the message pump only.
    pub fn agent_events(self: &Rc<Self>) {
        let events = std::mem::take(&mut *self.agents.inbox.lock().unwrap());
        for event in events {
            match event {
                Event::Call(n, line, reply) => self.agent_line(n, &line, Reply(Some(reply))),
                Event::Gone(n) => self.drop_call(n),
            }
        }
        self.agents.tasks.run();
        self.set_agent_timer();
    }

    pub fn agent_timer(&self) {
        self.agents.tasks.tick();
        self.set_agent_timer();
    }

    /// Another page is in the tab. Code an agent ran in one page can reach other
    /// windows of the same site, so it counts for a page that loads beside it.
    pub(super) fn agent_new_document(&self, tab: &Tab) {
        tab.agent.new_document();
        let url = tab.source();
        if self.same_site(&url).any(|t| t.agent.tainted.get()) {
            tab.agent.tainted.set(true);
        }
    }

    /// Open tabs on the host of `url`.
    fn same_site(&self, url: &str) -> impl Iterator<Item = Rc<Tab>> {
        let host = host_of(url);
        let tabs = self.tabs.borrow().clone();
        tabs.into_iter()
            .filter(move |t| host.is_some() && host_of(&t.url.borrow()) == host)
    }

    fn drop_call(&self, n: u64) {
        let running = self.agents.running.borrow_mut().remove(&n);
        if let Some(running) = running {
            self.agents.tasks.cancel(running.job);
            self.changed();
        }
    }

    fn agent_line(self: &Rc<Self>, n: u64, line: &str, reply: Reply) {
        let Ok(value) = serde_json::from_str::<Value>(line) else {
            return reply.send(&failure("Unreadable call."));
        };
        if let Some(id) = value["cancel"].as_str() {
            let found = self
                .agents
                .running
                .borrow()
                .iter()
                .find(|(_, r)| r.call == id)
                .map(|(n, _)| *n);
            found.into_iter().for_each(|n| self.drop_call(n));
            return reply.send(&json!({}));
        }
        if !value["relay"].is_null() {
            let relay = serde_json::from_value::<Relay>(value["relay"].clone());
            return reply.send(&relay.map_or(json!({}), |r| self.relay_question(r)));
        }
        let Ok(call) = serde_json::from_value::<Call>(value) else {
            return reply.send(&json!({}));
        };
        self.agents
            .sessions
            .borrow_mut()
            .entry(call.session.clone())
            .or_default();
        if self.agents.stopped.borrow().contains(&call.session) {
            return reply.send(&failure(
                "The user stopped you. Do not go on by other means. If they want you to continue, \
                 they can choose \"Let stopped agents continue\" under AI agents in Pluto.",
            ));
        }
        let app = self.clone();
        let id = call.id.clone();
        let job = self.agents.tasks.spawn(async move {
            let result = app.agent_tool(&call).await;
            let result = result.and_then(|r| app.still_shared(&call).map(|()| r));
            app.agent_log(&call, result.as_ref().err());
            let result = match result {
                Ok(content) => json!({ "content": content }),
                Err(e) => failure(&e),
            };
            app.agents.running.borrow_mut().remove(&n);
            reply.send(&result);
            app.changed();
            // Take the card away once nothing more happens.
            app.agents.tasks.until(Instant::now() + LINGER).await;
            app.changed();
        });
        let running = Running { call: id, job };
        self.agents.running.borrow_mut().insert(n, running);
    }

    async fn agent_tool(self: &Rc<Self>, call: &Call) -> Outcome<Vec<Value>> {
        self.not_paused().await;
        // Boxed: replaying a task comes back here.
        let text = match call.tool.as_str() {
            "screenshot" => return self.agent_screenshot(call).await,
            "tabs" => self.agent_tabs(call),
            "open" => self.agent_open(call).await,
            "close_tab" => self.agent_close(call),
            "history" => self.agent_history(call).await,
            "snapshot" => self.agent_snapshot(call).await,
            "read_text" => self.agent_read_text(call).await,
            "click" => self.agent_click(call).await,
            "hover" => self.agent_hover(call).await,
            "type" => self.agent_type(call).await,
            "press" => self.agent_press(call).await,
            "select" => self.agent_select(call).await,
            "scroll" => self.agent_scroll(call).await,
            "upload" => self.agent_upload(call).await,
            "wait" => self.agent_wait(call).await,
            "console" => self.agent_console(call).await,
            "network" => self.agent_network(call).await,
            "evaluate" => self.agent_evaluate(call).await,
            "emulate" => self.agent_emulate(call).await,
            "performance" => self.agent_performance(call).await,
            "ask_user" => self.agent_hand_over(call).await,
            "fill_login" => self.agent_fill_login(call).await,
            "task" => Box::pin(self.agent_task(call)).await,
            "cite" => self.agent_cite(call).await,
            other => Err(format!("Unknown tool: {other}")),
        }?;
        Ok(vec![json!({ "type": "text", "text": text })])
    }

    /// The user may take a shared tab elsewhere while it is being read.
    fn still_shared(&self, call: &Call) -> Outcome<()> {
        let last = self
            .agents
            .sessions
            .borrow()
            .get(&call.session)
            .and_then(|s| s.tab);
        let id = call.args["tab"].as_u64().map(|id| id as u32).or(last);
        match id.and_then(|id| self.tab(id)) {
            Some(tab) if !tab.agent.own => self.agent_host(&tab).map(drop).map_err(|e| {
                format!("{e} What you asked for may have been done, but its result is not for you to see.")
            }),
            _ => Ok(()),
        }
    }

    async fn not_paused(&self) {
        while self.agents.paused.get() {
            self.nap(150).await;
        }
    }

    async fn nap(&self, ms: u64) {
        let at = Instant::now() + Duration::from_millis(ms);
        self.agents.tasks.until(at).await;
    }

    /// Say on the card what is going on.
    fn doing(&self, call: &Call, tab: &Tab, text: &str) {
        self.agents.doing.replace(Some(Doing {
            who: call.client.clone(),
            text: plain(text, 70),
            tab: tab.id,
            at: Instant::now(),
        }));
        self.changed();
    }

    /// One line per call. What was typed is left out.
    fn agent_log(&self, call: &Call, error: Option<&String>) {
        const MOST: u64 = 2 * 1024 * 1024;
        let [year, month, day, hour, minute, second] = engine::local_time();
        let site = self
            .agents
            .sessions
            .borrow()
            .get(&call.session)
            .and_then(|s| s.tab)
            .and_then(|id| self.tab(id))
            .and_then(|t| host_of(&t.url.borrow()));
        let mut args = call.args.clone();
        if let Some(args) = args.as_object_mut() {
            for hidden in ["text", "inputs", "script"] {
                if let Some(value) = args.get_mut(hidden) {
                    let n = value
                        .as_str()
                        .map_or(value.to_string().len(), |s| s.chars().count());
                    *value = json!(format!("({n} characters)"));
                }
            }
        }
        let line = format!(
            "{:04}-{:02}-{:02} {:02}:{:02}:{:02}  {}  {}  {}  {}{}{}",
            year,
            month,
            day,
            hour,
            minute,
            second,
            call.client,
            site.as_deref().unwrap_or("-"),
            call.tool,
            if args.is_null() {
                String::new()
            } else {
                plain(&args.to_string(), 400)
            },
            error
                .map(|e| format!("  FAILED: {}", plain(e, 200)))
                .unwrap_or_default(),
            if cfg!(windows) { "\r\n" } else { "\n" },
        );
        let path = self.agents_dir().join("log.txt");
        let _ = std::fs::create_dir_all(self.agents_dir());
        if std::fs::metadata(&path).is_ok_and(|m| m.len() > MOST) {
            let _ = std::fs::rename(&path, path.with_file_name("log-older.txt"));
        }
        let written = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .and_then(|mut f| f.write_all(line.as_bytes()));
        if let Err(e) = written {
            eprintln!("[agents] could not write the log: {e}");
        }
    }

    // ── Asking ──────────────────────────────────────────────────────────

    #[allow(clippy::too_many_arguments)]
    async fn ask_user(
        self: &Rc<Self>,
        kind: Kind,
        who: &str,
        text: &str,
        note: &str,
        always: bool,
        tab: u32,
        limit: Duration,
    ) -> Option<Answer> {
        let id = self.agents.next_ask.replace(self.agents.next_ask.get() + 1);
        let (answer, waiting) = oneshot();
        self.agents.asks.borrow_mut().push_back(Rc::new(Ask {
            id,
            kind,
            who: who.into(),
            text: plain(text, 160),
            note: plain(note, 200),
            always,
            tab,
            answer: RefCell::new(Some(answer)),
        }));
        let _asked = Asked(Rc::downgrade(self), id);
        self.changed();
        // The user is probably looking at the agent, not at Pluto.
        self.call_attention();
        self.agents.tasks.within(limit, waiting).await.flatten()
    }

    /// The agent's program may ask its user what the card asks, if this Pluto was
    /// set up for that. Only about its own agent, and never "always".
    fn relay_question(&self, relay: Relay) -> Value {
        if !self.agents_ask_in_app() {
            return json!({ "off": true });
        }
        let sessions = self.agents.sessions.borrow();
        let tab = sessions.get(&relay.session).and_then(|s| s.tab);
        let ask = self.agents.asks.borrow().iter().find_map(|a| {
            let theirs = Some(a.tab) == tab && (a.kind == Kind::Dialog || a.who == relay.client);
            (theirs && a.answer.borrow().is_some()).then(|| a.clone())
        });
        let Some(ask) = ask else {
            return json!({});
        };
        if relay.ask != ask.id {
            return json!({ "ask": { "id": ask.id, "kind": ask.kind, "text": ask.text, "note": ask.note } });
        }
        if let Some(waiting) = ask.answer.take() {
            match relay.answer {
                Some(Answer::No) => waiting.send(Answer::No),
                Some(_) => waiting.send(Answer::Yes),
                None => drop(waiting),
            }
        }
        json!({})
    }

    /// The site a tab is on, if the agent may do `need` there. May ask.
    async fn allow(self: &Rc<Self>, call: &Call, tab: &Tab, need: Level) -> Outcome<String> {
        const WAIT: Duration = Duration::from_secs(300);
        loop {
            self.not_paused().await;
            let host = self.agent_host(tab)?;
            if need == Level::Read {
                return Ok(host);
            }
            let key = (call.session.clone(), host.clone());
            let level = if tab.agent.own {
                let always = self.agents.always.borrow().get(&host).copied();
                let once = self.agents.once.borrow().get(&key).copied();
                always.max(once).unwrap_or_default()
            } else {
                tab.agent.granted.get()
            };
            if level >= need {
                return Ok(host);
            }
            let refusal = || {
                format!("The user did not allow this on {host}. Do not look for a way around it; ask them in your own conversation if it matters.")
            };
            let refused = self.agents.refused.borrow().get(&key).copied();
            if refused.is_some_and(|at| at.elapsed() < NO_MEANS_NO) {
                return Err(refusal());
            }
            let what = if need == Level::Act {
                "click and type"
            } else {
                "run code and read traffic"
            };
            let (text, note) = if tab.agent.own {
                (format!("Let {} {what} on {host}?", call.client), "")
            } else {
                (
                    format!("Let {} {what} in your {host} tab?", call.client),
                    "It would act as you, with everything you are signed in to there.",
                )
            };
            let own = tab.agent.own;
            let answer = self
                .ask_user(Kind::Allow, &call.client, &text, note, own, tab.id, WAIT)
                .await;
            // The page may have gone elsewhere while the question was open.
            if self.agent_host(tab)? != host {
                continue;
            }
            match answer {
                None => return Err(format!("The user has not answered whether you may act on {host}. Tell them Pluto is asking, then try again.")),
                Some(Answer::No) => {
                    self.agents.refused.borrow_mut().insert(key, Instant::now());
                    return Err(refusal());
                }
                Some(answer) if own => {
                    if matches!(answer, Answer::Always) {
                        self.agents.always.borrow_mut().insert(host, need);
                        self.save_agent_sites();
                    } else {
                        self.agents.once.borrow_mut().insert(key, need);
                    }
                }
                Some(_) => tab.agent.granted.set(need),
            }
        }
    }

    /// The site a tab is on, provided the agent may look at it at all.
    fn agent_host(&self, tab: &Tab) -> Outcome<String> {
        if self.tab(tab.id).is_none() {
            return Err("This tab was closed.".into());
        }
        let url = tab.source();
        let host = host_of(&url).ok_or("There is no web page in this tab. Open one first.")?;
        let shared = tab.agent.shared.borrow().clone();
        if !tab.agent.own && shared.as_ref() != Some(&host) {
            return Err(match shared {
                Some(site) => {
                    format!("The user shared this tab for {site}, and it is somewhere else now.")
                }
                None => "The user is not sharing this tab.".into(),
            });
        }
        Ok(host)
    }

    /// Ask about one step that cannot be taken back.
    async fn confirm_step(
        self: &Rc<Self>,
        call: &Call,
        tab: &Tab,
        host: &str,
        risk: &Value,
    ) -> Outcome<()> {
        let Some(kind) = risk["kind"].as_str() else {
            return Ok(());
        };
        if kind == "file" {
            return Err("This opens a file picker, which you cannot use. Use the upload tool with this reference.".into());
        }
        if is_local(host) {
            return Ok(());
        }
        let label = risk["label"].as_str().unwrap_or_default();
        let what = if label.is_empty() {
            "send this form".into()
        } else {
            format!("press “{}”", plain(label, 50))
        };
        let (what, note) = match kind {
            "pay" => (what, "This looks like buying or paying."),
            "send" => (what, "This looks like sending or publishing."),
            "delete" => (what, "This looks like removing something."),
            "agree" => (what, "This looks like agreeing to something."),
            "frame" => (
                format!(
                    "click inside a part of the page from {}",
                    if label.is_empty() { "elsewhere" } else { label }
                ),
                "Pluto cannot see what is being clicked there.",
            ),
            _ => (what, "This sends what is filled in."),
        };
        self.agree(
            call,
            tab,
            &format!("Let {} {what} on {host}?", call.client),
            note,
        )
        .await
    }

    async fn agree(self: &Rc<Self>, call: &Call, tab: &Tab, text: &str, note: &str) -> Outcome<()> {
        let wait = Duration::from_secs(300);
        let doc = tab.agent.doc.get();
        let answer = self
            .ask_user(Kind::Confirm, &call.client, text, note, false, tab.id, wait)
            .await;
        self.not_paused().await;
        match answer {
            Some(Answer::No) => {
                Err("The user said no to this step. Do not look for a way around it.".into())
            }
            None => {
                Err("The user has not answered. Tell them Pluto is asking, then try again.".into())
            }
            Some(_) if tab.agent.doc.get() != doc => {
                Err("The page changed before the user answered. Look again.".into())
            }
            Some(_) => Ok(()),
        }
    }

    // ── Tabs ────────────────────────────────────────────────────────────

    fn agent_tabs(&self, call: &Call) -> Outcome<String> {
        let current = self
            .agents
            .sessions
            .borrow()
            .get(&call.session)
            .and_then(|s| s.tab);
        let mut lines = vec![];
        for t in self.tabs.borrow().iter() {
            let url = t.url.borrow().clone();
            let shared =
                t.agent.shared.borrow().is_some() && *t.agent.shared.borrow() == host_of(&url);
            if !t.agent.own && !shared {
                continue;
            }
            let mark = if current == Some(t.id) {
                " (last used)"
            } else {
                ""
            };
            let whose = if t.agent.own {
                "yours"
            } else {
                "shared by the user, signed in as them"
            };
            lines.push(format!(
                "{}: {} — {} [{whose}]{mark}",
                t.id,
                plain(&t.title.borrow(), 100),
                url
            ));
        }
        if lines.is_empty() {
            return Ok("No tabs yet. Use `open`.".into());
        }
        Ok(page::fenced("tabs", &lines.join("\n")))
    }

    fn remember_tab(&self, call: &Call, id: u32) {
        self.agents
            .sessions
            .borrow_mut()
            .entry(call.session.clone())
            .or_default()
            .tab = Some(id);
    }

    /// The tab a call is about, awake and drawing, with nobody else using it.
    async fn use_tab(self: &Rc<Self>, call: &Call) -> Outcome<InUse> {
        let id = match call.args["tab"].as_u64() {
            Some(id) => id as u32,
            None => self
                .agents
                .sessions
                .borrow()
                .get(&call.session)
                .and_then(|s| s.tab)
                .ok_or("You have no tab yet. Use `open`, or `tabs` to see what is there.")?,
        };
        let end = Instant::now() + Duration::from_secs(120);
        let mut woken = false;
        let tab = loop {
            let tab = self
                .tab(id)
                .filter(|t| t.agent.own || t.agent.shared.borrow().is_some())
                .ok_or(format!("There is no tab {id} for you. See `tabs`."))?;
            if tab.discarded.get() {
                woken = true;
                self.revive(&tab, false);
            } else if !tab.agent.in_use() {
                break tab;
            }
            if Instant::now() > end {
                return Err("This tab is still busy with an earlier call.".into());
            }
            self.nap(30).await;
        };
        self.remember_tab(call, id);
        tab.agent.calls.set(tab.agent.calls.get() + 1);
        if tab.hidden_since.get().is_some() {
            self.draw_unseen(&tab);
        }
        let tab = InUse {
            app: Rc::downgrade(self),
            tab,
        };
        // Just woken: it is on no site at all until its page starts to load.
        if tab.loading.get() && (woken || tab.source() == "about:blank") {
            self.come_to_rest(&tab).await;
        }
        Ok(tab)
    }

    async fn agent_open(self: &Rc<Self>, call: &Call) -> Outcome<String> {
        let typed = call.need("url")?.trim();
        let url = if typed.contains("://") {
            typed.to_owned()
        } else {
            let local = is_local(typed.split([':', '/']).next().unwrap_or_default());
            format!("{}://{typed}", if local { "http" } else { "https" })
        };
        let host = host_of(&url).ok_or("Only http and https addresses can be opened.")?;
        let step = Step::open(&url);
        if call.args["tab"].is_null() {
            let id = self
                .new_agent_tab(&url)
                .await
                .ok_or("The tab could not be opened.")?;
            self.remember_tab(call, id);
            let mut call = call.clone();
            call.args = json!({ "tab": id });
            let tab = self.use_tab(&call).await?;
            self.doing(&call, &tab, &format!("Opening {host}"));
            let out = self.arrive(&tab).await?;
            self.keep_step(&call, step);
            return Ok(format!("Opened in tab {id}.\n{out}"));
        }
        let tab = self.use_tab(call).await?;
        if !tab.agent.own {
            let here = self.allow(call, &tab, Level::Act).await?;
            if here != host {
                return Err(format!("The user shared this tab for {here} only. Leave out `tab` to use one of your own."));
            }
        }
        self.doing(call, &tab, &format!("Opening {host}"));
        tab.loading.set(true);
        tab.go_to(&url);
        let out = self.arrive(&tab).await?;
        self.keep_step(call, step);
        Ok(out)
    }

    fn agent_close(self: &Rc<Self>, call: &Call) -> Outcome<String> {
        let id = call.args["tab"].as_u64().ok_or("`tab` is missing.")? as u32;
        self.tab(id)
            .filter(|t| t.agent.own)
            .ok_or("You can only close tabs of your own.")?;
        self.close_soon(id);
        Ok("Closed.".into())
    }

    // ── What only the user can do ───────────────────────────────────────

    async fn agent_hand_over(self: &Rc<Self>, call: &Call) -> Outcome<String> {
        let message = call.need("message")?.to_owned();
        let limit = call.seconds("timeout_seconds", 600.0, 10.0..=3600.0);
        let tab = self.use_tab(call).await?;
        let host = self.allow(call, &tab, Level::Read).await?;
        self.doing(call, &tab, "Waiting for you");
        let answer = self
            .ask_user(
                Kind::Hand,
                &call.client,
                &message,
                &format!("{} needs you on {host}", call.client),
                false,
                tab.id,
                limit,
            )
            .await;
        match answer {
            None => Err(
                "The user has not finished yet. Tell them what you need, then call ask_user again."
                    .into(),
            ),
            Some(Answer::No) => Err("The user declined.".into()),
            Some(_) => {
                self.doing(call, &tab, "Going on");
                Ok(format!(
                    "The user says it is done.\n{}",
                    self.arrive(&tab).await?
                ))
            }
        }
    }

    async fn hello(&self) -> bool {
        let (passed, waiting) = oneshot();
        self.agents.hello.replace(Some(passed));
        self.use_secret(super::logins::Secret::Agent);
        let wait = Duration::from_secs(120);
        self.agents.tasks.within(wait, waiting).await.flatten() == Some(true)
    }

    async fn agent_fill_login(self: &Rc<Self>, call: &Call) -> Outcome<String> {
        let tab = self.use_tab(call).await?;
        let host = self.allow(call, &tab, Level::Read).await?;
        if tab.agent.tainted.get() {
            return Err("You ran code on this site. Close your other tabs of it and reload this one first: Pluto only fills logins into a page as the site made it.".into());
        }
        let url = tab.url.borrow().clone();
        let mut logins = self.logins_for(&url);
        if let Some(name) = call.str("username") {
            logins.retain(|l| l.username.eq_ignore_ascii_case(name));
        }
        let login = logins.first().cloned().ok_or(format!(
            "No such login is saved for {host}. Use ask_user to have the user sign in."
        ))?;
        self.doing(call, &tab, "Asking to sign in");
        let who = if login.username.is_empty() {
            String::new()
        } else {
            format!(" as {}", login.username)
        };
        let text = format!("Let {} sign in to {host}{who}?", call.client);
        let note = "Pluto fills in the password itself. The agent does not get to see it.";
        self.agree(call, &tab, &text, note).await?;
        self.activate(tab.id);
        // The end-to-end test has no finger to offer. Not in release builds.
        let test = cfg!(debug_assertions) && std::env::var_os("PLUTO_TEST_NO_HELLO").is_some();
        if !test && !self.hello().await {
            return Err(
                "The user did not confirm that it is them, so nothing was filled in.".into(),
            );
        }
        if self.agent_host(&tab)? != host {
            return Err("The page changed meanwhile. Look again.".into());
        }
        tab.agent.sealed.set(true);
        if !self.fill_in(&tab, login.id) {
            return Err("Pluto could not fill this login in here.".into());
        }
        self.nap(200).await;
        self.keep_step(call, Step::fill_login(&login.username));
        let lines = self.look(&tab).await?;
        Ok(format!(
            "Filled in. Press the page's sign-in button to go on.\n{}",
            page::fenced(&host, &page::render(&lines, None, 6000))
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::super::START_URL;
    use super::*;

    #[test]
    fn permissions_are_for_web_sites() {
        assert_eq!(
            host_of("https://Shop.Example:8443/x"),
            Some("shop.example".into())
        );
        assert_eq!(host_of("http://localhost:3000/"), Some("localhost".into()));
        for url in [
            "file:///C:/secret.txt",
            "chrome-extension://abc/x",
            "https://ui.pluto.invalid/",
            START_URL,
            "javascript:1",
            "about:blank",
        ] {
            assert_eq!(host_of(url), None, "{url}");
        }
        assert!(is_local("app.localhost") && is_local("127.0.0.1"));
        assert!(!is_local("localhost.evil.com") && !is_local("notlocalhost"));
        assert!(Level::Read < Level::Act && Level::Act < Level::Debug);
    }

    #[test]
    fn card_text_is_one_plain_line() {
        assert_eq!(plain("a\n\t b\u{202e}c\u{7}", 10), "a bc");
        assert_eq!(plain("abcdef", 4), "abc…");
    }
}
