//! VR through `OpenXR` (docs/spira-vr.md): what the game thread, the mods'
//! API and the graphics layer share.
//!
//! A mod asks for VR ([`request`]) before the device exists; the wgpu back
//! end then makes its Vulkan device through the `OpenXR` runtime and runs the
//! session (`crate::gfx::wgpu::xr`). Each frame:
//!
//! - the mod turns the game's camera by [`head`] and widens its field of
//!   view, and tells the host both views ([`set_view`]);
//! - the graphics layer splits the frame into the world and the UI (the
//!   split, [`split_on`]): it copies the world aside where the UI starts and
//!   lets the UI draw onto a transparent target, so the back buffer holds the
//!   UI alone;
//! - at `Present` the back end hands both to the runtime ([`Frame`]): the
//!   world as a quad far away in the direction it was drawn, the UI as a quad
//!   in front of the player. The runtime keeps both in place as the head
//!   moves, at the headset's rate.
//!
//! `FFX_XR=split` runs the split and the desktop picture without `OpenXR` (a
//! check of the split on any machine).

use std::sync::Mutex;

/// What a mod asks for ([`request`]).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Request {
    /// The UI quad's distance in metres.
    pub ui_distance: f32,
}

impl Default for Request {
    fn default() -> Self {
        Self { ui_distance: 2.0 }
    }
}

/// A view's extent: the tangents of its half-angles, left, right, up and
/// down (left and down negative), as `OpenXR`'s `XrFovf` gives them after
/// `tan`.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Tangents {
    /// Left edge (negative).
    pub left: f32,
    /// Right edge.
    pub right: f32,
    /// Top edge.
    pub up: f32,
    /// Bottom edge (negative).
    pub down: f32,
}

impl Tangents {
    /// Symmetric tangents for a vertical field of view `fovy` (radians) and
    /// an aspect ratio (width / height).
    #[must_use]
    pub fn from_fovy(fovy: f32, aspect: f32) -> Self {
        let v = (fovy * 0.5).tan();
        let h = v * aspect;
        Self {
            left: -h,
            right: h,
            up: v,
            down: -v,
        }
    }

    /// Whether every edge is finite and the extent isn't empty.
    #[must_use]
    pub fn is_valid(&self) -> bool {
        [self.left, self.right, self.up, self.down]
            .iter()
            .all(|t| t.is_finite())
            && self.right > self.left
            && self.up > self.down
    }
}

/// A rotation as a unit quaternion (x, y, z, w), `OpenXR`'s axes: x right,
/// y up, the view along -z.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Quat(pub [f32; 4]);

impl Default for Quat {
    fn default() -> Self {
        Self::IDENTITY
    }
}

impl std::ops::Mul for Quat {
    type Output = Self;

    /// `rhs` applied in `self`'s frame (the Hamilton product).
    fn mul(self, rhs: Self) -> Self {
        self.product(rhs)
    }
}

impl Quat {
    /// No rotation.
    pub const IDENTITY: Self = Self([0.0, 0.0, 0.0, 1.0]);

    /// The Hamilton product: `other` applied in `self`'s frame.
    #[must_use]
    fn product(self, other: Self) -> Self {
        let [ax, ay, az, aw] = self.0;
        let [bx, by, bz, bw] = other.0;
        Self([
            aw * bx + ax * bw + ay * bz - az * by,
            aw * by - ax * bz + ay * bw + az * bx,
            aw * bz + ax * by - ay * bx + az * bw,
            aw * bw - ax * bx - ay * by - az * bz,
        ])
    }

    /// The inverse of a unit quaternion.
    #[must_use]
    pub fn conjugate(self) -> Self {
        let [x, y, z, w] = self.0;
        Self([-x, -y, -z, w])
    }

    /// `v` rotated.
    #[must_use]
    pub fn rotate(self, v: [f32; 3]) -> [f32; 3] {
        let q = self
            .product(Quat([v[0], v[1], v[2], 0.0]))
            .product(self.conjugate());
        [q.0[0], q.0[1], q.0[2]]
    }

