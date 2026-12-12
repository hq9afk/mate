use std::collections::HashMap;

use glam::{Affine3A, Mat4, Quat, Vec3};

use crate::avatar::model::{Joint, Mesh, Model, Node};

/// Bone rotations for one frame.
///
/// Rotations are given in view space (the model turned to face `+Z`, `X` to the viewer's right, `Y` up) and
/// are relative: each one turns its bone, and everything below it, about the bone's joint.
#[derive(Debug, Clone, Default)]
pub struct Pose {
    rotations: HashMap<usize, Quat>,
    /// Absolute view-space rotations that override whatever the node's parents do.
    world: HashMap<usize, Quat>,
    /// Moves the whole body in view space, before anything else.
    pub root: Affine3A,
}

impl Pose {
    /// Turns `node` by `q` on top of any rotation it already has.
    pub fn rotate(&mut self, node: usize, q: Quat) {
        let r = self.rotations.entry(node).or_insert(Quat::IDENTITY);
        *r = q * *r;
    }

    pub fn rotation(&self, node: usize) -> Quat {
        self.rotations.get(&node).copied().unwrap_or(Quat::IDENTITY)
    }

    /// Gives `node` the view-space world rotation `q`, whatever its parents do.
    pub fn set_world(&mut self, node: usize, q: Quat) {
        self.world.insert(node, q);
    }

    /// Turns the whole body by `q` about the view-space point `pivot`, on top of any root motion.
    pub fn turn_about(&mut self, pivot: Vec3, q: Quat) {
        self.root = Affine3A::from_translation(pivot) * Affine3A::from_quat(q) * Affine3A::from_translation(-pivot) * self.root;
    }

    /// `a` at `t = 0` to `b` at `t = 1`. A node one pose leaves alone is at identity there; a world override only
    /// one pose sets is kept as it is.
    pub fn blend(a: &Pose, b: &Pose, t: f32) -> Pose {
        let mut rotations = HashMap::new();
        for &n in a.rotations.keys().chain(b.rotations.keys()) {
            rotations.insert(n, a.rotation(n).slerp(b.rotation(n), t));
        }
        let mut world = a.world.clone();
        for (&n, &q) in &b.world {
            world.insert(n, a.world.get(&n).map_or(q, |&p| p.slerp(q, t)));
        }
        let (_, ra, ta) = a.root.to_scale_rotation_translation();
        let (_, rb, tb) = b.root.to_scale_rotation_translation();
        Pose { rotations, world, root: Affine3A::from_rotation_translation(ra.slerp(rb, t), ta.lerp(tb, t)) }
    }
}

/// Every node's world matrix and world rotation, in view space.
pub struct World {
    pub matrices: Vec<Mat4>,
    pub rotations: Vec<Quat>,
}

impl World {
    pub fn position(&self, node: usize) -> Vec3 {
        self.matrices[node].w_axis.truncate()
    }
}

pub struct Skeleton {
    nodes: Vec<Node>,
    /// Node indices with every parent before its children.
    order: Vec<usize>,
    /// Rest-pose rotation of each node in model space.
    rest_world_rotation: Vec<Quat>,
    joints: Vec<Joint>,
    /// Model space to view space: a half turn for VRM 0.x.
    facing: Quat,
    pub humanoid: HashMap<String, usize>,
}

impl Skeleton {
    pub fn new(model: &Model) -> Skeleton {
        let mut order = Vec::with_capacity(model.nodes.len());
        let mut stack: Vec<usize> = (0..model.nodes.len()).filter(|&i| model.nodes[i].parent.is_none()).collect();
        while let Some(n) = stack.pop() {
            order.push(n);
            stack.extend((0..model.nodes.len()).filter(|&c| model.nodes[c].parent == Some(n)));
        }
        let mut rest_world_rotation = vec![Quat::IDENTITY; model.nodes.len()];
        for &n in &order {
            let parent = model.nodes[n].parent.map_or(Quat::IDENTITY, |p| rest_world_rotation[p]);
            rest_world_rotation[n] = parent * model.nodes[n].rotation;
        }
        Skeleton {
            nodes: model.nodes.clone(),
            order,
            rest_world_rotation,
            joints: model.joints.clone(),
            facing: if model.vrm0 { Quat::from_rotation_y(std::f32::consts::PI) } else { Quat::IDENTITY },
            humanoid: model.humanoid.clone(),
        }
    }

