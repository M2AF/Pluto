//! The developer tools, for agents: console, network, code, device emulation
//! and performance. What is recorded stays in memory and belongs to one tab.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::fmt::Write;
use std::rc::Rc;

use serde_json::Value;

use super::page::fenced;
use super::{plain, Call, InUse, Level, Outcome};
use crate::app::{App, Tab};

pub const MOST_MESSAGES: usize = 500;
pub const MOST_REQUESTS: usize = 800;
const MOST_BODY: usize = 60_000;

pub struct Message {
    pub site: Option<String>,
    pub text: String,
}

pub struct Request {
    pub site: Option<String>,
    pub id: String,
    pub method: String,
    pub url: String,
    pub kind: String,
    pub sent: Value,
    pub body: String,
    /// In seconds, on a clock of the engine's.
    pub started: f64,
    pub status: String,
    pub mime: String,
    pub received: Value,
    /// In milliseconds, once it is over.
    pub took: Option<f64>,
    pub size: f64,
}

#[derive(Default)]
pub struct Recorder {
    pub messages: RefCell<VecDeque<Message>>,
    pub requests: RefCell<VecDeque<Request>>,
    /// What the engine keeps for itself.
    pub engine: super::engine::Recording,
}

pub fn keep<T>(list: &RefCell<VecDeque<T>>, item: T, most: usize) {
    let mut list = list.borrow_mut();
    if list.len() == most {
        list.pop_front();
    }
    list.push_back(item);
}

#[cfg(windows)]
pub fn string(v: &Value) -> String {
    v.as_str().unwrap_or_default().to_owned()
}

/// Header lines, without the ones that would let someone act as the user.
fn headers(all: &Value) -> String {
    const SECRET: [&str; 6] = [
        "cookie",
        "set-cookie",
        "authorization",
        "proxy-authorization",
        "x-api-key",
        "x-csrf-token",
    ];
    let mut out = String::new();
    for (name, value) in all.as_object().into_iter().flatten() {
        let value = if SECRET.contains(&name.to_lowercase().as_str()) {
            "(hidden)"
        } else {
            value.as_str().unwrap_or_default()
        };
        let _ = writeln!(out, "  {name}: {}", plain(value, 300));
    }
    out
}

fn cut(text: &str, most: usize) -> String {
    if text.chars().count() <= most {
        return text.into();
    }
    let part: String = text.chars().take(most).collect();
    format!("{part}\n… {} characters in all", text.chars().count())
}

/// Paint and layout figures, and the requests that took longest.
pub fn measured(vitals: &Value, recorder: &Recorder) -> String {
    let mut out = String::new();
    for (name, value) in vitals.as_object().into_iter().flatten() {
        let value = value
            .as_str()
            .map_or_else(|| value.to_string(), str::to_owned);
        let _ = writeln!(out, "{name}: {value}");
    }
    let requests = recorder.requests.borrow();
    let mut slow: Vec<&Request> = requests.iter().filter(|r| r.took.is_some()).collect();
    let total: f64 = slow.iter().map(|r| r.size).sum();
    let _ = writeln!(
        out,
        "Requests: {}, {:.0} KB transferred",
        requests.len(),
        total / 1024.0
    );
    slow.sort_by(|a, b| {
        let took = |r: &Request| r.took.unwrap_or_default();
        took(b).total_cmp(&took(a))
    });
    out += "Slowest requests:\n";
    for r in slow.iter().take(8) {
        let _ = writeln!(
            out,
            "  {:.0} ms, {:.1} KB  {}",
            r.took.unwrap_or_default(),
            r.size / 1024.0,
            plain(&r.url, 160)
        );
    }
    out
}

impl App {
    /// The tab, the site and the recorder, if debugging is allowed here.
    pub(super) async fn debug(
        self: &Rc<Self>,
        call: &Call,
        what: &str,
    ) -> Outcome<(InUse, String, Rc<Recorder>, bool)> {
        let tab = self.use_tab(call).await?;
        let host = self.allow(call, &tab, Level::Debug).await?;
        // Also not from another tab of the site, which may be able to look in.
        if self
            .same_site(&tab.url.borrow())
            .any(|t| t.agent.sealed.get())
        {
            return Err("Debug tools are off until the next page loads: a saved password was just filled in here. Finish signing in, or reload.".into());
        }
        self.doing(call, &tab, &format!("{what} {host}"));
        let (recorder, new) = self.recorder(&tab).await?;
        Ok((tab, host, recorder, new))
    }

