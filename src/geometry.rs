/// Axis-aligned rectangle in logical pixels.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Rect {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

impl Rect {
    /// Squared distance from a point to the rectangle; zero inside.
    pub fn distance_sq(&self, px: f64, py: f64) -> f64 {
        let dx = (self.x - px).max(px - (self.x + self.w)).max(0.0);
        let dy = (self.y - py).max(py - (self.y + self.h)).max(0.0);
        dx * dx + dy * dy
    }

    pub fn contains(&self, px: f64, py: f64) -> bool {
        px >= self.x && px < self.x + self.w && py >= self.y && py < self.y + self.h
    }

    /// Moves the rectangle so it lies inside `area`; pins to the area's top-left if it is bigger.
    pub fn clamp_within(self, area: Rect) -> Rect {
        Rect {
            x: self.x.min(area.x + area.w - self.w).max(area.x),
            y: self.y.min(area.y + area.h - self.h).max(area.y),
            ..self
        }
    }
}

/// Index of the area containing the point, or else the nearest one.
pub fn area_at(areas: &[Rect], px: f64, py: f64) -> Option<usize> {
    (0..areas.len()).min_by(|&a, &b| areas[a].distance_sq(px, py).total_cmp(&areas[b].distance_sq(px, py)))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Edge {
    Bottom,
    Top,
    Left,
    Right,
}

/// Whether `areas[i]`'s `edge` at `along` (`x` for top and bottom, `y` for the sides) is an outer edge of the
/// desktop there: on the edge, with no other area just past it.
pub fn outer(areas: &[Rect], i: usize, edge: Edge, along: f64) -> bool {
    let a = areas[i];
    let (px, py) = match edge {
        Edge::Bottom => (along, a.y + a.h + 0.5),
        Edge::Top => (along, a.y - 0.5),
        Edge::Left => (a.x - 0.5, along),
        Edge::Right => (a.x + a.w + 0.5, along),
    };
    let on = match edge {
        Edge::Bottom | Edge::Top => along >= a.x && along < a.x + a.w,
        Edge::Left | Edge::Right => along >= a.y && along < a.y + a.h,
    };
    on && !areas.iter().enumerate().any(|(j, b)| j != i && b.contains(px, py))
}

/// The outer stretches of `areas[i]`'s `edge`, as `(start, end)` along it, in order: the edge less every part
/// another area lies just past.
pub fn stretches(areas: &[Rect], i: usize, edge: Edge) -> Vec<(f64, f64)> {
    let a = areas[i];
    let (lo, hi) = match edge {
        Edge::Bottom | Edge::Top => (a.x, a.x + a.w),
        Edge::Left | Edge::Right => (a.y, a.y + a.h),
    };
    let mut cuts: Vec<(f64, f64)> = areas
        .iter()
        .enumerate()
        .filter(|&(j, _)| j != i)
        .filter_map(|(_, b)| {
            // The line just past the edge, and the span of `b` along it if `b` covers that line.
            let (line, b0, b1, s0, s1) = match edge {
                Edge::Bottom => (a.y + a.h + 0.5, b.y, b.y + b.h, b.x, b.x + b.w),
                Edge::Top => (a.y - 0.5, b.y, b.y + b.h, b.x, b.x + b.w),
                Edge::Left => (a.x - 0.5, b.x, b.x + b.w, b.y, b.y + b.h),
                Edge::Right => (a.x + a.w + 0.5, b.x, b.x + b.w, b.y, b.y + b.h),
            };
            (line >= b0 && line < b1 && s1 > lo && s0 < hi).then_some((s0.max(lo), s1.min(hi)))
        })
        .collect();
    cuts.sort_by(|p, q| p.0.total_cmp(&q.0));
    let mut out = Vec::new();
    let mut from = lo;
    for (c0, c1) in cuts {
        if c0 > from {
            out.push((from, c0));
        }
        from = from.max(c1);
    }
    if hi > from {
        out.push((from, hi));
    }
    out
}

/// The outer stretch of `areas[i]`'s `edge` that contains `along`, if it is outer there.
pub fn stretch(areas: &[Rect], i: usize, edge: Edge, along: f64) -> Option<(f64, f64)> {
    stretches(areas, i, edge).into_iter().find(|&(s, e)| along >= s && along < e)
}

/// The outer edge of `areas[i]` she attaches to while held, if any is within `reach`: the bottom by her `seat`,
/// then the sides and top by her `body`'s outline, all in global pixels.
pub fn snap(areas: &[Rect], i: usize, seat: (f64, f64), body: Rect, reach: f64) -> Option<Edge> {
    let a = areas[i];
    let (cx, cy) = (body.x + body.w / 2.0, body.y + body.h / 2.0);
    if seat.1 >= a.y + a.h - reach && outer(areas, i, Edge::Bottom, seat.0) {
        Some(Edge::Bottom)
    } else if body.x <= a.x + reach && outer(areas, i, Edge::Left, cy) {
        Some(Edge::Left)
    } else if body.x + body.w >= a.x + a.w - reach && outer(areas, i, Edge::Right, cy) {
        Some(Edge::Right)
    } else if body.y <= a.y + reach && outer(areas, i, Edge::Top, cx) {
        Some(Edge::Top)
    } else {
        None
    }
}

/// Whether her `feet`, in global pixels, land on an outer bottom edge of `areas[i]` within `reach`.
pub fn lands(areas: &[Rect], i: usize, feet: (f64, f64), reach: f64) -> bool {
    let a = areas[i];
    (feet.1 - (a.y + a.h)).abs() <= reach && outer(areas, i, Edge::Bottom, feet.0)
}

/// `origin`, moved across `edge` of `area` so the surface point `contact` (pixels from the origin) is on it.
pub fn on_edge(area: Rect, edge: Edge, contact: (f64, f64), origin: (f64, f64)) -> (f64, f64) {
    match edge {
        Edge::Bottom => (origin.0, area.y + area.h - contact.1),
        Edge::Top => (origin.0, area.y - contact.1),
        Edge::Left => (area.x - contact.0, origin.1),
        Edge::Right => (area.x + area.w - contact.0, origin.1),
    }
}

/// Coarse outline of a shape: horizontal bands, each with the left and right extent of the points in it.
/// Coordinates are normalised to `0..1`, `y` downwards.
// ponytail: vertex extents per band; misses gaps narrower than a band (between legs). Rasterise triangles if it matters.
pub struct Silhouette {
    bands: Vec<Option<(f64, f64)>>,
}

impl Silhouette {
    #[cfg(test)]
    pub fn new(points: impl Iterator<Item = (f64, f64)>, band_count: usize) -> Silhouette {
        let mut bands = vec![None; band_count];
        Silhouette::add(&mut bands, points);
        Silhouette::from_bands(bands)
    }

    /// Widens `bands` (one per band, `None` while empty) to take in `points`.
    pub fn add(bands: &mut [Option<(f64, f64)>], points: impl Iterator<Item = (f64, f64)>) {
        let n = bands.len();
        for (x, y) in points {
            let band = &mut bands[((y * n as f64) as usize).min(n - 1)];
            *band = Some(band.map_or((x, x), |(a, b)| (a.min(x), b.max(x))));
        }
    }

    pub fn from_bands(bands: Vec<Option<(f64, f64)>>) -> Silhouette {
        Silhouette { bands }
    }

    /// The bands scaled into `target`, skipping empty ones.
    pub fn rects(&self, target: Rect) -> impl Iterator<Item = Rect> + '_ {
        let band_h = target.h / self.bands.len() as f64;
        self.bands.iter().enumerate().filter_map(move |(i, band)| {
            band.map(|(a, b)| Rect { x: target.x + a * target.w, y: target.y + i as f64 * band_h, w: (b - a) * target.w, h: band_h })
        })
    }
}