    pub fn bone(&self, name: &str) -> Option<usize> {
        self.humanoid.get(name).copied()
    }

    pub fn parent(&self, node: usize) -> Option<usize> {
        self.nodes[node].parent
    }

    /// World matrices and rotations of every node, in view space.
    pub fn world(&self, pose: &Pose) -> World {
        let mut matrices = vec![Mat4::IDENTITY; self.nodes.len()];
        // Rotation part of `matrices`, in model space, tracked separately so world overrides can undo parents.
        let mut world_rotation = vec![Quat::IDENTITY; self.nodes.len()];
        let root = Mat4::from(pose.root) * Mat4::from_quat(self.facing);
        // View space to model space for world overrides: undo the root turn and the facing.
        let to_model = (Quat::from_mat3a(&pose.root.matrix3) * self.facing).inverse();
        for &n in &self.order {
            let node = &self.nodes[n];
            let (parent, parent_rotation) = match node.parent {
                Some(p) => (matrices[p], world_rotation[p]),
                None => (root, Quat::IDENTITY),
            };
            let rotation = match pose.world.get(&n) {
                Some(&q) => parent_rotation.inverse() * to_model * q,
                None => {
                    // View-space turn, moved into model space, then into the bone's own rest frame.
                    let rest = self.rest_world_rotation[n];
                    let q = self.facing.inverse() * pose.rotation(n) * self.facing;
                    node.rotation * rest.inverse() * q * rest
                }
            };
            world_rotation[n] = parent_rotation * rotation;
            matrices[n] = parent * Mat4::from_scale_rotation_translation(node.scale, rotation, node.translation);
        }
        let to_view = to_model.inverse();
        let rotations = world_rotation.into_iter().map(|r| to_view * r).collect();
        World { matrices, rotations }
    }

    /// `world × inverse bind` for every joint of the model's global joint list.
    pub fn joint_matrices(&self, pose: &Pose) -> Vec<Mat4> {
        let world = self.world(pose);
        self.joints.iter().map(|j| world.matrices[j.node] * j.inverse_bind).collect()
    }

    /// View-space position of `node` in `pose`.
    pub fn position(&self, pose: &Pose, node: usize) -> Vec3 {
        self.world(pose).position(node)
    }
}

/// Vertex `i` of `mesh` with morph targets `(target, weight)` applied, skinned with `joints`, in view space.
pub fn skin_vertex(mesh: &Mesh, i: usize, joints: &[Mat4], morphs: &[(usize, f32)]) -> Vec3 {
    let v = &mesh.vertices[i];
    let p = Vec3::from(v.position) + morphs.iter().map(|&(t, w)| w * mesh.targets[t][i]).sum::<Vec3>();
    (0..4).map(|k| v.weights[k] * joints[v.joints[k] as usize].transform_point3(p)).sum()
}

