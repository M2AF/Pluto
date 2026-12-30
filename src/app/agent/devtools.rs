//! Developer tools through the DevTools protocol: recording, running code, device
//! emulation, and measuring.

use std::cell::RefCell;
use std::fmt::Write;
use std::rc::Rc;
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use webview2_com::DevToolsProtocolEventReceivedEventHandler;
use windows::core::HSTRING;

use super::value_of;
use crate::app::agent::debug::{
    keep, measured, string, Message, Recorder, Request, MOST_MESSAGES, MOST_REQUESTS,
};
use crate::app::agent::page::fenced;
use crate::app::agent::{host_of, plain, Call, InUse, Outcome};
use crate::app::{App, Tab};
use crate::task::{oneshot, Sender};
use crate::view::text;

/// Waiting for the trace of a tab to be finished.
pub type Trace = RefCell<Option<Sender<Value>>>;

impl Recorder {
    fn event(&self, tab: &Tab, name: &str, e: &Value) {
        if name == "Tracing.tracingComplete" {
            if let Some(waiting) = self.engine.take() {
                waiting.send(e["stream"].clone());
            }
            return;
        }
        // Nothing of a page that a saved password was put into.
        if tab.agent.sealed.get() {
            return;
        }
        let site = host_of(&tab.url.borrow());
        let say = |text: String| {
            let text = text.chars().take(4000).collect();
            keep(
                &self.messages,
                Message {
                    site: site.clone(),
                    text,
                },
                MOST_MESSAGES,
            );
        };
        match name {
            "Runtime.consoleAPICalled" => {
                let args: Vec<String> = e["args"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(shown)
                    .collect();
                let at = &e["stackTrace"]["callFrames"][0];
                say(format!(
                    "{}: {}{}",
                    string(&e["type"]),
                    args.join(" "),
                    place(at)
                ));
            }
            "Runtime.exceptionThrown" => {
                let d = &e["exceptionDetails"];
                let what = d["exception"]["description"]
                    .as_str()
                    .or(d["text"].as_str());
                say(format!("uncaught: {}{}", what.unwrap_or("error"), place(d)));
            }
            "Log.entryAdded" => {
                let l = &e["entry"];
                say(format!(
                    "{}: {} ({})",
                    string(&l["level"]),
                    string(&l["text"]),
                    string(&l["url"])
                ));
            }
            "Network.requestWillBeSent" => {
                let r = &e["request"];
                let url = string(&r["url"]);
                if url.starts_with("data:") {
                    return;
                }
                let request = Request {
                    // The address bar still shows the old page when a new one is asked for.
                    site: if e["type"] == "Document" {
                        host_of(&string(&e["documentURL"]))
                    } else {
                        site.clone()
                    },
                    id: string(&e["requestId"]),
                    method: string(&r["method"]),
                    url,
                    kind: string(&e["type"]).to_lowercase(),
                    sent: r["headers"].clone(),
                    body: string(&r["postData"]),
                    started: e["timestamp"].as_f64().unwrap_or_default(),
                    status: "pending".into(),
                    mime: String::new(),
                    received: Value::Null,
                    took: None,
                    size: 0.0,
                };
                keep(&self.requests, request, MOST_REQUESTS);
            }
            _ => {
                let id = string(&e["requestId"]);
                let mut requests = self.requests.borrow_mut();
                let Some(r) = requests.iter_mut().rev().find(|r| r.id == id) else {
                    return;
                };
                match name {
                    "Network.responseReceived" => {
                        r.status = e["response"]["status"].to_string();
                        r.mime = string(&e["response"]["mimeType"]);
                        r.received = e["response"]["headers"].clone();
                    }
                    "Network.loadingFinished" | "Network.loadingFailed" => {
                        r.took = e["timestamp"].as_f64().map(|t| (t - r.started) * 1000.0);
                        r.size = e["encodedDataLength"].as_f64().unwrap_or_default();
                        if name == "Network.loadingFailed" {
                            r.status = format!("failed: {}", string(&e["errorText"]));
                        }
                    }
                    _ => {}
                }
            }
        }
    }
}

fn place(at: &Value) -> String {
    match at["url"].as_str().filter(|u| !u.is_empty()) {
        Some(url) => format!(" ({url}:{})", at["lineNumber"].as_i64().unwrap_or(0) + 1),
        None => String::new(),
    }
}

/// One argument of a console call.
fn shown(arg: &Value) -> String {
    if let Some(s) = arg["value"].as_str() {
        return s.into();
    }
    if !arg["value"].is_null() {
        return arg["value"].to_string();
    }
    let preview: Vec<String> = arg["preview"]["properties"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|p| format!("{}: {}", string(&p["name"]), string(&p["value"])))
        .collect();
    if preview.is_empty() {
        arg["description"]
            .as_str()
            .or(arg["type"].as_str())
            .unwrap_or("null")
            .into()
    } else {
        format!("{{{}}}", preview.join(", "))
    }
}

impl App {
    /// Start recording what a tab logs and asks for, once.
    pub(in crate::app::agent) async fn recorder(
        self: &Rc<Self>,
        tab: &InUse,
    ) -> Outcome<(Rc<Recorder>, bool)> {
        if let Some(r) = tab.agent.recorder.borrow().clone() {
            return Ok((r, false));
        }
        let recorder = Rc::new(Recorder::default());
        for name in [
            "Runtime.consoleAPICalled",
            "Runtime.exceptionThrown",
            "Log.entryAdded",
            "Network.requestWillBeSent",
            "Network.responseReceived",
            "Network.loadingFinished",
            "Network.loadingFailed",
            "Tracing.tracingComplete",
        ] {
            let (to, of) = (Rc::downgrade(&recorder), Rc::downgrade(&tab.tab));
            let handler =
                DevToolsProtocolEventReceivedEventHandler::create(Box::new(move |_, args| {
                    if let (Some(to), Some(of), Some(args)) = (to.upgrade(), of.upgrade(), args) {
                        // SAFETY: COM call on the UI thread.
                        let json = text(|p| unsafe { args.ParameterObjectAsJson(p) });
                        to.event(&of, name, &serde_json::from_str(&json).unwrap_or_default());
                    }
                    Ok(())
                }));
            // SAFETY: COM calls on the UI thread; the handler holds weak references.
            unsafe {
                tab.view
                    .web
                    .GetDevToolsProtocolEventReceiver(&HSTRING::from(name))
                    .and_then(|r| r.add_DevToolsProtocolEventReceived(&handler, &mut 0))
                    .map_err(|e| e.message())?;
            }
        }
        tab.agent.recorder.replace(Some(recorder.clone()));
        for domain in ["Runtime", "Log", "Network"] {
            self.cdp(tab, &format!("{domain}.enable"), json!({}))
                .await?;
        }
        Ok((recorder, true))
    }

