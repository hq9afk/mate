use std::collections::HashMap;

use glam::{Mat4, Quat, Vec3};

use crate::model::{Joint, Model, Node};

/// Bone rotations for one frame.
///
/// Rotations are given in view space (the model turned to face `+Z`, `X` to the viewer's right, `Y` up) and
/// are relative: each one turns its bone, and everything below it, about the bone's joint.
#[derive(Debug, Clone, Default)]
pub struct Pose {
    rotations: HashMap<usize, Quat>,
    /// Nodes that keep their rest orientation whatever their parents do.
    pub hanging: Vec<usize>,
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
    pub spring_roots: Vec<usize>,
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
            spring_roots: model.spring_roots.clone(),
        }
    }

    pub fn bone(&self, name: &str) -> Option<usize> {
        self.humanoid.get(name).copied()
    }

    /// World matrices of every node, in view space.
    pub fn world_matrices(&self, pose: &Pose) -> Vec<Mat4> {
        let mut world = vec![Mat4::IDENTITY; self.nodes.len()];
        // Rotation part of `world`, in model space, tracked separately so hanging nodes can undo their parents.
        let mut world_rotation = vec![Quat::IDENTITY; self.nodes.len()];
        let root = Mat4::from_quat(self.facing);
        for &n in &self.order {
            let node = &self.nodes[n];
            let (parent, parent_rotation) = match node.parent {
                Some(p) => (world[p], world_rotation[p]),
                None => (root, Quat::IDENTITY),
            };
            let rest = self.rest_world_rotation[n];
            let rotation = if pose.hanging.contains(&n) {
                parent_rotation.inverse() * rest
            } else {
                // View-space turn, moved into model space, then into the bone's own rest frame.
                let q = self.facing.inverse() * pose.rotation(n) * self.facing;
                node.rotation * rest.inverse() * q * rest
            };
            world_rotation[n] = parent_rotation * rotation;
            world[n] = parent * Mat4::from_scale_rotation_translation(node.scale, rotation, node.translation);
        }
        world
    }

    /// `world × inverse bind` for every joint of the model's global joint list.
    pub fn joint_matrices(&self, pose: &Pose) -> Vec<Mat4> {
        let world = self.world_matrices(pose);
        self.joints.iter().map(|j| world[j.node] * j.inverse_bind).collect()
    }

    /// View-space position of `node` in `pose`.
    pub fn position(&self, pose: &Pose, node: usize) -> Vec3 {
        self.world_matrices(pose)[node].w_axis.truncate()
    }
}

/// Every vertex of `model` skinned with `joints`, in view space.
pub fn skin_vertices(model: &Model, joints: &[Mat4]) -> Vec<Vec3> {
    model
        .primitives
        .iter()
        .flat_map(|p| &p.vertices)
        .map(|v| {
            let p = Vec3::from(v.position);
            (0..4).map(|i| v.weights[i] * joints[v.joints[i] as usize].transform_point3(p)).sum()
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{animation::base_pose, model::keqing};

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
        let (lo, hi) = bounds(&skin_vertices(&m, &sk.joint_matrices(&pose)));
        assert!(hi.x - lo.x < 1.0, "width {}", hi.x - lo.x);
    }

    #[test]
    fn hanging_node_keeps_rest_orientation() {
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
        let hair = sk.spring_roots.iter().copied().find(|&r| under_head(r)).expect("a spring root under the head");
        let mut pose = Pose::default();
        pose.rotate(head, Quat::from_rotation_y(45f32.to_radians()));
        let rest = sk.world_matrices(&Pose::default())[hair].to_scale_rotation_translation().1;
        pose.hanging.push(hair);
        let hung = sk.world_matrices(&pose)[hair].to_scale_rotation_translation().1;
        assert!(rest.angle_between(hung) < 1e-3, "{}", rest.angle_between(hung));
    }
}