/// Every vertex of `model` skinned with `joints`, in view space, with per-mesh morph weights if given.
pub fn skin_vertices(model: &Model, joints: &[Mat4], morphs: Option<&[Vec<(usize, f32)>]>) -> Vec<Vec3> {
    let mut out = Vec::with_capacity(model.meshes.iter().map(|m| m.vertices.len()).sum());
    for (m, mesh) in model.meshes.iter().enumerate() {
        let w = morphs.and_then(|w| w.get(m)).map_or(&[][..], |w| w);
        out.extend((0..mesh.vertices.len()).map(|i| skin_vertex(mesh, i, joints, w)));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{motion::animation::base_pose, avatar::model::keqing};

    fn bounds(points: &[Vec3]) -> (Vec3, Vec3) {
        points.iter().fold((Vec3::MAX, Vec3::MIN), |(lo, hi), &p| (lo.min(p), hi.max(p)))
    }

    #[test]
    fn rest_pose_cancels_inverse_bind() {
        let m = keqing();
        let sk = Skeleton::new(&m);
        let turn = Mat4::from_rotation_y(std::f32::consts::PI);
        for j in sk.joint_matrices(&Pose::default()) {
            assert!(j.abs_diff_eq(turn, 1e-4), "{j:?}");
        }
    }

    #[test]
    fn base_pose_lowers_arms() {
        let m = keqing();
        let sk = Skeleton::new(&m);
        let pose = base_pose(&sk);
        for side in ["left", "right"] {
            let hand = sk.position(&pose, sk.bone(&format!("{side}Hand")).unwrap());
            let shoulder = sk.position(&pose, sk.bone(&format!("{side}UpperArm")).unwrap());
            assert!(hand.y < shoulder.y - 0.3, "{side} hand {hand} shoulder {shoulder}");
        }
        let (lo, hi) = bounds(&skin_vertices(&m, &sk.joint_matrices(&pose), None));
        assert!(hi.x - lo.x < 1.0, "width {}", hi.x - lo.x);
    }

    #[test]
    fn set_world_overrides_parents() {
        let m = keqing();
        let sk = Skeleton::new(&m);
        let head = sk.bone("head").unwrap();
        let under_head = |r: usize| {
            let mut n = Some(r);
            while let Some(i) = n {
                if i == head {
                    return true;
                }
                n = m.nodes[i].parent;
            }
            false
        };
        let hair = m.springs.iter().map(|c| c.joints[0].node).find(|&r| under_head(r)).expect("a spring root under the head");
        let mut pose = Pose::default();
        pose.rotate(head, Quat::from_rotation_y(45f32.to_radians()));
        let rest = sk.world(&Pose::default()).rotations[hair];
        let tilt = Quat::from_rotation_x(0.3) * rest;
        pose.set_world(hair, tilt);
        let world = sk.world(&pose);
        assert!(world.rotations[hair].angle_between(tilt) < 1e-3);
        let from_matrix = world.matrices[hair].to_scale_rotation_translation().1;
        assert!(from_matrix.angle_between(tilt) < 1e-3, "{}", from_matrix.angle_between(tilt));
    }

    #[test]
    fn blend_ends_match_poses() {
        let m = keqing();
        let sk = Skeleton::new(&m);
        let mut a = base_pose(&sk);
        a.set_world(m.springs[0].joints[0].node, Quat::from_rotation_z(0.2));
        let mut b = Pose::default();
        b.rotate(sk.bone("head").unwrap(), Quat::from_rotation_y(0.5));
        b.set_world(m.springs[0].joints[0].node, Quat::from_rotation_x(0.3));
        b.turn_about(Vec3::new(0.0, 1.0, 0.0), Quat::from_rotation_z(0.4));
        for (t, pose) in [(0.0, &a), (1.0, &b)] {
            let (got, want) = (sk.joint_matrices(&Pose::blend(&a, &b, t)), sk.joint_matrices(pose));
            for (g, w) in got.iter().zip(&want) {
                assert!(g.abs_diff_eq(*w, 1e-5), "t {t}");
            }
        }
    }

    #[test]
    fn turn_about_keeps_pivot_and_world_overrides() {
        let m = keqing();
        let sk = Skeleton::new(&m);
        let spine = sk.bone("spine").unwrap();
        let hair = m.springs[0].joints[0].node;
        let mut pose = Pose::default();
        pose.set_world(hair, Quat::from_rotation_x(0.3));
        let pivot = sk.position(&pose, spine);
        pose.turn_about(pivot, Quat::from_rotation_z(0.4));
        let world = sk.world(&pose);
        assert!(world.position(spine).distance(pivot) < 1e-5);
        assert!(world.rotations[hair].angle_between(Quat::from_rotation_x(0.3)) < 1e-3);
    }

    #[test]
    fn morphs_move_vertices() {
        let m = keqing();
        let sk = Skeleton::new(&m);
        let joints = sk.joint_matrices(&Pose::default());
        let face = m.meshes.iter().position(|x| x.targets.len() == 60).unwrap();
        let mut morphs = vec![Vec::new(); m.meshes.len()];
        morphs[face] = vec![(21, 1.0)];
        let (a, b) = (skin_vertices(&m, &joints, None), skin_vertices(&m, &joints, Some(&morphs)));
        let moved = a.iter().zip(&b).filter(|(a, b)| a.distance(**b) > 1e-5).count();
        assert!(moved > 0 && moved <= 1495, "{moved}");
    }
}
