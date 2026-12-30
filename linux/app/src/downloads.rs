//! The Downloads button: what was downloaded since Pluto started, with progress,
//! and what can be done with each.

use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::rc::{Rc, Weak};

use gtk::prelude::*;
use gtk::{gio, glib};

use super::{after, App, Panel, Tab};
use crate::chrome::{
    actions, column, empty, label, name_for_readers, note, panel, row_box, row_button, scroller,
    text_button,
};
use crate::guard::site_host;
use crate::icon::{self, Icon};
use crate::stage::{Layer, Stage};

/// Progress arrives far more often than anyone can read it.
const TELL_EVERY_MS: u64 = 200;
/// How long the list shows by itself when a download starts.
const SHOW_MS: u64 = 3000;
const MAX_LISTED: usize = 100;

#[derive(Clone, Copy, PartialEq)]
enum State {
    Running,
    Done,
    Failed,
}

pub struct Item {
    id: u32,
    download: webkit::Download,
    view: glib::WeakRef<webkit::WebView>,
    site: String,
    path: RefCell<PathBuf>,
    state: Cell<State>,
    problem: RefCell<String>,
}

impl Item {
    fn running(&self) -> bool {
        self.state.get() == State::Running
    }

    fn name(&self) -> String {
        match self.path.borrow().file_name() {
            Some(name) => name.to_string_lossy().into_owned(),
            None => "Starting…".into(),
        }
    }

    /// The total is zero when the site did not say.
    fn total(&self) -> u64 {
        self.download.response().map_or(0, |r| r.content_length())
    }
}

pub struct Ui {
    pub panel: gtk::Box,
    pub layer: Rc<Layer>,
    list: gtk::Box,
    nothing: gtk::Label,
    folder: gtk::Button,
    clear: gtk::Button,
    /// Finished since the list was last looked at.
    finished: Cell<bool>,
    queued: Cell<bool>,
    next: Cell<u32>,
    /// What the rows were made for, and the parts that change meanwhile.
    drawn: RefCell<String>,
    moving: RefCell<Vec<(u32, gtk::Label, gtk::ProgressBar)>>,
}

impl Ui {
    pub fn new(stage: &Stage) -> Self {
        let panel = panel("down");
        panel.set_width_request(340);
        let list = column();
        let nothing = note("Nothing downloaded since Pluto started.");
        let folder = text_button("Open folder", &[]);
        let clear = text_button("Clear list", &[]);
        let scroller = scroller(&list, 420);
        // Even an empty list takes up room.
        nothing
            .bind_property("visible", &scroller, "visible")
            .sync_create()
            .invert_boolean()
            .build();
        panel.append(&scroller);
        panel.append(&nothing);
        panel.append(&actions(&[&folder, &clear]));
        let layer = stage.add_layer(&panel, vec![(panel.clone().upcast(), 16.0)], 0.2);
        Self {
            panel,
            layer,
            list,
            nothing,
            folder,
            clear,
            finished: Cell::new(false),
            queued: Cell::new(false),
            next: Cell::new(1),
            drawn: RefCell::default(),
            moving: RefCell::default(),
        }
    }
}

fn size(bytes: u64) -> String {
    let mut n = bytes as f64;
    let mut unit = 0;
    while n >= 1000.0 && unit < 4 {
        n /= 1024.0;
        unit += 1;
    }
    let digits = usize::from(unit > 0 && n < 10.0);
    let unit = ["bytes", "KB", "MB", "GB", "TB"][unit];
    format!("{n:.digits$} {unit}")
}

fn folder() -> PathBuf {
    glib::user_special_dir(glib::UserDirectory::Downloads)
        .unwrap_or_else(|| glib::home_dir().join("Downloads"))
}

impl App {
    pub(super) fn wire_downloads_panel(self: &Rc<Self>) {
        self.on(&self.down.folder, |a| {
            a.set_panel(None);
            let dir = folder();
            let _ = std::fs::create_dir_all(&dir);
            a.open_path(&dir);
        });
        self.on(&self.down.clear, |a| {
            a.downloads.borrow_mut().retain(|d| d.running());
            a.draw_downloads();
        });
        self.draw_downloads();
    }

    pub(super) fn watch_downloads(self: &Rc<Self>, session: &webkit::NetworkSession) {
        let app = Rc::downgrade(self);
        session.connect_download_started(move |_, download| {
            if let Some(app) = app.upgrade() {
                app.add_download(download);
            }
        });
    }

