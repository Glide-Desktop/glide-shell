use std::time::{Duration, Instant};

const LOCKED_BLANK: Duration = Duration::from_secs(30);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    Blank,
    Lock,
    Suspend,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Policy {
    pub blank: Option<Duration>,
    pub lock: Option<Duration>,
    pub suspend: Option<Duration>,
    pub suspend_on_battery: Option<Duration>,
}

impl Default for Policy {
    fn default() -> Self {
        Self {
            blank: Some(Duration::from_mins(10)),
            lock: Some(Duration::ZERO),
            suspend: None,
            suspend_on_battery: None,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Holds {
    pub inhibited: bool,
    pub casting: bool,
}

impl Policy {
    fn blank_after(&self, locked: bool) -> Option<Duration> {
        self.blank.map(|after| if locked { after.min(LOCKED_BLANK) } else { after })
    }

    const fn suspend_after(&self, on_battery: bool) -> Option<Duration> {
        if on_battery { self.suspend_on_battery } else { self.suspend }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct Idle {
    pub policy: Policy,
    since: Instant,
    lit_since: Instant,
    under_lock: bool,
    blanked_at: Option<Instant>,
    locked: bool,
    suspended: bool,
}

impl Idle {
    #[must_use]
    pub fn new(now: Instant) -> Self {
        Self {
            policy: Policy::default(),
            since: now,
            lit_since: now,
            under_lock: false,
            blanked_at: None,
            locked: false,
            suspended: false,
        }
    }

    pub fn activity(&mut self, now: Instant) {
        *self = Self { policy: self.policy, under_lock: self.under_lock, ..Self::new(now) };
    }

    #[must_use]
    pub const fn is_idle(&self) -> bool {
        self.blanked_at.is_some()
    }

    pub fn poll(&mut self, now: Instant, holds: Holds, under_lock: bool, on_battery: bool) -> [Option<Step>; 3] {
        let awake = holds.inhibited || holds.casting;
        let lit = if under_lock { holds.casting } else { awake };
        if awake && (self.blanked_at.is_none() || under_lock) {
            self.since = now;
        }
        if lit || under_lock != self.under_lock {
            self.lit_since = now;
        }
        self.under_lock = under_lock;
        let passed = |since: Instant, after: Option<Duration>| {
            after.is_some_and(|after| now.saturating_duration_since(since) >= after)
        };

        let blank = self.blanked_at.is_none() && !lit && passed(self.lit_since, self.policy.blank_after(under_lock));
        if blank {
            self.blanked_at = Some(now);
        }
        let lock = !self.locked
            && self
                .blanked_at
                .zip(self.policy.lock)
                .is_some_and(|(at, delay)| now.saturating_duration_since(at) >= delay);
        self.locked |= lock;
        let suspend = !self.suspended && !awake && passed(self.since, self.policy.suspend_after(on_battery));
        self.suspended |= suspend;

        [blank.then_some(Step::Blank), lock.then_some(Step::Lock), suspend.then_some(Step::Suspend)]
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Contact<S> {
    Button(u32),
    Touch(S),
}

#[derive(Debug)]
pub struct WakeGuard<S> {
    held: Vec<Contact<S>>,
}

impl<S> Default for WakeGuard<S> {
    fn default() -> Self {
        Self { held: Vec::new() }
    }
}

impl<S: PartialEq> WakeGuard<S> {
    pub fn press(&mut self, waking: bool, contact: Contact<S>) -> bool {
        if waking {
            self.held.push(contact);
        }
        waking
    }

    #[must_use]
    pub fn follows(&self, contact: &Contact<S>) -> bool {
        self.held.contains(contact)
    }

    pub fn release(&mut self, contact: &Contact<S>) -> bool {
        let before = self.held.len();
        self.held.retain(|held| held != contact);
        self.held.len() != before
    }

    pub fn cancel_touches(&mut self) {
        self.held.retain(|held| matches!(held, Contact::Button(_)));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MINUTE: Duration = Duration::from_mins(1);

    #[test]
    fn the_click_that_wakes_the_screen_is_swallowed_with_its_release() {
        let mut guard = WakeGuard::<u8>::default();
        assert!(guard.press(true, Contact::Button(0x110)));
        assert!(!guard.press(false, Contact::Button(0x111)), "a click on a lit screen goes through");
        assert!(!guard.release(&Contact::Button(0x111)));
        assert!(guard.release(&Contact::Button(0x110)));
        assert!(!guard.release(&Contact::Button(0x110)), "only the one release is swallowed");
    }

    #[test]
    fn a_waking_touch_is_swallowed_until_it_lifts_or_is_cancelled() {
        let mut guard = WakeGuard::<u8>::default();
        assert!(guard.press(true, Contact::Touch(0)));
        assert!(guard.follows(&Contact::Touch(0)));
        assert!(!guard.follows(&Contact::Touch(1)));
        assert!(guard.release(&Contact::Touch(0)));
        assert!(!guard.follows(&Contact::Touch(0)));
        guard.press(true, Contact::Touch(2));
        guard.press(true, Contact::Button(0x110));
        guard.cancel_touches();
        assert!(!guard.follows(&Contact::Touch(2)));
        assert!(guard.follows(&Contact::Button(0x110)));
    }

    fn steps(idle: &mut Idle, now: Instant, inhibited: bool, on_battery: bool) -> Vec<Step> {
        idle.poll(now, Holds { inhibited, casting: false }, false, on_battery).into_iter().flatten().collect()
    }

    fn locked_steps(idle: &mut Idle, now: Instant, holds: Holds) -> Vec<Step> {
        idle.poll(now, holds, true, true).into_iter().flatten().collect()
    }

    fn idle_with(policy: Policy) -> (Idle, Instant) {
        let start = Instant::now();
        let mut idle = Idle::new(start);
        idle.policy = policy;
        (idle, start)
    }

    #[test]
    fn by_default_the_screen_blanks_and_locks_together_after_ten_minutes() {
        let (mut idle, start) = idle_with(Policy::default());
        assert!(steps(&mut idle, start + 9 * MINUTE, false, false).is_empty());
        assert!(!idle.is_idle());
        assert_eq!(steps(&mut idle, start + 10 * MINUTE, false, false), [Step::Blank, Step::Lock]);
        assert!(idle.is_idle());
        assert!(steps(&mut idle, start + 11 * MINUTE, false, false).is_empty(), "each step fires once per idle period");
    }

    #[test]
    fn a_lock_delay_runs_from_the_moment_the_screen_went_off() {
        let policy = Policy { lock: Some(2 * MINUTE), ..Policy::default() };
        let (mut idle, start) = idle_with(policy);
        assert_eq!(steps(&mut idle, start + 10 * MINUTE, false, false), [Step::Blank]);
        assert!(steps(&mut idle, start + 11 * MINUTE, false, false).is_empty());
        assert_eq!(steps(&mut idle, start + 12 * MINUTE, false, false), [Step::Lock]);
    }

    #[test]
    fn an_inhibitor_that_appears_after_the_blank_cannot_hold_back_the_lock() {
        let policy = Policy { lock: Some(2 * MINUTE), ..Policy::default() };
        let (mut idle, start) = idle_with(policy);
        assert_eq!(steps(&mut idle, start + 10 * MINUTE, false, false), [Step::Blank]);
        assert_eq!(steps(&mut idle, start + 12 * MINUTE, true, false), [Step::Lock]);
    }

    #[test]
    fn locking_can_be_switched_off_and_blanking_too() {
        let (mut idle, start) = idle_with(Policy { lock: None, ..Policy::default() });
        assert_eq!(steps(&mut idle, start + 60 * MINUTE, false, false), [Step::Blank]);
        let (mut idle, start) = idle_with(Policy { blank: None, ..Policy::default() });
        assert!(steps(&mut idle, start + 60 * MINUTE, false, false).is_empty(), "no blank means no idle lock either");
    }

    #[test]
    fn an_inhibitor_counts_as_activity_so_the_full_timeout_runs_after_it_ends() {
        let (mut idle, start) = idle_with(Policy::default());
        assert!(steps(&mut idle, start + 30 * MINUTE, true, false).is_empty());
        assert!(steps(&mut idle, start + 39 * MINUTE, false, false).is_empty());
        assert_eq!(steps(&mut idle, start + 40 * MINUTE, false, false), [Step::Blank, Step::Lock]);
    }

    #[test]
    fn activity_starts_a_fresh_idle_period_and_keeps_the_policy() {
        let policy = Policy { lock: None, ..Policy::default() };
        let (mut idle, start) = idle_with(policy);
        assert_eq!(steps(&mut idle, start + 10 * MINUTE, false, false), [Step::Blank]);
        idle.activity(start + 11 * MINUTE);
        assert!(!idle.is_idle());
        assert_eq!(idle.policy, policy);
        assert!(steps(&mut idle, start + 20 * MINUTE, false, false).is_empty());
        assert_eq!(steps(&mut idle, start + 21 * MINUTE, false, false), [Step::Blank]);
    }

    #[test]
    fn suspend_uses_the_battery_timeout_only_on_battery_and_respects_inhibitors() {
        let policy = Policy { suspend: Some(30 * MINUTE), suspend_on_battery: Some(5 * MINUTE), ..Policy::default() };
        let (mut idle, start) = idle_with(policy);
        assert_eq!(steps(&mut idle, start + 5 * MINUTE, false, true), [Step::Suspend], "before the blank, on battery");
        assert!(steps(&mut idle, start + 6 * MINUTE, false, true).is_empty());

        let (mut idle, start) = idle_with(policy);
        assert!(steps(&mut idle, start + 5 * MINUTE, false, false).is_empty());
        assert_eq!(steps(&mut idle, start + 10 * MINUTE, false, false), [Step::Blank, Step::Lock]);
        assert!(steps(&mut idle, start + 30 * MINUTE, true, false).is_empty(), "an inhibitor holds suspend back");
        assert_eq!(steps(&mut idle, start + 31 * MINUTE, false, false), [Step::Suspend]);
    }

    #[test]
    fn a_locked_screen_goes_dark_half_a_minute_after_the_lock_or_the_last_input() {
        let (mut idle, start) = idle_with(Policy { lock: None, ..Policy::default() });
        let second = Duration::from_secs(1);
        let locked = start + 5 * MINUTE;
        assert!(locked_steps(&mut idle, locked, Holds::default()).is_empty(), "the time counts from the lock");
        assert!(locked_steps(&mut idle, locked + 29 * second, Holds::default()).is_empty());
        idle.activity(locked + 29 * second);
        assert!(locked_steps(&mut idle, locked + 58 * second, Holds::default()).is_empty(), "a key starts it again");
        assert_eq!(locked_steps(&mut idle, locked + 59 * second, Holds::default()), [Step::Blank]);

        let short = Policy { blank: Some(10 * second), lock: None, ..Policy::default() };
        let (mut idle, start) = idle_with(short);
        locked_steps(&mut idle, start, Holds::default());
        assert_eq!(locked_steps(&mut idle, start + 10 * second, Holds::default()), [Step::Blank], "never later");

        let (mut idle, start) = idle_with(Policy { blank: None, ..Policy::default() });
        locked_steps(&mut idle, start, Holds::default());
        assert!(locked_steps(&mut idle, start + 60 * MINUTE, Holds::default()).is_empty(), "blanking is off");
    }

    #[test]
    fn an_app_cannot_keep_a_locked_screen_lit_but_still_holds_back_the_suspend() {
        let policy = Policy { suspend_on_battery: Some(5 * MINUTE), ..Policy::default() };
        let playing = Holds { inhibited: true, casting: false };
        let (mut idle, start) = idle_with(policy);
        locked_steps(&mut idle, start, playing);
        assert_eq!(locked_steps(&mut idle, start + MINUTE, playing), [Step::Blank, Step::Lock]);
        assert!(locked_steps(&mut idle, start + 60 * MINUTE, playing).is_empty());
        assert!(locked_steps(&mut idle, start + 61 * MINUTE, Holds::default()).is_empty(), "a pause between tracks");
        assert_eq!(locked_steps(&mut idle, start + 65 * MINUTE, Holds::default()), [Step::Suspend]);

        let casting = Holds { inhibited: false, casting: true };
        let (mut idle, start) = idle_with(policy);
        locked_steps(&mut idle, start, casting);
        assert!(locked_steps(&mut idle, start + 60 * MINUTE, casting).is_empty(), "mirroring to a TV goes on");
    }

    #[test]
    fn suspend_is_off_unless_configured() {
        let (mut idle, start) = idle_with(Policy::default());
        let all: Vec<Step> =
            (0..600).flat_map(|minute| steps(&mut idle, start + minute * MINUTE, false, true)).collect();
        assert_eq!(all, [Step::Blank, Step::Lock]);
    }
}