    pub(in crate::app::agent) async fn response_body(
        &self,
        tab: &Tab,
        _: &Recorder,
        id: &str,
    ) -> Option<String> {
        let body = self
            .cdp(tab, "Network.getResponseBody", json!({ "requestId": id }))
            .await
            .ok()?;
        Some(if body["base64Encoded"] == true {
            "(binary)".into()
        } else {
            string(&body["body"])
        })
    }

    pub(in crate::app::agent) async fn run_code(&self, tab: &Tab, script: &str) -> Outcome<Value> {
        let run = json!({
            "expression": script, "returnByValue": true, "awaitPromise": true,
            "replMode": true, "timeout": 20_000,
        });
        value_of(self.cdp(tab, "Runtime.evaluate", run).await?)
    }

    pub(in crate::app::agent) async fn agent_emulate(
        self: &Rc<Self>,
        call: &Call,
    ) -> Outcome<String> {
        let (tab, host, ..) = self.debug(call, "Changing the view of").await?;
        let (w, h) = (call.args["width"].as_u64(), call.args["height"].as_u64());
        let mobile = call.flag("mobile");
        let mut said = vec![];
        if w.is_some() || h.is_some() || mobile {
            let w = w
                .unwrap_or(if mobile { 390 } else { 1280 })
                .clamp(200, 4000);
            let h = h.unwrap_or(if mobile { 844 } else { 800 }).clamp(200, 4000);
            let size = json!({ "width": w, "height": h, "deviceScaleFactor": 0, "mobile": mobile });
            self.cdp(&tab, "Emulation.setDeviceMetricsOverride", size)
                .await?;
            said.push(format!(
                "{w} × {h}{}",
                if mobile { ", as a phone" } else { "" }
            ));
        } else {
            self.cdp(&tab, "Emulation.clearDeviceMetricsOverride", json!({}))
                .await?;
        }
        self.cdp(
            &tab,
            "Emulation.setTouchEmulationEnabled",
            json!({ "enabled": mobile }),
        )
        .await?;
        let scheme = call.str("color_scheme").unwrap_or_default();
        let media = json!({ "features": [{ "name": "prefers-color-scheme", "value": scheme }] });
        self.cdp(&tab, "Emulation.setEmulatedMedia", media).await?;
        if !scheme.is_empty() {
            said.push(format!("{scheme} mode"));
        }
        let network = call.str("network").unwrap_or("normal");
        // Latency in ms, then bytes per second. -1 is no limit.
        let (offline, latency, speed) = match network {
            "offline" => (true, 0, 0),
            "slow" => (false, 400, 50_000),
            "fast" => (false, 60, 1_100_000),
            _ => (false, 0, -1),
        };
        let conditions = json!({ "offline": offline, "latency": latency, "downloadThroughput": speed, "uploadThroughput": speed });
        self.cdp(&tab, "Network.emulateNetworkConditions", conditions)
            .await?;
        if network != "normal" {
            said.push(format!("{network} network"));
        }
        Ok(if said.is_empty() {
            format!("{host} is shown normally again.")
        } else {
            format!(
                "{host} is now shown with: {}. Reload if the site decides this when it loads.",
                said.join(", ")
            )
        })
    }