    /// The rotation about the vertical axis (y) only: the heading of the
    /// view direction, without its pitch and roll. Identity when the view
    /// points straight up or down.
    #[must_use]
    pub fn yaw_only(self) -> Self {
        let view = self.rotate([0.0, 0.0, -1.0]);
        let (vx, vz) = (view[0], view[2]);
        if (vx * vx + vz * vz).sqrt() < 1e-4 {
            return Self::IDENTITY;
        }
        // heading: the angle from -z towards -x (counter-clockwise from above)
        let yaw = (-vx).atan2(-vz);
        let (sin, cos) = (yaw * 0.5).sin_cos();
        Self([0.0, sin, 0.0, cos])
    }

    /// Normalised; identity for a zero or non-finite quaternion.
    #[must_use]
    pub fn normalized(self) -> Self {
        let n = self.0.iter().map(|v| v * v).sum::<f32>().sqrt();
        if !n.is_finite() || n < 1e-6 {
            return Self::IDENTITY;
        }
        Self(self.0.map(|v| v / n))
    }
}

/// The views of the frame being drawn ([`set_view`]).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct FrameView {
    /// The game's own extent: where its UI and its markers are placed.
    pub game: Tangents,
    /// The extent the world is drawn with (the game's, widened).
    pub render: Tangents,
    /// The head's rotation the world was drawn with, relative to the
    /// player's forward ([`head`] when the mod asked).
    pub head: Quat,
    /// Draw the whole frame on the UI quad, opaque (a pre-rendered room,
    /// a movie, the mod's head look off).
    pub flat: bool,
}

/// The frame handed to the back end at `Present` (`Backend::xr_present`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Frame {
    /// The layer's copy of the world (a texture id of the layer's own),
    /// `None` when the split saw no world this frame (the whole frame is
    /// on the back buffer then and goes onto the UI quad, opaque).
    pub world: Option<u32>,
    /// The back buffer (the UI over transparency when `world` is set).
    pub ui: u32,
    /// The views (`set_view`).
    pub view: FrameView,
}

/// The session's state, as the mods see it ([`status`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[repr(i32)]
pub enum Status {
    /// Nobody asked.
    #[default]
    Off = 0,
    /// Asked; the device isn't made yet.
    Requested = 1,
    /// The session runs and the headset shows the game.
    Running = 2,
    /// The session runs but the headset shows something else (the
    /// runtime's menu, the headset is off).
    Idle = 3,
    /// No runtime, no headset, or the back end can't (D3D11): the game
    /// stays on the desktop.
    Unavailable = 4,
    /// The runtime ended the session (the player quit VR).
    Ended = 5,
}

#[derive(Debug, Default)]
struct Shared {
    request: Option<Request>,
    status: Status,
    /// Why it's unavailable or ended.
    reason: String,
    /// The head's rotation in the reference space, predicted for the next
    /// frame's display.
    head: Quat,
    /// The player's forward (yaw only) in the reference space.
    forward: Quat,
    /// Where the head was at the last recentre (the UI quad is placed from
    /// there).
    origin: [f32; 3],
    /// A recentre is due at the next head pose.
    recenter: bool,
    /// A forward was taken (the first head pose takes one).
    centred: bool,
    /// The headset's refresh rate (Hz), 0 unknown.
    refresh: f32,
    /// This frame's views.
    view: FrameView,
    /// The headset's per-eye extents (union of both eyes).
    eyes: Tangents,
    /// The controllers as the game's pad ([`pad`]).
    pad: Pad,
    /// The game's rumble on the VR pad: left and right motor ([`rumble`]).
    rumble: [u16; 2],
}

static SHARED: Mutex<Option<Shared>> = Mutex::new(None);

fn with<R>(f: impl FnOnce(&mut Shared) -> R) -> R {
    let mut g = SHARED
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    f(g.get_or_insert_with(Shared::default))
}

/// Asks for VR (a mod, before the boot). False when the device already
/// exists (too late; the next start).
#[must_use]
pub fn request(r: Request) -> bool {
    with(|s| {
        if s.status != Status::Off && s.status != Status::Requested {
            return false;
        }
        s.request = Some(r);
        s.status = Status::Requested;
        true
    })
}

/// What was asked for, if anything.
#[must_use]
pub fn requested() -> Option<Request> {
    with(|s| s.request)
}

