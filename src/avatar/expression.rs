use crate::avatar::model::Expression;

/// Per mesh, the active morph targets and their weights.
pub type MorphWeights = Vec<Vec<(usize, f32)>>;

pub const MAX_ACTIVE: usize = 16; // morphs blended per mesh; shader's limit

const BLINK_CLOSE: f32 = 0.06;
const BLINK_HOLD: f32 = 0.04;
const BLINK_OPEN: f32 = 0.10;
const BLINK: f32 = BLINK_CLOSE + BLINK_HOLD + BLINK_OPEN;
const BLINK_GAP: (f32, f32) = (2.0, 6.0); // s between blinks
const DOUBLE_BLINK_CHANCE: f32 = 0.2;
const DOUBLE_BLINK_GAP: f32 = 0.1; // s between a double blink
const REACTION_EASE: f32 = 0.25; // s to ease a reaction
const PUT_DOWN: f32 = 1.5; // s happy after put down

/**
Morph weights for expressions on at the given strengths. Binds that hit the same target add up, clamped
to 1; past `MAX_ACTIVE` targets in a mesh, the smallest are dropped.
*/
pub fn morph_weights<'a>(meshes: usize, on: impl IntoIterator<Item = (&'a Expression, f32)>) -> MorphWeights {
    let mut out: MorphWeights = vec![Vec::new(); meshes];
    for (e, s) in on {
        for b in e.binds.iter().filter(|_| s > 0.0) {
            let list = &mut out[b.mesh];
            match list.iter_mut().find(|(t, _)| *t == b.target) {
                Some((_, w)) => *w += s * b.weight,
                None => list.push((b.target, s * b.weight)),
            }
        }
    }
    for list in &mut out {
        list.iter_mut().for_each(|(_, w)| *w = w.min(1.0));
        list.retain(|&(_, w)| w > 0.0);
        list.sort_by(|a, b| b.1.total_cmp(&a.1));
        list.truncate(MAX_ACTIVE);
    }
    out
}

/// xorshift64* on a nonzero `state`, uniform in `0..1`.
pub fn random(state: &mut u64) -> f32 {
    *state ^= *state >> 12;
    *state ^= *state << 25;
    *state ^= *state >> 27;
    (state.wrapping_mul(0x2545_f491_4f6c_dd1d) >> 40) as f32 / (1u64 << 24) as f32
}

/// Turns pointer events and time into expression weights: blinking, and reactions to hover, drag and drop.
pub struct Face {
    expressions: Vec<Expression>,
    meshes: usize,
    blink: Option<usize>,
    joy: Option<usize>,
    surprised: Option<usize>,
    fun: Option<usize>,
    t: f32,
    blink_start: f32,
    next_blink: f32,
    second: bool, // next blink is a double
    hovered: bool,
    dragging: bool,
    released_at: f32,
    reactions: [f32; 3], // `joy`, `Surprised`, `fun` weights
    rng: u64,
}

impl Face {
    pub fn new(expressions: Vec<Expression>, meshes: usize, seed: u64) -> Face {
        let find = |name: &str| expressions.iter().position(|e| e.name == name);
        let mut face = Face {
            blink: find("blink"),
            joy: find("joy"),
            // `keqing.vrm`'s custom group, VRM 1.0's preset, else the open mouth.
            surprised: expressions.iter().position(|e| e.name.eq_ignore_ascii_case("surprised")).or(find("o")),
            fun: find("fun"),
            expressions,
            meshes,
            t: 0.0,
            blink_start: f32::NEG_INFINITY,
            next_blink: 0.0,
            second: false,
            hovered: false,
            dragging: false,
            released_at: f32::NEG_INFINITY,
            reactions: [0.0; 3],
            rng: seed | 1,
        };
        face.next_blink = face.gap();
        face
    }

    pub fn hover(&mut self, on: bool) {
        self.hovered = on;
    }

    pub fn press(&mut self) {
        self.dragging = true;
    }

    pub fn release(&mut self) {
        self.dragging = false;
        self.released_at = self.t;
    }

    fn random(&mut self) -> f32 {
        random(&mut self.rng)
    }

    fn gap(&mut self) -> f32 {
        BLINK_GAP.0 + self.random() * (BLINK_GAP.1 - BLINK_GAP.0)
    }

    fn targets(&self) -> [f32; 3] {
        let fun = !self.dragging && self.t - self.released_at < PUT_DOWN;
        let joy = self.hovered && !self.dragging && !fun;
        [joy, self.dragging, fun].map(|on| if on { 1.0 } else { 0.0 })
    }

