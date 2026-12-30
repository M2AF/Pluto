//! What the agents' side needs from WebView2 and Windows. The Linux build has its
//! own file with the same functions, `linux/app/src/engine.rs`.
//!
//! Pages are read and worked through DevTools methods, called in-process: no port
//! is opened.

use std::cell::Cell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Duration;

use serde_json::{json, Value};
use webview2_com::Microsoft::Web::WebView2::Win32::*;
use webview2_com::{CallDevToolsProtocolMethodCompletedHandler, ScriptDialogOpeningEventHandler};
use windows::core::{Result as WinResult, HSTRING};
use windows::Win32::System::SystemInformation::GetLocalTime;
use windows::Win32::UI::WindowsAndMessaging::{
    FlashWindowEx, KillTimer, SetTimer, FLASHWINFO, FLASHW_TIMERNOFG, FLASHW_TRAY,
};

use super::page::{key_code, GONE, LONGEST_SHOT};
use super::{host_of, plain, Answer, Kind, Outcome, TabState};
use crate::app::{App, Cmd, Tab, TIMER_AGENT};
use crate::store::Settings;
use crate::task::{oneshot, Receiver, Sender};
use crate::view::text;
use crate::{system, window};

#[path = "devtools.rs"]
mod devtools;
pub use devtools::Trace as Recording;

/// Agents browse here: nothing the user is signed in to, and no extensions.
pub const PROFILE: &str = "PlutoAgents";
const SCRIPT: &str = include_str!("../../../ui/agent-page.js");
const CDP_LIMIT: Duration = Duration::from_secs(30);

/// Kept with each tab.
#[derive(Default)]
pub struct State {
    /// The world Pluto's own script runs in, and the document it is for.
    world: Cell<Option<(u32, i64)>>,
}

/// Year, month, day, hour, minute, second.
pub fn local_time() -> [u16; 6] {
    // SAFETY: no preconditions.
    let t = unsafe { GetLocalTime() };
    [t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond]
}

impl TabState {
    /// Remember why a page did not load, for whoever asked for it.
    pub fn load_failed(&self, args: &ICoreWebView2NavigationCompletedEventArgs) {
        let mut status = COREWEBVIEW2_WEB_ERROR_STATUS::default();
        // SAFETY: COM call on the UI thread with a valid out-pointer.
        let known = unsafe { args.WebErrorStatus(&mut status) }.is_ok();
        // A download or a newer navigation takes over from this one.
        if self.own
            && known
            && status != COREWEBVIEW2_WEB_ERROR_STATUS_OPERATION_CANCELED
            && status != COREWEBVIEW2_WEB_ERROR_STATUS_CONNECTION_ABORTED
        {
            self.note(format!(
                "The page did not load properly (error {}).",
                status.0
            ));
        }
    }
}

/// Lets the page go on when a dialog's answer never comes.
struct Held(ICoreWebView2Deferral);

impl Drop for Held {
    fn drop(&mut self) {
        // SAFETY: COM call on the UI thread, once.
        unsafe {
            let _ = self.0.Complete();
        }
    }
}

impl Tab {
    /// Where the tab is right now. `url` can be a moment behind.
    pub(super) fn source(&self) -> String {
        // SAFETY: COM call on the UI thread.
        text(|p| unsafe { self.view.web.Source(p) })
    }

    pub(super) fn draw(&self, on: bool) {
        self.view.show(on);
    }

    pub(super) fn go_to(&self, url: &str) {
        self.view.navigate(url);
    }

    /// Back, forward or reload.
    pub(super) fn travel(&self, action: &str) -> Outcome<()> {
        // SAFETY: COM calls on the UI thread.
        unsafe {
            match action {
                "back" => self.view.web.GoBack(),
                "forward" => self.view.web.GoForward(),
                "reload" => self.view.web.Reload(),
                _ => return Err("Use back, forward or reload.".into()),
            }
            .map_err(|e| e.message())?;
        }
        Ok(())
    }
}