/// The session's state.
#[must_use]
pub fn status() -> Status {
    with(|s| s.status)
}

/// Why VR is unavailable or ended (empty otherwise).
#[must_use]
pub fn reason() -> String {
    with(|s| s.reason.clone())
}

/// The back end's word on the session.
pub fn set_status(status: Status, reason: &str) {
    let changed = with(|s| {
        let changed = s.status != status;
        s.status = status;
        reason.clone_into(&mut s.reason);
        changed
    });
    if changed {
        let why = if reason.is_empty() {
            String::new()
        } else {
            format!(": {reason}")
        };
        crate::log::note(&format!("xr: {status:?}{why}"));
    }
}

/// Whether the graphics layer splits the world from the UI: the session
/// runs (or idles), or `FFX_XR=split`.
#[must_use]
pub fn split_on() -> bool {
    matches!(status(), Status::Running | Status::Idle) || split_forced()
}

/// `FFX_XR=split`: the split and the desktop picture without `OpenXR`.
#[must_use]
pub fn split_forced() -> bool {
    static FORCED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *FORCED.get_or_init(|| std::env::var("FFX_XR").is_ok_and(|v| v == "split"))
}

/// The head's rotation relative to the player's forward, predicted for the
/// next frame's display (identity without a session).
#[must_use]
pub fn head() -> Quat {
    with(|s| s.forward.conjugate().product(s.head).normalized())
}

/// The back end's newest head pose (rotation and position in the reference
/// space); a pending recentre takes its heading as the new forward and its
/// position as the UI's origin.
pub fn set_head(q: Quat, position: [f32; 3]) {
    with(|s| {
        s.head = q.normalized();
        if s.recenter || !s.centred {
            s.forward = s.head.yaw_only();
            s.origin = position;
            s.recenter = false;
            s.centred = true;
            crate::log::note("xr: recentred");
        }
    });
}

/// The player's forward becomes where the head looks now (its heading).
pub fn recenter() {
    with(|s| s.recenter = true);
}

/// The player's forward, in the reference space.
#[must_use]
pub fn forward() -> Quat {
    with(|s| s.forward)
}

/// Where the head was at the last recentre, in the reference space.
#[must_use]
pub fn origin() -> [f32; 3] {
    with(|s| s.origin)
}

/// The headset's refresh rate (Hz, 0 unknown).
#[must_use]
pub fn refresh_hz() -> f32 {
    with(|s| s.refresh)
}

/// The back end's word on the refresh rate.
pub fn set_refresh_hz(hz: f32) {
    with(|s| s.refresh = hz);
}

/// The union of both eyes' extents (zero before the session).
#[must_use]
pub fn eyes() -> Tangents {
    with(|s| s.eyes)
}

/// The back end's word on the eyes' extents.
pub fn set_eyes(t: Tangents) {
    with(|s| s.eyes = t);
}

/// The mod's views for the frame being drawn.
pub fn set_view(v: FrameView) {
    with(|s| s.view = v);
}

/// The views for the frame being drawn.
#[must_use]
pub fn view() -> FrameView {
    with(|s| s.view)
}

/// The VR controllers as the game's pad, the newest state the back end
/// read (nothing pressed before the session has the focus).
#[must_use]
pub fn pad() -> Pad {
    with(|s| s.pad)
}

/// The back end's newest pad ([`Pad::map`]).
pub fn set_pad(p: Pad) {
    with(|s| s.pad = p);
}

/// The game's rumble on the VR pad (`XInputSetState`): the left and right
/// motor's speed.
#[must_use]
pub fn rumble() -> [u16; 2] {
    with(|s| s.rumble)
}

/// `XInputSetState` on the VR pad.
pub fn set_rumble(motors: [u16; 2]) {
    with(|s| s.rumble = motors);
}

