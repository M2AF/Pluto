//! What outlives a session: tasks an agent can repeat step by step (and that
//! run as Playwright tests elsewhere), and evidence kept for research.

use std::fmt::Write as _;
use std::io::Write as _;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

use super::page::Line;
use super::{engine, plain, Call, Level, Outcome};
use crate::app::App;

const MOST_STEPS: usize = 500;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Step {
    #[serde(rename = "do")]
    action: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    url: Option<String>,
    /// What it is done to: the same role and name, counting from the top.
    #[serde(skip_serializing_if = "Option::is_none")]
    role: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    name: Option<String>,
    #[serde(skip_serializing_if = "is_zero")]
    nth: usize,
    /// Typed text, a key, an option, or a username. Never a password.
    #[serde(skip_serializing_if = "Option::is_none")]
    value: Option<String>,
    /// The name under which a replay can give another value.
    #[serde(skip_serializing_if = "Option::is_none")]
    input: Option<String>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    append: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    at: Option<(f64, f64)>,
}

fn is_zero(n: &usize) -> bool {
    *n == 0
}

impl Step {
    fn new(action: &str) -> Self {
        Self {
            action: action.into(),
            ..Self::default()
        }
    }
    fn with(action: &str, value: &str) -> Self {
        Self {
            value: Some(value.into()),
            ..Self::new(action)
        }
    }
    pub fn open(url: &str) -> Self {
        Self {
            url: Some(url.into()),
            ..Self::new("open")
        }
    }
    pub fn on(action: &str, line: &Line, nth: usize) -> Self {
        Self {
            role: Some(line.role.clone()),
            name: Some(line.name.clone()),
            nth,
            ..Self::new(action)
        }
    }
    pub fn click_at(x: f64, y: f64) -> Self {
        Self {
            at: Some((x, y)),
            ..Self::new("click")
        }
    }
    /// `text` is `None` for a password: a replay has to be given it.
    pub fn type_in(line: &Line, nth: usize, text: Option<&String>, append: bool) -> Self {
        Self {
            value: text.cloned(),
            append,
            ..Self::on("type", line, nth)
        }
    }
    pub fn select(line: &Line, nth: usize, option: &str) -> Self {
        Self {
            value: Some(option.into()),
            ..Self::on("select", line, nth)
        }
    }
    pub fn press(key: &str) -> Self {
        Self::with("press", key)
    }
    pub fn history(action: &str) -> Self {
        Self::with("history", action)
    }
    pub fn fill_login(username: &str) -> Self {
        Self::with("fill_login", username)
    }

    fn told(&self) -> String {
        let name = self
            .name
            .as_deref()
            .filter(|n| !n.is_empty())
            .or(self.role.as_deref());
        let mut out = self.action.clone();
        for part in [self.url.as_deref(), name].into_iter().flatten() {
            let _ = write!(out, " {}", plain(part, 80));
        }
        let value = self.value.as_deref().map(|v| plain(v, 60));
        out += &match (&self.input, value) {
            (Some(input), Some(value)) => format!(" = \"{value}\" (input: {input})"),
            (Some(input), None) => format!(" (input: {input}, must be given)"),
            (None, Some(value)) => format!(" {value}"),
            _ => String::new(),
        };
        out
    }
}

#[derive(Serialize, Deserialize)]
struct Task {
    name: String,
    steps: Vec<Step>,
}

/// A file name from whatever an agent calls something.
fn slug(name: &str) -> String {
    let mut out = String::new();
    for c in name.trim().to_lowercase().chars() {
        if c.is_alphanumeric() {
            out.push(c);
        } else if !out.ends_with('-') && !out.is_empty() {
            out.push('-');
        }
        if out.len() >= 60 {
            break;
        }
    }
    let out = out.trim_end_matches('-');
    // Device names are not files on Windows, whatever comes after them.
    let device = matches!(out, "con" | "prn" | "aux" | "nul")
        || (out.len() == 4 && (out.starts_with("com") || out.starts_with("lpt")));
    if device {
        format!("{out}-task")
    } else {
        out.to_owned()
    }
}

/// Leave out what was corrected right away, and name the values.
fn tidy(steps: &[Step]) -> Vec<Step> {
    let mut out: Vec<Step> = vec![];
    for step in steps {
        if let Some(last) = out.last_mut() {
            let same = last.action == "type"
                && step.action == "type"
                && !step.append
                && (&last.role, &last.name, last.nth) == (&step.role, &step.name, step.nth);
            if same {
                *last = step.clone();
                continue;
            }
        }
        out.push(step.clone());
    }
    let mut used: Vec<String> = vec![];
    for step in out
        .iter_mut()
        .filter(|s| matches!(s.action.as_str(), "type" | "select"))
    {
        let name = slug(step.name.as_deref().unwrap_or_default()).replace('-', "_");
        let name = if name.is_empty() {
            "value".into()
        } else {
            name
        };
        let mut unique = name.clone();
        let mut n = 2;
        while used.contains(&unique) {
            unique = format!("{name}_{n}");
            n += 1;
        }
        used.push(unique.clone());
        step.input = Some(unique);
    }
    out
}

