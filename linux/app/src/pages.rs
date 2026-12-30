//! Holds the page of every tab. One is on show. Others are out of sight, and
//! WebKit then stops drawing them, except those an agent is working in: they are
//! laid out and drawn as usual, only not onto the screen.

use std::cell::RefCell;
use std::collections::HashMap;

use gtk::glib;
use gtk::prelude::*;
use gtk::subclass::prelude::*;

mod imp {
    use super::*;

    #[derive(Default)]
    pub struct Pages {
        pub shown: RefCell<Option<gtk::Widget>>,
        pub working: RefCell<Vec<gtk::Widget>>,
        /// Pages laid out for another size of window.
        pub sizes: RefCell<HashMap<gtk::Widget, (i32, i32)>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for Pages {
        const NAME: &'static str = "PlutoPages";
        type Type = super::Pages;
        type ParentType = gtk::Widget;
    }

    impl ObjectImpl for Pages {
        fn constructed(&self) {
            self.parent_constructed();
            self.obj().set_overflow(gtk::Overflow::Hidden);
        }

        fn dispose(&self) {
            self.shown.take();
            self.working.take();
            self.sizes.take();
            while let Some(child) = self.obj().first_child() {
                child.unparent();
            }
        }
    }

    impl WidgetImpl for Pages {
        fn size_allocate(&self, width: i32, height: i32, _: i32) {
            let mut child = self.obj().first_child();
            while let Some(c) = child {
                child = c.next_sibling();
                if c.should_layout() {
                    let (w, h) = self
                        .sizes
                        .borrow()
                        .get(&c)
                        .copied()
                        .unwrap_or((width, height));
                    c.measure(gtk::Orientation::Horizontal, -1);
                    c.allocate(w, h, -1, None);
                }
            }
        }

        fn snapshot(&self, snapshot: &gtk::Snapshot) {
            let shown = self.shown.borrow().clone();
            let working = self.working.borrow().clone();
            // The page waits for its last frame to be used before it goes on.
            let unseen = gtk::Snapshot::new();
            for page in working.iter().filter(|w| Some(*w) != shown.as_ref()) {
                self.obj().snapshot_child(page, &unseen);
            }
            if let Some(page) = shown {
                self.obj().snapshot_child(&page, snapshot);
            }
        }
    }
}

glib::wrapper! {
    pub struct Pages(ObjectSubclass<imp::Pages>)
        @extends gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

impl Pages {
    pub fn new() -> Self {
        glib::Object::new()
    }

    pub fn add(&self, page: &impl IsA<gtk::Widget>) {
        page.set_child_visible(false);
        page.set_can_target(false);
        page.set_parent(self);
    }

    pub fn remove(&self, page: &impl IsA<gtk::Widget>) {
        let page = page.upcast_ref::<gtk::Widget>();
        let imp = self.imp();
        if imp.shown.borrow().as_ref() == Some(page) {
            imp.shown.take();
        }
        imp.working.borrow_mut().retain(|w| w != page);
        imp.sizes.borrow_mut().remove(page);
        page.unparent();
    }

    pub fn show(&self, page: &impl IsA<gtk::Widget>) {
        let page = page.upcast_ref::<gtk::Widget>();
        let old = self.imp().shown.replace(Some(page.clone()));
        for w in old.iter().chain([page]) {
            self.refresh(w);
        }
    }

    /// Keep a page drawing while it is out of sight.
    pub fn set_working(&self, page: &impl IsA<gtk::Widget>, on: bool) {
        let page = page.upcast_ref::<gtk::Widget>();
        {
            let mut working = self.imp().working.borrow_mut();
            working.retain(|w| w != page);
            if on {
                working.push(page.clone());
            }
        }
        self.refresh(page);
    }

    pub fn set_page_size(&self, page: &impl IsA<gtk::Widget>, size: Option<(i32, i32)>) {
        let page = page.upcast_ref::<gtk::Widget>().clone();
        {
            let mut sizes = self.imp().sizes.borrow_mut();
            match size {
                Some(size) => sizes.insert(page, size),
                None => sizes.remove(&page),
            };
        }
        self.queue_allocate();
    }

    fn refresh(&self, page: &gtk::Widget) {
        let shown = self.imp().shown.borrow().as_ref() == Some(page);
        let working = self.imp().working.borrow().contains(page);
        page.set_child_visible(shown || working);
        page.set_can_target(shown);
        self.queue_allocate();
        self.queue_draw();
    }
}
