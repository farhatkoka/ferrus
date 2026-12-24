use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use gtk::glib;
use gtk::prelude::*;
use gtk::subclass::prelude::*;

use crate::geometry::{BOARD_HEIGHT, BOARD_WIDTH, BoardTransform};
use crate::model::BoardRect;
use crate::ui::wire_canvas::WireCanvas;

#[derive(Clone)]
pub struct BoardLayoutData {
    pub rects: HashMap<String, BoardRect>,
    pub fit_to_window: bool,
    pub text_scale: f64,
    pub wire_canvas: Option<WireCanvas>,
    pub on_transform: Option<Rc<dyn Fn(BoardTransform)>>,
}

impl Default for BoardLayoutData {
    fn default() -> Self {
        Self {
            rects: HashMap::new(),
            fit_to_window: true,
            text_scale: 1.0,
            wire_canvas: None,
            on_transform: None,
        }
    }
}

mod imp_layout {
    use super::*;

    #[derive(Default)]
    pub struct BoardLayout {
        pub data: Rc<RefCell<BoardLayoutData>>,
        pub last_transform: Cell<Option<BoardTransform>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for BoardLayout {
        const NAME: &'static str = "PwBoardLayout";
        type Type = super::BoardLayout;
        type ParentType = gtk::LayoutManager;
    }

    impl ObjectImpl for BoardLayout {}

    impl LayoutManagerImpl for BoardLayout {
        fn measure(
            &self,
            _widget: &gtk::Widget,
            orientation: gtk::Orientation,
            _for_size: i32,
        ) -> (i32, i32, i32, i32) {
            let fit = self.data.borrow().fit_to_window;
            if fit {
                match orientation {
                    gtk::Orientation::Horizontal => (240, BOARD_WIDTH as i32, -1, -1),
                    gtk::Orientation::Vertical => (180, BOARD_HEIGHT as i32, -1, -1),
                    _ => (0, 0, -1, -1),
                }
            } else {
                match orientation {
                    gtk::Orientation::Horizontal => {
                        (BOARD_WIDTH as i32, BOARD_WIDTH as i32, -1, -1)
                    }
                    gtk::Orientation::Vertical => {
                        (BOARD_HEIGHT as i32, BOARD_HEIGHT as i32, -1, -1)
                    }
                    _ => (0, 0, -1, -1),
                }
            }
        }

        fn allocate(&self, widget: &gtk::Widget, width: i32, height: i32, baseline: i32) {
            let (fit, rects, wire_canvas, cb) = {
                let d = self.data.borrow();
                (
                    d.fit_to_window,
                    d.rects.clone(),
                    d.wire_canvas.clone(),
                    d.on_transform.clone(),
                )
            };

            let transform = BoardTransform::compute(width as f64, height as f64, fit);
            if let Some(wc) = &wire_canvas {
                wc.set_transform_if_changed(transform);
            }

            let mut child_opt = widget.first_child();
            while let Some(child) = child_opt {
                let next = child.next_sibling();
                if child.should_layout() {
                    let name = child.widget_name();
                    if name == "wire-canvas" {
                        child.size_allocate(&gtk::Allocation::new(0, 0, width, height), baseline);
                    } else if let Some(rect) = rects.get(name.as_str()) {
                        let sr = transform.board_to_screen_rect(*rect);
                        let alloc = gtk::Allocation::new(
                            sr.x.round() as i32,
                            sr.y.round() as i32,
                            sr.w.round().max(1.0) as i32,
                            sr.h.round().max(1.0) as i32,
                        );
                        child.size_allocate(&alloc, baseline);
                    }
                }
                child_opt = next;
            }

            let prev = self.last_transform.get();
            if prev.is_none_or(|p| {
                (p.scale - transform.scale).abs() > 1e-4
                    || (p.client_w - transform.client_w).abs() > 0.5
                    || (p.client_h - transform.client_h).abs() > 0.5
            }) {
                self.last_transform.set(Some(transform));
                if let Some(on_tr) = cb {
                    glib::idle_add_local_once(move || on_tr(transform));
                }
            }
        }
    }
}

glib::wrapper! {
    pub struct BoardLayout(ObjectSubclass<imp_layout::BoardLayout>)
        @extends gtk::LayoutManager;
}

impl Default for BoardLayout {
    fn default() -> Self {
        Self::new()
    }
}

impl BoardLayout {
    #[must_use]
    pub fn new() -> Self {
        glib::Object::new()
    }

    pub fn update_data(&self, f: impl FnOnce(&mut BoardLayoutData)) {
        f(&mut self.imp().data.borrow_mut());
        self.layout_changed();
    }
}

mod imp_container {
    use super::*;

    #[derive(Default)]
    pub struct BoardContainer;

