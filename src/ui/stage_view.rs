//! Native GTK4 widget that renders an embedded Wayland `ComposedFrame` inside the
//! `App stage` card and forwards pointer, scroll, keyboard, focus, and resize events
//! directly to the embedded client. Zero Hyprland/WM overlay dependency.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::os::fd::AsRawFd;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Instant;

use gtk::gdk;
use gtk::glib;
use gtk::graphene;
use gtk::gsk;
use gtk::prelude::*;
use gtk::subclass::prelude::*;

use crate::wayland_embed::{
    ComposedFrame, DRM_FORMAT_ABGR8888, DRM_FORMAT_ARGB8888, EmbedCommand, LayerContent,
    ShmPixelFormat,
};

// Linux evdev button codes (`linux/input-event-codes.h`).
const BTN_LEFT: u32 = 0x110;
const BTN_RIGHT: u32 = 0x111;
const BTN_MIDDLE: u32 = 0x112;
const BTN_SIDE: u32 = 0x113;
const BTN_EXTRA: u32 = 0x114;

/// Zero-copy `AsRef<[u8]>` wrapper around `Arc<Vec<u8>>` for `glib::Bytes::from_owned`.
#[derive(Clone)]
struct SharedVecBytes(Arc<Vec<u8>>);

impl AsRef<[u8]> for SharedVecBytes {
    fn as_ref(&self) -> &[u8] {
        self.0.as_slice()
    }
}

struct CachedLayer {
    x: i32,
    y: i32,
    dst_w: i32,
    dst_h: i32,
    y_invert: bool,
    solid_rgba: Option<[f32; 4]>,
    texture: Option<gdk::Texture>,
}

#[derive(Clone, Copy, Debug)]
struct ViewportTransform {
    scale: f64,
    offset_x: f64,
    offset_y: f64,
}

impl Default for ViewportTransform {
    fn default() -> Self {
        Self {
            scale: 1.0,
            offset_x: 0.0,
            offset_y: 0.0,
        }
    }
}

impl ViewportTransform {
    fn compute(view_w: f64, view_h: f64, content_w: f64, content_h: f64) -> Self {
        if view_w <= 1.0 || view_h <= 1.0 || content_w <= 1.0 || content_h <= 1.0 {
            return Self::default();
        }
        if content_w <= view_w + 0.5 && content_h <= view_h + 0.5 {
            // Keep smaller buffers centered cleanly rather than pinned to the top-left corner.
            let offset_x = ((view_w - content_w) * 0.5).max(0.0);
            let offset_y = ((view_h - content_h) * 0.5).max(0.0);
            return Self {
                scale: 1.0,
                offset_x,
                offset_y,
            };
        }
        let scale = (view_w / content_w).min(view_h / content_h).clamp(0.1, 1.0);
        let offset_x = ((view_w - content_w * scale) * 0.5).max(0.0);
        let offset_y = ((view_h - content_h * scale) * 0.5).max(0.0);
        Self {
            scale,
            offset_x,
            offset_y,
        }
    }

    fn to_client(self, x: f64, y: f64) -> (f64, f64) {
        (
            ((x - self.offset_x) / self.scale).max(0.0),
            ((y - self.offset_y) / self.scale).max(0.0),
        )
    }
}

#[derive(Default)]
pub struct StageSurfaceViewInner {
    toplevel_id: Cell<Option<u64>>,
    corner_radius: Cell<f32>,
    command_sink: RefCell<Option<Rc<dyn Fn(EmbedCommand)>>>,
    on_resize: RefCell<Option<Rc<dyn Fn(u64, i32, i32)>>>,
    layers: RefCell<Vec<CachedLayer>>,
    content_size: Cell<(i32, i32)>,
    transform: Cell<ViewportTransform>,
    cached_textures: RefCell<HashMap<u64, (usize, gdk::Texture)>>,
    last_alloc: Cell<(i32, i32)>,
    frame_dirty: Cell<bool>,
    tick_id: RefCell<Option<gtk::TickCallbackId>>,
    start_time: RefCell<Option<Instant>>,
    pointer_inside: Cell<bool>,
    last_mods: Cell<(u32, u32)>, // (depressed, locked)
}

