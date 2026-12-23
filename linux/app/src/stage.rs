//! The page with glass floating over it.
//!
//! GTK has no backdrop filter, so this container draws one: it renders the page
//! once, then draws blurred copies of that same frame under each island before
//! the island itself. A page repaint redraws the stage, so glass is never stale.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use gtk::prelude::*;
use gtk::subclass::prelude::*;
use gtk::{gdk, glib, graphene, gsk};

/// Something that fades and slides in over the page: the bar or a dropdown.
pub struct Layer {
    pub widget: gtk::Widget,
    /// The glass surfaces inside it, with their corner radii.
    glass: Vec<(gtk::Widget, f32)>,
    /// 0 hidden, 1 shown.
    at: Cell<f64>,
    open: Cell<bool>,
    seconds: f64,
}

impl Layer {
    pub fn is_open(&self) -> bool {
        self.open.get()
    }
}

mod imp {
    use super::*;

    #[derive(Default)]
    pub struct Stage {
        pub layers: RefCell<Vec<Rc<Layer>>>,
        pub page: RefCell<Option<gtk::Widget>>,
        pub ticking: Cell<bool>,
        pub last_frame: Cell<i64>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for Stage {
        const NAME: &'static str = "PlutoStage";
        type Type = super::Stage;
        type ParentType = gtk::Widget;
    }

    impl ObjectImpl for Stage {
        fn dispose(&self) {
            while let Some(child) = self.obj().first_child() {
                child.unparent();
            }
        }
    }

    impl WidgetImpl for Stage {
        fn measure(&self, way: gtk::Orientation, _: i32) -> (i32, i32, i32, i32) {
            let least = match way {
                gtk::Orientation::Horizontal => 420,
                _ => 240,
            };
            // Measured so GTK knows their needs; they float, so they add nothing.
            let mut child = self.obj().first_child();
            while let Some(c) = child {
                c.measure(way, -1);
                child = c.next_sibling();
            }
            (least, least, -1, -1)
        }

        fn size_allocate(&self, width: i32, height: i32, _: i32) {
            // Each child places itself by its own alignment and margins.
            let mut child = self.obj().first_child();
            while let Some(c) = child {
                if c.should_layout() {
                    c.allocate(width, height, -1, None);
                }
                child = c.next_sibling();
            }
        }

        fn snapshot(&self, snapshot: &gtk::Snapshot) {
            let obj = self.obj();
            let Some(page) = self.page.borrow().clone() else {
                return;
            };
            let drawing = gtk::Snapshot::new();
            obj.snapshot_child(&page, &drawing);
            let page = drawing.to_node();
            if let Some(page) = &page {
                snapshot.append_node(page);
            }
            for layer in self.layers.borrow().iter() {
                let at = layer.at.get();
                if at <= 0.0 || !layer.widget.is_visible() {
                    continue;
                }
                let eased = 1.0 - (1.0 - at).powi(3);
                snapshot.save();
                snapshot.translate(&graphene::Point::new(0.0, (-8.0 * (1.0 - eased)) as f32));
                snapshot.push_opacity(eased);
                for (glass, radius) in &layer.glass {
                    let bounds = glass.compute_bounds(&*obj).filter(|_| glass.is_mapped());
                    if let (Some(b), Some(page)) = (bounds, &page) {
                        draw_glass(snapshot, page, &b, *radius);
                    }
                }
                obj.snapshot_child(&layer.widget, snapshot);
                snapshot.pop();
                snapshot.restore();
            }
        }
    }