    #[glib::object_subclass]
    impl ObjectSubclass for BoardContainer {
        const NAME: &'static str = "PwBoardContainer";
        type Type = super::BoardContainer;
        type ParentType = gtk::Widget;
    }

    impl ObjectImpl for BoardContainer {
        fn dispose(&self) {
            while let Some(child) = self.obj().first_child() {
                child.unparent();
            }
        }
    }

    impl WidgetImpl for BoardContainer {}
}

glib::wrapper! {
    pub struct BoardContainer(ObjectSubclass<imp_container::BoardContainer>)
        @extends gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

impl Default for BoardContainer {
    fn default() -> Self {
        Self::new()
    }
}

impl BoardContainer {
    #[must_use]
    pub fn new() -> Self {
        let obj: Self = glib::Object::new();
        obj.set_overflow(gtk::Overflow::Hidden);
        obj.set_hexpand(true);
        obj.set_vexpand(true);
        obj
    }

    pub fn add_child(&self, child: &impl IsA<gtk::Widget>, name: &str) {
        child.set_widget_name(name);
        child.set_parent(self);
    }

    pub fn raise_child(&self, child: &impl IsA<gtk::Widget>) {
        if let Some(last) = self.last_child()
            && last != *child.as_ref()
        {
            child.insert_after(self, Some(&last));
        }
    }
}

pub type ResizeCallback = Rc<dyn Fn(i32, i32)>;

mod imp_watcher_layout {
    use super::*;

    #[derive(Default)]
    pub struct WatcherLayout {
        pub callback: RefCell<Option<ResizeCallback>>,
        pub last_size: Cell<(i32, i32)>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for WatcherLayout {
        const NAME: &'static str = "PwWatcherLayout";
        type Type = super::WatcherLayout;
        type ParentType = gtk::LayoutManager;
    }

    impl ObjectImpl for WatcherLayout {}

    impl LayoutManagerImpl for WatcherLayout {
        fn measure(
            &self,
            widget: &gtk::Widget,
            orientation: gtk::Orientation,
            for_size: i32,
        ) -> (i32, i32, i32, i32) {
            if let Some(child) = widget.first_child()
                && child.should_layout()
            {
                return child.measure(orientation, for_size);
            }
            (0, 0, -1, -1)
        }

        fn allocate(&self, widget: &gtk::Widget, width: i32, height: i32, baseline: i32) {
            if let Some(child) = widget.first_child()
                && child.should_layout()
            {
                child.size_allocate(&gtk::Allocation::new(0, 0, width, height), baseline);
            }
            if self.last_size.get() != (width, height) {
                self.last_size.set((width, height));
                if let Some(cb) = self.callback.borrow().as_ref().cloned() {
                    glib::idle_add_local_once(move || cb(width, height));
                }
            }
        }
    }
}

glib::wrapper! {
    pub struct WatcherLayout(ObjectSubclass<imp_watcher_layout::WatcherLayout>)
        @extends gtk::LayoutManager;
}

impl Default for WatcherLayout {
    fn default() -> Self {
        Self::new()
    }
}

impl WatcherLayout {
    #[must_use]
    pub fn new() -> Self {
        glib::Object::new()
    }
}

mod imp_watcher {
    use super::*;

    #[derive(Default)]
    pub struct SizeWatcher {
        pub layout: RefCell<Option<WatcherLayout>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for SizeWatcher {
        const NAME: &'static str = "PwSizeWatcher";
        type Type = super::SizeWatcher;
        type ParentType = gtk::Widget;
    }

    impl ObjectImpl for SizeWatcher {
        fn dispose(&self) {
            while let Some(child) = self.obj().first_child() {
                child.unparent();
            }
        }
    }

    impl WidgetImpl for SizeWatcher {}
}

glib::wrapper! {
    pub struct SizeWatcher(ObjectSubclass<imp_watcher::SizeWatcher>)
        @extends gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

impl Default for SizeWatcher {
    fn default() -> Self {
        Self::new()
    }
}

impl SizeWatcher {
    #[must_use]
    pub fn new() -> Self {
        let obj: Self = glib::Object::new();
        let layout = WatcherLayout::new();
        obj.set_layout_manager(Some(layout.clone()));
        *obj.imp().layout.borrow_mut() = Some(layout);
        obj.set_hexpand(true);
        obj.set_vexpand(true);
        obj
    }

    pub fn set_child(&self, child: &impl IsA<gtk::Widget>) {
        while let Some(old) = self.first_child() {
            old.unparent();
        }
        child.set_parent(self);
    }

    pub fn on_resize(&self, cb: ResizeCallback) {
        if let Some(layout) = self.imp().layout.borrow().as_ref() {
            *layout.imp().callback.borrow_mut() = Some(cb);
        }
    }
}
