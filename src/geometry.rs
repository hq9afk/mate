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

#[cfg(test)]
mod tests {
    use super::Rect;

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
