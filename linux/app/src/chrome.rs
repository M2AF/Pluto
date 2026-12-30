//! Builds the island widgets. No behaviour lives here; `app.rs` wires it up.

use gtk::prelude::*;
use gtk::{gdk, pango};

use crate::icon::{self, Icon};

/// Height of the strip the islands float in; also the drag area.
pub const STRIP: i32 = 58;
const EDGE: i32 = 10;
const ISLAND: i32 = 40;
const GAP: i32 = 10;

pub struct Chrome {
    pub nub: gtk::Box,
    pub bar: gtk::Box,
    pub islands: Vec<gtk::Widget>,

    pub tabs: gtk::Button,
    pub tab_count: gtk::Label,
    pub new_tab: gtk::Button,
    pub back: gtk::Button,
    pub forward: gtk::Button,
    pub reload: gtk::Button,
    pub reload_icon: Icon,
    pub address: gtk::Box,
    pub site_icon: gtk::Box,
    pub site: gtk::Button,
    pub site_name: gtk::Label,
    pub site_note: gtk::Label,
    pub url: gtk::Text,
    pub progress: gtk::ProgressBar,
    pub guard: gtk::Button,
    pub shield: Icon,
    pub badge: gtk::Label,
    pub keys: gtk::Button,
    pub keys_badge: gtk::Label,
    pub down: gtk::Button,
    pub down_badge: gtk::Label,
    pub agent: gtk::Button,
    pub agent_island: gtk::Box,
    pub minimize: gtk::Button,
    pub maximize: gtk::Button,
    pub maximize_icon: Icon,
    pub close: gtk::Button,

    pub tabs_panel: gtk::Box,
    pub tab_list: gtk::Box,
    pub show_bar: gtk::Switch,
    pub suggest_panel: gtk::Box,
    pub suggest_list: gtk::Box,
    pub clear_recents: gtk::Button,
    pub guard_panel: gtk::Box,
    pub guard_host: gtk::Label,
    pub guard_site: gtk::Switch,
    pub guard_all: gtk::Switch,
    pub guard_page: gtk::Label,
    pub guard_tab: gtk::Label,
    pub guard_note: gtk::Label,
    pub guard_reload: gtk::Button,

    pub find_panel: gtk::Box,
    pub find_text: gtk::Text,
    pub find_count: gtk::Label,
    pub find_previous: gtk::Button,
    pub find_next: gtk::Button,
    pub find_close: gtk::Button,
    pub toast: gtk::Box,
    pub toast_text: gtk::Label,
}

pub fn row_box(spacing: i32) -> gtk::Box {
    gtk::Box::new(gtk::Orientation::Horizontal, spacing)
}

pub fn column() -> gtk::Box {
    gtk::Box::new(gtk::Orientation::Vertical, 0)
}

pub fn label(text: &str, classes: &[&str]) -> gtk::Label {
    gtk::Label::builder()
        .label(text)
        .xalign(0.0)
        .ellipsize(pango::EllipsizeMode::End)
        .css_classes(classes.iter().map(|c| c.to_string()).collect::<Vec<_>>())
        .build()
}

pub fn name_for_readers(widget: &impl IsA<gtk::Accessible>, name: &str) {
    widget.update_property(&[gtk::accessible::Property::Label(name)]);
}

pub fn button(path: &str, name: &str, hint: &str) -> (gtk::Button, Icon) {
    let icon = Icon::new(path);
    let button = gtk::Button::builder()
        .child(&icon)
        .valign(gtk::Align::Center)
        .build();
    name_for_readers(&button, name);
    if !hint.is_empty() {
        button.set_tooltip_text(Some(hint));
    }
    (button, icon)
}

fn island(children: &[&gtk::Widget]) -> gtk::Box {
    let island = row_box(2);
    island.add_css_class("island");
    island.add_css_class("glass");
    children.iter().for_each(|c| island.append(*c));
    island
}

pub fn panel(class: &str) -> gtk::Box {
    let panel = column();
    panel.set_css_classes(&["panel", "glass", class]);
    panel.set_halign(gtk::Align::Start);
    panel.set_valign(gtk::Align::Start);
    panel.set_margin_top(STRIP);
    panel
}

pub fn scroller(list: &gtk::Box, max: i32) -> gtk::ScrolledWindow {
    gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .propagate_natural_height(true)
        .max_content_height(max)
        .child(list)
        .build()
}

pub fn switch_row(text: &str) -> (gtk::Box, gtk::Switch) {
    let row = row_box(12);
    row.set_height_request(36);
    let text_label = label(text, &[]);
    text_label.set_hexpand(true);
    let switch = gtk::Switch::builder().valign(gtk::Align::Center).build();
    name_for_readers(&switch, text);
    row.append(&text_label);
    row.append(&switch);
    (row, switch)
}