    pub(in crate::app::agent) async fn agent_performance(
        self: &Rc<Self>,
        call: &Call,
    ) -> Outcome<String> {
        let (tab, host, recorder, _) = self.debug(call, "Measuring").await?;
        let long = call.seconds("seconds", 5.0, 1.0..=30.0);
        recorder.requests.borrow_mut().clear();
        self.cdp(&tab, "Profiler.enable", json!({})).await?;
        self.cdp(&tab, "Profiler.start", json!({})).await?;
        let categories = "devtools.timeline,v8.execute,blink.user_timing,loading,latencyInfo,disabled-by-default-devtools.timeline,disabled-by-default-devtools.timeline.frame,disabled-by-default-lighthouse";
        let tracing = self
            .cdp(
                &tab,
                "Tracing.start",
                json!({ "transferMode": "ReturnAsStream", "categories": categories }),
            )
            .await;
        // SAFETY: COM call on the UI thread.
        unsafe {
            let _ = tab.view.web.Reload();
        }
        let start = Instant::now();
        self.come_to_rest(&tab).await;
        let left = long.saturating_sub(start.elapsed());
        self.nap(left.as_millis() as u64).await;

        let vitals = self.page(&tab, "vitals()").await;
        let profile = self.cdp(&tab, "Profiler.stop", json!({})).await;
        let _ = self.cdp(&tab, "Profiler.disable", json!({})).await;
        let saved = match tracing {
            Ok(_) => self.save_trace(&tab, &recorder, &host).await,
            Err(e) => Err(e),
        };

        let mut body = measured(&vitals?, &recorder);
        if let Ok(profile) = profile {
            body += "Functions that took the most time themselves:\n";
            for (ms, what) in hottest(&profile["profile"]).into_iter().take(10) {
                let _ = writeln!(body, "  {ms:.0} ms  {}", plain(&what, 200));
            }
        }
        let saved = match saved {
            Ok(path) => format!("Trace: {path} (open it in the DevTools Performance panel, F12)"),
            Err(e) => format!("No trace could be saved: {e}"),
        };
        Ok(format!("{}\n{saved}", fenced(&host, &body)))
    }