fn playwright(task: &Task) -> String {
    let q = |s: &str| json!(s).to_string();
    let mut out = format!(
        "// Recorded in Pluto. Inputs can be set as environment variables.\nimport {{ test, expect }} from '@playwright/test'\n\ntest({}, async ({{ page, context }}) => {{\n",
        q(&task.name)
    );
    let mut asserted = false;
    for step in &task.steps {
        let name = step.name.as_deref().unwrap_or_default();
        let value = match (&step.input, &step.value) {
            (Some(input), Some(value)) => {
                format!("process.env.{} ?? {}", input.to_uppercase(), q(value))
            }
            (Some(input), None) => format!("process.env.{} ?? ''", input.to_uppercase()),
            (None, value) => q(value.as_deref().unwrap_or_default()),
        };
        // A password box has no role.
        let target = if step.action == "type" && step.value.is_none() {
            format!("page.getByLabel({}).nth({})", q(name), step.nth)
        } else {
            let named = if name.is_empty() {
                String::new()
            } else {
                format!(", {{ name: {}, exact: true }}", q(name))
            };
            format!(
                "page.getByRole({}{named}).nth({})",
                q(step.role.as_deref().unwrap_or_default()),
                step.nth
            )
        };
        let line = match step.action.as_str() {
            "open" => format!(
                "await page.goto({})",
                q(step.url.as_deref().unwrap_or_default())
            ),
            "click" => match step.at {
                Some((x, y)) => format!("await page.mouse.click({x}, {y})"),
                None => format!("await {target}.click()"),
            },
            "hover" => format!("await {target}.hover()"),
            "type" if step.append => format!("await {target}.pressSequentially({value})"),
            "type" => format!("await {target}.fill({value})"),
            "select" => format!("await {target}.selectOption({value})"),
            "press" => format!("await page.keyboard.press({value})"),
            "history" => match step.value.as_deref() {
                Some("back") => "await page.goBack()".into(),
                Some("forward") => "await page.goForward()".into(),
                _ => "await page.reload()".into(),
            },
            "latest_tab" => "page = context.pages().at(-1)".into(),
            _ => "// Signed in with a saved login here: set up storageState instead.".into(),
        };
        let _ = writeln!(out, "  {line}");
        if !asserted && step.action == "open" {
            out += "  await expect(page.locator('body')).toBeVisible()\n";
            asserted = true;
        }
    }
    out += "})\n";
    out
}

impl App {
    pub(super) fn keep_step(&self, call: &Call, step: Step) {
        // Steps of a replay are already recorded.
        if call.id.is_empty() {
            return;
        }
        let mut sessions = self.agents.sessions.borrow_mut();
        let session = sessions.entry(call.session.clone()).or_default();
        let moved = session.steps_in.is_some() && session.steps_in != session.tab;
        if moved && step.action != "open" {
            session.steps.push(Step::new("latest_tab"));
        }
        session.steps_in = session.tab;
        session.steps.push(step);
        let over = session.steps.len().saturating_sub(MOST_STEPS);
        session.steps.drain(..over);
    }

    fn tasks_dir(&self) -> PathBuf {
        self.agents_dir().join("Tasks")
    }

    pub(super) async fn agent_task(self: &Rc<Self>, call: &Call) -> Outcome<String> {
        match call.need("action")? {
            "start" => {
                let mut sessions = self.agents.sessions.borrow_mut();
                let session = sessions.entry(call.session.clone()).or_default();
                session.steps.clear();
                session.steps_in = session.tab;
                // So that a replay starts from the same place.
                if let Some(tab) = session.tab.and_then(|id| self.tab(id)) {
                    session.steps.push(Step::open(&tab.url.borrow()));
                }
                Ok("Recording your steps from here.".into())
            }
            "save" => self.save_task(call),
            "replay" => self.replay_task(call).await,
            "list" => {
                let mut out = vec![];
                for file in std::fs::read_dir(self.tasks_dir())
                    .into_iter()
                    .flatten()
                    .flatten()
                {
                    let task = std::fs::read(file.path())
                        .ok()
                        .and_then(|b| serde_json::from_slice::<Task>(&b).ok());
                    if let Some(task) = task {
                        let inputs: Vec<&str> = task
                            .steps
                            .iter()
                            .filter_map(|s| s.input.as_deref())
                            .collect();
                        out.push(format!(
                            "{}: {} steps, inputs: {}",
                            task.name,
                            task.steps.len(),
                            if inputs.is_empty() {
                                "none".into()
                            } else {
                                inputs.join(", ")
                            }
                        ));
                    }
                }
                out.sort();
                Ok(if out.is_empty() {
                    "No saved tasks.".into()
                } else {
                    out.join("\n")
                })
            }
            _ => Err("Use start, save, replay or list.".into()),
        }
    }