    pub(super) async fn agent_console(self: &Rc<Self>, call: &Call) -> Outcome<String> {
        let (_tab, host, recorder, new) = self.debug(call, "Reading the console of").await?;
        if new {
            // The engine hands over what it still remembers.
            self.nap(150).await;
        }
        let query = call.str("query").map(str::to_lowercase);
        let mut lines: Vec<String> = recorder
            .messages
            .borrow()
            .iter()
            .filter(|m| m.site.as_ref() == Some(&host))
            .map(|m| m.text.clone())
            .filter(|t| query.as_ref().is_none_or(|q| t.to_lowercase().contains(q)))
            .collect();
        if call.flag("clear") {
            recorder.messages.borrow_mut().clear();
        }
        let left = lines.len().saturating_sub(150);
        lines.drain(..left);
        let mut out = String::new();
        if new {
            out += "Recording has started. Reload to capture the page from its beginning.\n";
        }
        if lines.is_empty() {
            return Ok(out + "No messages.");
        }
        if left > 0 {
            let _ = writeln!(out, "The latest 150 of {}:", left + 150);
        }
        Ok(out + &fenced(&host, &lines.join("\n")))
    }

    pub(super) async fn agent_network(self: &Rc<Self>, call: &Call) -> Outcome<String> {
        let (tab, host, recorder, new) = self.debug(call, "Reading the requests of").await?;
        if let Some(id) = call.str("id") {
            return self.agent_request(&tab, &host, &recorder, id).await;
        }
        let query = call.str("query").map(str::to_lowercase);
        let mut lines = vec![];
        for r in recorder
            .requests
            .borrow()
            .iter()
            .filter(|r| r.site.as_ref() == Some(&host))
        {
            let took = r
                .took
                .map(|t| format!(", {t:.0} ms, {:.1} KB", r.size / 1024.0))
                .unwrap_or_default();
            let line = format!(
                "[{}] {} {} {} ({} {}{took})",
                r.id,
                r.status,
                r.method,
                plain(&r.url, 300),
                r.kind,
                r.mime
            );
            if query
                .as_ref()
                .is_none_or(|q| line.to_lowercase().contains(q))
            {
                lines.push(line);
            }
        }
        if call.flag("clear") {
            recorder.requests.borrow_mut().clear();
        }
        let left = lines.len().saturating_sub(150);
        lines.drain(..left);
        let mut out = String::new();
        if new {
            out += "Recording has started. Reload to capture the page from its beginning.\n";
        }
        if lines.is_empty() {
            return Ok(out + "No requests.");
        }
        if left > 0 {
            let _ = writeln!(out, "The latest 150 of {}:", left + 150);
        }
        Ok(out + &fenced(&host, &lines.join("\n")))
    }

    async fn agent_request(
        &self,
        tab: &Tab,
        host: &str,
        recorder: &Recorder,
        id: &str,
    ) -> Outcome<String> {
        let head = {
            let requests = recorder.requests.borrow();
            let r = requests
                .iter()
                .rev()
                .find(|r| r.id == id && r.site.as_deref() == Some(host))
                .ok_or("There is no such request. List them first.")?;
            let mut out = format!("{} {}\nStatus: {}\n", r.method, r.url, r.status);
            let _ = write!(out, "Sent:\n{}", headers(&r.sent));
            if !r.body.is_empty() {
                let _ = writeln!(out, "Body sent:\n{}", cut(&r.body, 10_000));
            }
            let _ = write!(out, "Received:\n{}", headers(&r.received));
            out
        };
        let body = match self.response_body(tab, recorder, id).await {
            Some(body) => cut(&body, MOST_BODY),
            None => "(no longer available)".into(),
        };
        Ok(fenced(host, &format!("{head}Body:\n{body}")))
    }

    pub(super) async fn agent_evaluate(self: &Rc<Self>, call: &Call) -> Outcome<String> {
        let script = call.need("script")?.to_owned();
        let (tab, host, ..) = self.debug(call, "Running code on").await?;
        self.same_site(&tab.url.borrow())
            .for_each(|t| t.agent.tainted.set(true));
        let value = self
            .run_code(&tab, &script)
            .await
            .map_err(|e| format!("It threw an error:\n{}", fenced(&host, &cut(&e, 4000))))?;
        // It may have started something, like a load.
        self.nap(50).await;
        let text = value.as_str().map_or_else(
            || serde_json::to_string_pretty(&value).unwrap_or_default(),
            str::to_owned,
        );
        Ok(fenced(&host, &cut(&text, MOST_BODY)))
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn headers_hide_what_identifies_the_user() {
        let h =
            headers(&json!({ "Cookie": "sid=1", "Authorization": "Bearer x", "Accept": "*/*" }));
        assert!(!h.contains("sid") && !h.contains("Bearer") && h.contains("Accept: */*"));
    }
}