#[cfg(test)]
mod tests {
    use super::{Edge, Rect, Silhouette, area_at, lands, on_edge, outer, snap, stretch, stretches};

    #[test]
    fn silhouette_bands() {
        // Two points in the top band, nothing in the middle, one point exactly on the bottom edge.
        let s = Silhouette::new([(0.25, 0.0), (0.75, 0.3), (0.5, 1.0)].into_iter(), 3);
        let rects: Vec<Rect> = s.rects(Rect { x: 100.0, y: 0.0, w: 10.0, h: 300.0 }).collect();
        assert_eq!(rects.len(), 2);
        assert_eq!(rects[0], Rect { x: 102.5, y: 0.0, w: 5.0, h: 100.0 });
        assert_eq!(rects[1], Rect { x: 105.0, y: 200.0, w: 0.0, h: 100.0 });
    }

    const R: Rect = Rect { x: 10.0, y: 20.0, w: 100.0, h: 50.0 };

    const HDMI: Rect = Rect { x: 0.0, y: 0.0, w: 1920.0, h: 1080.0 };

    #[test]
    fn clamp_inside_is_unchanged() {
        assert_eq!(R.clamp_within(HDMI), R);
    }

    #[test]
    fn clamp_partly_outside() {
        let r = Rect { x: 1900.0, y: -5.0, ..R }.clamp_within(HDMI);
        assert_eq!((r.x, r.y), (1820.0, 0.0));
    }