/// GTK hides a bare text field from screen readers unless it has a role.
pub fn text_field() -> gtk::builders::TextBuilder {
    gtk::Text::builder().accessible_role(gtk::AccessibleRole::TextBox)
}

/// A line of the user's own words, with what it is for above it.
pub fn field(name: &str) -> (gtk::Box, gtk::Text) {
    let text = text_field().css_classes(["field"]).hexpand(true).build();
    name_for_readers(&text, name);
    let all = column();
    all.set_margin_top(10);
    all.append(&label(name, &["dim", "small"]));
    all.append(&text);
    (all, text)
}

/// Text that says something about what is above it.
pub fn note(text: &str) -> gtk::Label {
    let note = label(text, &["dim", "small", "note"]);
    note.set_ellipsize(pango::EllipsizeMode::None);
    note.set_wrap(true);
    note.set_wrap_mode(pango::WrapMode::WordChar);
    note.set_max_width_chars(36);
    note
}

/// Buttons with words, side by side.
pub fn actions(buttons: &[&gtk::Button]) -> gtk::Box {
    let row = row_box(6);
    row.set_homogeneous(true);
    row.set_margin_top(10);
    for button in buttons {
        button.add_css_class("action");
        row.append(*button);
    }
    row
}

pub fn text_button(text: &str, classes: &[&str]) -> gtk::Button {
    gtk::Button::builder()
        .label(text)
        .css_classes(classes.iter().map(|c| c.to_string()).collect::<Vec<_>>())
        .build()
}

/// A small button at the end of a row.
pub fn row_button(path: &str, name: &str) -> gtk::Button {
    let (button, _) = button(path, name, name);
    button.set_css_classes(&["x", "lit"]);
    button
}

pub fn empty(list: &gtk::Box) {
    while let Some(child) = list.first_child() {
        list.remove(&child);
    }
}

mod layout {
    use gtk::prelude::*;
    use gtk::subclass::prelude::*;
    use gtk::{gdk, glib};

    use super::{EDGE, GAP, ISLAND, STRIP};

    /// Sides as wide as they need, the address centred in the window at 720 or less.
    #[derive(Default)]
    pub struct BarLayout;

    #[glib::object_subclass]
    impl ObjectSubclass for BarLayout {
        const NAME: &'static str = "PlutoBarLayout";
        type Type = super::BarLayout;
        type ParentType = gtk::LayoutManager;
    }

    impl ObjectImpl for BarLayout {}

    impl LayoutManagerImpl for BarLayout {
        fn measure(&self, _: &gtk::Widget, way: gtk::Orientation, _: i32) -> (i32, i32, i32, i32) {
            match way {
                gtk::Orientation::Vertical => (STRIP, STRIP, -1, -1),
                _ => (0, 0, -1, -1),
            }
        }

        fn allocate(&self, bar: &gtk::Widget, width: i32, _: i32, _: i32) {
            let mut child = bar.first_child();
            let mut parts = Vec::new();
            while let Some(c) = child {
                child = c.next_sibling();
                parts.push(c);
            }
            let [left, center, right] = parts.as_slice() else {
                return;
            };
            let natural = |w: &gtk::Widget| w.measure(gtk::Orientation::Horizontal, -1).1;
            let (l, r) = (natural(left), natural(right));
            let least = center.measure(gtk::Orientation::Horizontal, -1).0;
            let side = l.max(r) + EDGE + GAP;
            let (x, w) = if width - 2 * side >= least.max(360) {
                let w = (width - 2 * side).min(720);
                ((width - w) / 2, w)
            } else {
                // Narrow window: give up centring before giving up the address.
                let x = l + EDGE + GAP;
                (x, (width - x - r - EDGE - GAP).max(least))
            };
            let put = |child: &gtk::Widget, x: i32, w: i32| {
                child.size_allocate(&gdk::Rectangle::new(x, EDGE, w, ISLAND), -1);
            };
            put(left, EDGE, l);
            put(center, x, w);
            put(right, (width - EDGE - r).max(x + w + GAP), r);
        }
    }
}

gtk::glib::wrapper! {
    pub struct BarLayout(ObjectSubclass<layout::BarLayout>) @extends gtk::LayoutManager;
}

