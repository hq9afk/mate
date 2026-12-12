use std::{
    ffi::c_void,
    ptr::NonNull,
    time::{Duration, Instant},
};

use glam::Vec3;
use smithay_client_toolkit::{
    compositor::{CompositorState, FrameCallbackData},
    output::OutputState,
    registry::{ProvidesRegistryState, RegistryState},
    registry_handlers,
    seat::SeatState,
    shell::{
        WaylandSurface,
        wlr_layer::{LayerShell, LayerSurface},
    },
};
use wayland_client::{
    QueueHandle,
    protocol::{wl_output::WlOutput, wl_pointer::WlPointer},
};

use crate::{
    animation::Animator,
    expression::Face,
    geometry::{Rect, Silhouette},
    hyprland,
    physics::Physics,
    render::{Renderer, Target},
    skeleton::Skeleton,
};

/// How far in front of her head, in metres, the cursor is imagined. Smaller makes her turn more readily.
const LOOK_DISTANCE: f32 = 0.6;
/// Minimum time between idle frames: 30 frames per second.
const IDLE_FRAME: Duration = Duration::from_millis(33);

/// A character-sized layer surface on one output.
pub struct PetSurface {
    // `target` holds a `wgpu` surface built on `surface`'s `wl_surface`, so it must drop first.
    pub target: Target,
    pub surface: LayerSurface,
    pub output: WlOutput,
    /// The output's logical rectangle in global coordinates.
    pub area: Rect,
    /// Global logical position of the surface's top-left corner.
    pub origin: (f64, f64),
    pub scale: i32,
    pub configured: bool,
    pub frame_pending: bool,
    /// Whether a buffer was ever presented. Until then the compositor sends no frame callbacks, so the first
    /// frame must always be drawn.
    pub drawn: bool,
}

pub struct App {
    pub registry_state: RegistryState,
    pub seat_state: SeatState,
    pub output_state: OutputState,
    pub compositor: CompositorState,
    pub layer_shell: LayerShell,
    pub display: NonNull<c_void>,
    pub pointer: Option<WlPointer>,

    /// `None` only until the outputs are known at startup.
    pub pet: Option<PetSurface>,
    /// The surface that holds the pointer grab after a drag crossed to another output; dropped on release.
    pub grab: Option<PetSurface>,
    pub renderer: Renderer,

    /// Character size in logical pixels.
    pub size: (f64, f64),
    pub silhouette: Silhouette,
    /// View-space box the renderer maps onto the surface.
    pub frame_min: Vec3,
    pub frame_max: Vec3,
    pub skeleton: Skeleton,
    pub animator: Animator,
    pub physics: Physics,
    pub face: Face,

    /// Pointer offset from the surface origin while dragging.
    pub drag: Option<(f64, f64)>,
    /// Last pointer position over the surface, the look target when Hyprland can't say where the cursor is.
    pub pointer_local: Option<(f64, f64)>,

    pub start: Instant,
    pub last_draw: Instant,
    pub last_update: Instant,
    pub exit: bool,
}

impl App {
    /// Surface-local logical pixels to the view-space point she looks at.
    fn look_point(&self, (lx, ly): (f64, f64)) -> Vec3 {
        let (min, max) = (self.frame_min, self.frame_max);
        let x = min.x + (lx / self.size.0) as f32 * (max.x - min.x);
        let y = max.y - (ly / self.size.1) as f32 * (max.y - min.y);
        Vec3::new(x, y, self.animator.head_position().z + LOOK_DISTANCE)
    }

    /// Tells the physics her surface moved by `(dx, dy)` logical pixels.
    pub fn surface_moved(&mut self, (dx, dy): (f64, f64)) {
        let metres = (self.frame_max.y - self.frame_min.y) / self.size.1 as f32;
        self.physics.shift(Vec3::new(dx as f32, -dy as f32, 0.0) * metres);
    }

    /// Called from the current surface's frame callback and after its first configure.
    pub fn tick(&mut self, qh: &QueueHandle<Self>) {
        let Some(pet) = &self.pet else { return };
        if !pet.configured || pet.frame_pending {
            return;
        }
        let origin = pet.origin;
        let local = hyprland::cursor_pos().map(|(x, y)| (x as f64 - origin.0, y as f64 - origin.1)).or(self.pointer_local);
        let target = local.map(|l| self.look_point(l));
        self.animator.look_at(target);

        let now = Instant::now();
        let full_rate =
            self.drag.is_some() || !self.animator.settled() || self.physics.moving() || self.face.transitioning();
        let pet = self.pet.as_mut().unwrap();
        let surface = pet.surface.wl_surface();
        surface.frame(qh, FrameCallbackData(surface.clone()));
        pet.frame_pending = true;
        if pet.drawn && !full_rate && now - self.last_draw < IDLE_FRAME {
            // Nothing worth a frame yet; just ask to be woken at the next one.
            pet.surface.commit();
            return;
        }

        let dt = (now - self.last_update).as_secs_f32().min(0.1);
        self.animator.update(dt);
        self.face.update(dt);
        self.last_update = now;
        self.last_draw = now;
        let mut pose = self.animator.pose(&self.skeleton, (now - self.start).as_secs_f32());
        self.physics.step(dt, &self.skeleton.world(&pose));
        self.physics.apply(&mut pose);
        self.renderer.update_joints(&self.skeleton.joint_matrices(&pose));
        self.renderer.update_morphs(&self.face.morph_weights());
        // The frame request is committed together with the buffer by `present`.
        self.renderer.draw(&pet.target);
        pet.drawn = true;
    }
}

impl ProvidesRegistryState for App {
    fn registry(&mut self) -> &mut RegistryState {
        &mut self.registry_state
    }
    registry_handlers![OutputState, SeatState];
}

smithay_client_toolkit::delegate_registry!(App);
smithay_client_toolkit::delegate_dispatch2!(App);