impl App {
    pub(super) fn agents_dir(&self) -> PathBuf {
        self.store.webview_dir().with_file_name("Agents")
    }

    pub(super) fn agents_allowed(&self) -> bool {
        self.store.settings().allow_agents
    }

    pub(super) fn agents_ask_in_app(&self) -> bool {
        self.store.settings().agents_ask_in_app
    }

    pub(super) fn save_agents_allowed(&self, on: bool) {
        self.store.save_settings(&Settings {
            allow_agents: on,
            ..self.store.settings()
        });
    }

    pub(super) fn tell_user(&self, text: String) {
        self.post(Cmd::Say(text));
    }

    pub(super) fn copy_text(&self, text: &str) {
        if let Err(e) = system::copy_text(self.hwnd, text) {
            self.tell_user(format!("It could not be copied.\n\n{}", e.message()));
        }
    }

    pub(super) fn open_folder(&self, dir: &Path) {
        self.shell_open(dir);
    }

    pub(super) fn call_attention(&self) {
        let flash = FLASHWINFO {
            cbSize: size_of::<FLASHWINFO>() as u32,
            hwnd: self.hwnd,
            dwFlags: FLASHW_TRAY | FLASHW_TIMERNOFG,
            uCount: 3,
            dwTimeout: 0,
        };
        // SAFETY: a valid struct for our own window.
        unsafe {
            let _ = FlashWindowEx(&flash);
        }
    }

    pub(super) fn set_agent_timer(&self) {
        // SAFETY: a timer on our own window.
        unsafe {
            match self.agents.tasks.next_due() {
                Some(wait) => {
                    let wait = (wait.as_millis() as u32).saturating_add(1);
                    SetTimer(Some(self.hwnd), TIMER_AGENT, wait, None);
                }
                None => drop(KillTimer(Some(self.hwnd), TIMER_AGENT)),
            }
        }
    }

    pub(super) async fn new_agent_tab(self: &Rc<Self>, url: &str) -> Option<u32> {
        let (made, waiting) = oneshot();
        self.open_tab(url, false, None, true, move |tab| {
            made.send(tab.map(|t| t.id))
        });
        waiting.await.flatten()
    }

    pub(super) fn close_soon(&self, id: u32) {
        self.post(Cmd::Close(id));
    }

    /// Have a tab that is out of sight work as if it were in view.
    pub(super) fn draw_unseen(&self, tab: &Tab) {
        // Its visual stays hidden, but a page that is not drawing answers
        // neither screenshots nor clicks.
        if !window::is_minimized(self.hwnd) {
            let (w, h) = window::client_size(self.hwnd);
            tab.view.layout(w, h, self.scale.get());
        }
        tab.view.show(true);
    }

    /// Pages in the agents' profile cannot open a window of their own to ask
    /// something: it goes on the card, or is answered for the agent.
    pub(in crate::app) fn watch_dialogs(self: &Rc<Self>, tab: &Rc<Tab>) -> WinResult<()> {
        let (weak, id) = (Rc::downgrade(self), Rc::downgrade(tab));
        let handler = ScriptDialogOpeningEventHandler::create(Box::new(move |_, args| {
            let (Some(app), Some(tab), Some(args)) = (weak.upgrade(), id.upgrade(), args) else {
                return Ok(());
            };
            // SAFETY: COM calls on the UI thread; the deferral keeps `args` valid.
            unsafe {
                let mut kind = COREWEBVIEW2_SCRIPT_DIALOG_KIND::default();
                args.Kind(&mut kind)?;
                if kind == COREWEBVIEW2_SCRIPT_DIALOG_KIND_BEFOREUNLOAD {
                    return args.Accept();
                }
                let message = plain(&text(|p| args.Message(p)), 300);
                if kind == COREWEBVIEW2_SCRIPT_DIALOG_KIND_ALERT && tab.agent.in_use() {
                    tab.agent
                        .note(format!("The page showed a message: {message}"));
                    return Ok(());
                }
                let held = Held(args.GetDeferral()?);
                let host = host_of(&tab.url.borrow()).unwrap_or_default();
                let limit = Duration::from_secs(300);
                let job = app.clone();
                app.agents.tasks.spawn(async move {
                    let _held = held;
                    let who = format!("{host} asks");
                    let ask =
                        job.ask_user(Kind::Dialog, &host, &message, &who, false, tab.id, limit);
                    let yes = matches!(ask.await, Some(Answer::Yes | Answer::Always));
                    if yes {
                        let _ = args.Accept();
                    }
                    let how = if yes { "agreed" } else { "said no" };
                    tab.agent
                        .note(format!("The page asked: {message} The user {how}."));
                });
            }
            Ok(())
        }));
        // SAFETY: COM calls on the UI thread; the handler holds weak references.
        unsafe {
            tab.view
                .web
                .Settings()?
                .SetAreDefaultScriptDialogsEnabled(false)?;
            tab.view.web.add_ScriptDialogOpening(&handler, &mut 0)
        }
    }

