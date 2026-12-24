use std::cell::RefCell;
use std::collections::HashSet;
use std::rc::Rc;

use gtk::gdk;
use gtk::glib;
use gtk::graphene;
use gtk::gsk;
use gtk::prelude::*;
use gtk::subclass::prelude::*;

use crate::geometry::BoardTransform;
use crate::model::Side;
use crate::routing::{Point, RoutedWire, distance_point_to_polyline};
use crate::ui::state::SignalTone;

#[derive(Debug, Clone)]
pub struct ActiveBeamPulse {
    pub connection_id: String,
    pub reverse: bool,
    pub tone: SignalTone,
    pub start_time: f64,
    pub duration: f64,
}

#[derive(Debug, Clone)]
pub struct WireRenderState {
    pub wires: Vec<RoutedWire>,
    pub selected_connection_id: Option<String>,
    pub hovered_connection_id: Option<String>,
    pub active_wire_id: Option<String>,
    pub active_wire_reverse: bool,
    pub highlighted_wire_ids: HashSet<String>,
    pub working_wire_ids: HashSet<String>,
    pub bidirectional_wire_ids: HashSet<String>,
    pub focus_dim_active: bool,
    pub delivery_progress: Option<f64>,
    /// Real event-driven call & return beams currently in transit.
    pub active_pulses: Vec<ActiveBeamPulse>,
    /// Continuous monotonic clock in seconds (shared with board.rs pulse emitter).
    pub flow_time: f64,
    /// Smart alignment guides while dragging/resizing: `(is_vertical, board_coord)`.
    pub guides: Vec<(bool, f64)>,
    pub transform: BoardTransform,
    pub transparent_surface: bool,
    pub reduced_motion: bool,
    cached_geom_gen: u64,
    cached_geoms: Vec<CachedWireGeom>,
}

#[derive(Debug, Clone)]
struct CachedWireGeom {
    path: gsk::Path,
    pts: Vec<Point>,
    cum_len: Vec<f64>,
    total_len: f64,
    bounds: graphene::Rect,
    start: Point,
    end: Point,
}

impl Default for WireRenderState {
    fn default() -> Self {
        Self {
            wires: Vec::new(),
            selected_connection_id: None,
            hovered_connection_id: None,
            active_wire_id: None,
            active_wire_reverse: false,
            highlighted_wire_ids: HashSet::new(),
            working_wire_ids: HashSet::new(),
            bidirectional_wire_ids: HashSet::new(),
            focus_dim_active: false,
            delivery_progress: None,
            active_pulses: Vec::new(),
            flow_time: 0.0,
            guides: Vec::new(),
            transform: BoardTransform::compute(1440.0, 860.0, true),
            transparent_surface: false,
            reduced_motion: false,
            cached_geom_gen: 0,
            cached_geoms: Vec::new(),
        }
    }
}

impl WireRenderState {
    pub fn mark_geometry_dirty(&mut self) {
        self.cached_geom_gen = self.cached_geom_gen.wrapping_add(1);
        self.cached_geoms.clear();
    }

    /// True only when there is live call/return traffic, active agent work, replay, or hover.
    /// Allows the frame-clock callback to stay at literal 0% CPU when the desk is quiet.
    #[must_use]
    pub fn has_live_animation(&self) -> bool {
        !self.reduced_motion
            && (!self.active_pulses.is_empty()
                || !self.working_wire_ids.is_empty()
                || self.hovered_connection_id.is_some()
                || self.delivery_progress.is_some())
    }

    pub fn prune_finished_pulses(&mut self, now: f64) {
        // Keep a short tail window (+0.38s) after transit finishes so the destination dock ring plays out.
        self.active_pulses
            .retain(|p| now < p.start_time + p.duration + 0.38);
    }