    fn add_download(self: &Rc<Self>, download: &webkit::Download) {
        let url = download.request().and_then(|r| r.uri()).unwrap_or_default();
        let item = Rc::new(Item {
            id: self.down.next.replace(self.down.next.get() + 1),
            download: download.clone(),
            view: download
                .web_view()
                .map(|v| v.downgrade())
                .unwrap_or_default(),
            site: site_host(&url).unwrap_or_default(),
            path: RefCell::default(),
            state: Cell::new(State::Running),
            problem: RefCell::default(),
        });
        {
            let mut list = self.downloads.borrow_mut();
            list.insert(0, item.clone());
            if list.len() > MAX_LISTED {
                if let Some(oldest) = list.iter().rposition(|d| !d.running()) {
                    list.remove(oldest);
                }
            }
        }

        type Ends = (Weak<App>, Weak<Item>);
        let ends = || -> Ends { (Rc::downgrade(self), Rc::downgrade(&item)) };
        let both = |(app, item): &Ends| app.upgrade().zip(item.upgrade());
        let e = ends();
        download.connect_decide_destination(move |download, suggested| {
            let Some((app, item)) = both(&e) else {
                return false;
            };
            let dir = folder();
            if let Err(e) = std::fs::create_dir_all(&dir) {
                item.problem
                    .replace(format!("The folder cannot be written to ({e})"));
                download.cancel();
                return true;
            }
            let taken: Vec<PathBuf> = app
                .downloads
                .borrow()
                .iter()
                .filter(|d| d.running())
                .map(|d| d.path.borrow().clone())
                .collect();
            let path = free_path(&dir, suggested, &taken);
            download.set_destination(&path.to_string_lossy());
            item.path.replace(path);
            app.downloads_changed();
            true
        });
        let e = ends();
        download.connect_received_data(move |_, _| {
            if let Some((app, _)) = both(&e) {
                app.downloads_changed();
            }
        });
        let e = ends();
        download.connect_failed(move |_, error| {
            let Some((app, item)) = both(&e) else { return };
            item.state.set(State::Failed);
            if item.problem.borrow().is_empty() {
                let cancelled = error.matches(webkit::DownloadError::CancelledByUser);
                item.problem.replace(if cancelled {
                    "Cancelled".into()
                } else {
                    format!("The download failed ({})", error.message())
                });
            }
            app.downloads_changed();
        });
        let e = ends();
        // Comes after `failed` too.
        download.connect_finished(move |_| {
            let Some((app, item)) = both(&e).filter(|(_, d)| d.running()) else {
                return;
            };
            item.state.set(State::Done);
            if app.panel.get() != Some(Panel::Down) {
                app.down.finished.set(true);
            }
            app.downloads_changed();
            if !app.busy_elsewhere() {
                app.reveal();
                app.hide_soon(SHOW_MS);
            }
        });

        self.draw_downloads();
        if self.busy_elsewhere() {
            return;
        }
        // Show where it went, then get out of the way.
        self.set_panel(Some(Panel::Down));
        let turn = self.hover_turn.get() + 1;
        self.hover_turn.set(turn);
        after(SHOW_MS, self, move |app| {
            if app.hover_turn.get() == turn && app.panel.get() == Some(Panel::Down) {
                app.set_panel(None);
            }
        });
    }

    fn busy_elsewhere(&self) -> bool {
        self.editing.get() || self.keys_busy() || self.page_fullscreen.get()
    }

    pub(super) fn is_downloading(&self) -> bool {
        self.downloads.borrow().iter().any(|d| d.running())
    }

    pub(super) fn downloads_into(&self, tab: &Tab) -> bool {
        self.downloads
            .borrow()
            .iter()
            .any(|d| d.running() && d.view.upgrade().as_ref() == Some(&tab.view))
    }

    pub(super) fn seen_downloads(self: &Rc<Self>) {
        self.down.finished.set(false);
        // Files may have been moved or deleted since.
        self.draw_downloads();
    }

    /// Draw soon, however many things change until then.
    fn downloads_changed(self: &Rc<Self>) {
        if !self.down.queued.replace(true) {
            after(TELL_EVERY_MS, self, |app| {
                app.down.queued.set(false);
                app.draw_downloads();
            });
        }
    }

    fn draw_downloads(self: &Rc<Self>) {
        let ui = &self.down;
        let items = self.downloads.borrow().clone();
        let running = items.iter().filter(|d| d.running()).count();
        self.ui
            .down_badge
            .set_visible(running > 0 || ui.finished.get());
        self.ui.down_badge.set_label(&match running {
            0 => "✓".to_owned(),
            n => n.to_string(),
        });
        ui.nothing.set_visible(items.is_empty());
        ui.clear.set_sensitive(items.iter().any(|d| !d.running()));

        let here: Vec<bool> = items.iter().map(|d| d.path.borrow().exists()).collect();
        // Rows stay while only the numbers in them change, so that a click on one
        // is not lost.
        let mut key = String::new();
        for (d, here) in items.iter().zip(&here) {
            key += &format!("{}|{}|{}|{here}\n", d.id, d.name(), d.state.get() as u8);
        }
        if ui.drawn.replace(key.clone()) != key {
            empty(&ui.list);
            ui.moving.borrow_mut().clear();
            for (d, here) in items.iter().zip(&here) {
                self.add_download_row(d, *here);
            }
        }
        for (id, words, bar) in ui.moving.borrow().iter() {
            let Some(d) = items.iter().find(|d| d.id == *id) else {
                continue;
            };
            let (received, total) = (d.download.received_data_length(), d.total());
            if total > 0 {
                words.set_label(&format!("{} of {}", size(received), size(total)));
                bar.set_fraction(received as f64 / total as f64);
            } else {
                words.set_label(&size(received));
                bar.pulse();
            }
        }
    }

