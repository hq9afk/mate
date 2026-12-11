/// Axis-aligned rectangle in surface-local logical pixels.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Rect {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

impl Rect {
    /// Half-open on the far edges, matching how `wl_region` covers pixels.
    pub fn contains(&self, px: f64, py: f64) -> bool {
        px >= self.x && py >= self.y && px < self.x + self.w && py < self.y + self.h
    }

    /// Moves the rectangle so it lies inside a `width` x `height` area; pins to the top-left if it is bigger.
    pub fn clamp_within(self, width: f64, height: f64) -> Rect {
        Rect {
            x: self.x.min(width - self.w).max(0.0),
            y: self.y.min(height - self.h).max(0.0),
            ..self
        }
    }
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
    use super::{Rect, Silhouette};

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

    #[test]
    fn contains_edges() {
        assert!(R.contains(10.0, 20.0));
        assert!(R.contains(109.9, 69.9));
        assert!(!R.contains(110.0, 30.0));
        assert!(!R.contains(50.0, 70.0));
        assert!(!R.contains(9.9, 30.0));
    }

    #[test]
    fn clamp_inside_is_unchanged() {
        assert_eq!(R.clamp_within(1920.0, 1080.0), R);
    }

    #[test]
    fn clamp_partly_outside() {
        let r = Rect { x: 1900.0, y: -5.0, ..R }.clamp_within(1920.0, 1080.0);
        assert_eq!((r.x, r.y), (1820.0, 0.0));
    }

    #[test]
    fn clamp_bigger_than_area_pins_top_left() {
        let r = Rect { x: 50.0, y: 50.0, w: 300.0, h: 300.0 }.clamp_within(200.0, 200.0);
        assert_eq!((r.x, r.y), (0.0, 0.0));
    }
}