    fn save_task(&self, call: &Call) -> Outcome<String> {
        let name = slug(call.need("name")?);
        if name.is_empty() {
            return Err("Give it a name with letters or digits.".into());
        }
        let steps = self
            .agents
            .sessions
            .borrow()
            .get(&call.session)
            .map(|s| tidy(&s.steps))
            .unwrap_or_default();
        if steps.is_empty() {
            return Err("There are no steps to save yet.".into());
        }
        let task = Task {
            name: name.clone(),
            steps,
        };
        let dir = self.tasks_dir();
        let (file, test) = (
            dir.join(format!("{name}.json")),
            dir.join(format!("{name}.spec.js")),
        );
        std::fs::create_dir_all(&dir)
            .and_then(|()| std::fs::write(&file, serde_json::to_vec_pretty(&task)?))
            .and_then(|()| std::fs::write(&test, playwright(&task)))
            .map_err(|e| format!("It could not be saved: {e}"))?;
        let steps: Vec<String> = task
            .steps
            .iter()
            .enumerate()
            .map(|(i, s)| format!("{}. {}", i + 1, s.told()))
            .collect();
        Ok(format!(
            "Saved as {name}.\n{}\nPlaywright test: {}\nAdd checks to it for what should be true at the end.",
            steps.join("\n"),
            test.display()
        ))
    }

    async fn replay_task(self: &Rc<Self>, call: &Call) -> Outcome<String> {
        let name = slug(call.need("name")?);
        let bytes = std::fs::read(self.tasks_dir().join(format!("{name}.json")))
            .map_err(|_| "There is no such task. See task list.")?;
        let task: Task = serde_json::from_slice(&bytes)
            .map_err(|e| format!("The task's file is damaged: {e}"))?;
        let inputs = &call.args["inputs"];
        let missing: Vec<&str> = task
            .steps
            .iter()
            .filter(|s| s.value.is_none())
            .filter_map(|s| s.input.as_deref())
            .filter(|i| !inputs[*i].is_string())
            .collect();
        if !missing.is_empty() {
            return Err(format!(
                "These inputs must be given: {}.",
                missing.join(", ")
            ));
        }
        let mut log = vec![];
        let mut last = String::new();
        for (i, step) in task.steps.iter().enumerate() {
            let told = format!("{}. {}", i + 1, step.told());
            match self.replay_step(call, step, inputs).await {
                Ok(said) => {
                    log.push(format!("{told}: done"));
                    last = said;
                }
                Err(e) => {
                    return Err(format!(
                        "{}\n{told}: FAILED\n{e}\n\nThe steps after it were not done.",
                        log.join("\n")
                    ));
                }
            }
        }
        Ok(format!(
            "{}\n\nAfter the last step:\n{last}",
            log.join("\n")
        ))
    }

    async fn replay_step(
        self: &Rc<Self>,
        call: &Call,
        step: &Step,
        inputs: &Value,
    ) -> Outcome<String> {
        let value = step
            .input
            .as_ref()
            .and_then(|i| inputs[i].as_str().map(str::to_owned))
            .or(step.value.clone())
            .unwrap_or_default();
        let mut args = Map::new();
        let mut set = |name: &str, value: Value| drop(args.insert(name.into(), value));
        let mut tool = step.action.as_str();
        match tool {
            "open" => set("url", json!(step.url)),
            "press" => set("key", json!(value)),
            "history" => set("action", json!(value)),
            "fill_login" if !value.is_empty() => set("username", json!(value)),
            "type" => {
                set("text", json!(value));
                set("append", json!(step.append));
            }
            "select" => set("option", json!(value)),
            "latest_tab" => {
                let latest = self
                    .tabs
                    .borrow()
                    .iter()
                    .filter(|t| t.agent.own)
                    .map(|t| t.id)
                    .max();
                self.remember_tab(call, latest.ok_or("There is no tab.")?);
                tool = "snapshot";
            }
            _ => {}
        }
        if let Some((x, y)) = step.at {
            set("x", json!(x));
            set("y", json!(y));
        }
        if let Some(role) = &step.role {
            set("ref", json!(self.find_again(call, role, step).await?));
        }
        let sub = Call {
            id: String::new(),
            tool: tool.into(),
            args: Value::Object(args),
            ..call.clone()
        };
        let said = Box::pin(self.agent_tool(&sub)).await?;
        Ok(said[0]["text"].as_str().unwrap_or_default().to_owned())
    }

