use std::collections::HashSet;

use glam::Vec3;

use crate::{
    avatar::model::Model,
    avatar::skeleton::{Pose, Skeleton, World, skin_vertices},
};

/// Capsules from a humanoid bone to its child bone.
const SEGMENTS: [(&str, &str); 10] = [
    ("spine", "chest"),
    ("chest", "neck"),
    ("leftUpperArm", "leftLowerArm"),
    ("leftLowerArm", "leftHand"),
    ("rightUpperArm", "rightLowerArm"),
    ("rightLowerArm", "rightHand"),
    ("leftUpperLeg", "leftLowerLeg"),
    ("leftLowerLeg", "leftFoot"),
    ("rightUpperLeg", "rightLowerLeg"),
    ("rightLowerLeg", "rightFoot"),
];
/// A collider's radius is this percentile of its vertices' distances from its centre line.
const PERCENTILE: f32 = 0.6;
/// Colliders shrunk below this are dropped.
const MIN_RADIUS: f32 = 0.01;

/// A sphere (`a == b`) or capsule on a bone. `a` and `b` are offsets from the bone's joint in its world rotation.
#[derive(Debug, Clone, Copy)]
pub struct Collider {
    pub node: usize,
    pub a: Vec3,
    pub b: Vec3,
    pub radius: f32,
}

impl Collider {
    /// View-space ends of the centre line in `world`.
    pub fn ends(&self, world: &World) -> (Vec3, Vec3) {
        let (p, r) = (world.position(self.node), world.rotations[self.node]);
        (p + r * self.a, p + r * self.b)
    }
}

/// The point of segment `a..b` closest to `p`.
pub fn closest(a: Vec3, b: Vec3, p: Vec3) -> Vec3 {
    let ab = b - a;
    let len = ab.length_squared();
    if len == 0.0 { a } else { a + ab * ((p - a).dot(ab) / len).clamp(0.0, 1.0) }
}

/// The closest points of segments `p1..q1` and `p2..q2`, one on each (Ericson, Real-Time Collision Detection 5.1.9).
pub fn closest_between(p1: Vec3, q1: Vec3, p2: Vec3, q2: Vec3) -> (Vec3, Vec3) {
    let (d1, d2, r) = (q1 - p1, q2 - p2, p1 - p2);
    let (a, e, f) = (d1.length_squared(), d2.length_squared(), d2.dot(r));
    const EPS: f32 = 1e-12;
    let (s, t) = if a <= EPS {
        (0.0, if e <= EPS { 0.0 } else { (f / e).clamp(0.0, 1.0) })
    } else if e <= EPS {
        ((-d1.dot(r) / a).clamp(0.0, 1.0), 0.0)
    } else {
        let (b, c) = (d1.dot(d2), d1.dot(r));
        let denom = a * e - b * b;
        let s = if denom > EPS { ((b * f - c * e) / denom).clamp(0.0, 1.0) } else { 0.0 };
        let t = (b * s + f) / e;
        if t < 0.0 {
            ((-c / a).clamp(0.0, 1.0), 0.0)
        } else if t > 1.0 {
            (((b - c) / a).clamp(0.0, 1.0), 1.0)
        } else {
            (s, t)
        }
    };
    (p1 + d1 * s, p2 + d2 * t)
}

/// The humanoid bone a spring chain starting at `root` hangs from; the chain ignores colliders on it.
pub fn anchor_bone(sk: &Skeleton, root: usize) -> Option<usize> {
    let mut n = sk.parent(root)?;
    while !sk.humanoid.values().any(|&b| b == n) {
        n = sk.parent(n)?;
    }
    Some(n)
}