    #[test]
    fn clamp_into_offset_area() {
        let area = Rect { x: -1600.0, y: -1440.0, w: 5120.0, h: 1440.0 };
        // Left of the area and hanging off its bottom edge at y = 0.
        let r = Rect { x: -2000.0, y: 10.0, ..R }.clamp_within(area);
        assert_eq!((r.x, r.y), (-1600.0, -50.0));
    }

    #[test]
    fn clamp_bigger_than_area_pins_top_left() {
        let r = Rect { x: 50.0, y: 50.0, w: 300.0, h: 300.0 }.clamp_within(Rect { x: 0.0, y: 0.0, w: 200.0, h: 200.0 });
        assert_eq!((r.x, r.y), (0.0, 0.0));
    }

    #[test]
    fn area_at_picks_containing_then_nearest() {
        // The user's layout: DP-3, DP-1 (short, to its right), HDMI-A-1 below.
        let areas = [
            Rect { x: -1600.0, y: -1440.0, w: 5120.0, h: 1440.0 },
            Rect { x: 3520.0, y: -1440.0, w: 2560.0, h: 682.0 },
            HDMI,
        ];
        assert_eq!(area_at(&areas, 100.0, 100.0), Some(2));
        assert_eq!(area_at(&areas, 4000.0, -1000.0), Some(1));
        // Below DP-1's short bottom edge and just right of DP-3: DP-3 (80 px away) beats DP-1 (158 px).
        assert_eq!(area_at(&areas, 3600.0, -600.0), Some(0));
        assert_eq!(area_at(&[], 0.0, 0.0), None);
    }

    /// The user's layout: DP-3, DP-1 (short, to its right), HDMI-A-1 below DP-3.
    const LAYOUT: [Rect; 3] = [
        Rect { x: -1600.0, y: -1440.0, w: 5120.0, h: 1440.0 },
        Rect { x: 3520.0, y: -1440.0, w: 2560.0, h: 682.0 },
        HDMI,
    ];

    #[test]
    fn outer_edges() {
        // DP-3's bottom is inner above HDMI-A-1 and outer elsewhere.
        assert!(!outer(&LAYOUT, 0, Edge::Bottom, 100.0));
        assert!(outer(&LAYOUT, 0, Edge::Bottom, -100.0));
        assert!(outer(&LAYOUT, 0, Edge::Bottom, 2500.0));
        // DP-3's right edge meets DP-1 on DP-1's height only.
        assert!(!outer(&LAYOUT, 0, Edge::Right, -1000.0));
        assert!(outer(&LAYOUT, 0, Edge::Right, -500.0));
        assert!(!outer(&LAYOUT, 1, Edge::Left, -1000.0));
        assert!(outer(&LAYOUT, 0, Edge::Top, 0.0));
        // HDMI-A-1's top is under DP-3.
        assert!(!outer(&LAYOUT, 2, Edge::Top, 500.0));
        assert!(outer(&LAYOUT, 2, Edge::Left, 500.0));
        // Off the edge's own span.
        assert!(!outer(&LAYOUT, 2, Edge::Bottom, 2500.0));
    }