    // ── DevTools ────────────────────────────────────────────────────────

    /// Call a DevTools method on a tab. Runs in-process: no port is opened.
    async fn cdp(&self, tab: &Tab, method: &str, params: Value) -> Outcome<Value> {
        self.cdp_within(tab, method, params, CDP_LIMIT).await
    }

    async fn cdp_within(
        &self,
        tab: &Tab,
        method: &str,
        params: Value,
        limit: Duration,
    ) -> Outcome<Value> {
        let (answer, waiting): (Sender<Outcome<Value>>, Receiver<_>) = oneshot();
        let handler =
            CallDevToolsProtocolMethodCompletedHandler::create(Box::new(move |status, result| {
                let value = serde_json::from_str::<Value>(&result).unwrap_or_default();
                answer.send(match status {
                    Ok(()) => Ok(value),
                    Err(e) => Err(value["message"]
                        .as_str()
                        .map_or_else(|| e.message(), str::to_owned)),
                });
                Ok(())
            }));
        let (name, params) = (HSTRING::from(method), HSTRING::from(params.to_string()));
        // SAFETY: COM call on the UI thread; the strings outlive it.
        unsafe {
            tab.view
                .web
                .CallDevToolsProtocolMethod(&name, &params, &handler)
        }
        .map_err(|e| e.message())?;
        match self.agents.tasks.within(limit, waiting).await {
            Some(Some(result)) => result,
            Some(None) => Err("The page went away.".into()),
            None => Err(format!("The page did not respond ({method}).")),
        }
    }

    // ── Looking ─────────────────────────────────────────────────────────

    async fn world(&self, tab: &Tab) -> Outcome<i64> {
        let doc = tab.agent.doc.get();
        if let Some((_, world)) = tab.agent.engine.world.get().filter(|(d, _)| *d == doc) {
            return Ok(world);
        }
        let tree = self.cdp(tab, "Page.getFrameTree", json!({})).await?;
        let frame = &tree["frameTree"]["frame"]["id"];
        let world = self
            .cdp(
                tab,
                "Page.createIsolatedWorld",
                json!({ "frameId": frame, "worldName": "Pluto" }),
            )
            .await?;
        let world = world["executionContextId"]
            .as_i64()
            .ok_or("The page is not ready.")?;
        tab.agent.engine.world.set(Some((doc, world)));
        Ok(world)
    }

    /// Run a function of agent-page.js, such as `text()`.
    pub(super) async fn page(&self, tab: &Tab, call: &str) -> Outcome<Value> {
        for again in [true, false] {
            let world = self.world(tab).await?;
            let run = json!({
                "contextId": world,
                "expression": format!("({SCRIPT}).{call}"),
                "returnByValue": true, "awaitPromise": true,
            });
            match self.cdp(tab, "Runtime.evaluate", run).await {
                Ok(answer) => return value_of(answer),
                Err(e) if again => {
                    let _ = e;
                    tab.agent.engine.world.set(None);
                }
                Err(e) => return Err(e),
            }
        }
        unreachable!()
    }