#[glib::object_subclass]
impl ObjectSubclass for StageSurfaceViewInner {
    const NAME: &'static str = "PwStageSurfaceView";
    type Type = StageSurfaceView;
    type ParentType = gtk::Widget;
}

impl ObjectImpl for StageSurfaceViewInner {
    fn constructed(&self) {
        self.parent_constructed();
        let widget = self.obj();
        widget.set_focusable(true);
        widget.set_can_focus(true);
        widget.set_can_target(true);
        widget.set_hexpand(true);
        widget.set_vexpand(true);
        widget.set_overflow(gtk::Overflow::Hidden);
        *self.start_time.borrow_mut() = Some(Instant::now());
        self.corner_radius.set(8.0);
    }

    fn dispose(&self) {
        if let Some(id) = self.tick_id.borrow_mut().take() {
            id.remove();
        }
        self.layers.borrow_mut().clear();
        self.cached_textures.borrow_mut().clear();
    }
}

impl WidgetImpl for StageSurfaceViewInner {
    fn size_allocate(&self, width: i32, height: i32, baseline: i32) {
        self.parent_size_allocate(width, height, baseline);
        let w = width.max(1);
        let h = height.max(1);
        if self.last_alloc.get() != (w, h) {
            self.last_alloc.set((w, h));
            if let Some(tid) = self.toplevel_id.get()
                && let Some(cb) = self.on_resize.borrow().as_ref()
            {
                cb(tid, w, h);
            }
        }
    }

    fn snapshot(&self, snapshot: &gtk::Snapshot) {
        let widget = self.obj();
        let w = widget.width() as f32;
        let h = widget.height() as f32;
        if w < 1.0 || h < 1.0 {
            return;
        }
        let r = self.corner_radius.get().max(0.0);
        let bounds = graphene::Rect::new(0.0, 0.0, w, h);
        let rounded = gsk::RoundedRect::from_rect(bounds, r);
        snapshot.push_rounded_clip(&rounded);

        // Dark backdrop inside the rounded card viewport so transparent app edges look crisp.
        snapshot.append_color(&gdk::RGBA::new(0.039, 0.051, 0.063, 0.94), &bounds);

        let (cw, ch) = self.content_size.get();
        let xform = ViewportTransform::compute(
            f64::from(w),
            f64::from(h),
            f64::from(cw.max(1)),
            f64::from(ch.max(1)),
        );
        self.transform.set(xform);

        snapshot.save();
        if (xform.offset_x.abs() > 0.01) || (xform.offset_y.abs() > 0.01) {
            snapshot.translate(&graphene::Point::new(
                xform.offset_x as f32,
                xform.offset_y as f32,
            ));
        }
        if (xform.scale - 1.0).abs() > 0.001 {
            snapshot.scale(xform.scale as f32, xform.scale as f32);
        }
        // Clip strictly to the logical window rect so over-allocated GPU buffers (e.g. Chromium
        // Ozone 256px-aligned DMA-BUFs) never bleed outside the window bounds.
        snapshot.push_clip(&graphene::Rect::new(
            0.0,
            0.0,
            cw.max(1) as f32,
            ch.max(1) as f32,
        ));

        let layers = self.layers.borrow();
        for layer in layers.iter() {
            let rect = graphene::Rect::new(
                layer.x as f32,
                layer.y as f32,
                layer.dst_w.max(1) as f32,
                layer.dst_h.max(1) as f32,
            );
            if let Some(rgba) = layer.solid_rgba {
                snapshot.append_color(&gdk::RGBA::new(rgba[0], rgba[1], rgba[2], rgba[3]), &rect);
            } else if let Some(tex) = &layer.texture {
                if layer.y_invert {
                    snapshot.save();
                    snapshot.translate(&graphene::Point::new(rect.x(), rect.y() + rect.height()));
                    snapshot.scale(1.0, -1.0);
                    let flipped = graphene::Rect::new(0.0, 0.0, rect.width(), rect.height());
                    snapshot.append_texture(tex, &flipped);
                    snapshot.restore();
                } else {
                    snapshot.append_texture(tex, &rect);
                }
            }
        }

        snapshot.pop();
        snapshot.restore();
        snapshot.pop();
    }
}