impl Chrome {
    pub fn new() -> Self {
        // ── The bar ─────────────────────────────────────────────────────
        let tab_count = label("1", &["count"]);
        tab_count.set_valign(gtk::Align::Center);
        let inner = row_box(8);
        inner.append(&Icon::new(icon::TABS));
        inner.append(&label("Tabs", &[]));
        inner.append(&tab_count);
        let tabs = gtk::Button::builder()
            .child(&inner)
            .css_classes(["label"])
            .build();
        name_for_readers(&tabs, "Tabs");
        let (new_tab, _) = button(icon::PLUS, "New tab", "New tab (Ctrl+T)");
        let tabs_island = island(&[tabs.upcast_ref()]);
        let new_island = island(&[new_tab.upcast_ref()]);
        let (back, _) = button(icon::BACK, "Back", "Back (Alt+Left)");
        let (forward, _) = button(icon::FORWARD, "Forward", "Forward (Alt+Right)");
        let (reload, reload_icon) = button(icon::RELOAD, "Reload", "Reload (Ctrl+R)");
        let nav = island(&[back.upcast_ref(), forward.upcast_ref(), reload.upcast_ref()]);
        let left = row_box(8);
        left.append(&nav);

        let site_icon = row_box(0);
        site_icon.set_width_request(18);
        site_icon.set_valign(gtk::Align::Center);
        let site_name = label("", &[]);
        let site_note = label("", &["dim"]);
        site_note.set_hexpand(true);
        let site_inner = row_box(8);
        site_inner.append(&site_name);
        site_inner.append(&site_note);
        let site = gtk::Button::builder()
            .child(&site_inner)
            .css_classes(["site"])
            .hexpand(true)
            .tooltip_text("Edit address (Ctrl+L)")
            .build();
        let url = text_field()
            .placeholder_text("Search or enter address")
            .hexpand(true)
            .visible(false)
            .build();
        name_for_readers(&url, "Search or enter address");
        let line = row_box(0);
        line.append(&site_icon);
        line.append(&site);
        line.append(&url);
        let progress = gtk::ProgressBar::builder()
            .valign(gtk::Align::End)
            .can_target(false)
            .visible(false)
            .build();
        let over = gtk::Overlay::builder().child(&line).hexpand(true).build();
        over.add_overlay(&progress);
        let address = island(&[over.upcast_ref()]);
        address.add_css_class("address");
        address.set_hexpand(true);

        let (guard, shield) = button(icon::SHIELD, "Magic Guard", "");
        shield.add_css_class("shield");
        let badged = |button: &gtk::Button| {
            let island = island(&[button.upcast_ref()]);
            let badge = gtk::Label::builder()
                .css_classes(["badge"])
                .halign(gtk::Align::End)
                .valign(gtk::Align::Start)
                .margin_top(3)
                .margin_end(3)
                .can_target(false)
                .visible(false)
                .build();
            let both = gtk::Overlay::builder().child(&island).build();
            both.add_overlay(&badge);
            (island, badge, both)
        };
        let (guard_island, badge, guard_with_badge) = badged(&guard);
        let (keys, _) = button(icon::KEY, "Passwords", "");
        let (keys_island, keys_badge, keys_with_badge) = badged(&keys);
        let (down, _) = button(icon::DOWNLOADS, "Downloads", "");
        let (down_island, down_badge, down_with_badge) = badged(&down);
        let (agent, _) = button(icon::AGENT, "AI agents", "");
        let agent_island = island(&[agent.upcast_ref()]);
        agent_island.set_visible(false);

        let center = row_box(8);
        center.append(&new_island);
        center.append(&tabs_island);
        center.append(&address);
        center.append(&guard_with_badge);
        center.append(&keys_with_badge);
        center.append(&down_with_badge);
        center.append(&agent_island);

        let (minimize, _) = button(icon::MINIMIZE, "Minimize", "");
        let (maximize, maximize_icon) = button(icon::MAXIMIZE, "Maximize", "");
        let (close, _) = button(icon::CLOSE, "Close window", "");
        close.add_css_class("close");
        let window = island(&[
            minimize.upcast_ref(),
            maximize.upcast_ref(),
            close.upcast_ref(),
        ]);

        let bar = row_box(0);
        bar.set_valign(gtk::Align::Start);
        bar.append(&left);
        bar.append(&center);
        bar.append(&window);
        bar.set_layout_manager(Some(gtk::glib::Object::new::<BarLayout>()));

        // ── Tabs ────────────────────────────────────────────────────────
        let tabs_panel = panel("tabs");
        tabs_panel.set_width_request(340);
        let tab_list = column();
        tabs_panel.append(&scroller(&tab_list, 456));
        let (bar_row, show_bar) = switch_row("Always show the bar");
        bar_row.set_margin_start(10);
        bar_row.set_margin_end(8);
        let rule = column();
        rule.add_css_class("rule");
        rule.set_margin_top(6);
        rule.append(&bar_row);
        tabs_panel.append(&rule);

        // ── Suggestions ─────────────────────────────────────────────────
        let suggest_panel = panel("suggest");
        let suggest_list = column();
        suggest_panel.append(&scroller(&suggest_list, 320));
        let clear_recents = gtk::Button::builder()
            .label("Clear recent sites")
            .css_classes(["quiet"])
            .focus_on_click(false)
            .build();
        suggest_panel.append(&clear_recents);

        // ── Magic Guard ─────────────────────────────────────────────────
        let guard_panel = panel("guard");
        guard_panel.set_width_request(296);
        let head = row_box(12);
        head.set_margin_bottom(10);
        let mascot = gtk::Image::builder()
            .pixel_size(40)
            .css_classes(["mascot"])
            .overflow(gtk::Overflow::Hidden)
            .build();
        let png = gtk::glib::Bytes::from_static(include_bytes!("../../../ui/magic-guard.png"));
        mascot.set_paintable(gdk::Texture::from_bytes(&png).ok().as_ref());
        head.append(&mascot);
        let names = column();
        names.set_valign(gtk::Align::Center);
        names.append(&label("Magic Guard", &["title"]));
        let guard_host = label("", &["dim", "small"]);
        names.append(&guard_host);
        head.append(&names);
        guard_panel.append(&head);
        let (site_row, guard_site) = switch_row("Protection for this site");
        let (all_row, guard_all) = switch_row("Magic Guard everywhere");
        guard_panel.append(&site_row);
        guard_panel.append(&all_row);
        let stats = row_box(0);
        stats.set_homogeneous(true);
        stats.set_css_classes(&["rule"]);
        stats.set_margin_top(8);
        stats.set_margin_bottom(10);
        let stat = |text: &str| {
            let number = label("0", &["number"]);
            let cell = column();
            cell.set_margin_top(10);
            cell.append(&number);
            cell.append(&label(text, &["dim", "small"]));
            stats.append(&cell);
            number
        };
        let guard_page = stat("Blocked on this page");
        let guard_tab = stat("Blocked in this tab");
        guard_panel.append(&stats);
        let guard_note = label("", &["dim", "small"]);
        guard_note.set_ellipsize(pango::EllipsizeMode::None);
        guard_note.set_wrap(true);
        guard_note.set_max_width_chars(34);
        guard_panel.append(&guard_note);
        let guard_reload = gtk::Button::builder()
            .label("Reload page to apply")
            .css_classes(["reload"])
            .visible(false)
            .build();
        guard_panel.append(&guard_reload);

        // ── Find, and brief notices ─────────────────────────────────────
        let find_panel = panel("find");
        find_panel.set_orientation(gtk::Orientation::Horizontal);
        find_panel.set_halign(gtk::Align::End);
        find_panel.set_margin_end(EDGE);
        let find_text = text_field()
            .placeholder_text("Find on page")
            .width_chars(24)
            .build();
        name_for_readers(&find_text, "Find on page");
        let find_count = label("", &["dim", "small"]);
        find_count.set_margin_end(8);
        let (find_previous, _) = button(icon::UP, "Previous match", "");
        let (find_next, _) = button(icon::DOWN, "Next match", "");
        let (find_close, _) = button(icon::CLOSE, "Close find", "");
        find_panel.append(&find_text);
        find_panel.append(&find_count);
        find_panel.append(&find_previous);
        find_panel.append(&find_next);
        find_panel.append(&find_close);

        let toast = row_box(8);
        toast.set_css_classes(&["glass", "toast"]);
        toast.set_halign(gtk::Align::Center);
        toast.set_valign(gtk::Align::End);
        toast.set_margin_bottom(20);
        let toast_text = label("", &[]);
        toast_text.set_max_width_chars(60);
        toast.append(&toast_text);

        let nub = row_box(0);
        nub.set_css_classes(&["glass", "nub"]);
        nub.set_halign(gtk::Align::Center);
        nub.set_valign(gtk::Align::Start);
        nub.set_margin_top(5);

        let islands = [
            &tabs_island,
            &new_island,
            &nav,
            &address,
            &guard_island,
            &keys_island,
            &down_island,
            &agent_island,
            &window,
        ]
        .map(|w| w.clone().upcast())
        .to_vec();
        Self {
            nub,
            bar,
            islands,
            tabs,
            tab_count,
            new_tab,
            back,
            forward,
            reload,
            reload_icon,
            address,
            site_icon,
            site,
            site_name,
            site_note,
            url,
            progress,
            guard,
            shield,
            badge,
            keys,
            keys_badge,
            down,
            down_badge,
            agent,
            agent_island,
            minimize,
            maximize,
            maximize_icon,
            close,
            tabs_panel,
            tab_list,
            show_bar,
            suggest_panel,
            suggest_list,
            clear_recents,
            guard_panel,
            guard_host,
            guard_site,
            guard_all,
            guard_page,
            guard_tab,
            guard_note,
            guard_reload,
            find_panel,
            find_text,
            find_count,
            find_previous,
            find_next,
            find_close,
            toast,
            toast_text,
        }
    }
}