/// The VR controllers' state as the `OpenXR` actions give it
/// (`crate::gfx::wgpu::xr`, docs/spira-vr.md, "The controllers").
#[derive(Debug, Clone, Copy, PartialEq, Default)]
#[allow(clippy::struct_excessive_bools)] // one per button
pub struct Controllers {
    /// Right A, right B, left X, left Y.
    pub a: bool,
    pub b: bool,
    pub x: bool,
    pub y: bool,
    /// The menu button.
    pub menu: bool,
    /// The thumbsticks' clicks: left, right.
    pub clicks: [bool; 2],
    /// The triggers, 0..=1: left, right.
    pub triggers: [f32; 2],
    /// The squeezes (grips), 0..=1: left, right.
    pub squeezes: [f32; 2],
    /// The thumbsticks (x, y), -1..=1, up and right positive: left, right.
    pub sticks: [[f32; 2]; 2],
}

/// `XINPUT_GAMEPAD_*` bits.
pub mod button {
    pub const DPAD_UP: u16 = 0x0001;
    pub const DPAD_DOWN: u16 = 0x0002;
    pub const DPAD_LEFT: u16 = 0x0004;
    pub const DPAD_RIGHT: u16 = 0x0008;
    pub const START: u16 = 0x0010;
    pub const BACK: u16 = 0x0020;
    pub const LEFT_THUMB: u16 = 0x0040;
    pub const RIGHT_THUMB: u16 = 0x0080;
    pub const LEFT_SHOULDER: u16 = 0x0100;
    pub const RIGHT_SHOULDER: u16 = 0x0200;
    pub const A: u16 = 0x1000;
    pub const B: u16 = 0x2000;
    pub const X: u16 = 0x4000;
    pub const Y: u16 = 0x8000;
}

/// A squeeze presses its shoulder above this, and lets go below
/// [`SQUEEZE_OFF`].
pub const SQUEEZE_ON: f32 = 0.6;
/// See [`SQUEEZE_ON`].
pub const SQUEEZE_OFF: f32 = 0.4;
/// The left stick presses a D-pad direction past this on its axis, and
/// lets go below [`DPAD_OFF`] (a full diagonal, 0.71 per axis, presses
/// none: the walk stays analog).
pub const DPAD_ON: f32 = 0.75;
/// See [`DPAD_ON`].
pub const DPAD_OFF: f32 = 0.6;
/// A trigger below this reads 0 (the game counts any non-zero trigger as
/// L2/R2 held); above it the rest of the travel spans 1..=255.
pub const TRIGGER_DEAD: f32 = 0.05;

/// The VR pad's `XINPUT_STATE`: packet number, buttons, triggers, sticks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Pad {
    /// `dwPacketNumber`: advances whenever the rest changes.
    pub packet: u32,
    /// `wButtons`.
    pub buttons: u16,
    /// `bLeftTrigger`, `bRightTrigger`.
    pub triggers: [u8; 2],
    /// `sThumbLX`, `sThumbLY`, `sThumbRX`, `sThumbRY` (up positive).
    pub sticks: [i16; 4],
}

impl Pad {
    /// The 16 bytes of `XINPUT_STATE`.
    #[must_use]
    pub fn bytes(&self) -> [u8; 16] {
        let mut s = [0u8; 16];
        s[0..4].copy_from_slice(&self.packet.to_le_bytes());
        s[4..6].copy_from_slice(&self.buttons.to_le_bytes());
        s[6] = self.triggers[0];
        s[7] = self.triggers[1];
        for (i, v) in self.sticks.iter().enumerate() {
            s[8 + 2 * i..10 + 2 * i].copy_from_slice(&v.to_le_bytes());
        }
        s
    }

    /// An `XINPUT_STATE`'s fields.
    #[must_use]
    pub fn from_bytes(s: &[u8; 16]) -> Self {
        let w = |i: usize| i16::from_le_bytes([s[8 + 2 * i], s[9 + 2 * i]]);
        Self {
            packet: u32::from_le_bytes([s[0], s[1], s[2], s[3]]),
            buttons: u16::from_le_bytes([s[4], s[5]]),
            triggers: [s[6], s[7]],
            sticks: [w(0), w(1), w(2), w(3)],
        }
    }