    /// The reference of what a step was done to. Pages take a moment to show it.
    async fn find_again(self: &Rc<Self>, call: &Call, role: &str, step: &Step) -> Outcome<String> {
        let name = step.name.as_deref().unwrap_or_default();
        let end = Instant::now() + Duration::from_secs(10);
        let sub = Call {
            args: Value::Null,
            ..call.clone()
        };
        loop {
            {
                let tab = self.use_tab(&sub).await?;
                self.allow(&sub, &tab, Level::Read).await?;
                let lines = self.look(&tab).await.unwrap_or_default();
                let found = lines
                    .iter()
                    .filter(|l| l.node.is_some() && l.role == role && l.name == name)
                    .nth(step.nth);
                if let Some(line) = found {
                    return Ok(line.reference.clone());
                }
            }
            if Instant::now() >= end {
                return Err(format!("There is no {role} \"{name}\" on the page now."));
            }
            self.nap(250).await;
        }
    }

    /// Keep a claim with the words, address, time and picture that support it.
    pub(super) async fn agent_cite(self: &Rc<Self>, call: &Call) -> Outcome<String> {
        let (topic, claim, quote) = (
            call.need("topic")?,
            call.need("claim")?,
            call.need("quote")?,
        );
        let folder = slug(topic);
        let squash = |s: &str| {
            s.split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
                .replace(['“', '”'], "\"")
                .replace(['‘', '’'], "'")
        };
        let wanted = squash(quote);
        if folder.is_empty() || wanted.chars().count() < 8 {
            return Err("Give a topic, and a quote of at least a few words.".into());
        }
        let tab = self.use_tab(call).await?;
        let host = self.allow(call, &tab, Level::Read).await?;
        self.doing(call, &tab, &format!("Keeping a source from {host}"));
        let text = self.page(&tab, "everything()").await?;
        if !squash(text.as_str().unwrap_or_default())
            .to_lowercase()
            .contains(&wanted.to_lowercase())
        {
            return Err(
                "Those words are not on this page. Quote it exactly, or find another source."
                    .into(),
            );
        }
        let picture = self.picture(&tab, false).await?;
        let picture = crate::start::unbase64(&picture).ok_or("The page could not be drawn.")?;
        let dir = self.agents_dir().join("Research").join(folder);
        std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        let n = (1..)
            .find(|n| !dir.join(format!("{n}.jpg")).exists())
            .unwrap_or(1);
        let [year, month, day, hour, minute, _] = engine::local_time();
        let (url, title) = (tab.url.borrow().clone(), plain(&tab.title.borrow(), 200));
        let entry = format!(
            "## {n}. {}\n\n> {}\n\n{title}  \n<{url}>  \nSeen {year:04}-{month:02}-{day:02} {hour:02}:{minute:02} · [picture]({n}.jpg)\n\n",
            plain(claim, 500), plain(quote, 1500),
        );
        let notes = dir.join("sources.md");
        std::fs::write(dir.join(format!("{n}.jpg")), picture)
            .and_then(|()| {
                std::fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(&notes)
            })
            .and_then(|mut f| f.write_all(entry.as_bytes()))
            .map_err(|e| format!("It could not be saved: {e}"))?;
        Ok(format!("Kept as source {n}: {url}\nIn {}", notes.display()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_become_safe_files() {
        assert_eq!(slug("../../Evil: Task!"), "evil-task");
        assert_eq!(slug("CON"), "con-task");
        assert_eq!(slug("Müller Rechnung"), "müller-rechnung");
        assert_eq!(slug("..."), "");
    }

    #[test]
    fn recordings_are_tidied_named_and_exported() {
        let field = |name: &str, value: Option<&str>| Step {
            role: Some("textbox".into()),
            name: Some(name.into()),
            value: value.map(str::to_owned),
            ..Step::new("type")
        };
        let steps = tidy(&[
            Step::open("https://a.test/"),
            field("Email", Some("typo")),
            field("Email", Some("a@b.c")),
            field("Password", None),
            Step::press("Enter"),
        ]);
        assert_eq!(steps.len(), 4);
        assert_eq!(steps[1].value.as_deref(), Some("a@b.c"));
        assert_eq!(steps[2].input.as_deref(), Some("password"));
        let task = Task {
            name: "sign'in".into(),
            steps,
        };
        let json = serde_json::to_string(&task).unwrap();
        assert_eq!(
            serde_json::from_str::<Task>(&json).unwrap().steps,
            task.steps
        );
        let test = playwright(&task);
        assert!(test.contains(r#"page.getByRole("textbox", { name: "Email", exact: true }).nth(0).fill(process.env.EMAIL ?? "a@b.c")"#));
        assert!(
            test.contains(r#"page.getByLabel("Password").nth(0).fill(process.env.PASSWORD ?? '')"#)
        );
    }
}