    /// The same for a function about one element.
    pub(super) async fn on_node(
        &self,
        tab: &Tab,
        node: i64,
        function: &str,
        args: Vec<Value>,
    ) -> Outcome<Value> {
        let object = self.object(tab, node).await?;
        let args = args.into_iter().map(|a| json!({ "value": a })).collect();
        value_of(self.call_on(tab, &object, function, args, true).await?)
    }

    async fn call_on(
        &self,
        tab: &Tab,
        object: &str,
        function: &str,
        mut args: Vec<Value>,
        by_value: bool,
    ) -> Outcome<Value> {
        args.insert(0, json!({ "value": function }));
        let run = json!({
            "objectId": object,
            "functionDeclaration": format!("function(name, ...args) {{ return ({SCRIPT})[name](this, ...args) }}"),
            "arguments": args, "returnByValue": by_value,
        });
        self.cdp(tab, "Runtime.callFunctionOn", run).await
    }

    async fn object(&self, tab: &Tab, node: i64) -> Outcome<String> {
        let world = self.world(tab).await?;
        let ours = json!({ "backendNodeId": node, "executionContextId": world });
        let found = match self.cdp(tab, "DOM.resolveNode", ours).await {
            Ok(found) => found,
            // In a frame, which has worlds of its own.
            Err(_) => self
                .cdp(tab, "DOM.resolveNode", json!({ "backendNodeId": node }))
                .await
                .map_err(|_| GONE)?,
        };
        found["object"]["objectId"]
            .as_str()
            .map(str::to_owned)
            .ok_or(GONE.into())
    }

    /// The accessibility nodes of the page, and of the frames in it by the element
    /// that holds them.
    pub(super) async fn outline(
        &self,
        tab: &Tab,
    ) -> Outcome<(Vec<Value>, HashMap<i64, Vec<Value>>)> {
        let tree = self.cdp(tab, "Page.getFrameTree", json!({})).await?;
        let mut frames = HashMap::new();
        let mut left: Vec<&Value> = tree["frameTree"]["childFrames"]
            .as_array()
            .into_iter()
            .flatten()
            .collect();
        while let Some(frame) = left.pop() {
            left.extend(frame["childFrames"].as_array().into_iter().flatten());
            let id = &frame["frame"]["id"];
            // Frames of other sites run elsewhere and answer neither question.
            let owner = self
                .cdp(tab, "DOM.getFrameOwner", json!({ "frameId": id }))
                .await;
            let nodes = self
                .cdp(tab, "Accessibility.getFullAXTree", json!({ "frameId": id }))
                .await;
            if let (Ok(owner), Ok(mut nodes)) = (owner, nodes) {
                if let (Some(owner), Value::Array(nodes)) =
                    (owner["backendNodeId"].as_i64(), nodes["nodes"].take())
                {
                    frames.insert(owner, nodes);
                }
            }
        }
        let mut all = self
            .cdp(tab, "Accessibility.getFullAXTree", json!({}))
            .await?;
        let Value::Array(nodes) = all["nodes"].take() else {
            return Err("The page could not be read.".into());
        };
        Ok((nodes, frames))
    }

    /// The page as a JPEG in base64, one pixel per CSS pixel.
    pub(super) async fn draw_page(&self, tab: &Tab, full: bool) -> Outcome<String> {
        let layout = self.cdp(tab, "Page.getLayoutMetrics", json!({})).await?;
        let n = |v: &Value| v.as_f64().unwrap_or_default();
        let view = &layout["cssVisualViewport"];
        let (x, y, w, h) = if full {
            let size = &layout["cssContentSize"];
            (
                0.0,
                0.0,
                n(&size["width"]),
                n(&size["height"]).min(LONGEST_SHOT),
            )
        } else {
            (
                n(&view["pageX"]),
                n(&view["pageY"]),
                n(&view["clientWidth"]),
                n(&view["clientHeight"]),
            )
        };
        // The clip's scale comes on top of the display's own.
        let device = self
            .page(tab, "ratio()")
            .await?
            .as_f64()
            .unwrap_or(1.0)
            .max(0.1);
        let shot = json!({
            "format": "jpeg", "quality": 80, "captureBeyondViewport": full,
            "clip": { "x": x, "y": y, "width": w, "height": h, "scale": 1.0 / device },
        });
        let shot = self.cdp(tab, "Page.captureScreenshot", shot).await?;
        shot["data"]
            .as_str()
            .map(str::to_owned)
            .ok_or("The page could not be drawn.".into())
    }

