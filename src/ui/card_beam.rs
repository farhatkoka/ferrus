use std::cell::{Cell, RefCell};
use std::time::Instant;

use gtk::gdk;
use gtk::glib;
use gtk::graphene;
use gtk::gsk;
use gtk::prelude::*;
use gtk::subclass::prelude::*;

use crate::ui::state::SignalTone;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CardVisualMode {
    #[default]
    Idle,
    Selected,
    Working,
    Blocked,
    Quota,
    Attention,
}

#[derive(Debug, Clone)]
struct BeamOverlayState {
    mode: CardVisualMode,
    reduced_motion: bool,
    hover_active: bool,
    hover_x: f64,
    hover_y: f64,
    pulse_tone: Option<SignalTone>,
    pulse_started_at: Option<Instant>,
    anim_epoch: Instant,
}

impl Default for BeamOverlayState {
    fn default() -> Self {
        Self {
            mode: CardVisualMode::Idle,
            reduced_motion: false,
            hover_active: false,
            hover_x: 0.0,
            hover_y: 0.0,
            pulse_tone: None,
            pulse_started_at: None,
            anim_epoch: Instant::now(),
        }
    }
}

const PULSE_DURATION_SECS: f64 = 0.88;
const CARD_CORNER_RADIUS: f32 = 12.0;

mod imp {
    use super::*;

    #[derive(Default)]
    pub struct CardBeamOverlay {
        pub(super) state: RefCell<BeamOverlayState>,
        pub(super) tick_id: RefCell<Option<gtk::TickCallbackId>>,
        pub(super) last_draw: Cell<Option<Instant>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for CardBeamOverlay {
        const NAME: &'static str = "PwCardBeamOverlay";
        type Type = super::CardBeamOverlay;
        type ParentType = gtk::Widget;
    }

    impl ObjectImpl for CardBeamOverlay {
        fn constructed(&self) {
            self.parent_constructed();
            let obj = self.obj();
            obj.set_can_target(false);
            obj.set_focusable(false);
            obj.set_hexpand(true);
            obj.set_vexpand(true);
        }

        fn dispose(&self) {
            if let Some(id) = self.tick_id.borrow_mut().take() {
                id.remove();
            }
        }
    }

