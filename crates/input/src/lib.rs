//! Host-controlled authorization and input coordinate mapping.
use remote_common::control::{InputEvent, Permission};
use std::time::{Duration, Instant};

#[cfg(windows)]
mod injection;
#[cfg(windows)]
pub use injection::{inject, map_output, HostInput};
#[cfg(windows)]
pub mod clipboard;
pub mod files;

pub struct InputGate {
    permission: Permission,
    approved: bool,
    tokens: f64,
    updated: Instant,
}

impl InputGate {
    pub fn new(now: Instant) -> Self {
        Self {
            permission: Permission::ViewOnly,
            approved: false,
            tokens: 120.0,
            updated: now,
        }
    }

    /// Call only from the local host approval UI after session authentication.
    pub fn approve(&mut self, permission: Permission) {
        self.permission = permission;
        self.approved = true;
    }

    pub fn revoke(&mut self) {
        self.approved = false;
        self.permission = Permission::ViewOnly;
    }

    pub fn authorize(&mut self, event: InputEvent, now: Instant) -> bool {
        let elapsed = now
            .saturating_duration_since(self.updated)
            .min(Duration::from_secs(1));
        self.updated = self.updated.max(now);
        self.tokens = (self.tokens + elapsed.as_secs_f64() * 600.0).min(120.0);
        let valid =
            !matches!(event, InputEvent::Key { scan_code, .. } if !(1..=127).contains(&scan_code));
        if !self.approved || self.permission != Permission::Control || !valid || self.tokens < 1.0 {
            return false;
        }
        self.tokens -= 1.0;
        true
    }
}

/// Map a viewer pixel inside the displayed image rectangle to normalized coordinates.
/// Pass the actual letterboxed image rectangle, excluding surrounding window chrome.
pub fn map_pointer(
    x: i32,
    y: i32,
    left: i32,
    top: i32,
    width: u32,
    height: u32,
) -> Option<(u16, u16)> {
    let x = i64::from(x) - i64::from(left);
    let y = i64::from(y) - i64::from(top);
    if width < 2 || height < 2 || x < 0 || y < 0 || x >= i64::from(width) || y >= i64::from(height)
    {
        return None;
    }
    Some((
        (x * 65535 / i64::from(width - 1)) as u16,
        (y * 65535 / i64::from(height - 1)) as u16,
    ))
}

/// Remove the encoder's even-aligned letterbox before mapping to the captured monitor.
pub fn map_letterboxed(
    event: InputEvent,
    source: (u32, u32),
    encoded: (u32, u32),
) -> Option<InputEvent> {
    let InputEvent::Move { x, y } = event else {
        return Some(event);
    };
    let (source_width, source_height) = (u64::from(source.0), u64::from(source.1));
    let (width, height) = (u64::from(encoded.0), u64::from(encoded.1));
    if source_width == 0 || source_height == 0 || width < 2 || height < 2 {
        return None;
    }
    let (inner_width, inner_height) = if source_width * height > width * source_height {
        (width, (width * source_height / source_width) & !1)
    } else {
        ((height * source_width / source_height) & !1, height)
    };
    if inner_width < 2 || inner_height < 2 {
        return None;
    }
    let left = ((width - inner_width) / 2) & !1;
    let top = ((height - inner_height) / 2) & !1;
    let px = u64::from(x) * (width - 1) / 65535;
    let py = u64::from(y) * (height - 1) / 65535;
    if px < left || py < top || px >= left + inner_width || py >= top + inner_height {
        return None;
    }
    Some(InputEvent::Move {
        x: ((px - left) * 65535 / (inner_width - 1)) as u16,
        y: ((py - top) * 65535 / (inner_height - 1)) as u16,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn consent_permission_revocation_and_rate_limit() {
        let now = Instant::now();
        let mut gate = InputGate::new(now);
        let event = InputEvent::Move { x: 0, y: 0 };
        assert!(!gate.authorize(event, now));
        gate.approve(Permission::ViewOnly);
        assert!(!gate.authorize(event, now));
        gate.approve(Permission::Control);
        for _ in 0..120 {
            assert!(gate.authorize(event, now));
        }
        assert!(!gate.authorize(event, now));
        assert!(gate.authorize(event, now + Duration::from_millis(10)));
        gate.revoke();
        assert!(!gate.authorize(event, now + Duration::from_secs(1)));
    }

    #[test]
    fn maps_image_edges_and_excludes_letterbox() {
        assert_eq!(map_pointer(10, 20, 10, 20, 1280, 720), Some((0, 0)));
        assert_eq!(
            map_pointer(1289, 739, 10, 20, 1280, 720),
            Some((65535, 65535))
        );
        assert_eq!(map_pointer(9, 20, 10, 20, 1280, 720), None);
    }

    #[test]
    fn encoded_letterbox_cannot_move_pointer_outside_the_shared_monitor() {
        assert!(map_letterboxed(
            InputEvent::Move { x: 0, y: 32767 },
            (1024, 768),
            (1280, 720)
        )
        .is_none());
        let center = map_letterboxed(
            InputEvent::Move { x: 32768, y: 32768 },
            (1024, 768),
            (1280, 720),
        )
        .unwrap();
        assert!(matches!(
            center,
            InputEvent::Move {
                x: 32000..=33500,
                y: 32000..=33500
            }
        ));
        assert_eq!(
            map_letterboxed(InputEvent::Wheel { delta: 120 }, (1024, 768), (1280, 720)),
            Some(InputEvent::Wheel { delta: 120 })
        );
    }
}