/// Colliders built from her body, since VRM files often have none or exporter-specific ones: a sphere for the
/// head and capsules along the torso, arms and legs, sized from the vertices each bone moves in `base`, then
/// shrunk so no spring joint starts inside one in the T-pose.
pub fn build(model: &Model, sk: &Skeleton, base: &Pose) -> Vec<Collider> {
    let world = sk.world(base);
    let points = skin_vertices(model, &sk.joint_matrices(base), None);
    let springs: HashSet<usize> = model.springs.iter().flat_map(|c| &c.joints).map(|j| j.node).collect();
    let bones: HashSet<usize> = sk.humanoid.values().copied().collect();
    // The humanoid bone that moves each vertex most, through twist and other helper bones; none for spring bones.
    let owner = |mut n: usize| loop {
        if springs.contains(&n) {
            return None;
        }
        if bones.contains(&n) {
            return Some(n);
        }
        n = sk.parent(n)?;
    };
    let owners: Vec<Option<usize>> = model
        .meshes
        .iter()
        .flat_map(|m| &m.vertices)
        .map(|v| {
            let k = (0..4).max_by(|&a, &b| v.weights[a].total_cmp(&v.weights[b])).unwrap();
            owner(model.joints[v.joints[k] as usize].node)
        })
        .collect();
    let owned = |bone: usize| points.iter().zip(&owners).filter(move |(_, o)| **o == Some(bone)).map(|(p, _)| *p);
    let percentile = |mut d: Vec<f32>| {
        d.sort_by(f32::total_cmp);
        d.get(((d.len().max(1) - 1) as f32 * PERCENTILE) as usize).copied()
    };

    let mut colliders = Vec::new();
    if let Some(head) = sk.bone("head") {
        let pts: Vec<Vec3> = owned(head).collect();
        if !pts.is_empty() {
            let centre = pts.iter().sum::<Vec3>() / pts.len() as f32;
            if let Some(radius) = percentile(pts.iter().map(|p| p.distance(centre)).collect()) {
                let a = world.rotations[head].inverse() * (centre - world.position(head));
                colliders.push(Collider { node: head, a, b: a, radius });
            }
        }
    }
    for (from, to) in SEGMENTS {
        let (Some(f), Some(t)) = (sk.bone(from), sk.bone(to)) else { continue };
        let (a, b) = (world.position(f), world.position(t));
        if let Some(radius) = percentile(owned(f).map(|p| p.distance(closest(a, b, p))).collect()) {
            colliders.push(Collider { node: f, a: Vec3::ZERO, b: world.rotations[f].inverse() * (b - a), radius });
        }
    }

    let rest = sk.world(&Pose::default());
    for chain in &model.springs {
        let ignore = anchor_bone(sk, chain.joints[0].node);
        for j in &chain.joints {
            let p = rest.position(j.node);
            for c in colliders.iter_mut().filter(|c| Some(c.node) != ignore) {
                let (a, b) = c.ends(&rest);
                c.radius = c.radius.min(p.distance(closest(a, b, p)) - j.radius);
            }
        }
    }
    colliders.retain(|c| c.radius >= MIN_RADIUS);
    colliders
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{motion::animation::base_pose, avatar::model::keqing};

    #[test]
    fn segments_closest() {
        let close = |a: (Vec3, Vec3), b: (Vec3, Vec3)| a.0.distance(b.0) < 1e-6 && a.1.distance(b.1) < 1e-6;
        // Crossing, parallel, past an end, and a point.
        let (x, y, z) = (Vec3::X, Vec3::Y, Vec3::Z);
        assert!(close(closest_between(-x, x, z - y, z + y), (Vec3::ZERO, z)));
        assert!(close(closest_between(Vec3::ZERO, x, y, y + x), (Vec3::ZERO, y)));
        assert!(close(closest_between(Vec3::ZERO, x, 2.0 * x + y, 3.0 * x + y), (x, 2.0 * x + y)));
        assert!(close(closest_between(-x, x, y, y), (Vec3::ZERO, y)));
    }

    #[test]
    fn keqing_colliders() {
        let m = keqing();
        let sk = Skeleton::new(&m);
        let colliders = build(&m, &sk, &base_pose(&sk));
        assert!(colliders.len() >= 9, "{colliders:?}");
        assert!(colliders.iter().all(|c| c.radius > 0.0));
        let rest = sk.world(&Pose::default());
        for chain in &m.springs {
            let ignore = anchor_bone(&sk, chain.joints[0].node);
            for j in &chain.joints {
                let p = rest.position(j.node);
                for c in colliders.iter().filter(|c| Some(c.node) != ignore) {
                    let (a, b) = c.ends(&rest);
                    assert!(p.distance(closest(a, b, p)) >= c.radius + j.radius - 1e-5, "joint {} inside {c:?}", j.node);
                }
            }
        }
    }
}
