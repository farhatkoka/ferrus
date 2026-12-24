use std::cmp::Ordering;
use std::collections::{BinaryHeap, HashMap};

use crate::model::{BoardRect, Connection, PanelState, PortAnchor, Side};

pub const WIRE_CLEARANCE: f64 = 6.0;
pub const PORT_LEAD: f64 = 7.5;
const TURN_PENALTY: f64 = 32.0;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Point {
    pub x: f64,
    pub y: f64,
}

impl Point {
    #[must_use]
    pub const fn new(x: f64, y: f64) -> Self {
        Self { x, y }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct RoutedWire {
    pub connection_id: String,
    pub from_panel_id: String,
    pub to_panel_id: String,
    pub start: Point,
    pub end: Point,
    pub points: Vec<Point>,
    pub from_side: Side,
    pub to_side: Side,
}

#[must_use]
pub fn anchor_point(rect: BoardRect, anchor: &PortAnchor) -> (Point, Point) {
    let f = anchor.fraction.clamp(0.05, 0.95);
    match anchor.side {
        Side::Top => {
            let p = Point::new(rect.x + rect.w * f, rect.y);
            (p, Point::new(p.x, p.y - PORT_LEAD))
        }
        Side::Right => {
            let p = Point::new(rect.right(), rect.y + rect.h * f);
            (p, Point::new(p.x + PORT_LEAD, p.y))
        }
        Side::Bottom => {
            let p = Point::new(rect.x + rect.w * f, rect.bottom());
            (p, Point::new(p.x, p.y + PORT_LEAD))
        }
        Side::Left => {
            let p = Point::new(rect.x, rect.y + rect.h * f);
            (p, Point::new(p.x - PORT_LEAD, p.y))
        }
    }
}

#[must_use]
fn segment_hits_rect(a: Point, b: Point, rect: BoardRect, clearance: f64) -> bool {
    let rx0 = rect.x - clearance;
    let rx1 = rect.right() + clearance;
    let ry0 = rect.y - clearance;
    let ry1 = rect.bottom() + clearance;

    let min_x = a.x.min(b.x);
    let max_x = a.x.max(b.x);
    let min_y = a.y.min(b.y);
    let max_y = a.y.max(b.y);

    max_x > rx0 && min_x < rx1 && max_y > ry0 && min_y < ry1
}

#[must_use]
fn path_clears_obstacles(pts: &[Point], obstacles: &[BoardRect], clearance: f64) -> bool {
    pts.windows(2).all(|w| {
        !obstacles
            .iter()
            .any(|r| segment_hits_rect(w[0], w[1], *r, clearance))
    })
}

fn push_unique_coord(coords: &mut Vec<f64>, val: f64) {
    if !coords.iter().any(|c| (*c - val).abs() < 0.75) {
        coords.push(val);
    }
}

fn simplify_orthogonal(pts: Vec<Point>) -> Vec<Point> {
    let mut deduped: Vec<Point> = Vec::with_capacity(pts.len());
    for p in pts {
        if let Some(last) = deduped.last()
            && (last.x - p.x).abs() < 0.5
            && (last.y - p.y).abs() < 0.5
        {
            continue;
        }
        deduped.push(p);
    }
    let mut out: Vec<Point> = Vec::with_capacity(deduped.len());
    for p in deduped {
        while out.len() >= 2 {
            let a = out[out.len() - 2];
            let b = out[out.len() - 1];
            let collinear_x = (a.x - b.x).abs() < 0.5 && (b.x - p.x).abs() < 0.5;
            let collinear_y = (a.y - b.y).abs() < 0.5 && (b.y - p.y).abs() < 0.5;
            if collinear_x || collinear_y {
                out.pop();
            } else {
                break;
            }
        }
        out.push(p);
    }
    out
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Dir {
    Start,
    Horiz,
    Vert,
}

#[derive(Clone, Copy)]
struct QueueItem {
    cost: f64,
    idx: usize,
    dir: Dir,
}

impl PartialEq for QueueItem {
    fn eq(&self, other: &Self) -> bool {
        self.cost == other.cost && self.idx == other.idx && self.dir == other.dir
    }
}
impl Eq for QueueItem {}

impl PartialOrd for QueueItem {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for QueueItem {
    fn cmp(&self, other: &Self) -> Ordering {
        other
            .cost
            .partial_cmp(&self.cost)
            .unwrap_or(Ordering::Equal)
    }
}

fn route_on_grid(
    lead_a: Point,
    lead_b: Point,
    obstacles: &[BoardRect],
    all_rects: &[BoardRect],
    clearance: f64,
) -> Option<Vec<Point>> {
    let mut xs = Vec::new();
    let mut ys = Vec::new();

    push_unique_coord(&mut xs, lead_a.x);
    push_unique_coord(&mut xs, lead_b.x);
    push_unique_coord(&mut ys, lead_a.y);
    push_unique_coord(&mut ys, lead_b.y);

    for r in all_rects {
        push_unique_coord(&mut xs, (r.x - clearance).max(4.0));
        push_unique_coord(&mut xs, (r.right() + clearance).min(1436.0));
        push_unique_coord(&mut ys, (r.y - clearance).max(4.0));
        push_unique_coord(&mut ys, (r.bottom() + clearance).min(856.0));
    }

    // Add centerlines of narrow gaps between rectangles so wires thread cleanly between close cards.
    for i in 0..all_rects.len() {
        for j in 0..all_rects.len() {
            let a = all_rects[i];
            let b = all_rects[j];
            let dx = b.x - a.right();
            if dx > 2.0 && dx < 48.0 {
                push_unique_coord(&mut xs, a.right() + dx * 0.5);
            }
            let dy = b.y - a.bottom();
            if dy > 2.0 && dy < 48.0 {
                push_unique_coord(&mut ys, a.bottom() + dy * 0.5);
            }
        }
    }

    xs.sort_by(|a, b| a.partial_cmp(b).unwrap_or(Ordering::Equal));
    ys.sort_by(|a, b| a.partial_cmp(b).unwrap_or(Ordering::Equal));

    let nx = xs.len();
    let ny = ys.len();
    let find_idx = |arr: &[f64], target: f64| -> usize {
        arr.iter()
            .enumerate()
            .min_by(|(_, a), (_, b)| {
                ((*a - target).abs())
                    .partial_cmp(&((*b - target).abs()))
                    .unwrap_or(Ordering::Equal)
            })
            .map(|(i, _)| i)
            .unwrap_or(0)
    };

    let sx = find_idx(&xs, lead_a.x);
    let sy = find_idx(&ys, lead_a.y);
    let gx = find_idx(&xs, lead_b.x);
    let gy = find_idx(&ys, lead_b.y);

    let start_node = sy * nx + sx;
    let goal_node = gy * nx + gx;

    let mut dist: HashMap<(usize, Dir), f64> = HashMap::new();
    let mut prev: HashMap<(usize, Dir), (usize, Dir)> = HashMap::new();
    let mut heap = BinaryHeap::new();

    dist.insert((start_node, Dir::Start), 0.0);
    heap.push(QueueItem {
        cost: 0.0,
        idx: start_node,
        dir: Dir::Start,
    });

    let mut best_goal: Option<(f64, Dir)> = None;

    while let Some(QueueItem { cost, idx, dir }) = heap.pop() {
        if let Some((best, _)) = best_goal
            && cost >= best
        {
            break;
        }
        if let Some(&known) = dist.get(&(idx, dir))
            && cost > known + 1e-6
        {
            continue;
        }
        if idx == goal_node {
            best_goal = Some((cost, dir));
            continue;
        }

        let x_i = idx % nx;
        let y_i = idx / nx;
        let p_cur = Point::new(xs[x_i], ys[y_i]);

        let neighbors = [
            (x_i.checked_sub(1).map(|nx_i| (nx_i, y_i, Dir::Horiz))),
            (if x_i + 1 < nx {
                Some((x_i + 1, y_i, Dir::Horiz))
            } else {
                None
            }),
            (y_i.checked_sub(1).map(|ny_i| (x_i, ny_i, Dir::Vert))),
            (if y_i + 1 < ny {
                Some((x_i, y_i + 1, Dir::Vert))
            } else {
                None
            }),
        ];

        for nb in neighbors.into_iter().flatten() {
            let (nx_i, ny_i, next_dir) = nb;
            let p_next = Point::new(xs[nx_i], ys[ny_i]);
            if obstacles
                .iter()
                .any(|r| segment_hits_rect(p_cur, p_next, *r, clearance))
            {
                continue;
            }
            let seg_len = (p_next.x - p_cur.x).abs() + (p_next.y - p_cur.y).abs();
            let turn = if dir != Dir::Start && dir != next_dir {
                TURN_PENALTY
            } else {
                0.0
            };
            let next_cost = cost + seg_len + turn;
            let next_idx = ny_i * nx + nx_i;
            let key = (next_idx, next_dir);
            if dist.get(&key).is_none_or(|&d| next_cost < d - 1e-6) {
                dist.insert(key, next_cost);
                prev.insert(key, (idx, dir));
                heap.push(QueueItem {
                    cost: next_cost,
                    idx: next_idx,
                    dir: next_dir,
                });
            }
        }
    }

    let (_, mut cur_dir) = best_goal?;
    let mut cur_idx = goal_node;
    let mut rev_pts = Vec::new();
    loop {
        let xi = cur_idx % nx;
        let yi = cur_idx / nx;
        rev_pts.push(Point::new(xs[xi], ys[yi]));
        if cur_idx == start_node && cur_dir == Dir::Start {
            break;
        }
        let &(p_idx, p_dir) = prev.get(&(cur_idx, cur_dir))?;
        cur_idx = p_idx;
        cur_dir = p_dir;
    }
    rev_pts.reverse();
    Some(rev_pts)
}

#[must_use]
pub fn route_connection(conn: &Connection, panels: &[PanelState]) -> Option<RoutedWire> {
    let from_panel = panels
        .iter()
        .find(|p| p.id == conn.from.panel_id && p.visible)?;
    let to_panel = panels
        .iter()
        .find(|p| p.id == conn.to.panel_id && p.visible)?;

    let (start, lead_a) = anchor_point(from_panel.rect, &conn.from);
    let (end, lead_b) = anchor_point(to_panel.rect, &conn.to);

    let all_visible_rects: Vec<BoardRect> = panels
        .iter()
        .filter(|p| p.visible)
        .map(|p| p.rect)
        .collect();

    let unrelated_obstacles: Vec<BoardRect> = panels
        .iter()
        .filter(|p| p.visible && p.id != from_panel.id && p.id != to_panel.id)
        .map(|p| p.rect)
        .collect();

    let all_obstacles = all_visible_rects.clone();

    let chosen_mid = try_fast_routes(lead_a, lead_b, &all_obstacles)
        .or_else(|| {
            route_on_grid(
                lead_a,
                lead_b,
                &all_obstacles,
                &all_visible_rects,
                WIRE_CLEARANCE,
            )
        })
        .or_else(|| {
            route_on_grid(
                lead_a,
                lead_b,
                &unrelated_obstacles,
                &all_visible_rects,
                WIRE_CLEARANCE,
            )
        })
        .or_else(|| {
            route_on_grid(
                lead_a,
                lead_b,
                &unrelated_obstacles,
                &all_visible_rects,
                1.0,
            )
        })
        .unwrap_or_else(|| {
            let mid_x = (lead_a.x + lead_b.x) * 0.5;
            vec![
                lead_a,
                Point::new(mid_x, lead_a.y),
                Point::new(mid_x, lead_b.y),
                lead_b,
            ]
        });

    let mut full = Vec::with_capacity(chosen_mid.len() + 2);
    full.push(start);
    full.extend(chosen_mid);
    full.push(end);

    Some(RoutedWire {
        connection_id: conn.id.clone(),
        from_panel_id: from_panel.id.clone(),
        to_panel_id: to_panel.id.clone(),
        start,
        end,
        points: simplify_orthogonal(full),
        from_side: conn.from.side,
        to_side: conn.to.side,
    })
}

fn try_fast_routes(lead_a: Point, lead_b: Point, obstacles: &[BoardRect]) -> Option<Vec<Point>> {
    // 1. Straight line when aligned
    if (lead_a.x - lead_b.x).abs() < 1.5 {
        let mid_x = (lead_a.x + lead_b.x) * 0.5;
        let straight = vec![Point::new(mid_x, lead_a.y), Point::new(mid_x, lead_b.y)];
        if path_clears_obstacles(&straight, obstacles, WIRE_CLEARANCE) {
            return Some(straight);
        }
    }
    if (lead_a.y - lead_b.y).abs() < 1.5 {
        let mid_y = (lead_a.y + lead_b.y) * 0.5;
        let straight = vec![Point::new(lead_a.x, mid_y), Point::new(lead_b.x, mid_y)];
        if path_clears_obstacles(&straight, obstacles, WIRE_CLEARANCE) {
            return Some(straight);
        }
    }

    // 2. Single-elbow candidates (H-V and V-H)
    let hv = vec![lead_a, Point::new(lead_b.x, lead_a.y), lead_b];
    let vh = vec![lead_a, Point::new(lead_a.x, lead_b.y), lead_b];
    let hv_ok = path_clears_obstacles(&hv, obstacles, WIRE_CLEARANCE);
    let vh_ok = path_clears_obstacles(&vh, obstacles, WIRE_CLEARANCE);

    match (hv_ok, vh_ok) {
        (true, false) => Some(hv),
        (false, true) => Some(vh),
        (true, true) => Some(hv),
        (false, false) => None,
    }
}

#[must_use]
pub fn route_all(connections: &[Connection], panels: &[PanelState]) -> Vec<RoutedWire> {
    connections
        .iter()
        .filter_map(|c| route_connection(c, panels))
        .collect()
}

#[must_use]
pub fn distance_point_to_segment(px: f64, py: f64, a: Point, b: Point) -> f64 {
    let dx = b.x - a.x;
    let dy = b.y - a.y;
    let len_sq = dx * dx + dy * dy;
    if len_sq < 1e-9 {
        return ((px - a.x).powi(2) + (py - a.y).powi(2)).sqrt();
    }
    let t = (((px - a.x) * dx + (py - a.y) * dy) / len_sq).clamp(0.0, 1.0);
    let proj_x = a.x + t * dx;
    let proj_y = a.y + t * dy;
    ((px - proj_x).powi(2) + (py - proj_y).powi(2)).sqrt()
}

#[must_use]
pub fn distance_point_to_polyline(px: f64, py: f64, pts: &[Point]) -> f64 {
    pts.windows(2)
        .map(|w| distance_point_to_segment(px, py, w[0], w[1]))
        .fold(f64::INFINITY, f64::min)
}

#[must_use]
pub fn point_along_polyline(pts: &[Point], t: f64) -> Option<Point> {
    if pts.len() < 2 {
        return pts.first().copied();
    }
    let total_len: f64 = pts
        .windows(2)
        .map(|w| ((w[1].x - w[0].x).powi(2) + (w[1].y - w[0].y).powi(2)).sqrt())
        .sum();
    if total_len < 1e-6 {
        return pts.first().copied();
    }
    let target = total_len * t.clamp(0.0, 1.0);
    let mut acc = 0.0;
    for w in pts.windows(2) {
        let seg = ((w[1].x - w[0].x).powi(2) + (w[1].y - w[0].y).powi(2)).sqrt();
        if acc + seg >= target {
            let local_t = if seg < 1e-6 {
                0.0
            } else {
                (target - acc) / seg
            };
            return Some(Point::new(
                w[0].x + (w[1].x - w[0].x) * local_t,
                w[0].y + (w[1].y - w[0].y) * local_t,
            ));
        }
        acc += seg;
    }
    pts.last().copied()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::geometry::{default_connections, default_panels};

    #[test]
    fn default_routes_clear_unrelated_panels() {
        let panels = default_panels();
        let conns = default_connections();
        let routed = route_all(&conns, &panels);
        assert_eq!(routed.len(), 8);

        for wire in &routed {
            assert!(wire.points.len() >= 2);
            let unrelated: Vec<BoardRect> = panels
                .iter()
                .filter(|p| p.id != wire.from_panel_id && p.id != wire.to_panel_id)
                .map(|p| p.rect)
                .collect();
            for seg in wire.points.windows(2) {
                for r in &unrelated {
                    assert!(
                        !segment_hits_rect(seg[0], seg[1], *r, 0.5),
                        "wire {} segment {:?}->{:?} crossed panel {:?}",
                        wire.connection_id,
                        seg[0],
                        seg[1],
                        r
                    );
                }
            }
        }
    }

    #[test]
    fn moved_leader_reroutes_around_obstacle() {
        let mut panels = default_panels();
        // Move Leader to the bottom-right open area (non-overlapping) so WorkLog sits
        // directly between MainWorker and Leader, forcing conn-main-leader to route around it.
        if let Some(leader) = panels.iter_mut().find(|p| p.id == "leader") {
            leader.rect.x = 960.0;
            leader.rect.y = 650.0;
        }
        let conns = default_connections();
        let routed = route_all(&conns, &panels);
        assert_eq!(routed.len(), 8);
        for wire in &routed {
            let unrelated: Vec<BoardRect> = panels
                .iter()
                .filter(|p| p.id != wire.from_panel_id && p.id != wire.to_panel_id)
                .map(|p| p.rect)
                .collect();
            for seg in wire.points.windows(2) {
                for r in &unrelated {
                    assert!(
                        !segment_hits_rect(seg[0], seg[1], *r, 0.5),
                        "rerouted wire {} segment {:?}->{:?} hit panel {:?}",
                        wire.connection_id,
                        seg[0],
                        seg[1],
                        r
                    );
                }
            }
        }
    }

    #[test]
    fn polyline_hit_test_detects_wire_within_margin() {
        let pts = vec![Point::new(100.0, 100.0), Point::new(200.0, 100.0)];
        assert!(distance_point_to_polyline(150.0, 105.0, &pts) < 6.0);
        assert!(distance_point_to_polyline(150.0, 130.0, &pts) > 20.0);
    }
}
