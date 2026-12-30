//! Line icons, drawn from the same paths as the Windows build's `chrome.html`.

use std::cell::RefCell;

use gtk::prelude::*;
use gtk::subclass::prelude::*;
use gtk::{glib, graphene, gsk};

pub const TABS: &str = "M2 4h12M4 8h8M6 12h4";
pub const PLUS: &str = "M8 3v10M3 8h10";
pub const BACK: &str = "M10 3L5 8l5 5";
pub const FORWARD: &str = "M6 3l5 5l-5 5";
pub const RELOAD: &str = "M13 8A5 5 0 1 1 11.5 4.5M13 2v3h-3";
pub const CLOSE: &str = "M4 4l8 8M12 4l-8 8";
pub const MINIMIZE: &str = "M4 8h8";
pub const MAXIMIZE: &str = "M4.5 4.5h7v7h-7z";
pub const RESTORE: &str = "M6.5 4.5h5v5M4 6.5h5.5v5.5h-5.5z";
pub const SEARCH: &str = "M11 7A4 4 0 1 1 3 7A4 4 0 1 1 11 7M10 10l3.5 3.5";
pub const GLOBE: &str = "M13.5 8A5.5 5.5 0 1 1 2.5 8A5.5 5.5 0 1 1 13.5 8M2.5 8h11M8 2.5c3.5 3.5 3.5 7.5 0 11M8 2.5c-3.5 3.5-3.5 7.5 0 11";
pub const SHIELD: &str = "M8 1.7l5 2.1v3.4c0 3.4-2.1 5.9-5 6.8c-2.9-.9-5-3.4-5-6.8V3.8L8 1.7z";
pub const UP: &str = "M3 10l5-5l5 5";
pub const DOWN: &str = "M3 6l5 5l5-5";
pub const KEY: &str = "M8.5 10.5A3 3 0 1 1 2.5 10.5A3 3 0 1 1 8.5 10.5M7.7 8.3l5.8-5.8M11 5l2 2";
pub const DOWNLOADS: &str = "M8 2.5v7M5 7l3 3l3-3M3 13h10";
pub const FOLDER: &str = "M2.5 12.5v-9h4l1.5 2h5.5v7z";
pub const FILE: &str = "M4 2.5h5L12 5.5v8h-8zM9 2.5v3h3";
pub const AGENT: &str = "M3 2.5L13 7L8.8 8.8L7 13z";
pub const PAUSE: &str = "M5.5 4v8M10.5 4v8";
pub const PLAY: &str = "M5.5 3.5L12 8l-6.5 4.5z";
pub const COPY: &str = "M7 5.5h5a1.5 1.5 0 0 1 1.5 1.5v5a1.5 1.5 0 0 1-1.5 1.5h-5a1.5 1.5 0 0 1-1.5-1.5v-5a1.5 1.5 0 0 1 1.5-1.5zM3 10.5v-7a1 1 0 0 1 1-1h7";
pub const EYE: &str = "M1.5 8S4 3.5 8 3.5S14.5 8 14.5 8S12 12.5 8 12.5S1.5 8 1.5 8zM10 8A2 2 0 1 1 6 8A2 2 0 1 1 10 8";
pub const CHECK: &str = "M3 8.5l3.5 3.5L13 4.5";

mod imp {
    use super::*;

    #[derive(Default)]
    pub struct Icon {
        pub path: RefCell<Option<gsk::Path>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for Icon {
        const NAME: &'static str = "PlutoIcon";
        type Type = super::Icon;
        type ParentType = gtk::Widget;

        fn class_init(class: &mut Self::Class) {
            class.set_accessible_role(gtk::AccessibleRole::Presentation);
            class.set_css_name("lineicon");
        }
    }

    impl ObjectImpl for Icon {}

    impl WidgetImpl for Icon {
        fn measure(&self, _: gtk::Orientation, _: i32) -> (i32, i32, i32, i32) {
            (16, 16, -1, -1)
        }

        fn snapshot(&self, snapshot: &gtk::Snapshot) {
            let Some(path) = self.path.borrow().clone() else {
                return;
            };
            let obj = self.obj();
            let (w, h) = (obj.width() as f32, obj.height() as f32);
            let scale = w.min(h) / 16.0;
            snapshot.translate(&graphene::Point::new(
                (w - 16.0 * scale) / 2.0,
                (h - 16.0 * scale) / 2.0,
            ));
            snapshot.scale(scale, scale);
            let stroke = gsk::Stroke::new(1.6);
            stroke.set_line_cap(gsk::LineCap::Round);
            stroke.set_line_join(gsk::LineJoin::Round);
            snapshot.append_stroke(&path, &stroke, &obj.color());
        }
    }
}

glib::wrapper! {
    pub struct Icon(ObjectSubclass<imp::Icon>)
        @extends gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

impl Icon {
    pub fn new(path: &str) -> Self {
        let icon: Self = glib::Object::new();
        icon.set_halign(gtk::Align::Center);
        icon.set_valign(gtk::Align::Center);
        icon.set(path);
        icon
    }

    pub fn set(&self, path: &str) {
        self.imp().path.replace(gsk::Path::parse(path).ok());
        self.queue_draw();
    }
}
