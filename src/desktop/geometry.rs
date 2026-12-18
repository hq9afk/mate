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

/**
Whether `areas[i]`'s bottom edge at `x` is an outer edge of the desktop there: on the edge, with no other area
just below it.
*/
pub fn outer(areas: &[Rect], i: usize, x: f64) -> bool {
    let a = areas[i];
    let on = x >= a.x && x < a.x + a.w;
    on && !areas.iter().enumerate().any(|(j, b)| j != i && b.contains(x, a.y + a.h + 0.5))
}

/**
The outer stretches of `areas[i]`'s bottom edge, as `(start, end)` in `x`, in order: the edge less every part
another area lies just below.
*/
pub fn stretches(areas: &[Rect], i: usize) -> Vec<(f64, f64)> {
    let a = areas[i];
    let (lo, hi) = (a.x, a.x + a.w);
    let line = a.y + a.h + 0.5;
    let mut cuts: Vec<(f64, f64)> = areas
        .iter()
        .enumerate()
        .filter(|&(j, _)| j != i)
        .filter_map(|(_, b)| {
            let (s0, s1) = (b.x, b.x + b.w); // `b`'s span
            (line >= b.y && line < b.y + b.h && s1 > lo && s0 < hi).then_some((s0.max(lo), s1.min(hi)))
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

/// The outer stretch of `areas[i]`'s bottom edge that contains `x`, if it is outer there.
pub fn stretch(areas: &[Rect], i: usize, x: f64) -> Option<(f64, f64)> {
    stretches(areas, i).into_iter().find(|&(s, e)| x >= s && x < e)
}

/// Whether the held model attaches to `areas[i]`'s outer bottom edge: its `seat` is within `reach`, in global pixels.
pub fn snap(areas: &[Rect], i: usize, seat: (f64, f64), reach: f64) -> bool {
    let a = areas[i];
    seat.1 >= a.y + a.h - reach && outer(areas, i, seat.0)
}

/// Whether the model's `feet`, in global pixels, land on an outer bottom edge of `areas[i]` within `reach`.
pub fn lands(areas: &[Rect], i: usize, feet: (f64, f64), reach: f64) -> bool {
    let a = areas[i];
    (feet.1 - (a.y + a.h)).abs() <= reach && outer(areas, i, feet.0)
}

/// `origin`, moved up or down so the surface point `contact` (pixels from the origin) is on `area`'s bottom edge.
pub fn on_edge(area: Rect, contact: (f64, f64), origin: (f64, f64)) -> (f64, f64) {
    (origin.0, area.y + area.h - contact.1)
}

/**
Where a fresh start puts the model: its `soles` on the middle of the longest outer stretch of `areas[i]`'s bottom
edge, else of the whole edge. Returns the origin and whether it is on an outer stretch.
*/
pub fn fresh_spot(areas: &[Rect], i: usize, soles: (f64, f64)) -> ((f64, f64), bool) {
    let a = areas[i];
    let longest = stretches(areas, i).into_iter().max_by(|p, q| (p.1 - p.0).total_cmp(&(q.1 - q.0)));
    let (start, end) = longest.unwrap_or((a.x, a.x + a.w));
    (on_edge(a, soles, ((start + end) / 2.0 - soles.0, 0.0)), longest.is_some())
}

/// Where along one axis of an output `mate move` or `mate sit` puts the model.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Align {
    Start, // top or left
    Middle,
    End,     // bottom or right
    Px(f64), // the contact this far from the output's top or left, the outline kept on the output
}

/// A `mate move` or `mate sit` position on an output.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Place {
    At { x: Align, y: Align }, // standing
    Fresh,                     // standing, as at startup, by `fresh_spot`
    Seat(Align),               // sitting on the bottom edge
}

/**
Where `Place::At { x, y }` puts the waist, in global pixels: `outline` and `contact` are relative to the waist, the
contact on the hips' line. The outline touches the sides it is aligned to, except at the bottom, where the contact
is on the edge; centred across, the contact is on the middle. At `Align::Px`, the contact is there, unless that
takes the outline past the start or end it would align to.
*/
pub fn spot(area: Rect, x: Align, y: Align, outline: Rect, contact: (f64, f64)) -> (f64, f64) {
    let (left, right) = (area.x - outline.x, area.x + area.w - (outline.x + outline.w));
    let wx = match x {
        Align::Start => left,
        Align::Middle => area.x + area.w / 2.0 - contact.0, // by the hips' line, not a lopsided outline
        Align::End => right,
        Align::Px(px) => (area.x + px - contact.0).min(right).max(left), // `left` wins on a too narrow output
    };
    let (top, bottom) = (area.y - outline.y, area.y + area.h - contact.1);
    let wy = match y {
        Align::Start => top,
        Align::Middle => area.y + area.h / 2.0 - (outline.y + outline.h / 2.0),
        Align::End => bottom,
        Align::Px(px) => (area.y + px - contact.1).min(bottom).max(top),
    };
    (wx, wy)
}

/**
Coarse outline of a shape: horizontal bands, each with the left and right extent of the points in it.
Coordinates are normalised to `0..1`, `y` downwards.
*/
// Vertex extents per band, so gaps narrower than a band (between the legs) are missed.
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
            band.map(|(a, b)| Rect {
                x: target.x + a * target.w,
                y: target.y + i as f64 * band_h,
                w: (b - a) * target.w,
                h: band_h,
            })
        })
    }
}