    /// Two blurs, as on Windows: a light one at the rim and a deep one inside,
    /// which reads as the thickness of a pane of glass.
    fn draw_glass(
        snapshot: &gtk::Snapshot,
        page: &gsk::RenderNode,
        bounds: &graphene::Rect,
        radius: f32,
    ) {
        for (inset, blur) in [(0.0, 3.0), (3.0, 16.0)] {
            let area = bounds.inset_r(inset, inset);
            let round = gsk::RoundedRect::from_rect(area, (radius - inset).max(0.0));
            snapshot.push_rounded_clip(&round);
            snapshot.push_color_matrix(&saturate(1.5), &graphene::Vec4::zero());
            snapshot.push_blur(blur);
            // Blur a little more than is visible, on an opaque ground, or the
            // window's own edge would bleed in as transparency.
            let source = area.inset_r(-2.0 * blur as f32, -2.0 * blur as f32);
            snapshot.append_color(&gdk::RGBA::new(0.12, 0.13, 0.33, 1.0), &source);
            snapshot.push_clip(&source);
            snapshot.append_node(page);
            snapshot.pop();
            snapshot.pop();
            snapshot.pop();
            snapshot.pop();
        }
    }

    fn saturate(s: f32) -> graphene::Matrix {
        let (r, g, b) = (0.213 * (1.0 - s), 0.715 * (1.0 - s), 0.072 * (1.0 - s));
        graphene::Matrix::from_float([
            r + s,
            r,
            r,
            0.0, //
            g,
            g + s,
            g,
            0.0, //
            b,
            b,
            b + s,
            0.0, //
            0.0,
            0.0,
            0.0,
            1.0,
        ])
    }
}

glib::wrapper! {
    pub struct Stage(ObjectSubclass<imp::Stage>)
        @extends gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

impl Stage {
    pub fn new(page: &impl IsA<gtk::Widget>) -> Self {
        let stage: Self = glib::Object::new();
        page.set_parent(&stage);
        stage
            .imp()
            .page
            .replace(Some(page.clone().upcast::<gtk::Widget>()));
        stage
    }

    /// Later layers draw on top. Layers start hidden.
    pub fn add_layer(
        &self,
        widget: &impl IsA<gtk::Widget>,
        glass: Vec<(gtk::Widget, f32)>,
        seconds: f64,
    ) -> Rc<Layer> {
        let widget = widget.clone().upcast::<gtk::Widget>();
        widget.set_visible(false);
        widget.set_parent(self);
        let layer = Rc::new(Layer {
            widget,
            glass,
            at: Cell::new(0.0),
            open: Cell::new(false),
            seconds,
        });
        self.imp().layers.borrow_mut().push(layer.clone());
        layer
    }

    pub fn set_open(&self, layer: &Layer, open: bool) {
        if layer.open.replace(open) == open {
            return;
        }
        // While fading out it must not swallow clicks meant for the page.
        layer.widget.set_can_target(open);
        if open {
            layer.widget.set_visible(true);
        }
        let animate = gtk::Settings::default().is_none_or(|s| s.is_gtk_enable_animations());
        if !animate || !self.is_mapped() {
            layer.at.set(if open { 1.0 } else { 0.0 });
            layer.widget.set_visible(open);
            self.queue_draw();
            return;
        }
        let imp = self.imp();
        if !imp.ticking.replace(true) {
            imp.last_frame.set(0);
            self.add_tick_callback(|stage, clock| stage.tick(clock.frame_time()));
        }
    }

    fn tick(&self, now: i64) -> glib::ControlFlow {
        let imp = self.imp();
        let last = imp.last_frame.replace(now);
        // A slow frame must not skip the animation entirely.
        let passed = if last == 0 {
            0.0
        } else {
            ((now - last) as f64 / 1e6).min(0.05)
        };
        let mut moving = false;
        let layers = imp.layers.borrow().clone();
        for layer in layers {
            let to = if layer.open.get() { 1.0 } else { 0.0 };
            let at = layer.at.get();
            if at == to {
                layer.widget.set_visible(layer.open.get());
                continue;
            }
            let step = passed / layer.seconds;
            let next = if to > at {
                (at + step).min(1.0)
            } else {
                (at - step).max(0.0)
            };
            layer.at.set(next);
            if next == to {
                layer.widget.set_visible(layer.open.get());
            } else {
                moving = true;
            }
        }
        self.queue_draw();
        if moving {
            glib::ControlFlow::Continue
        } else {
            imp.ticking.set(false);
            glib::ControlFlow::Break
        }
    }
}