    // ── Acting ──────────────────────────────────────────────────────────

    /// Scroll an element into view and say where its middle is.
    pub(super) async fn place(&self, tab: &Tab, node: i64) -> Outcome<(f64, f64)> {
        let id = json!({ "backendNodeId": node });
        let hidden =
            "It is not visible, so it cannot be used. Something may have to be opened first.";
        self.cdp(tab, "DOM.scrollIntoViewIfNeeded", id.clone())
            .await
            .map_err(|_| hidden)?;
        let quads = self
            .cdp(tab, "DOM.getContentQuads", id)
            .await
            .map_err(|_| hidden)?;
        let quad: Vec<f64> = quads["quads"][0]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_f64)
            .collect();
        if quad.len() != 8 {
            return Err(hidden.into());
        }
        let middle = |i: usize| (quad[i] + quad[i + 2] + quad[i + 4] + quad[i + 6]) / 4.0;
        Ok((middle(0), middle(1)))
    }

    /// The element a click at a point would land on.
    async fn hit(&self, tab: &Tab, (x, y): (f64, f64)) -> Option<String> {
        let at = json!({ "x": x as i64, "y": y as i64, "includeUserAgentShadowDOM": false });
        let hit = self.cdp(tab, "DOM.getNodeForLocation", at).await.ok()?;
        self.object(tab, hit["backendNodeId"].as_i64()?).await.ok()
    }

    /// Outline what is about to be used, if the user can see it.
    pub(super) async fn point_out(&self, tab: &Tab, node: i64) {
        if tab.id != self.active.get() || tab.hidden_since.get().is_some() {
            return;
        }
        let lime = |a: f64| json!({ "r": 189, "g": 236, "b": 137, "a": a });
        let _ = self.cdp(tab, "DOM.enable", json!({})).await;
        let _ = self.cdp(tab, "Overlay.enable", json!({})).await;
        let show = json!({
            "backendNodeId": node,
            "highlightConfig": { "contentColor": lime(0.25), "paddingColor": lime(0.25), "borderColor": lime(1.0) },
        });
        if self.cdp(tab, "Overlay.highlightNode", show).await.is_ok() {
            self.nap(350).await;
            let _ = self.cdp(tab, "Overlay.hideHighlight", json!({})).await;
        }
        // Left on, it would answer the user's own DevTools as well.
        let _ = self.cdp(tab, "Overlay.disable", json!({})).await;
    }

    async fn mouse_at(
        &self,
        tab: &Tab,
        kind: &str,
        (x, y): (f64, f64),
        button: &str,
        clicks: u32,
    ) -> Outcome<()> {
        let held = if kind == "mousePressed" {
            match button {
                "left" => 1,
                "right" => 2,
                "middle" => 4,
                _ => 0,
            }
        } else {
            0
        };
        let event = json!({ "type": kind, "x": x, "y": y, "button": button, "buttons": held, "clickCount": clicks });
        // A message box the page opens holds the answer back until it is closed.
        self.cdp_within(
            tab,
            "Input.dispatchMouseEvent",
            event,
            Duration::from_secs(310),
        )
        .await
        .map(drop)
    }

    /// What a click would land on: something covering the element that is meant,
    /// and why the user should be asked first, or null.
    pub(super) async fn aim(
        &self,
        tab: &Tab,
        node: Option<i64>,
        at: (f64, f64),
    ) -> Outcome<(Option<String>, Value)> {
        let mut hit = self.hit(tab, at).await;
        if let (Some(node), Some(object)) = (node, &hit) {
            let target = self.object(tab, node).await?;
            let hit_too = vec![json!({ "objectId": object })];
            // Different worlds cannot be compared: that is a frame, and fine.
            if let Ok(covered) = self.call_on(tab, &target, "covered", hit_too, true).await {
                if let Some(by) = value_of(covered)?.as_str() {
                    return Ok((Some(by.to_owned()), Value::Null));
                }
            }
        } else if let Some(node) = node {
            hit = Some(self.object(tab, node).await?);
        }
        let risk = match &hit {
            Some(object) => value_of(self.call_on(tab, object, "click", vec![], true).await?)?,
            None => Value::Null,
        };
        Ok((None, risk))
    }

    pub(super) async fn point_at(&self, tab: &Tab, at: (f64, f64)) -> Outcome<()> {
        self.mouse_at(tab, "mouseMoved", at, "none", 0).await
    }

    pub(super) async fn click_at(
        &self,
        tab: &Tab,
        at: (f64, f64),
        button: &str,
        double: bool,
    ) -> Outcome<()> {
        self.point_at(tab, at).await?;
        for n in 1..=if double { 2 } else { 1 } {
            self.mouse_at(tab, "mousePressed", at, button, n).await?;
            self.mouse_at(tab, "mouseReleased", at, button, n).await?;
        }
        Ok(())
    }

    /// Type into what has the keyboard.
    pub(super) async fn insert_text(&self, tab: &Tab, text: &str) -> Outcome<()> {
        self.cdp(tab, "Input.insertText", json!({ "text": text }))
            .await
            .map(drop)
    }

    /// `modifiers`: 1 Alt, 2 Ctrl, 4 Win, 8 Shift.
    pub(super) async fn key(&self, tab: &Tab, key: &str, modifiers: u32) -> Outcome<()> {
        let (key, code, vk, mut text) = key_code(key).ok_or_else(|| {
            format!("Unknown key: {key}. Use names such as Enter, ArrowDown or a.")
        })?;
        // With Ctrl, Alt or Win a letter is a command, not text.
        if modifiers & 7 != 0 {
            text.clear();
        }
        let limit = Duration::from_secs(310);
        let down = json!({
            "type": if text.is_empty() { "rawKeyDown" } else { "keyDown" },
            "key": key, "code": code, "windowsVirtualKeyCode": vk, "modifiers": modifiers, "text": text,
        });
        self.cdp_within(tab, "Input.dispatchKeyEvent", down, limit)
            .await?;
        let up = json!({ "type": "keyUp", "key": key, "code": code, "windowsVirtualKeyCode": vk, "modifiers": modifiers });
        self.cdp_within(tab, "Input.dispatchKeyEvent", up, limit)
            .await
            .map(drop)
    }

    /// The file field an element is or belongs to.
    pub(super) async fn file_field(&self, tab: &Tab, node: i64) -> Outcome<Option<String>> {
        let object = self.object(tab, node).await?;
        let field = self
            .call_on(tab, &object, "fileField", vec![], false)
            .await?;
        Ok(field["result"]["objectId"].as_str().map(str::to_owned))
    }

    pub(super) async fn put_file(&self, tab: &Tab, field: String, path: &Path) -> Outcome<()> {
        let files = json!({ "files": [path], "objectId": field });
        self.cdp(tab, "DOM.setFileInputFiles", files)
            .await
            .map(drop)
    }
}

/// The value of an evaluation, or what it threw.
pub(super) fn value_of(mut answer: Value) -> Outcome<Value> {
    let thrown = &answer["exceptionDetails"];
    if !thrown.is_null() {
        let text = thrown["exception"]["description"]
            .as_str()
            .or(thrown["exception"]["value"].as_str())
            .or(thrown["text"].as_str())
            .unwrap_or("The page's script failed.");
        return Err(text.into());
    }
    let result = &mut answer["result"];
    if result["value"].is_null() && !result["description"].is_null() {
        return Ok(result["description"].take());
    }
    Ok(result["value"].take())
}