    fn ensure_geoms(&mut self) {
        if self.cached_geoms.len() == self.wires.len() && !self.wires.is_empty() {
            return;
        }
        let scale = self.transform.scale;
        let fillet_r = (11.0 * scale).clamp(5.0, 14.0);
        self.cached_geoms = self
            .wires
            .iter()
            .map(|wire| {
                let screen_pts: Vec<Point> = wire
                    .points
                    .iter()
                    .map(|p| {
                        let (sx, sy) = self.transform.board_to_screen_point(p.x, p.y);
                        Point::new(sx, sy)
                    })
                    .collect();
                let (pts, cum_len, total_len) = sample_rounded_polyline(&screen_pts, fillet_r);
                let path = build_rounded_polyline_path(&screen_pts, fillet_r);
                let bounds = compute_padded_bounds(&pts, 20.0);
                let start = screen_pts.first().copied().unwrap_or(Point::new(0.0, 0.0));
                let end = screen_pts.last().copied().unwrap_or(start);
                CachedWireGeom {
                    path,
                    pts,
                    cum_len,
                    total_len,
                    bounds,
                    start,
                    end,
                }
            })
            .collect();
    }
}

type ArrivalRing = (bool, f32, f32, (f32, f32, f32));

fn tone_colors(tone: SignalTone) -> ((f32, f32, f32), (f32, f32, f32)) {
    match tone {
        SignalTone::Call => ((0.949, 0.514, 0.420), (1.00, 0.92, 0.87)), // Copper -> warm ivory
        SignalTone::Return => ((0.455, 0.776, 0.553), (0.91, 1.00, 0.93)), // Emerald -> mint-ivory
        SignalTone::Alert => ((0.922, 0.392, 0.420), (1.00, 0.86, 0.87)), // Crimson -> rose
        SignalTone::Info => ((0.820, 0.815, 0.785), (0.99, 0.98, 0.96)), // Quiet chalk -> ivory
    }
}

mod imp {
    use super::*;

    #[derive(Default)]
    pub struct WireCanvas {
        pub state: Rc<RefCell<WireRenderState>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for WireCanvas {
        const NAME: &'static str = "PwWireCanvas";
        type Type = super::WireCanvas;
        type ParentType = gtk::Widget;
    }

    impl ObjectImpl for WireCanvas {}