    pub fn update(&mut self, dt: f32) {
        self.t += dt;
        if self.t >= self.next_blink {
            self.blink_start = self.next_blink;
            let double = !self.second && self.random() < DOUBLE_BLINK_CHANCE;
            self.second = double;
            self.next_blink = self.blink_start + BLINK + if double { DOUBLE_BLINK_GAP } else { self.gap() };
        }
        let targets = self.targets();
        for (w, target) in self.reactions.iter_mut().zip(targets) {
            *w += (target - *w).clamp(-dt / REACTION_EASE, dt / REACTION_EASE);
        }
    }

    /// Eyelid closure of the current blink, before reactions override it.
    fn blink_weight(&self) -> f32 {
        let s = self.t - self.blink_start;
        if s < 0.0 || s >= BLINK {
            0.0
        } else if s < BLINK_CLOSE {
            s / BLINK_CLOSE
        } else if s < BLINK_CLOSE + BLINK_HOLD {
            1.0
        } else {
            1.0 - (s - BLINK_CLOSE - BLINK_HOLD) / BLINK_OPEN
        }
    }

    /// Whether any weight is still changing.
    pub fn transitioning(&self) -> bool {
        self.t - self.blink_start < BLINK || self.reactions != self.targets()
    }

    pub fn morph_weights(&self) -> MorphWeights {
        let [joy, surprised, fun] = self.reactions;
        // VRM 1.0 `overrideBlink`: an expression that shapes the eyes suppresses blinking, so lids never close twice.
        let blink = self.blink_weight() * (1.0 - joy.max(surprised).max(fun));
        let on = [(self.blink, blink), (self.joy, joy), (self.surprised, surprised), (self.fun, fun)];
        morph_weights(self.meshes, on.into_iter().filter_map(|(e, w)| Some((&self.expressions[e?], w))))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::avatar::model::Bind;

    fn expr(name: &str, binds: &[(usize, f32)]) -> Expression {
        Expression {
            name: name.into(),
            binds: binds.iter().map(|&(target, weight)| Bind { mesh: 0, target, weight }).collect(),
        }
    }

    fn face() -> Face {
        Face::new(
            vec![
                expr("blink", &[(0, 1.0)]),
                expr("joy", &[(1, 1.0)]),
                expr("Surprised", &[(2, 1.0)]),
                expr("fun", &[(3, 1.0)]),
            ],
            1,
            42,
        )
    }

    fn weight(w: &MorphWeights, target: usize) -> f32 {
        w[0].iter().find(|(t, _)| *t == target).map_or(0.0, |&(_, w)| w)
    }

    #[test]
    fn blinks_close_fully_once_each() {
        let mut f = face();
        let (mut starts, mut closes, mut last) = (0, 0, 0.0);
        for _ in 0..240 * 120 {
            f.update(1.0 / 240.0);
            let b = f.blink_weight();
            assert!((0.0..=1.0).contains(&b), "{b}");
            starts += (last == 0.0 && b > 0.0) as u32;
            closes += (last < 1.0 && b == 1.0) as u32;
            last = b;
        }
        // About one blink per 4 s plus some doubles over two minutes.
        assert!((20..=50).contains(&starts), "{starts}");
        assert_eq!(starts, closes);
    }

    #[test]
    fn joy_suppresses_blink() {
        let mut f = face();
        f.hover(true);
        f.update(0.5);
        f.blink_start = f.t - BLINK_CLOSE - 0.01;
        let w = f.morph_weights();
        assert_eq!(weight(&w, 1), 1.0);
        assert_eq!(weight(&w, 0), 0.0);
        f.hover(false);
        f.update(0.5);
        f.blink_start = f.t - BLINK_CLOSE - 0.01;
        assert_eq!(weight(&f.morph_weights(), 0), 1.0);
    }

    #[test]
    fn drag_then_drop() {
        let mut f = face();
        f.hover(true);
        f.press();
        f.update(0.3);
        assert_eq!(weight(&f.morph_weights(), 2), 1.0);
        f.release();
        f.update(0.3);
        let w = f.morph_weights();
        assert_eq!((weight(&w, 2), weight(&w, 3), weight(&w, 1)), (0.0, 1.0, 0.0));
        f.update(1.5);
        assert_eq!(weight(&f.morph_weights(), 1), 1.0);
    }

    #[test]
    fn same_target_binds_clamp() {
        let e = expr("x", &[(5, 0.7), (5, 0.7)]);
        assert_eq!(morph_weights(1, [(&e, 1.0)]), vec![vec![(5, 1.0)]]);
    }

    #[test]
    fn keeps_largest_targets() {
        let binds: Vec<(usize, f32)> = (0..20).map(|i| (i, (i + 1) as f32 / 20.0)).collect();
        let w = morph_weights(1, [(&expr("x", &binds), 1.0)]);
        assert_eq!(w[0].len(), MAX_ACTIVE);
        assert!(w[0].iter().all(|&(t, _)| t >= 4), "{w:?}");
    }
}
