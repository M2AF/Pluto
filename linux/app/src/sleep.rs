//! Tab sleeping. WebKitGTK cannot suspend a page and wake it as it was, but it
//! slows down pages out of sight by itself. What is left to do here is to close
//! the page process of a tab nobody has looked at for long, which frees nearly
//! all it used. The tab stays in the list and loads its address again when it is
//! shown. When it is unclear whether something would be lost, it is left alone.

use std::rc::Rc;
use std::time::{Duration, Instant};

use gtk::glib;
use webkit::prelude::*;

use super::{App, GuardStatus, Tab};

/// How often to look for tabs to put to sleep.
const CHECK_EVERY: Duration = Duration::from_secs(30);

/// `None` means never: zero, negative or absurd settings.
fn delay(minutes: f64) -> Option<Duration> {
    Duration::try_from_secs_f64(minutes * 60.0)
        .ok()
        .filter(|d| !d.is_zero())
}

impl Tab {
    /// How long it has been both out of sight and silent. Going by the last
    /// sound keeps a call awake through its pauses.
    fn idle_for(&self) -> Option<Duration> {
        let hidden = self.hidden_since.get()?;
        let last = [self.last_sound.get(), self.agent.last_used()];
        let since = last.into_iter().flatten().fold(hidden, Instant::max);
        Some(since.elapsed())
    }

    /// Work the user would notice stopping.
    fn busy(&self) -> bool {
        let capturing = |state| state != webkit::MediaCaptureState::None;
        let view = &self.view;
        self.loading.get()
            || self.agent.in_use()
            || view.is_playing_audio()
            || capturing(view.microphone_capture_state())
            || capturing(view.camera_capture_state())
            || capturing(view.display_capture_state())
    }

    /// Loading the address again would bring back what is there now, as far as
    /// can be told: nothing was typed, no other tab talks to it, and it is an
    /// ordinary page.
    fn reloadable(&self) -> bool {
        !self.edited.get() && !self.related.get() && self.url.borrow().starts_with("http")
    }
}

impl App {
    pub(super) fn start_sleeping(self: &Rc<Self>) {
        let Some(after) = delay(self.settings.borrow().discard_after_minutes) else {
            return;
        };
        let every = after.min(CHECK_EVERY).max(Duration::from_millis(100));
        let app = Rc::downgrade(self);
        glib::timeout_add_local(every, move || {
            let Some(app) = app.upgrade() else {
                return glib::ControlFlow::Break;
            };
            let tabs = app.tabs.borrow().clone();
            for tab in tabs {
                let due = tab.idle_for().is_some_and(|idle| idle >= after);
                if due
                    && !tab.discarded.get()
                    && tab.reloadable()
                    && !tab.busy()
                    && !app.downloads_into(&tab)
                {
                    tab.discarded.set(true);
                    tab.view.terminate_web_process();
                    app.changed();
                }
            }
            glib::ControlFlow::Continue
        });
    }

    /// Load a sleeping tab's page again.
    pub(super) fn revive(&self, tab: &Rc<Tab>, _show: bool) {
        if tab.discarded.replace(false) {
            tab.guard.set(GuardStatus::Loading);
            tab.loading.set(true);
            tab.view.reload();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn odd_delays_mean_never() {
        for minutes in [0.0, -1.0, f64::NAN, f64::INFINITY, 1e300] {
            assert_eq!(delay(minutes), None);
        }
        assert_eq!(delay(0.5), Some(Duration::from_secs(30)));
    }
}