    impl WidgetImpl for WireCanvas {
        fn snapshot(&self, snapshot: &gtk::Snapshot) {
            let mut st = self.state.borrow_mut();
            let w = self.obj().width() as f32;
            let h = self.obj().height() as f32;
            if w <= 1.0 || h <= 1.0 {
                return;
            }
            st.ensure_geoms();

            // Smart alignment snap guides drawn quietly behind cards
            if !st.guides.is_empty() {
                let pb = gsk::PathBuilder::new();
                for &(is_vertical, coord) in &st.guides {
                    if is_vertical {
                        let (sx, _) = st.transform.board_to_screen_point(coord, 0.0);
                        let x = sx.round() as f32 + 0.5;
                        pb.move_to(x, 0.0);
                        pb.line_to(x, h);
                    } else {
                        let (_, sy) = st.transform.board_to_screen_point(0.0, coord);
                        let y = sy.round() as f32 + 0.5;
                        pb.move_to(0.0, y);
                        pb.line_to(w, y);
                    }
                }
                let stroke = gsk::Stroke::new(1.0);
                stroke.set_dash(&[4.0, 4.0]);
                snapshot.append_stroke(
                    &pb.to_path(),
                    &stroke,
                    &gdk::RGBA::new(0.949, 0.514, 0.420, 0.45),
                );
            }

            // Layering: dimmed -> idle -> related/hover -> selected/working/live-pulse
            let mut ordered: Vec<usize> = (0..st.wires.len()).collect();
            ordered.sort_by_key(|&idx| {
                let cid = &st.wires[idx].connection_id;
                let has_pulse = st
                    .active_pulses
                    .iter()
                    .any(|p| p.connection_id == *cid && st.flow_time >= p.start_time);
                let is_sel = st.selected_connection_id.as_deref() == Some(cid.as_str());
                let is_act = st.active_wire_id.as_deref() == Some(cid.as_str());
                let is_wrk = st.working_wire_ids.contains(cid);
                let is_hov = st.hovered_connection_id.as_deref() == Some(cid.as_str());
                let is_rel = st.highlighted_wire_ids.contains(cid);
                if has_pulse || is_act || is_wrk {
                    3u8
                } else if is_sel || is_hov {
                    2u8
                } else if is_rel {
                    1u8
                } else {
                    0u8
                }
            });

            let scale = st.transform.scale as f32;
            let s_clamped = scale.clamp(0.82, 1.12);

            for idx in ordered {
                let wire = &st.wires[idx];
                let geom = &st.cached_geoms[idx];
                if geom.pts.len() < 2 || geom.total_len < 4.0 {
                    continue;
                }

                let is_selected = st
                    .selected_connection_id
                    .as_deref()
                    .is_some_and(|id| id == wire.connection_id);
                let is_hovered = st
                    .hovered_connection_id
                    .as_deref()
                    .is_some_and(|id| id == wire.connection_id);
                let is_active = st
                    .active_wire_id
                    .as_deref()
                    .is_some_and(|id| id == wire.connection_id);
                let is_working = st.working_wire_ids.contains(&wire.connection_id);
                let is_related = st.highlighted_wire_ids.contains(&wire.connection_id);
                let wire_pulses: Vec<&ActiveBeamPulse> = st
                    .active_pulses
                    .iter()
                    .filter(|p| {
                        p.connection_id == wire.connection_id && st.flow_time >= p.start_time
                    })
                    .collect();
                let has_pulse = !wire_pulses.is_empty();
                let hot = is_selected || is_active || is_working || has_pulse;
                let warm = is_hovered || is_related;
                let dimmed = st.focus_dim_active && !hot && !warm;

                let track_w = if hot {
                    1.85
                } else if warm {
                    1.6
                } else {
                    1.35
                } * s_clamped;

                // 1) Thin crisp dark ink backing on clear wallpaper
                if st.transparent_surface && !dimmed {
                    let back_alpha = if hot {
                        0.68
                    } else if warm {
                        0.52
                    } else {
                        0.38
                    };
                    snapshot.append_stroke(
                        &geom.path,
                        &make_round_stroke(track_w + 2.2),
                        &gdk::RGBA::new(0.03, 0.04, 0.05, back_alpha),
                    );
                }

                // 2) Quiet static architectural track (calm at rest — zero screensaver noise!)
                let track_rgba = if let Some(latest_p) = wire_pulses.last() {
                    let (t_rgb, _) = tone_colors(latest_p.tone);
                    gdk::RGBA::new(t_rgb.0, t_rgb.1, t_rgb.2, 0.42)
                } else if is_working || is_selected || is_active {
                    gdk::RGBA::new(0.949, 0.514, 0.420, 0.36)
                } else if warm {
                    gdk::RGBA::new(0.925, 0.918, 0.890, 0.34)
                } else if dimmed {
                    gdk::RGBA::new(0.910, 0.905, 0.880, 0.14)
                } else {
                    gdk::RGBA::new(0.925, 0.918, 0.890, 0.25)
                };
                snapshot.append_stroke(&geom.path, &make_round_stroke(track_w), &track_rgba);

                let mut arrival_rings: Vec<ArrivalRing> = Vec::new();

                if !st.reduced_motion {
                    // 3a) Real event-driven Call / Return / Alert / Info beams
                    for pulse in &wire_pulses {
                        let age = st.flow_time - pulse.start_time;
                        let (tail_rgb, head_rgb) = tone_colors(pulse.tone);
                        if age <= pulse.duration {
                            let u = (age / pulse.duration.max(0.05)).clamp(0.0, 1.0);
                            let eased = ease_in_out_cubic(u);
                            let path_t = if pulse.reverse { 1.0 - eased } else { eased };
                            let env = smooth_edge_envelope(u, 0.12, 0.14) as f32;
                            render_beam_at(
                                snapshot,
                                geom,
                                track_w + 0.55,
                                path_t,
                                pulse.reverse,
                                80.0 * s_clamped,
                                tail_rgb,
                                head_rgb,
                                env,
                            );
                        } else {
                            // Subtle expanding dock ring at the exact receiver port as the call/return lands
                            let post_u = ((age - pulse.duration) / 0.38).clamp(0.0, 1.0) as f32;
                            let ease_out = 1.0 - (1.0 - post_u) * (1.0 - post_u);
                            arrival_rings.push((
                                pulse.reverse,
                                (3.0 + ease_out * 10.5) * s_clamped,
                                (1.0 - post_u) * 0.68,
                                tail_rgb,
                            ));
                        }
                    }

                    // 3b) Example replay step beam
                    if is_active && let Some(progress) = st.delivery_progress {
                        let u = progress.clamp(0.0, 1.0);
                        let path_t = if st.active_wire_reverse {
                            1.0 - ease_in_out_cubic(u)
                        } else {
                            ease_in_out_cubic(u)
                        };
                        let env = smooth_edge_envelope(u, 0.12, 0.14) as f32;
                        let (tail_rgb, head_rgb) = tone_colors(if st.active_wire_reverse {
                            SignalTone::Return
                        } else {
                            SignalTone::Call
                        });
                        render_beam_at(
                            snapshot,
                            geom,
                            track_w + 0.5,
                            path_t,
                            st.active_wire_reverse,
                            78.0 * s_clamped,
                            tail_rgb,
                            head_rgb,
                            env,
                        );
                    } else if is_working && !has_pulse {
                        // 3c) Quiet heartbeat ONLY while this connected agent is actively running a turn
                        let raw = (st.flow_time / 2.2).rem_euclid(1.0);
                        let u = raw / 0.72;
                        if u <= 1.0 {
                            let eased = ease_in_out_cubic(u);
                            let env = smooth_edge_envelope(u, 0.14, 0.16) as f32 * 0.85;
                            let (tail_rgb, head_rgb) = tone_colors(SignalTone::Call);
                            render_beam_at(
                                snapshot,
                                geom,
                                track_w + 0.35,
                                eased,
                                false,
                                72.0 * s_clamped,
                                tail_rgb,
                                head_rgb,
                                env,
                            );
                        }
                    } else if is_hovered && !has_pulse {
                        // 3d) Subtle single directional preview ONLY on mouse hover
                        let raw = (st.flow_time / 2.6).rem_euclid(1.0);
                        let u = raw / 0.65;
                        if u <= 1.0 {
                            let eased = ease_in_out_cubic(u);
                            let env = smooth_edge_envelope(u, 0.16, 0.18) as f32 * 0.72;
                            let (tail_rgb, head_rgb) = tone_colors(SignalTone::Info);
                            render_beam_at(
                                snapshot,
                                geom,
                                track_w + 0.25,
                                eased,
                                false,
                                66.0 * s_clamped,
                                tail_rgb,
                                head_rgb,
                                env,
                            );
                        }
                    }
                } else if hot {
                    // Accessible static indicator when Reduced Motion is enabled
                    let (pt, dir) = sample_point_and_tangent(
                        geom,
                        if st.active_wire_reverse { 0.34 } else { 0.66 },
                    );
                    let (tx, ty) = if st.active_wire_reverse {
                        (-dir.0, -dir.1)
                    } else {
                        dir
                    };
                    draw_static_chevron(snapshot, pt, (tx, ty), 4.8 * f64::from(s_clamped));
                }

                // 4) Terminal socket pins flush at card edges
                let port_r = (if hot {
                    3.1
                } else if warm {
                    2.7
                } else {
                    2.3
                }) * s_clamped;
                let pin_rgba = if let Some(latest_p) = wire_pulses.last() {
                    let (rgb, _) = tone_colors(latest_p.tone);
                    gdk::RGBA::new(rgb.0, rgb.1, rgb.2, 1.0)
                } else if is_working || is_selected || is_active {
                    gdk::RGBA::new(0.949, 0.514, 0.420, 1.0)
                } else if warm {
                    gdk::RGBA::new(0.935, 0.928, 0.900, 0.88)
                } else if dimmed {
                    gdk::RGBA::new(0.910, 0.905, 0.880, 0.24)
                } else {
                    gdk::RGBA::new(0.925, 0.918, 0.890, 0.66)
                };
                draw_port_socket(
                    snapshot,
                    geom.start,
                    wire.from_side,
                    port_r,
                    pin_rgba,
                    hot || warm,
                    st.transparent_surface,
                );
                draw_port_socket(
                    snapshot,
                    geom.end,
                    wire.to_side,
                    port_r,
                    pin_rgba,
                    hot || warm,
                    st.transparent_surface,
                );

                // Expanding port arrival rings (exact receiver socket!)
                for (reverse, ring_r, ring_alpha, rgb) in arrival_rings {
                    let (pt, side) = if reverse {
                        (geom.start, wire.from_side)
                    } else {
                        (geom.end, wire.to_side)
                    };
                    let c = port_center(pt, side, port_r);
                    let pb = gsk::PathBuilder::new();
                    pb.add_circle(&c, ring_r);
                    snapshot.append_stroke(
                        &pb.to_path(),
                        &make_round_stroke(1.35),
                        &gdk::RGBA::new(rgb.0, rgb.1, rgb.2, ring_alpha),
                    );
                }
            }
        }
    }
}

glib::wrapper! {
    pub struct WireCanvas(ObjectSubclass<imp::WireCanvas>)
        @extends gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

impl Default for WireCanvas {
    fn default() -> Self {
        Self::new()
    }
}

impl WireCanvas {
    #[must_use]
    pub fn new() -> Self {
        let obj: Self = glib::Object::new();
        obj.set_can_target(false);
        obj
    }

    pub fn set_transform_if_changed(&self, transform: BoardTransform) {
        let changed = {
            let mut st = self.imp().state.borrow_mut();
            if st.transform != transform {
                st.transform = transform;
                st.mark_geometry_dirty();
                true
            } else {
                false
            }
        };
        if changed {
            self.queue_draw();
        }
    }

    pub fn update_state(&self, update: impl FnOnce(&mut WireRenderState)) {
        {
            let mut st = self.imp().state.borrow_mut();
            update(&mut st);
        }
        self.queue_draw();
    }

    pub fn needs_animation_frame(&self) -> bool {
        self.imp().state.borrow().has_live_animation()
    }

    #[must_use]
    pub fn hit_test(&self, sx: f64, sy: f64, max_board_dist: f64) -> Option<String> {
        let st = self.imp().state.borrow();
        let (bx, by) = st.transform.screen_to_board_point(sx, sy);
        let mut best: Option<(f64, String)> = None;
        for wire in &st.wires {
            let d = distance_point_to_polyline(bx, by, &wire.points);
            if d <= max_board_dist && best.as_ref().is_none_or(|(bd, _)| d < *bd) {
                best = Some((d, wire.connection_id.clone()));
            }
        }
        best.map(|(_, id)| id)
    }
}

#[allow(clippy::too_many_arguments)]
fn render_beam_at(
    snapshot: &gtk::Snapshot,
    geom: &CachedWireGeom,
    stroke_w: f32,
    path_t: f64,
    reverse: bool,
    tail_radius: f32,
    tail_rgb: (f32, f32, f32),
    head_rgb: (f32, f32, f32),
    alpha: f32,
) {
    if alpha <= 0.01 {
        return;
    }
    let d = path_t * geom.total_len;
    let head_pt = sample_at_dist(geom, d);
    let trail_offset = (tail_radius as f64 * 0.48).min(geom.total_len * 0.36);
    let trail_d = if reverse {
        (d + trail_offset).min(geom.total_len)
    } else {
        (d - trail_offset).max(0.0)
    };
    let trail_pt = sample_at_dist(geom, trail_d);

    draw_masked_gradient_beam(
        snapshot,
        &geom.path,
        &geom.bounds,
        stroke_w,
        head_pt,
        trail_pt,
        tail_radius,
        tail_rgb,
        head_rgb,
        alpha,
    );
}

/// Masks a silky dual-stage GPU radial gradient strictly inside the exact rounded wire stroke.
#[allow(clippy::too_many_arguments)]
fn draw_masked_gradient_beam(
    snapshot: &gtk::Snapshot,
    path: &gsk::Path,
    bounds: &graphene::Rect,
    stroke_w: f32,
    head_pt: Point,
    trail_pt: Point,
    tail_radius: f32,
    tail_rgb: (f32, f32, f32),
    head_rgb: (f32, f32, f32),
    alpha: f32,
) {
    snapshot.push_mask(gsk::MaskMode::Alpha);
    snapshot.append_stroke(
        path,
        &make_round_stroke(stroke_w),
        &gdk::RGBA::new(1.0, 1.0, 1.0, 1.0),
    );
    snapshot.pop();

    let tail_stops = [
        gsk::ColorStop::new(
            0.0,
            gdk::RGBA::new(tail_rgb.0, tail_rgb.1, tail_rgb.2, 0.78 * alpha),
        ),
        gsk::ColorStop::new(
            0.45,
            gdk::RGBA::new(tail_rgb.0, tail_rgb.1, tail_rgb.2, 0.30 * alpha),
        ),
        gsk::ColorStop::new(1.0, gdk::RGBA::new(tail_rgb.0, tail_rgb.1, tail_rgb.2, 0.0)),
    ];
    snapshot.append_radial_gradient(
        bounds,
        &graphene::Point::new(trail_pt.x as f32, trail_pt.y as f32),
        tail_radius,
        tail_radius,
        0.0,
        1.0,
        &tail_stops,
    );

    let head_r = (tail_radius * 0.34).max(15.0);
    let head_stops = [
        gsk::ColorStop::new(
            0.0,
            gdk::RGBA::new(head_rgb.0, head_rgb.1, head_rgb.2, alpha),
        ),
        gsk::ColorStop::new(
            0.48,
            gdk::RGBA::new(tail_rgb.0, tail_rgb.1, tail_rgb.2, 0.70 * alpha),
        ),
        gsk::ColorStop::new(1.0, gdk::RGBA::new(tail_rgb.0, tail_rgb.1, tail_rgb.2, 0.0)),
    ];
    snapshot.append_radial_gradient(
        bounds,
        &graphene::Point::new(head_pt.x as f32, head_pt.y as f32),
        head_r,
        head_r,
        0.0,
        1.0,
        &head_stops,
    );

    snapshot.pop();
}

fn ease_in_out_cubic(t: f64) -> f64 {
    let x = t.clamp(0.0, 1.0);
    if x < 0.5 {
        4.0 * x * x * x
    } else {
        1.0 - (-2.0 * x + 2.0).powi(3) * 0.5
    }
}

fn smooth_edge_envelope(u: f64, fade_in: f64, fade_out: f64) -> f64 {
    let x = u.clamp(0.0, 1.0);
    if x < fade_in {
        (x / fade_in).clamp(0.0, 1.0)
    } else if x > 1.0 - fade_out {
        ((1.0 - x) / fade_out).clamp(0.0, 1.0)
    } else {
        1.0
    }
}

fn make_round_stroke(width: f32) -> gsk::Stroke {
    let s = gsk::Stroke::new(width);
    s.set_line_cap(gsk::LineCap::Round);
    s.set_line_join(gsk::LineJoin::Round);
    s
}

fn build_rounded_polyline_path(pts: &[Point], radius: f64) -> gsk::Path {
    let pb = gsk::PathBuilder::new();
    if pts.is_empty() {
        return pb.to_path();
    }
    pb.move_to(pts[0].x as f32, pts[0].y as f32);
    if pts.len() == 2 {
        pb.line_to(pts[1].x as f32, pts[1].y as f32);
        return pb.to_path();
    }
    for i in 1..(pts.len() - 1) {
        let prev = pts[i - 1];
        let curr = pts[i];
        let next = pts[i + 1];

        let dx1 = curr.x - prev.x;
        let dy1 = curr.y - prev.y;
        let len1 = dx1.hypot(dy1);
        let dx2 = next.x - curr.x;
        let dy2 = next.y - curr.y;
        let len2 = dx2.hypot(dy2);

        if len1 < 1e-3 || len2 < 1e-3 {
            pb.line_to(curr.x as f32, curr.y as f32);
            continue;
        }
        let r = radius.min(len1 * 0.45).min(len2 * 0.45);
        let sx = (curr.x - (dx1 / len1) * r) as f32;
        let sy = (curr.y - (dy1 / len1) * r) as f32;
        let ex = (curr.x + (dx2 / len2) * r) as f32;
        let ey = (curr.y + (dy2 / len2) * r) as f32;

        pb.line_to(sx, sy);
        pb.quad_to(curr.x as f32, curr.y as f32, ex, ey);
    }
    if let Some(last) = pts.last() {
        pb.line_to(last.x as f32, last.y as f32);
    }
    pb.to_path()
}

fn sample_rounded_polyline(pts: &[Point], radius: f64) -> (Vec<Point>, Vec<f64>, f64) {
    let mut out = Vec::with_capacity(pts.len() * 6);
    if pts.is_empty() {
        return (out, Vec::new(), 0.0);
    }
    out.push(pts[0]);
    if pts.len() >= 3 {
        for i in 1..(pts.len() - 1) {
            let prev = pts[i - 1];
            let curr = pts[i];
            let next = pts[i + 1];

            let dx1 = curr.x - prev.x;
            let dy1 = curr.y - prev.y;
            let len1 = dx1.hypot(dy1);
            let dx2 = next.x - curr.x;
            let dy2 = next.y - curr.y;
            let len2 = dx2.hypot(dy2);

            if len1 < 1e-3 || len2 < 1e-3 {
                out.push(curr);
                continue;
            }
            let r = radius.min(len1 * 0.45).min(len2 * 0.45);
            let sx = curr.x - (dx1 / len1) * r;
            let sy = curr.y - (dy1 / len1) * r;
            let ex = curr.x + (dx2 / len2) * r;
            let ey = curr.y + (dy2 / len2) * r;

            for step in 0..=6usize {
                let t = step as f64 / 6.0;
                let omt = 1.0 - t;
                let qx = omt * omt * sx + 2.0 * omt * t * curr.x + t * t * ex;
                let qy = omt * omt * sy + 2.0 * omt * t * curr.y + t * t * ey;
                out.push(Point::new(qx, qy));
            }
        }
    }
    if let Some(last) = pts.last() {
        out.push(*last);
    }
    let mut cum_len = Vec::with_capacity(out.len());
    let mut acc = 0.0;
    cum_len.push(0.0);
    for w in out.windows(2) {
        acc += (w[1].x - w[0].x).hypot(w[1].y - w[0].y);
        cum_len.push(acc);
    }
    (out, cum_len, acc)
}

fn compute_padded_bounds(pts: &[Point], pad: f32) -> graphene::Rect {
    if pts.is_empty() {
        return graphene::Rect::new(0.0, 0.0, 1.0, 1.0);
    }
    let mut min_x = f64::MAX;
    let mut min_y = f64::MAX;
    let mut max_x = f64::MIN;
    let mut max_y = f64::MIN;
    for p in pts {
        min_x = min_x.min(p.x);
        min_y = min_y.min(p.y);
        max_x = max_x.max(p.x);
        max_y = max_y.max(p.y);
    }
    graphene::Rect::new(
        min_x as f32 - pad,
        min_y as f32 - pad,
        (max_x - min_x) as f32 + pad * 2.0,
        (max_y - min_y) as f32 + pad * 2.0,
    )
}

fn sample_at_dist(geom: &CachedWireGeom, target: f64) -> Point {
    let t = target.clamp(0.0, geom.total_len);
    for i in 1..geom.cum_len.len() {
        let d0 = geom.cum_len[i - 1];
        let d1 = geom.cum_len[i];
        if t <= d1 {
            let span = (d1 - d0).max(1e-6);
            let f = (t - d0) / span;
            let a = geom.pts[i - 1];
            let b = geom.pts[i];
            return Point::new(a.x + (b.x - a.x) * f, a.y + (b.y - a.y) * f);
        }
    }
    geom.pts.last().copied().unwrap_or(Point::new(0.0, 0.0))
}

fn sample_point_and_tangent(geom: &CachedWireGeom, t: f64) -> (Point, (f64, f64)) {
    let d = t.clamp(0.0, 1.0) * geom.total_len;
    let p0 = sample_at_dist(geom, (d - 2.0).max(0.0));
    let p1 = sample_at_dist(geom, (d + 2.0).min(geom.total_len));
    let dx = p1.x - p0.x;
    let dy = p1.y - p0.y;
    let len = dx.hypot(dy).max(1e-6);
    (sample_at_dist(geom, d), (dx / len, dy / len))
}

fn port_center(pt: Point, side: Side, r: f32) -> graphene::Point {
    let offset = r * 0.45;
    let (cx, cy) = match side {
        Side::Top => (pt.x as f32, pt.y as f32 - offset),
        Side::Right => (pt.x as f32 + offset, pt.y as f32),
        Side::Bottom => (pt.x as f32, pt.y as f32 + offset),
        Side::Left => (pt.x as f32 - offset, pt.y as f32),
    };
    graphene::Point::new(cx, cy)
}

fn draw_port_socket(
    snapshot: &gtk::Snapshot,
    pt: Point,
    side: Side,
    r: f32,
    color: gdk::RGBA,
    filled: bool,
    transparent: bool,
) {
    let center = port_center(pt, side, r);
    let bg_pb = gsk::PathBuilder::new();
    bg_pb.add_circle(&center, r + if transparent { 1.3 } else { 1.0 });
    let bg_rgba = if transparent {
        gdk::RGBA::new(0.03, 0.04, 0.05, 0.84)
    } else {
        gdk::RGBA::new(0.07, 0.09, 0.11, 1.0)
    };
    snapshot.append_fill(&bg_pb.to_path(), gsk::FillRule::Winding, &bg_rgba);

    let port_pb = gsk::PathBuilder::new();
    port_pb.add_circle(&center, if filled { r } else { (r - 0.35).max(1.2) });
    let port_path = port_pb.to_path();
    if filled {
        snapshot.append_fill(&port_path, gsk::FillRule::Winding, &color);
    } else {
        snapshot.append_stroke(&port_path, &make_round_stroke(1.2), &color);
    }
}

fn draw_static_chevron(snapshot: &gtk::Snapshot, center: Point, dir: (f64, f64), size: f64) {
    let (tx, ty) = dir;
    let (nx, ny) = (-ty, tx);
    let pb = gsk::PathBuilder::new();
    pb.move_to(
        (center.x - tx * size * 0.5 + nx * size * 0.6) as f32,
        (center.y - ty * size * 0.5 + ny * size * 0.6) as f32,
    );
    pb.line_to(
        (center.x + tx * size * 0.55) as f32,
        (center.y + ty * size * 0.55) as f32,
    );
    pb.line_to(
        (center.x - tx * size * 0.5 - nx * size * 0.6) as f32,
        (center.y - ty * size * 0.5 - ny * size * 0.6) as f32,
    );
    snapshot.append_stroke(
        &pb.to_path(),
        &make_round_stroke(1.6),
        &gdk::RGBA::new(0.949, 0.514, 0.420, 0.96),
    );
}