    fn add_download_row(self: &Rc<Self>, d: &Rc<Item>, here: bool) {
        let (state, name) = (d.state.get(), d.name());
        let words = column();
        words.set_valign(gtk::Align::Center);
        words.append(&label(&name, &["strong"]));
        let about = label("", &["dim", "small"]);
        words.append(&about);
        let inner = row_box(10);
        inner.append(&Icon::new(icon::FILE));
        inner.append(&words);
        let open = gtk::Button::builder()
            .child(&inner)
            .css_classes(["pick", "tall"])
            .hexpand(true)
            .sensitive(state == State::Done && here)
            .build();
        name_for_readers(&open, &format!("Open {name}"));
        let file = d.path.borrow().clone();
        self.on(&open, move |a| {
            a.set_panel(None);
            a.open_path(&file);
        });
        let row = row_box(0);
        row.add_css_class("row");
        row.append(&open);
        self.down.list.append(&row);
        match state {
            State::Running => {
                let cancel = row_button(icon::CLOSE, "Cancel");
                let download = d.download.clone();
                self.on(&cancel, move |_| download.cancel());
                row.append(&cancel);
                let bar = gtk::ProgressBar::builder()
                    .css_classes(["thin"])
                    .margin_start(8)
                    .margin_end(8)
                    .build();
                self.down.list.append(&bar);
                self.down.moving.borrow_mut().push((d.id, about, bar));
            }
            State::Done if here => {
                let parts = [size(d.download.received_data_length()), d.site.clone()];
                let parts: Vec<_> = parts.into_iter().filter(|p| !p.is_empty()).collect();
                about.set_label(&parts.join(" · "));
                let show = row_button(icon::FOLDER, "Show in folder");
                let file = d.path.borrow().clone();
                self.on(&show, move |a| {
                    a.set_panel(None);
                    a.show_in_folder(&file);
                });
                row.append(&show);
            }
            State::Done => about.set_label("Moved or deleted"),
            State::Failed => about.set_label(&d.problem.borrow()),
        }
    }

    fn show_in_folder(&self, path: &Path) {
        let (app, path) = (self.weak(), path.to_owned());
        gtk::FileLauncher::new(Some(&gio::File::for_path(&path))).open_containing_folder(
            Some(&self.window),
            gio::Cancellable::NONE,
            move |result| {
                // Not every desktop can point at a file.
                if let (Err(_), Some(app), Some(dir)) = (result, app.upgrade(), path.parent()) {
                    app.open_path(dir);
                }
            },
        );
    }
}

/// `name` in `dir`, numbered if taken by a file or a download that is still to
/// become one. The name comes from the site, so only
/// its last component is used.
fn free_path(dir: &Path, name: &str, taken: &[PathBuf]) -> PathBuf {
    let name = Path::new(name)
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "download".into());
    let (stem, ext) = match name.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() => (stem.to_owned(), format!(".{ext}")),
        _ => (name.clone(), String::new()),
    };
    let mut path = dir.join(&name);
    let mut n = 1;
    while path.exists() || taken.contains(&path) {
        path = dir.join(format!("{stem} ({n}){ext}"));
        n += 1;
    }
    path
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn downloads_stay_in_their_folder_and_never_overwrite() {
        let dir = std::env::temp_dir().join(format!("pluto-dl-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        assert_eq!(free_path(&dir, "../../etc/passwd", &[]), dir.join("passwd"));
        assert_eq!(free_path(&dir, "..", &[]), dir.join("download"));
        std::fs::write(dir.join("a.tar"), b"").unwrap();
        let first = dir.join("a (1).tar");
        assert_eq!(free_path(&dir, "a.tar", &[]), first);
        assert_eq!(free_path(&dir, "a.tar", &[first]), dir.join("a (2).tar"));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn sizes_read_well() {
        for (bytes, text) in [
            (0, "0 bytes"),
            (999, "999 bytes"),
            (1000, "1.0 KB"),
            (52_000, "51 KB"),
            (3_000_000, "2.9 MB"),
        ] {
            assert_eq!(size(bytes), text);
        }
    }
}