    /// The pad the controllers `c` make after `prev` (the thresholds'
    /// hysteresis looks at what `prev` held; the packet advances when
    /// anything changed). The table: docs/spira-vr.md, "The controllers".
    #[must_use]
    pub fn map(c: &Controllers, prev: &Self) -> Self {
        use button as b;
        // pressed past `on`, or still past `off` when it was pressed
        let held = |v: f32, on: f32, off: f32, bit: u16| -> u16 {
            let was = prev.buttons & bit != 0;
            if v > on || (was && v > off) { bit } else { 0 }
        };
        let mut buttons = 0;
        for (on, bit) in [
            (c.a, b::A),
            (c.b, b::B),
            (c.x, b::X),
            (c.y, b::Y),
            (c.menu, b::START),
            (c.clicks[0], b::BACK),
            (c.clicks[1], b::RIGHT_THUMB),
        ] {
            if on {
                buttons |= bit;
            }
        }
        buttons |= held(c.squeezes[0], SQUEEZE_ON, SQUEEZE_OFF, b::LEFT_SHOULDER);
        buttons |= held(c.squeezes[1], SQUEEZE_ON, SQUEEZE_OFF, b::RIGHT_SHOULDER);
        let [lx, ly] = c.sticks[0];
        buttons |= held(lx, DPAD_ON, DPAD_OFF, b::DPAD_RIGHT);
        buttons |= held(-lx, DPAD_ON, DPAD_OFF, b::DPAD_LEFT);
        buttons |= held(ly, DPAD_ON, DPAD_OFF, b::DPAD_UP);
        buttons |= held(-ly, DPAD_ON, DPAD_OFF, b::DPAD_DOWN);
        let next = Self {
            packet: prev.packet,
            buttons,
            triggers: c.triggers.map(trigger_byte),
            sticks: [
                stick_word(c.sticks[0][0]),
                stick_word(c.sticks[0][1]),
                stick_word(c.sticks[1][0]),
                stick_word(c.sticks[1][1]),
            ],
        };
        if next == *prev {
            next
        } else {
            Self {
                packet: prev.packet.wrapping_add(1),
                ..next
            }
        }
    }
}

/// A trigger's 0..=1 as `XInput`'s 0..=255, 0 below [`TRIGGER_DEAD`].
#[must_use]
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)] // 1..=255
pub fn trigger_byte(v: f32) -> u8 {
    if v.is_nan() || v < TRIGGER_DEAD {
        return 0;
    }
    let t = ((v.min(1.0) - TRIGGER_DEAD) / (1.0 - TRIGGER_DEAD)).clamp(0.0, 1.0);
    (1.0 + t * 254.0).round() as u8
}

