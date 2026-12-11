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

/// Coarse outline of a shape: horizontal bands, each with the left and right extent of the points in it.
/// Coordinates are normalised to `0..1`, `y` downwards.
// ponytail: vertex extents per band; misses gaps narrower than a band (between legs). Rasterise triangles if it matters.
pub struct Silhouette {
    bands: Vec<Option<(f64, f64)>>,
}

impl Silhouette {
    pub fn new(points: impl Iterator<Item = (f64, f64)>, band_count: usize) -> Silhouette {
        let mut bands = vec![None; band_count];
        for (x, y) in points {
            let i = ((y * band_count as f64) as usize).min(band_count - 1);
            let band: &mut Option<(f64, f64)> = &mut bands[i];
            *band = Some(band.map_or((x, x), |(a, b)| (a.min(x), b.max(x))));
        }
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
    use super::{Rect, Silhouette, area_at};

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
}
