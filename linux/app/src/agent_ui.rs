//! What the user sees of AI agents: the panel, and the card with what one is
//! doing or asking. The rules are in `src/app/agent.rs`. Off, all of this is one
//! line under Tabs.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::{Duration, Instant};

use gtk::prelude::*;
use serde_json::Value;

use super::agent::Answer;
use super::{after, App, Panel, Tab};
use crate::chrome::{
    actions, button, column, empty, label, name_for_readers, note, panel, row_box, row_button,
    scroller, switch_row, text_button, STRIP,
};
use crate::icon::{self, Icon};
use crate::stage::{Layer, Stage};

/// A question that appears under a click already on its way was not read.
const READ_AFTER: Duration = Duration::from_millis(600);

pub struct Ui {
    pub panel: gtk::Box,
    pub layer: Rc<Layer>,
    allow: gtk::Button,
    on: gtk::Switch,
    share: gtk::Switch,
    note: gtk::Label,
    sites: gtk::Box,
    site_list: gtk::Box,
    drawn_sites: RefCell<String>,
    resume: gtk::Button,
    copies: [(gtk::Button, &'static str); 2],
    folder: gtk::Button,

    pub card_layer: Rc<Layer>,
    dot: gtk::Box,
    text: gtk::Label,
    small: gtk::Label,
    yes: gtk::Button,
    always: gtk::Button,
    show: gtk::Button,
    pause: gtk::Button,
    pause_icon: Icon,
    no: gtk::Button,
    /// What the card is about, from `agent_state`.
    card: RefCell<Value>,
    asked: Cell<u32>,
    asked_at: Cell<Option<Instant>>,
}

impl Ui {
    pub fn new(stage: &Stage, tabs_panel: &gtk::Box) -> Self {
        let allow = text_button("Let AI agents use Pluto", &["quiet"]);
        tabs_panel.append(&allow);

        let panel = panel("agents");
        panel.set_width_request(296);
        let (on_row, on) = switch_row("AI agents may use Pluto");
        let (share_row, share) = switch_row("Share this tab with them");
        let note = note("");
        let sites = column();
        sites.append(&label("Always allowed", &["heading"]));
        let site_list = column();
        sites.append(&scroller(&site_list, 160));
        let resume = text_button("Let stopped agents continue", &["reload"]);
        let copies = [
            (text_button("Copy for Claude", &[]), "claude"),
            (text_button("Copy for Codex", &[]), "codex"),
        ];
        for (button, _) in &copies {
            button.set_tooltip_text(Some("Copies a command to run once in a terminal"));
        }
        let folder = text_button("Activity log and saved tasks", &["quiet"]);
        panel.append(&on_row);
        panel.append(&share_row);
        panel.append(&note);
        panel.append(&sites);
        panel.append(&resume);
        panel.append(&actions(&[&copies[0].0, &copies[1].0]));
        panel.append(&folder);
        let layer = stage.add_layer(&panel, vec![(panel.clone().upcast(), 16.0)], 0.2);

        let card = card();
        let dot = row_box(0);
        dot.add_css_class("dot");
        dot.set_valign(gtk::Align::Center);
        dot.set_margin_end(8);
        let words = column();
        words.set_valign(gtk::Align::Center);
        words.set_margin_end(8);
        let text = label("", &["strong"]);
        text.set_max_width_chars(64);
        let small = label("", &["dim", "small"]);
        small.set_max_width_chars(72);
        words.append(&text);
        words.append(&small);
        let yes = text_button("Allow", &["action", "go"]);
        let always = text_button("Always", &["action"]);
        let show = text_button("Take over", &["action"]);
        let (pause, pause_icon) = button(icon::PAUSE, "Pause", "");
        pause.add_css_class("action");
        pause.add_css_class("square");
        let no = text_button("Stop", &["action"]);
        card.append(&dot);
        card.append(&words);
        for b in [&yes, &always, &show, &pause, &no] {
            b.set_focus_on_click(false);
            card.append(b);
        }
        let card_layer = stage.add_layer(&card, vec![(card.clone().upcast(), 16.0)], 0.2);
        Self {
            panel,
            layer,
            allow,
            on,
            share,
            note,
            sites,
            site_list,
            drawn_sites: RefCell::default(),
            resume,
            copies,
            folder,
            card_layer,
            dot,
            text,
            small,
            yes,
            always,
            show,
            pause,
            pause_icon,
            no,
            card: RefCell::default(),
            asked: Cell::new(0),
            asked_at: Cell::new(None),
        }
    }
}

/// Glass in the middle, below where the islands go.
pub fn card() -> gtk::Box {
    let card = row_box(6);
    card.set_css_classes(&["glass", "card"]);
    card.set_halign(gtk::Align::Center);
    card.set_valign(gtk::Align::Start);
    card.set_margin_top(STRIP);
    card
}

impl App {
    pub(super) fn wire_agents(self: &Rc<Self>) {
        let ui = &self.agent_ui;
        self.on(&ui.allow, |a| {
            a.allow_agents(true);
            // Next to its island, which is only about to be there.
            after(60, a, |a| {
                if a.settings.borrow().allow_agents {
                    a.set_panel(Some(Panel::Agent));
                }
            });
        });
        self.on_switch(&ui.on, |a, on| {
            a.allow_agents(on);
            if !on {
                a.set_panel(None);
            }
        });
        self.on_switch(&ui.share, |a, on| a.share_tab(on));
        self.on(&ui.resume, |a| a.resume_agents());
        self.on(&ui.folder, |a| {
            a.set_panel(None);
            a.open_agents_folder();
        });
        for (button, program) in &ui.copies {
            let program = *program;
            let copy = button.clone();
            let name = button.label().unwrap_or_default();
            self.on(button, move |a| {
                a.copy_agent_setup(program);
                copy.set_label("Copied");
                let (copy, name) = (copy.clone(), name.clone());
                after(1500, a, move |_| copy.set_label(&name));
            });
        }
        self.on(&ui.yes, |a| a.settle_ask(Answer::Yes));
        self.on(&ui.always, |a| a.settle_ask(Answer::Always));
        self.on(&ui.no, |a| {
            if a.agent_ui.asked.get() != 0 {
                a.settle_ask(Answer::No);
            } else {
                a.stop_agents();
            }
        });
        self.on(&ui.pause, |a| {
            let paused = a.agent_ui.card.borrow()["paused"] == true;
            a.pause_agents(!paused);
        });
        self.on(&ui.show, |a| {
            if a.agent_ui.asked.get() == 0 {
                a.pause_agents(true);
            }
            a.show_agent_tab();
        });
    }

    fn settle_ask(&self, answer: Answer) {
        let ui = &self.agent_ui;
        let read = ui
            .asked_at
            .get()
            .is_some_and(|at| at.elapsed() > READ_AFTER);
        if ui.asked.get() != 0 && read {
            self.answer_agent(ui.asked.get(), answer);
        }
    }

    /// Only from `draw`, so that setting the switches is not taken for a click.
    pub(super) fn draw_agents(self: &Rc<Self>, tab: &Rc<Tab>) {
        let state = self.agent_state(Some(tab));
        let ui = &self.agent_ui;
        let on = state["on"] == true;
        ui.allow.set_visible(!on);
        self.ui.agent_island.set_visible(on);
        ui.on.set_active(on);
        ui.share.set_active(state["shared"] == true);
        ui.share.set_sensitive(state["shareable"] == true);
        ui.note.set_label(if tab.agent.own {
            "This tab belongs to an agent. It has its own cookies and logins."
        } else if state["shared"] == true {
            "Agents can read this tab, signed in as you, while it stays on this site. They ask before doing more."
        } else {
            "They work in tabs of their own, without your logins, and ask before acting on a site."
        });
        ui.resume.set_visible(state["stopped"] == true);
        let sites = state["sites"].as_array().cloned().unwrap_or_default();
        ui.sites.set_visible(!sites.is_empty());
        let key = state["sites"].to_string();
        if ui.drawn_sites.replace(key.clone()) != key {
            empty(&ui.site_list);
            for site in &sites {
                let host = site["host"].as_str().unwrap_or_default().to_owned();
                let level = if site["level"] == "debug" {
                    "act and debug"
                } else {
                    "act"
                };
                let row = row_box(8);
                row.append(&label(&host, &[]));
                let what = label(level, &["dim", "small"]);
                what.set_hexpand(true);
                row.append(&what);
                let x = row_button(icon::CLOSE, &format!("Stop allowing {host}"));
                self.on(&x, move |a| a.forget_agent_site(&host));
                row.append(&x);
                ui.site_list.append(&row);
            }
        }
        self.draw_agent_card(&state["card"]);
        self.draw_cards();
    }

    fn draw_agent_card(&self, card: &Value) {
        let ui = &self.agent_ui;
        ui.card.replace(card.clone());
        for widget in [
            self.ui.nub.upcast_ref::<gtk::Widget>(),
            self.ui.agent.upcast_ref(),
        ] {
            if card.is_null() {
                widget.remove_css_class("busy");
            } else {
                widget.add_css_class("busy");
            }
        }
        if card.is_null() {
            return ui.asked.set(0);
        }
        let is = |name: &str| card[name] == true;
        let text = |name: &str| card[name].as_str().unwrap_or_default();
        let kind = text("kind");
        let asks = kind != "doing";
        let id = if asks {
            card["id"].as_u64().unwrap_or(0) as u32
        } else {
            0
        };
        if ui.asked.replace(id) != id {
            ui.asked_at.set(Some(Instant::now()));
        }
        let line = if asks {
            text("text").to_owned()
        } else if is("paused") {
            "Paused. The page is yours.".into()
        } else {
            format!("{}: {}", text("who"), text("text"))
        };
        ui.text.set_label(&line);
        ui.text.set_tooltip_text(Some(&line));
        ui.small.set_label(text("note"));
        ui.small.set_visible(!text("note").is_empty());
        // Asked about a page that is not in view: look first.
        let yes = match kind {
            "doing" => "",
            "hand" if is("here") => "Done",
            "hand" => "",
            "dialog" => "OK",
            _ => "Allow",
        };
        ui.yes.set_visible(!yes.is_empty());
        ui.yes.set_label(yes);
        ui.always.set_visible(is("always"));
        ui.show.set_visible(!is("here"));
        ui.show.set_label(if asks { "Show" } else { "Take over" });
        if kind == "hand" {
            ui.show.add_css_class("go");
        } else {
            ui.show.remove_css_class("go");
        }
        ui.pause.set_visible(!asks);
        let (path, name) = if is("paused") {
            (icon::PLAY, "Let it continue")
        } else {
            (icon::PAUSE, "Pause")
        };
        ui.pause_icon.set(path);
        ui.pause.set_tooltip_text(Some(name));
        name_for_readers(&ui.pause, name);
        ui.no.set_label(match kind {
            "doing" => "Stop",
            "dialog" => "Cancel",
            _ => "No",
        });
        if !asks && !is("paused") {
            ui.dot.add_css_class("working");
        } else {
            ui.dot.remove_css_class("working");
        }
    }

    /// Show the card that is wanted, if any: an agent's before an update's.
    pub(super) fn draw_cards(&self) {
        let free = self.panel.get().is_none() && !self.editing.get() && !self.page_fullscreen.get();
        let agent = {
            let card = self.agent_ui.card.borrow();
            let is = |name: &str| card[name] == true;
            // A page may not hide a question, but other panels and typing come first.
            free && !card.is_null()
                && (card["kind"] != "doing" || is("paused") || is("here") || self.bar.is_open())
        };
        self.stage.set_open(&self.agent_ui.card_layer, agent);
        let update = free && !agent && self.update_card_wanted();
        self.stage.set_open(&self.update_ui.card_layer, update);
    }
}