/// A stick axis' -1..=1 as `XInput`'s -32768..=32767.
#[must_use]
#[allow(clippy::cast_possible_truncation)] // clamped first
pub fn stick_word(v: f32) -> i16 {
    if v.is_nan() {
        return 0;
    }
    let v = v.clamp(-1.0, 1.0);
    if v < 0.0 {
        (v * 32768.0).round() as i16
    } else {
        (v * 32767.0).round() as i16
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_buttons_map_onto_the_xbox_layout() {
        let c = Controllers {
            a: true,
            y: true,
            menu: true,
            clicks: [true, true],
            ..Controllers::default()
        };
        let p = Pad::map(&c, &Pad::default());
        assert_eq!(
            p.buttons,
            button::A | button::Y | button::START | button::BACK | button::RIGHT_THUMB
        );
        let c = Controllers {
            b: true,
            x: true,
            ..Controllers::default()
        };
        assert_eq!(Pad::map(&c, &p).buttons, button::B | button::X);
    }

    #[test]
    fn squeezes_press_the_shoulders_with_hysteresis() {
        let sq = |l, r| Controllers {
            squeezes: [l, r],
            ..Controllers::default()
        };
        let p = Pad::map(&sq(0.5, 0.7), &Pad::default());
        assert_eq!(p.buttons, button::RIGHT_SHOULDER);
        // between the thresholds: the right stays held, the left stays up
        let p = Pad::map(&sq(0.5, 0.5), &p);
        assert_eq!(p.buttons, button::RIGHT_SHOULDER);
        let p = Pad::map(&sq(0.65, 0.39), &p);
        assert_eq!(p.buttons, button::LEFT_SHOULDER);
    }

    #[test]
    fn the_left_stick_also_presses_the_dpad() {
        let st = |x, y| Controllers {
            sticks: [[x, y], [0.0, 0.0]],
            ..Controllers::default()
        };
        let p = Pad::map(&st(0.0, 0.8), &Pad::default());
        assert_eq!(p.buttons, button::DPAD_UP);
        // still held above the release threshold, let go below it
        let p = Pad::map(&st(0.0, 0.65), &p);
        assert_eq!(p.buttons, button::DPAD_UP);
        let p = Pad::map(&st(-0.9, 0.55), &p);
        assert_eq!(p.buttons, button::DPAD_LEFT);
        let p = Pad::map(&st(0.1, -1.0), &p);
        assert_eq!(p.buttons, button::DPAD_DOWN);
        // a full diagonal presses no direction (the walk stays analog)
        let p = Pad::map(&st(0.707, 0.707), &Pad::default());
        assert_eq!(p.buttons, 0);
    }

    #[test]
    fn sticks_and_triggers_take_xinputs_ranges() {
        let c = Controllers {
            triggers: [1.0, 0.02],
            sticks: [[-1.0, 1.0], [0.5, -0.5]],
            ..Controllers::default()
        };
        let p = Pad::map(&c, &Pad::default());
        assert_eq!(p.triggers, [255, 0]);
        assert_eq!(p.sticks, [-32768, 32767, 16384, -16384]);
        assert_eq!(trigger_byte(TRIGGER_DEAD), 1);
        assert_eq!(trigger_byte(f32::NAN), 0);
        assert_eq!(stick_word(2.0), 32767);
        assert_eq!(stick_word(f32::NAN), 0);
    }

    #[test]
    fn the_packet_advances_when_the_state_changes() {
        let idle = Pad::map(&Controllers::default(), &Pad::default());
        assert_eq!(idle, Pad::default());
        let c = Controllers {
            a: true,
            ..Controllers::default()
        };
        let p = Pad::map(&c, &idle);
        assert_eq!(p.packet, 1);
        assert_eq!(Pad::map(&c, &p).packet, 1);
        assert_eq!(Pad::map(&Controllers::default(), &p).packet, 2);
        let wrap = Pad {
            packet: u32::MAX,
            ..Pad::default()
        };
        assert_eq!(Pad::map(&c, &wrap).packet, 0);
    }

    #[test]
    fn a_pad_is_xinputs_sixteen_bytes() {
        let p = Pad {
            packet: 7,
            buttons: 0x1004,
            triggers: [255, 128],
            sticks: [-32768, 32767, 0, -16384],
        };
        let b = p.bytes();
        assert_eq!(&b[0..4], &7u32.to_le_bytes());
        assert_eq!((b[4], b[5], b[6], b[7]), (0x04, 0x10, 255, 128));
        assert_eq!(Pad::from_bytes(&b), p);
    }

    fn close(a: [f32; 3], b: [f32; 3]) -> bool {
        a.iter().zip(b).all(|(x, y)| (x - y).abs() < 1e-4)
    }

    #[test]
    fn yaw_only_keeps_the_heading_and_drops_pitch() {
        // 90 degrees left (about +y), then 30 degrees up (about +x)
        let (s, c) = (std::f32::consts::FRAC_PI_4).sin_cos();
        let left = Quat([0.0, s, 0.0, c]);
        let (s, c) = (std::f32::consts::PI / 12.0).sin_cos();
        let up = Quat([s, 0.0, 0.0, c]);
        let q = left.product(up);
        let f = q.yaw_only().rotate([0.0, 0.0, -1.0]);
        assert!(close(f, [-1.0, 0.0, 0.0]), "{f:?}");
    }

    #[test]
    fn rotate_and_conjugate_undo_each_other() {
        let q = Quat([0.1, 0.7, -0.2, 0.68]).normalized();
        let v = [0.3, -0.5, 0.8];
        assert!(close(q.conjugate().rotate(q.rotate(v)), v));
    }

    #[test]
    fn tangents_from_a_field_of_view() {
        let t = Tangents::from_fovy(std::f32::consts::FRAC_PI_2, 2.0);
        assert!((t.up - 1.0).abs() < 1e-6 && (t.right - 2.0).abs() < 1e-6);
        assert!(t.is_valid());
        assert!(!Tangents::default().is_valid());
    }
}