    async fn save_trace(&self, tab: &Tab, recorder: &Recorder, host: &str) -> Outcome<String> {
        let (done, waiting) = oneshot();
        recorder.engine.replace(Some(done));
        // A mark in the trace that says which process is this tab's.
        let mark = format!("pluto-{}", tab.agent.calls.as_ptr() as usize);
        self.page(tab, &format!("mark({})", json!(mark))).await?;
        self.cdp(tab, "Tracing.end", json!({})).await?;
        let stream = self
            .agents
            .tasks
            .within(Duration::from_secs(30), waiting)
            .await
            .flatten()
            .ok_or("the engine did not finish it")?;
        let mut trace = String::new();
        loop {
            let part = self
                .cdp(tab, "IO.read", json!({ "handle": stream, "size": 1 << 20 }))
                .await?;
            trace += part["data"].as_str().unwrap_or_default();
            if part["eof"] == true {
                break;
            }
        }
        let _ = self.cdp(tab, "IO.close", json!({ "handle": stream })).await;
        let trace = only_this_tab(&trace, &mark).ok_or("the trace could not be read")?;
        let dir = self.agents_dir().join("Traces");
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        let path = dir.join(format!(
            "{}-{stamp}.json",
            host.replace(|c: char| !c.is_ascii_alphanumeric() && c != '.', "_")
        ));
        std::fs::create_dir_all(&dir)
            .and_then(|()| std::fs::write(&path, trace))
            .map_err(|e| e.to_string())?;
        Ok(path.display().to_string())
    }
}

/// The engine traces the whole browser. Leave out everything that is not about
/// the tab: the addresses of the user's own tabs, for one.
fn only_this_tab(trace: &str, mark: &str) -> Option<String> {
    let mut trace: Value = serde_json::from_str(trace).ok()?;
    let events = trace["traceEvents"].as_array_mut()?;
    let pid = events.iter().find(|e| e["name"] == mark)?["pid"].clone();
    events.retain_mut(|e| {
        if e["name"] == "TracingStartedInBrowser" {
            if let Some(frames) = e["args"]["data"]["frames"].as_array_mut() {
                frames.retain(|f| f["processId"] == pid);
            }
            return true;
        }
        e["pid"] == pid
    });
    let events = trace["traceEvents"].take();
    Some(json!({ "traceEvents": events }).to_string())
}

/// Time spent in each function itself, from a CPU profile.
fn hottest(profile: &Value) -> Vec<(f64, String)> {
    let mut spent = std::collections::HashMap::<i64, f64>::new();
    let samples = profile["samples"].as_array().into_iter().flatten();
    let steps = profile["timeDeltas"].as_array().into_iter().flatten();
    for (sample, step) in samples.zip(steps) {
        *spent
            .entry(sample.as_i64().unwrap_or_default())
            .or_default() += step.as_f64().unwrap_or_default() / 1000.0;
    }
    let mut by_name = std::collections::HashMap::<String, f64>::new();
    for node in profile["nodes"].as_array().into_iter().flatten() {
        let f = &node["callFrame"];
        let name = string(&f["functionName"]);
        if matches!(name.as_str(), "(idle)" | "(program)" | "(root)") {
            continue;
        }
        let name = if name.is_empty() {
            "(anonymous)".into()
        } else {
            name
        };
        let ms = spent
            .get(&node["id"].as_i64().unwrap_or_default())
            .copied()
            .unwrap_or_default();
        *by_name.entry(format!("{name}{}", place(f))).or_default() += ms;
    }
    let mut all: Vec<(f64, String)> = by_name
        .into_iter()
        .map(|(n, ms)| (ms, n))
        .filter(|(ms, _)| *ms >= 0.5)
        .collect();
    all.sort_by(|a, b| b.0.total_cmp(&a.0));
    all
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn traces_keep_to_one_tab() {
        let trace = json!({ "metadata": { "x": "secret" }, "traceEvents": [
            { "name": "pluto-1", "pid": 7 },
            { "name": "ResourceSendRequest", "pid": 8, "args": { "url": "https://secret" } },
            { "name": "TracingStartedInBrowser", "pid": 1, "args": { "data": { "frames": [
                { "processId": 7, "url": "https://a" }, { "processId": 8, "url": "https://secret" } ] } } },
        ] });
        let kept = only_this_tab(&trace.to_string(), "pluto-1").unwrap();
        assert!(!kept.contains("secret") && kept.contains("https://a"));
        assert!(only_this_tab(&trace.to_string(), "other").is_none());
    }

    #[test]
    fn profiles_add_up_by_function() {
        let p = json!({
            "nodes": [
                { "id": 1, "callFrame": { "functionName": "(idle)" } },
                { "id": 2, "callFrame": { "functionName": "slow", "url": "https://a/x.js", "lineNumber": 4 } },
                { "id": 3, "callFrame": { "functionName": "slow", "url": "https://a/x.js", "lineNumber": 4 } },
            ],
            "samples": [1, 2, 3, 2], "timeDeltas": [9000, 2000, 3000, 1000],
        });
        assert_eq!(hottest(&p), [(6.0, "slow (https://a/x.js:5)".to_owned())]);
    }
}