    #[test]
    fn outer_stretches() {
        // DP-3's bottom splits around HDMI-A-1; its right side is outer below DP-1.
        assert_eq!(stretches(&LAYOUT, 0, Edge::Bottom), [(-1600.0, 0.0), (1920.0, 3520.0)]);
        assert_eq!(stretch(&LAYOUT, 0, Edge::Bottom, 2500.0), Some((1920.0, 3520.0)));
        assert_eq!(stretch(&LAYOUT, 0, Edge::Bottom, 100.0), None);
        assert_eq!(stretches(&LAYOUT, 0, Edge::Right), [(-758.0, 0.0)]);
        // HDMI-A-1's left side is one stretch, its top none.
        assert_eq!(stretches(&LAYOUT, 2, Edge::Left), [(0.0, 1080.0)]);
        assert_eq!(stretches(&LAYOUT, 2, Edge::Top), []);
        // Stretches agree with `outer`.
        for (i, edge) in [(0, Edge::Bottom), (0, Edge::Right), (1, Edge::Left), (2, Edge::Top), (0, Edge::Top)] {
            for along in (-2000..7000).step_by(37).map(f64::from) {
                assert_eq!(stretch(&LAYOUT, i, edge, along).is_some(), outer(&LAYOUT, i, edge, along), "{i} {edge:?} {along}");
            }
        }
    }

    #[test]
    fn snap_by_edge_and_priority() {
        let body = |x: f64, y: f64| Rect { x, y, w: 200.0, h: 300.0 };
        // HDMI-A-1: seat near the bottom, body near a side, then near the top (which is inner here).
        assert_eq!(snap(&LAYOUT, 2, (500.0, 1070.0), body(400.0, 800.0), 24.0), Some(Edge::Bottom));
        assert_eq!(snap(&LAYOUT, 2, (500.0, 1000.0), body(400.0, 700.0), 24.0), None);
        assert_eq!(snap(&LAYOUT, 2, (100.0, 600.0), body(10.0, 300.0), 24.0), Some(Edge::Left));
        assert_eq!(snap(&LAYOUT, 2, (1800.0, 600.0), body(1710.0, 300.0), 24.0), Some(Edge::Right));
        assert_eq!(snap(&LAYOUT, 2, (500.0, 300.0), body(400.0, 5.0), 24.0), None);
        // Bottom-left corner: bottom wins.
        assert_eq!(snap(&LAYOUT, 2, (100.0, 1070.0), body(0.0, 780.0), 24.0), Some(Edge::Bottom));
        // DP-3's top is outer; its left side wins over it in the corner.
        assert_eq!(snap(&LAYOUT, 0, (500.0, -1000.0), body(400.0, -1430.0), 24.0), Some(Edge::Top));
        assert_eq!(snap(&LAYOUT, 0, (-1500.0, -1000.0), body(-1600.0, -1430.0), 24.0), Some(Edge::Left));
        // Above HDMI-A-1, DP-3's bottom is inner.
        assert_eq!(snap(&LAYOUT, 0, (500.0, -10.0), body(400.0, -300.0), 24.0), None);
    }

    #[test]
    fn landing_and_placing_on_edges() {
        assert!(lands(&LAYOUT, 2, (500.0, 1050.0), 40.0));
        assert!(!lands(&LAYOUT, 2, (500.0, 1030.0), 40.0));
        assert!(!lands(&LAYOUT, 0, (500.0, -10.0), 40.0));
        let contact = (150.0, 480.0);
        let o = on_edge(HDMI, Edge::Bottom, contact, (300.0, 555.0));
        assert_eq!((o.0, o.1 + contact.1), (300.0, 1080.0));
        let o = on_edge(HDMI, Edge::Right, contact, (300.0, 555.0));
        assert_eq!((o.0 + contact.0, o.1), (1920.0, 555.0));
    }
}
