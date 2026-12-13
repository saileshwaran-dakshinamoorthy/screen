/// Host-side consent lifecycle for one request whose authentication has
/// already succeeded. The caller must bind this value to that connection.
#[derive(Debug, PartialEq, Eq)]
pub struct Consent {
    state: State,
}

#[derive(Debug, PartialEq, Eq)]
enum State {
    Pending,
    Granted,
    Ended,
}

impl Consent {
    pub fn pending() -> Self {
        Self {
            state: State::Pending,
        }
    }

    pub fn allow(&mut self) -> bool {
        if self.state != State::Pending {
            return false;
        }
        self.state = State::Granted;
        true
    }

    /// Deny a pending request or revoke consent on an active session.
    pub fn end(&mut self) {
        self.state = State::Ended;
    }

    pub fn control_allowed(&self) -> bool {
        self.state == State::Granted
    }
}

/// A locally configured deadline and visibility gate for an authenticated session.
/// Losing the indicator permanently revokes this approval.
pub struct SessionLease {
    consent: Consent,
    deadline: std::time::Instant,
    indicator: bool,
}

impl SessionLease {
    pub fn pending(now: std::time::Instant, lifetime: std::time::Duration) -> Option<Self> {
        if lifetime.is_zero() || lifetime > std::time::Duration::from_secs(3600) {
            return None;
        }
        Some(Self {
            consent: Consent::pending(),
            deadline: now.checked_add(lifetime)?,
            indicator: false,
        })
    }

    pub fn approve(&mut self, now: std::time::Instant, indicator_visible: bool) -> bool {
        if now >= self.deadline || !indicator_visible {
            self.revoke();
            return false;
        }
        self.indicator = true;
        self.consent.allow()
    }

    pub fn indicator_lost(&mut self) {
        self.revoke();
    }

    pub fn revoke(&mut self) {
        self.indicator = false;
        self.consent.end();
    }

    pub fn active(&mut self, now: std::time::Instant) -> bool {
        if now >= self.deadline {
            self.revoke();
        }
        self.indicator && self.consent.control_allowed()
    }
}

#[cfg(test)]
mod lease_tests {
    use super::*;
    use std::time::{Duration, Instant};

    #[test]
    fn expiry_and_indicator_loss_revoke_approval() {
        let now = Instant::now();
        let mut lease = SessionLease::pending(now, Duration::from_secs(60)).unwrap();
        assert!(!lease.active(now));
        assert!(lease.approve(now, true));
        assert!(lease.active(now));
        assert!(!lease.active(now + Duration::from_secs(60)));
        assert!(!lease.approve(now, true));
        let mut lease = SessionLease::pending(now, Duration::from_secs(60)).unwrap();
        assert!(lease.approve(now, true));
        lease.indicator_lost();
        assert!(!lease.active(now));
        assert!(!lease.approve(now, true));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn consent_is_required_and_can_be_revoked() {
        let mut consent = Consent::pending();
        assert!(!consent.control_allowed());
        assert!(consent.allow());
        assert!(consent.control_allowed());
        assert!(!consent.allow());
        consent.end();
        assert!(!consent.control_allowed());
        assert!(!consent.allow());
    }

    #[test]
    fn denial_is_terminal() {
        let mut consent = Consent::pending();
        consent.end();
        consent.end();
        assert!(!consent.allow());
        assert!(!consent.control_allowed());
    }
}