glib::wrapper! {
    pub struct StageSurfaceView(ObjectSubclass<StageSurfaceViewInner>)
        @extends gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

impl StageSurfaceView {
    #[must_use]
    pub fn new(
        toplevel_id: u64,
        corner_radius: f32,
        command_sink: Rc<dyn Fn(EmbedCommand)>,
        on_resize: Rc<dyn Fn(u64, i32, i32)>,
    ) -> Self {
        let obj: Self = glib::Object::new();
        let imp = obj.imp();
        imp.toplevel_id.set(Some(toplevel_id));
        imp.corner_radius.set(corner_radius);
        *imp.command_sink.borrow_mut() = Some(command_sink);
        *imp.on_resize.borrow_mut() = Some(on_resize);
        obj.install_input_controllers();
        obj.install_tick_callback();
        obj
    }

    #[must_use]
    pub fn toplevel_id(&self) -> Option<u64> {
        self.imp().toplevel_id.get()
    }

    pub fn set_corner_radius(&self, radius: f32) {
        self.imp().corner_radius.set(radius);
        self.queue_draw();
    }

    /// Forces the next GTK layout allocation to re-emit `on_resize` (useful after reparenting
    /// between Compact card view and Focus view so Chrome immediately matches the new aspect).
    pub fn reset_alloc_cache(&self) {
        self.imp().last_alloc.set((0, 0));
        self.queue_resize();
    }

    pub fn apply_frame(&self, frame: &ComposedFrame) {
        let imp = self.imp();
        let display = self.display();
        let mut new_layers = Vec::with_capacity(frame.layers.len());
        let mut new_cache: HashMap<u64, (usize, gdk::Texture)> = HashMap::new();
        let mut old_cache = imp.cached_textures.borrow_mut();

        for layer in &frame.layers {
            match &layer.content {
                LayerContent::Shm {
                    width,
                    height,
                    stride,
                    format,
                    bytes,
                } => {
                    let key = Arc::as_ptr(bytes) as usize;
                    let tex = if let Some((old_key, old_tex)) = old_cache.get(&layer.surface_id)
                        && *old_key == key
                    {
                        old_tex.clone()
                    } else {
                        let mem_fmt = match format {
                            ShmPixelFormat::Argb8888 => gdk::MemoryFormat::B8g8r8a8Premultiplied,
                            ShmPixelFormat::Xrgb8888 => gdk::MemoryFormat::B8g8r8x8,
                        };
                        let gbytes = glib::Bytes::from_owned(SharedVecBytes(Arc::clone(bytes)));
                        gdk::MemoryTexture::new(*width, *height, mem_fmt, &gbytes, *stride)
                            .upcast::<gdk::Texture>()
                    };
                    new_cache.insert(layer.surface_id, (key, tex.clone()));
                    new_layers.push(CachedLayer {
                        x: layer.x,
                        y: layer.y,
                        dst_w: layer.dst_w,
                        dst_h: layer.dst_h,
                        y_invert: false,
                        solid_rgba: None,
                        texture: Some(tex),
                    });
                }
                LayerContent::Dmabuf {
                    width,
                    height,
                    fourcc,
                    modifier,
                    y_invert,
                    planes,
                    release_handle,
                } => {
                    let key = Arc::as_ptr(planes) as usize;
                    let maybe_tex = if let Some((old_key, old_tex)) =
                        old_cache.get(&layer.surface_id)
                        && *old_key == key
                    {
                        Some(old_tex.clone())
                    } else if let Some(owned_planes) = planes.lock().ok().and_then(|mut g| g.take())
                    {
                        let mut builder = gdk::DmabufTextureBuilder::new()
                            .set_display(&display)
                            .set_width((*width).max(1) as u32)
                            .set_height((*height).max(1) as u32)
                            .set_fourcc(*fourcc)
                            .set_modifier(*modifier)
                            .set_n_planes(owned_planes.len() as u32)
                            .set_premultiplied(matches!(
                                *fourcc,
                                DRM_FORMAT_ARGB8888 | DRM_FORMAT_ABGR8888
                            ));
                        for (idx, p) in owned_planes.iter().enumerate() {
                            let idx_u = idx as u32;
                            // SAFETY: `owned_planes` is moved into the release closure below so
                            // every fd stays open until GTK finishes using the GPU texture.
                            builder = unsafe { builder.set_fd(idx_u, p.fd.as_raw_fd()) }
                                .set_offset(idx_u, p.offset)
                                .set_stride(idx_u, p.stride);
                        }
                        let rh = release_handle.clone();
                        let rh_err = release_handle.clone();
                        // SAFETY: FDs remain valid until the release callback runs.
                        match unsafe {
                            builder.build_with_release_func(move || {
                                drop(owned_planes);
                                rh.release();
                            })
                        } {
                            Ok(tex) => Some(tex),
                            Err(err) => {
                                eprintln!(
                                    "pw-stage dmabuf import failed (fourcc=0x{fourcc:08x}, mod=0x{modifier:016x}): {err}"
                                );
                                rh_err.release();
                                None
                            }
                        }
                    } else {
                        old_cache.get(&layer.surface_id).map(|(_, t)| t.clone())
                    };
                    if let Some(tex) = maybe_tex {
                        new_cache.insert(layer.surface_id, (key, tex.clone()));
                        new_layers.push(CachedLayer {
                            x: layer.x,
                            y: layer.y,
                            dst_w: layer.dst_w,
                            dst_h: layer.dst_h,
                            y_invert: *y_invert,
                            solid_rgba: None,
                            texture: Some(tex),
                        });
                    }
                }
                LayerContent::Solid { rgba } => {
                    new_layers.push(CachedLayer {
                        x: layer.x,
                        y: layer.y,
                        dst_w: layer.dst_w,
                        dst_h: layer.dst_h,
                        y_invert: false,
                        solid_rgba: Some(*rgba),
                        texture: None,
                    });
                }
            }
        }
        *old_cache = new_cache;
        drop(old_cache);
        // Use the root window's own logical size so stray/shadow subsurfaces or popups
        // can never shrink the main browser page away from the card edges.
        imp.content_size
            .set((frame.root_w.max(1), frame.root_h.max(1)));
        *imp.layers.borrow_mut() = new_layers;
        imp.frame_dirty.set(true);
        self.queue_draw();
    }

    fn time_ms(&self) -> u32 {
        self.imp()
            .start_time
            .borrow()
            .map_or(0, |t| t.elapsed().as_millis() as u32)
    }

    fn emit(&self, cmd: EmbedCommand) {
        if let Some(sink) = self.imp().command_sink.borrow().as_ref() {
            sink(cmd);
        }
    }

    fn sync_modifiers(&self, state: gdk::ModifierType) {
        let (dep, lock) = gtk_modifiers_to_xkb(state);
        let imp = self.imp();
        if imp.last_mods.get() != (dep, lock) {
            imp.last_mods.set((dep, lock));
            self.emit(EmbedCommand::KeyboardModifiers {
                depressed: dep,
                latched: 0,
                locked: lock,
                group: 0,
            });
        }
    }

    fn install_tick_callback(&self) {
        let id = self.add_tick_callback(|widget, _clock| {
            let imp = widget.imp();
            if imp.frame_dirty.replace(false)
                && let Some(tid) = imp.toplevel_id.get()
            {
                let t = widget.time_ms();
                widget.emit(EmbedCommand::FrameDone {
                    toplevel_id: tid,
                    time_ms: t,
                });
            }
            glib::ControlFlow::Continue
        });
        *self.imp().tick_id.borrow_mut() = Some(id);
    }

    fn install_input_controllers(&self) {
        // Pointer hover/motion/enter/leave
        let motion = gtk::EventControllerMotion::new();
        {
            let w_weak = self.downgrade();
            motion.connect_enter(move |_, x, y| {
                if let Some(w) = w_weak.upgrade()
                    && let Some(tid) = w.toplevel_id()
                {
                    let (cx, cy) = w.imp().transform.get().to_client(x, y);
                    w.imp().pointer_inside.set(true);
                    w.emit(EmbedCommand::PointerEnter {
                        toplevel_id: tid,
                        x: cx,
                        y: cy,
                    });
                }
            });
        }
        {
            let w_weak = self.downgrade();
            motion.connect_motion(move |_, x, y| {
                if let Some(w) = w_weak.upgrade()
                    && let Some(tid) = w.toplevel_id()
                {
                    let (cx, cy) = w.imp().transform.get().to_client(x, y);
                    let t = w.time_ms();
                    w.emit(EmbedCommand::PointerMotion {
                        toplevel_id: tid,
                        x: cx,
                        y: cy,
                        time_ms: t,
                    });
                }
            });
        }
        {
            let w_weak = self.downgrade();
            motion.connect_leave(move |_| {
                if let Some(w) = w_weak.upgrade() {
                    w.imp().pointer_inside.set(false);
                    w.emit(EmbedCommand::PointerLeave);
                }
            });
        }
        self.add_controller(motion);

        // Pointer button clicks (left/middle/right/side/extra) + grab keyboard focus
        let click = gtk::GestureClick::new();
        click.set_button(0);
        {
            let w_weak = self.downgrade();
            click.connect_pressed(move |g, _n_press, x, y| {
                if let Some(w) = w_weak.upgrade()
                    && let Some(tid) = w.toplevel_id()
                {
                    let (cx, cy) = w.imp().transform.get().to_client(x, y);
                    let _ = w.grab_focus();
                    let btn = gtk_button_to_evdev(g.current_button());
                    let t = w.time_ms();
                    w.emit(EmbedCommand::KeyboardFocus {
                        toplevel_id: Some(tid),
                    });
                    w.emit(EmbedCommand::PointerButton {
                        toplevel_id: tid,
                        x: cx,
                        y: cy,
                        button: btn,
                        pressed: true,
                        time_ms: t,
                    });
                }
            });
        }
        {
            let w_weak = self.downgrade();
            click.connect_released(move |g, _n_press, x, y| {
                if let Some(w) = w_weak.upgrade()
                    && let Some(tid) = w.toplevel_id()
                {
                    let (cx, cy) = w.imp().transform.get().to_client(x, y);
                    let btn = gtk_button_to_evdev(g.current_button());
                    let t = w.time_ms();
                    w.emit(EmbedCommand::PointerButton {
                        toplevel_id: tid,
                        x: cx,
                        y: cy,
                        button: btn,
                        pressed: false,
                        time_ms: t,
                    });
                }
            });
        }
        self.add_controller(click);

        // Scroll wheel / touchpad axis
        let scroll = gtk::EventControllerScroll::new(gtk::EventControllerScrollFlags::BOTH_AXES);
        {
            let w_weak = self.downgrade();
            scroll.connect_scroll(move |sc, dx, dy| {
                if let Some(w) = w_weak.upgrade() {
                    let t = w.time_ms();
                    let is_discrete = matches!(sc.unit(), gdk::ScrollUnit::Wheel);
                    let disc_x = if is_discrete { dx.round() as i32 } else { 0 };
                    let disc_y = if is_discrete { dy.round() as i32 } else { 0 };
                    w.emit(EmbedCommand::PointerAxis {
                        dx: dx * 15.0,
                        dy: dy * 15.0,
                        discrete_x: disc_x,
                        discrete_y: disc_y,
                        time_ms: t,
                    });
                    return glib::Propagation::Stop;
                }
                glib::Propagation::Proceed
            });
        }
        self.add_controller(scroll);

        // Keyboard focus tracking
        let focus = gtk::EventControllerFocus::new();
        {
            let w_weak = self.downgrade();
            focus.connect_enter(move |_| {
                if let Some(w) = w_weak.upgrade()
                    && let Some(tid) = w.toplevel_id()
                {
                    w.emit(EmbedCommand::KeyboardFocus {
                        toplevel_id: Some(tid),
                    });
                }
            });
        }
        {
            let w_weak = self.downgrade();
            focus.connect_leave(move |_| {
                if let Some(w) = w_weak.upgrade() {
                    w.emit(EmbedCommand::KeyboardFocus { toplevel_id: None });
                }
            });
        }
        self.add_controller(focus);

        // Keyboard press/release (Capture phase so arrows/Tab/Escape reach the embedded app)
        let key_ctrl = gtk::EventControllerKey::new();
        key_ctrl.set_propagation_phase(gtk::PropagationPhase::Capture);
        {
            let w_weak = self.downgrade();
            key_ctrl.connect_key_pressed(move |_, _keyval, keycode, mods| {
                if let Some(w) = w_weak.upgrade()
                    && w.has_focus()
                    && w.toplevel_id().is_some()
                {
                    let evdev = keycode.saturating_sub(8);
                    w.sync_modifiers(mods);
                    let t = w.time_ms();
                    w.emit(EmbedCommand::KeyboardKey {
                        keycode: evdev,
                        pressed: true,
                        time_ms: t,
                    });
                    return glib::Propagation::Stop;
                }
                glib::Propagation::Proceed
            });
        }
        {
            let w_weak = self.downgrade();
            key_ctrl.connect_key_released(move |_, _keyval, keycode, mods| {
                if let Some(w) = w_weak.upgrade()
                    && w.toplevel_id().is_some()
                {
                    let evdev = keycode.saturating_sub(8);
                    w.sync_modifiers(mods);
                    let t = w.time_ms();
                    w.emit(EmbedCommand::KeyboardKey {
                        keycode: evdev,
                        pressed: false,
                        time_ms: t,
                    });
                }
            });
        }
        {
            let w_weak = self.downgrade();
            key_ctrl.connect_modifiers(move |_, mods| {
                if let Some(w) = w_weak.upgrade() {
                    w.sync_modifiers(mods);
                }
                glib::Propagation::Proceed
            });
        }
        self.add_controller(key_ctrl);
    }
}

#[must_use]
pub fn gtk_button_to_evdev(button: u32) -> u32 {
    match button {
        1 => BTN_LEFT,
        2 => BTN_MIDDLE,
        3 => BTN_RIGHT,
        8 => BTN_SIDE,
        9 => BTN_EXTRA,
        other => BTN_LEFT.saturating_add(other.saturating_sub(1)),
    }
}

#[must_use]
pub fn gtk_modifiers_to_xkb(mods: gdk::ModifierType) -> (u32, u32) {
    let mut depressed = 0u32;
    let mut locked = 0u32;
    if mods.contains(gdk::ModifierType::SHIFT_MASK) {
        depressed |= 1 << 0;
    }
    if mods.contains(gdk::ModifierType::LOCK_MASK) {
        locked |= 1 << 1;
    }
    if mods.contains(gdk::ModifierType::CONTROL_MASK) {
        depressed |= 1 << 2;
    }
    if mods.contains(gdk::ModifierType::ALT_MASK) {
        depressed |= 1 << 3;
    }
    if mods.contains(gdk::ModifierType::SUPER_MASK) || mods.contains(gdk::ModifierType::META_MASK) {
        depressed |= 1 << 6;
    }
    (depressed, locked)
}

/// Queries the host `gdk::Display` for supported DMA-BUF `(fourcc, modifier)` formats.
#[must_use]
pub fn query_host_dmabuf_formats() -> Vec<(u32, u64)> {
    let Some(display) = gdk::Display::default() else {
        return Vec::new();
    };
    let fmts = display.dmabuf_formats();
    let n = fmts.n_formats();
    let mut out = Vec::with_capacity(n);
    for i in 0..n {
        out.push(fmts.format(i));
    }
    out
}