    impl WidgetImpl for CardBeamOverlay {
        fn snapshot(&self, snapshot: &gtk::Snapshot) {
            let widget = self.obj();
            let w = widget.width() as f32;
            let h = widget.height() as f32;
            if w < 16.0 || h < 16.0 {
                return;
            }

            let st = self.state.borrow();
            let now = Instant::now();

            // 1. Resting overhead specular rim (0% CPU at rest, gives glass machined catchlight)
            let (top_alpha, top_tint) = match st.mode {
                CardVisualMode::Selected => (0.28_f32, gdk::RGBA::new(0.98, 0.72, 0.64, 0.28)),
                CardVisualMode::Working => (0.22_f32, gdk::RGBA::new(0.96, 0.66, 0.50, 0.24)),
                CardVisualMode::Blocked | CardVisualMode::Attention => {
                    (0.0_f32, gdk::RGBA::new(0.90, 0.67, 0.34, 0.0))
                }
                CardVisualMode::Quota => (0.0_f32, gdk::RGBA::new(0.92, 0.39, 0.42, 0.0)),
                CardVisualMode::Idle => (0.21_f32, gdk::RGBA::new(1.0, 1.0, 1.0, 0.21)),
            };
            if top_alpha > 0.0 {
                let top_stops = [
                    gsk::ColorStop::new(0.0, top_tint),
                    gsk::ColorStop::new(
                        0.32,
                        gdk::RGBA::new(top_tint.red(), top_tint.green(), top_tint.blue(), 0.06),
                    ),
                    gsk::ColorStop::new(
                        1.0,
                        gdk::RGBA::new(top_tint.red(), top_tint.green(), top_tint.blue(), 0.0),
                    ),
                ];
                with_rounded_stroke_mask(snapshot, w, h, 1.0, |snap, bounds| {
                    snap.append_linear_gradient(
                        &bounds,
                        &graphene::Point::new(w * 0.5, 0.0),
                        &graphene::Point::new(w * 0.5, h * 0.55),
                        &top_stops,
                    );
                });
            }

            // 2. Semantic attention / error / reduced-motion static rims
            match st.mode {
                CardVisualMode::Blocked => {
                    let stops = [
                        gsk::ColorStop::new(0.0, gdk::RGBA::new(0.90, 0.67, 0.34, 0.72)),
                        gsk::ColorStop::new(0.65, gdk::RGBA::new(0.90, 0.67, 0.34, 0.30)),
                        gsk::ColorStop::new(1.0, gdk::RGBA::new(0.90, 0.67, 0.34, 0.14)),
                    ];
                    with_rounded_stroke_mask(snapshot, w, h, 1.4, |snap, bounds| {
                        snap.append_linear_gradient(
                            &bounds,
                            &graphene::Point::new(w * 0.5, 0.0),
                            &graphene::Point::new(w * 0.5, h),
                            &stops,
                        );
                    });
                }
                CardVisualMode::Quota => {
                    let stops = [
                        gsk::ColorStop::new(0.0, gdk::RGBA::new(0.92, 0.39, 0.42, 0.78)),
                        gsk::ColorStop::new(0.65, gdk::RGBA::new(0.92, 0.39, 0.42, 0.32)),
                        gsk::ColorStop::new(1.0, gdk::RGBA::new(0.92, 0.39, 0.42, 0.16)),
                    ];
                    with_rounded_stroke_mask(snapshot, w, h, 1.4, |snap, bounds| {
                        snap.append_linear_gradient(
                            &bounds,
                            &graphene::Point::new(w * 0.5, 0.0),
                            &graphene::Point::new(w * 0.5, h),
                            &stops,
                        );
                    });
                }
                CardVisualMode::Attention => {
                    let stops = [
                        gsk::ColorStop::new(0.0, gdk::RGBA::new(0.90, 0.67, 0.34, 0.52)),
                        gsk::ColorStop::new(1.0, gdk::RGBA::new(0.90, 0.67, 0.34, 0.12)),
                    ];
                    with_rounded_stroke_mask(snapshot, w, h, 1.2, |snap, bounds| {
                        snap.append_linear_gradient(
                            &bounds,
                            &graphene::Point::new(w * 0.5, 0.0),
                            &graphene::Point::new(w * 0.5, h),
                            &stops,
                        );
                    });
                }
                CardVisualMode::Working if st.reduced_motion => {
                    let stops = [
                        gsk::ColorStop::new(0.0, gdk::RGBA::new(0.96, 0.66, 0.50, 0.65)),
                        gsk::ColorStop::new(1.0, gdk::RGBA::new(0.85, 0.47, 0.34, 0.24)),
                    ];
                    with_rounded_stroke_mask(snapshot, w, h, 1.5, |snap, bounds| {
                        snap.append_linear_gradient(
                            &bounds,
                            &graphene::Point::new(w * 0.5, 0.0),
                            &graphene::Point::new(w * 0.5, h),
                            &stops,
                        );
                    });
                }
                _ => {}
            }

            // 3. Cursor-proximity focus glint (Linear / Vercel style — zero timer cost)
            if st.hover_active {
                let hx = st.hover_x as f32;
                let hy = st.hover_y as f32;
                let radius = (w.max(h) * 0.34).clamp(72.0, 128.0);
                let hover_stops = [
                    gsk::ColorStop::new(0.0, gdk::RGBA::new(0.98, 0.96, 0.93, 0.42)),
                    gsk::ColorStop::new(0.42, gdk::RGBA::new(0.95, 0.52, 0.42, 0.16)),
                    gsk::ColorStop::new(1.0, gdk::RGBA::new(0.95, 0.52, 0.42, 0.0)),
                ];
                with_rounded_stroke_mask(snapshot, w, h, 1.35, |snap, _bounds| {
                    snap.append_radial_gradient(
                        &graphene::Rect::new(0.0, 0.0, w, h),
                        &graphene::Point::new(hx, hy),
                        radius,
                        radius,
                        0.0,
                        1.0,
                        &hover_stops,
                    );
                });
            }

            // 4. Claude Terracotta Perimeter Comet while an agent is actively Working
            if st.mode == CardVisualMode::Working && !st.reduced_motion {
                let elapsed = now.duration_since(st.anim_epoch).as_secs_f64();
                // Smooth 3.8-second clockwise orbit along the card perimeter
                let angle_deg = ((elapsed * 95.0) % 360.0) as f32;
                let center = graphene::Point::new(w * 0.5, h * 0.5);

                // Tight crisp beam core
                let core_stops = [
                    gsk::ColorStop::new(0.0, gdk::RGBA::new(0.85, 0.47, 0.34, 0.0)),
                    gsk::ColorStop::new(0.68, gdk::RGBA::new(0.85, 0.47, 0.34, 0.0)),
                    gsk::ColorStop::new(0.82, gdk::RGBA::new(0.85, 0.47, 0.34, 0.58)),
                    gsk::ColorStop::new(0.925, gdk::RGBA::new(0.96, 0.66, 0.50, 0.92)),
                    gsk::ColorStop::new(0.978, gdk::RGBA::new(0.97, 0.91, 0.87, 0.98)),
                    gsk::ColorStop::new(1.0, gdk::RGBA::new(0.97, 0.91, 0.87, 0.0)),
                ];
                with_rounded_stroke_mask(snapshot, w, h, 1.7, |snap, bounds| {
                    snap.append_conic_gradient(&bounds, &center, angle_deg, &core_stops);
                });

                // Subtle 3.4px edge bloom strictly clipped to the border band
                let bloom_stops = [
                    gsk::ColorStop::new(0.0, gdk::RGBA::new(0.85, 0.47, 0.34, 0.0)),
                    gsk::ColorStop::new(0.74, gdk::RGBA::new(0.85, 0.47, 0.34, 0.0)),
                    gsk::ColorStop::new(0.94, gdk::RGBA::new(0.95, 0.58, 0.44, 0.24)),
                    gsk::ColorStop::new(1.0, gdk::RGBA::new(0.95, 0.58, 0.44, 0.0)),
                ];
                with_rounded_stroke_mask(snapshot, w, h, 3.4, |snap, bounds| {
                    snap.append_conic_gradient(&bounds, &center, angle_deg, &bloom_stops);
                });
            }

            // 5. Directional Wire Arrival Flare when a beam lands on this card
            if !st.reduced_motion
                && let Some(start) = st.pulse_started_at
            {
                let dt = now.duration_since(start).as_secs_f64();
                if dt < PULSE_DURATION_SECS {
                    let p = (dt / PULSE_DURATION_SECS) as f32;
                    let env = 1.0 - (1.0 - p).powi(3);
                    let fade = (1.0 - env).clamp(0.0, 1.0);
                    let angle_deg = (p * 260.0 - 45.0) % 360.0;
                    let center = graphene::Point::new(w * 0.5, h * 0.5);
                    let (base, tip) = pulse_palette(st.pulse_tone.unwrap_or(SignalTone::Call));
                    let stops = [
                        gsk::ColorStop::new(
                            0.0,
                            gdk::RGBA::new(base.red(), base.green(), base.blue(), 0.0),
                        ),
                        gsk::ColorStop::new(
                            0.58,
                            gdk::RGBA::new(base.red(), base.green(), base.blue(), 0.0),
                        ),
                        gsk::ColorStop::new(
                            0.82,
                            gdk::RGBA::new(base.red(), base.green(), base.blue(), 0.55 * fade),
                        ),
                        gsk::ColorStop::new(
                            0.95,
                            gdk::RGBA::new(tip.red(), tip.green(), tip.blue(), 0.94 * fade),
                        ),
                        gsk::ColorStop::new(
                            1.0,
                            gdk::RGBA::new(tip.red(), tip.green(), tip.blue(), 0.0),
                        ),
                    ];
                    with_rounded_stroke_mask(snapshot, w, h, 1.85, |snap, bounds| {
                        snap.append_conic_gradient(&bounds, &center, angle_deg, &stops);
                    });
                }
            }
        }
    }
}

glib::wrapper! {
    pub struct CardBeamOverlay(ObjectSubclass<imp::CardBeamOverlay>)
        @extends gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

impl Default for CardBeamOverlay {
    fn default() -> Self {
        Self::new()
    }
}

impl CardBeamOverlay {
    #[must_use]
    pub fn new() -> Self {
        glib::Object::new()
    }

    pub fn set_mode(&self, mode: CardVisualMode, reduced_motion: bool) {
        let changed = {
            let mut st = self.imp().state.borrow_mut();
            let prev = (st.mode, st.reduced_motion);
            if mode == CardVisualMode::Working && st.mode != CardVisualMode::Working {
                st.anim_epoch = Instant::now();
            }
            st.mode = mode;
            st.reduced_motion = reduced_motion;
            prev != (mode, reduced_motion)
        };
        if changed {
            self.ensure_tick_state();
            self.queue_draw();
        }
    }

    pub fn set_hover(&self, x: f64, y: f64) {
        {
            let mut st = self.imp().state.borrow_mut();
            st.hover_active = true;
            st.hover_x = x;
            st.hover_y = y;
        }
        self.queue_draw();
    }

    pub fn clear_hover(&self) {
        let was_active = {
            let mut st = self.imp().state.borrow_mut();
            let prev = st.hover_active;
            st.hover_active = false;
            prev
        };
        if was_active {
            self.queue_draw();
        }
    }

    pub fn trigger_pulse(&self, tone: SignalTone, reduced_motion: bool) {
        {
            let mut st = self.imp().state.borrow_mut();
            st.reduced_motion = reduced_motion;
            if reduced_motion {
                return;
            }
            st.pulse_tone = Some(tone);
            st.pulse_started_at = Some(Instant::now());
        }
        self.ensure_tick_state();
        self.queue_draw();
    }

    fn needs_animation(&self) -> bool {
        let st = self.imp().state.borrow();
        if st.reduced_motion {
            return false;
        }
        let pulse_live = st
            .pulse_started_at
            .is_some_and(|t| t.elapsed().as_secs_f64() < PULSE_DURATION_SECS);
        st.mode == CardVisualMode::Working || pulse_live
    }

    fn ensure_tick_state(&self) {
        let imp = self.imp();
        if self.needs_animation() {
            if imp.tick_id.borrow().is_none() {
                let id = self.add_tick_callback(|widget, _clock| {
                    let now = Instant::now();
                    let expired_pulse = {
                        let mut st = widget.imp().state.borrow_mut();
                        if st.pulse_started_at.is_some_and(|t| {
                            now.duration_since(t).as_secs_f64() >= PULSE_DURATION_SECS
                        }) {
                            st.pulse_started_at = None;
                            st.pulse_tone = None;
                            true
                        } else {
                            false
                        }
                    };
                    if !widget.needs_animation() {
                        widget.imp().tick_id.borrow_mut().take();
                        if expired_pulse {
                            widget.queue_draw();
                        }
                        return glib::ControlFlow::Break;
                    }
                    // Smooth ~30fps cap to stay ultra-cool on software/Haswell Vulkan
                    let should_draw = widget
                        .imp()
                        .last_draw
                        .get()
                        .is_none_or(|t| now.duration_since(t).as_millis() >= 32);
                    if should_draw {
                        widget.imp().last_draw.set(Some(now));
                        widget.queue_draw();
                    }
                    glib::ControlFlow::Continue
                });
                *imp.tick_id.borrow_mut() = Some(id);
            }
        } else if let Some(id) = imp.tick_id.borrow_mut().take() {
            id.remove();
        }
    }
}

fn pulse_palette(tone: SignalTone) -> (gdk::RGBA, gdk::RGBA) {
    match tone {
        SignalTone::Call => (
            gdk::RGBA::new(0.85, 0.47, 0.34, 1.0),
            gdk::RGBA::new(0.97, 0.91, 0.87, 1.0),
        ),
        SignalTone::Return => (
            gdk::RGBA::new(0.45, 0.78, 0.55, 1.0),
            gdk::RGBA::new(0.88, 0.98, 0.91, 1.0),
        ),
        SignalTone::Alert => (
            gdk::RGBA::new(0.92, 0.40, 0.42, 1.0),
            gdk::RGBA::new(0.98, 0.85, 0.65, 1.0),
        ),
        SignalTone::Info => (
            gdk::RGBA::new(0.48, 0.71, 0.89, 1.0),
            gdk::RGBA::new(0.88, 0.95, 1.0, 1.0),
        ),
    }
}

fn with_rounded_stroke_mask(
    snapshot: &gtk::Snapshot,
    w: f32,
    h: f32,
    stroke_width: f32,
    draw: impl FnOnce(&gtk::Snapshot, graphene::Rect),
) {
    let inset = (stroke_width * 0.5).max(0.5);
    let inner_w = (w - inset * 2.0).max(1.0);
    let inner_h = (h - inset * 2.0).max(1.0);
    let radius = (CARD_CORNER_RADIUS - inset).max(2.0);
    let stroke_rect = graphene::Rect::new(inset, inset, inner_w, inner_h);
    let rrect = gsk::RoundedRect::from_rect(stroke_rect, radius);

    let pb = gsk::PathBuilder::new();
    pb.add_rounded_rect(&rrect);
    let path = pb.to_path();
    let stroke = gsk::Stroke::new(stroke_width);

    snapshot.push_mask(gsk::MaskMode::Alpha);
    snapshot.append_stroke(&path, &stroke, &gdk::RGBA::WHITE);
    snapshot.pop();

    draw(snapshot, graphene::Rect::new(0.0, 0.0, w, h));
    snapshot.pop();
}