#[cfg(test)]
mod tests {
    use super::{Align, Rect, Silhouette, area_at, fresh_spot, lands, on_edge, outer, snap, spot, stretch, stretches};

    #[test]
    fn spot_aligns_outline_and_contact() {
        // Outline 100x400 from 50 left of and 100 above the waist; soles 10 right of and 300 below it.
        let outline = Rect { x: -50.0, y: -100.0, w: 100.0, h: 400.0 };
        let contact = (10.0, 300.0);
        let at = |x, y| spot(HDMI, x, y, outline, contact);
        assert_eq!(at(Align::Start, Align::Start), (50.0, 100.0));
        assert_eq!(at(Align::End, Align::End), (1870.0, 780.0));
        // Centred across by the soles, down by the outline.
        assert_eq!(at(Align::Middle, Align::Middle), (950.0, 440.0));
        // The contact at a point, else clamped onto the output.
        assert_eq!(at(Align::Px(500.0), Align::Px(700.0)), (490.0, 400.0));
        assert_eq!(at(Align::Px(-100.0), Align::Px(5000.0)), (50.0, 780.0));
        assert_eq!(at(Align::Px(5000.0), Align::Px(-100.0)), (1870.0, 100.0));
    }

    #[test]
    fn fresh_spot_stands_mid_outer_stretch() {
        // A narrower area below the left of the first leaves (300, 1000) outer.
        let areas = [Rect { x: 0.0, y: 0.0, w: 1000.0, h: 500.0 }, Rect { x: 0.0, y: 500.0, w: 300.0, h: 500.0 }];
        assert_eq!(fresh_spot(&areas, 0, (50.0, 200.0)), ((600.0, 300.0), true));
        assert_eq!(fresh_spot(&areas, 1, (50.0, 200.0)), ((100.0, 800.0), true));
    }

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

    const LAYOUT: [Rect; 3] = [
        // DP-3, DP-1 right, HDMI-A-1 below
        Rect { x: -1600.0, y: -1440.0, w: 5120.0, h: 1440.0 },
        Rect { x: 3520.0, y: -1440.0, w: 2560.0, h: 682.0 },
        HDMI,
    ];

    #[test]
    fn outer_edges() {
        // DP-3's bottom is inner above HDMI-A-1 and outer elsewhere.
        assert!(!outer(&LAYOUT, 0, 100.0));
        assert!(outer(&LAYOUT, 0, -100.0));
        assert!(outer(&LAYOUT, 0, 2500.0));
        // Off the edge's own span.
        assert!(!outer(&LAYOUT, 2, 2500.0));
    }

    #[test]
    fn outer_stretches() {
        // DP-3's bottom splits around HDMI-A-1.
        assert_eq!(stretches(&LAYOUT, 0), [(-1600.0, 0.0), (1920.0, 3520.0)]);
        assert_eq!(stretch(&LAYOUT, 0, 2500.0), Some((1920.0, 3520.0)));
        assert_eq!(stretch(&LAYOUT, 0, 100.0), None);
        // Stretches agree with `outer`.
        for i in 0..LAYOUT.len() {
            for x in (-2000..7000).step_by(37).map(f64::from) {
                assert_eq!(stretch(&LAYOUT, i, x).is_some(), outer(&LAYOUT, i, x), "{i} {x}");
            }
        }
    }

    #[test]
    fn snap_only_to_bottom() {
        // HDMI-A-1: seat near the bottom, then near a side or the top, which never attach.
        assert!(snap(&LAYOUT, 2, (500.0, 1070.0), 24.0));
        assert!(!snap(&LAYOUT, 2, (500.0, 1000.0), 24.0));
        assert!(!snap(&LAYOUT, 2, (10.0, 600.0), 24.0));
        assert!(!snap(&LAYOUT, 2, (1910.0, 600.0), 24.0));
        assert!(!snap(&LAYOUT, 2, (500.0, 5.0), 24.0));
        // DP-3's top and left side are outer but never attach.
        assert!(!snap(&LAYOUT, 0, (500.0, -1000.0), 24.0));
        assert!(!snap(&LAYOUT, 0, (-1500.0, -1000.0), 24.0));
        // Above HDMI-A-1, DP-3's bottom is inner.
        assert!(!snap(&LAYOUT, 0, (500.0, -10.0), 24.0));
    }

    #[test]
    fn landing_and_placing_on_edges() {
        assert!(lands(&LAYOUT, 2, (500.0, 1050.0), 40.0));
        assert!(!lands(&LAYOUT, 2, (500.0, 1030.0), 40.0));
        assert!(!lands(&LAYOUT, 0, (500.0, -10.0), 40.0));
        let contact = (150.0, 480.0);
        let o = on_edge(HDMI, contact, (300.0, 555.0));
        assert_eq!((o.0, o.1 + contact.1), (300.0, 1080.0));
    }
}
