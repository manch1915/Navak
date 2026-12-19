//! Who controls the desktop and whether they may act right now: one session at a time, Esc stops,
//! a locked screen or a secure desktop pauses. Pure state; the keyboard hook and the desktop watcher
//! only feed events in.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use crate::error::DesktopError;

/// Why actions are on hold.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PauseReason {
    /// The workstation is locked.
    ScreenLocked,
    /// A secure desktop (UAC prompt, Ctrl+Alt+Del) has the input.
    SecureDesktop,
}

/// Why a session ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StopReason {
    /// The owner pressed Esc.
    EscKey,
    /// The owner pressed a stop button (indicator bar or Navak window).
    StopButton,
    /// The session finished or its process died.
    SessionEnded,
}

/// Control state of the desktop.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ControlState {
    /// Nobody controls the desktop.
    Idle,
    /// A session controls the desktop.
    Running {
        /// Holder.
        session: String,
    },
    /// The holder keeps the desktop but cannot act.
    Paused {
        /// Holder.
        session: String,
        /// Why.
        reason: PauseReason,
    },
    /// The last session was stopped; a new one may start.
    Stopped {
        /// The stopped session.
        session: String,
        /// Why.
        reason: StopReason,
    },
}

/// Keys the hook reports; only Esc matters, the rest are ignored.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HookKey {
    /// Escape.
    Escape,
    /// Any other key.
    Other,
}

/// Input to the state machine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ControlEvent {
    /// A session asks to start controlling.
    Start {
        /// Session id.
        session: String,
    },
    /// A key went down. `injected` is the hook's flag for synthetic input, our own included.
    Key {
        /// Which key.
        key: HookKey,
        /// Whether the press was synthesised rather than typed by a person.
        injected: bool,
    },
    /// The input desktop changed.
    InputDesktop {
        /// Whether input is back on the ordinary user desktop.
        is_default: bool,
        /// Whether the workstation is locked.
        locked: bool,
    },
    /// A stop button was pressed.
    StopButton,
    /// The holder session finished or died.
    SessionEnded {
        /// Session id.
        session: String,
    },
}

/// Side effects the caller must carry out after an event.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ControlEffect {
    /// Drop these queued actions without running them.
    CancelActions(Vec<u64>),
    /// Release the gateway's exclusive lease held by this session.
    ReleaseLease(String),
    /// Tell the session it was stopped.
    NotifyStopped(String),
    /// Show the indicator bar for this session.
    ShowIndicator(String),
    /// Hide the indicator bar.
    HideIndicator,
}

/// The control state machine plus the queue of actions waiting to run.
#[derive(Debug)]
pub struct ControlMachine {
    state: ControlState,
    queue: VecDeque<u64>,
    next_action: u64,
}

impl Default for ControlMachine {
    fn default() -> Self {
        Self::new()
    }
}

impl ControlMachine {
    /// Idle machine.
    pub fn new() -> Self {
        Self {
            state: ControlState::Idle,
            queue: VecDeque::new(),
            next_action: 1,
        }
    }

    /// Current state.
    pub fn state(&self) -> &ControlState {
        &self.state
    }

    /// Session holding the desktop, running or paused.
    pub fn holder(&self) -> Option<&str> {
        match &self.state {
            ControlState::Running { session } | ControlState::Paused { session, .. } => {
                Some(session)
            }
            ControlState::Idle | ControlState::Stopped { .. } => None,
        }
    }

    /// Whether `session` may act right now.
    pub fn can_act(&self, session: &str) -> Result<(), DesktopError> {
        match &self.state {
            ControlState::Running { session: s } if s == session => Ok(()),
            ControlState::Paused { session: s, .. } if s == session => Err(DesktopError::Paused),
            ControlState::Stopped { session: s, .. } if s == session => {
                Err(DesktopError::StoppedByUser)
            }
            ControlState::Running { .. } | ControlState::Paused { .. } => Err(DesktopError::Busy),
            ControlState::Idle | ControlState::Stopped { .. } => Err(DesktopError::NotHolder),
        }
    }

    /// Queues an action for `session`; returns its id.
    pub fn enqueue(&mut self, session: &str) -> Result<u64, DesktopError> {
        self.can_act(session)?;
        let id = self.next_action;
        self.next_action += 1;
        self.queue.push_back(id);
        Ok(id)
    }

    /// Takes the next action to run, only while running.
    pub fn next_to_run(&mut self) -> Option<u64> {
        match self.state {
            ControlState::Running { .. } => self.queue.pop_front(),
            _ => None,
        }
    }

    /// Actions waiting to run.
    pub fn queued(&self) -> usize {
        self.queue.len()
    }

    /// Applies one event; returns what the caller must do.
    pub fn handle(&mut self, event: ControlEvent) -> Result<Vec<ControlEffect>, DesktopError> {
        match event {
            ControlEvent::Start { session } => self.start(session),
            ControlEvent::Key { key, injected } => {
                // Our own synthetic Esc (sent to close a dialog) must not stop the session.
                if key != HookKey::Escape || injected {
                    return Ok(Vec::new());
                }
                Ok(self.stop(StopReason::EscKey))
            }
            ControlEvent::StopButton => Ok(self.stop(StopReason::StopButton)),
            ControlEvent::SessionEnded { session } => {
                if self.holder() == Some(session.as_str()) {
                    Ok(self.stop(StopReason::SessionEnded))
                } else {
                    Ok(Vec::new())
                }
            }
            ControlEvent::InputDesktop { is_default, locked } => {
                Ok(self.desktop_changed(is_default, locked))
            }
        }
    }

    fn start(&mut self, session: String) -> Result<Vec<ControlEffect>, DesktopError> {
        match self.holder() {
            Some(holder) if holder == session => Ok(Vec::new()),
            Some(_) => Err(DesktopError::Busy),
            None => {
                self.queue.clear();
                self.state = ControlState::Running {
                    session: session.clone(),
                };
                Ok(vec![ControlEffect::ShowIndicator(session)])
            }
        }
    }

    fn stop(&mut self, reason: StopReason) -> Vec<ControlEffect> {
        let Some(session) = self.holder().map(str::to_owned) else {
            return Vec::new();
        };
        let cancelled: Vec<u64> = self.queue.drain(..).collect();
        self.state = ControlState::Stopped {
            session: session.clone(),
            reason,
        };
        let mut effects = Vec::new();
        if !cancelled.is_empty() {
            effects.push(ControlEffect::CancelActions(cancelled));
        }
        effects.push(ControlEffect::ReleaseLease(session.clone()));
        if reason != StopReason::SessionEnded {
            effects.push(ControlEffect::NotifyStopped(session));
        }
        effects.push(ControlEffect::HideIndicator);
        effects
    }

    fn desktop_changed(&mut self, is_default: bool, locked: bool) -> Vec<ControlEffect> {
        let Some(session) = self.holder().map(str::to_owned) else {
            return Vec::new();
        };
        if is_default && !locked {
            self.state = ControlState::Running { session };
        } else {
            let reason = if locked {
                PauseReason::ScreenLocked
            } else {
                PauseReason::SecureDesktop
            };
            self.state = ControlState::Paused { session, reason };
        }
        Vec::new()
    }
}

/// How often the keyboard hook is checked; Windows removes a slow hook without telling anyone.
pub const HOOK_RECHECK: Duration = Duration::from_secs(5);

/// Decides when to check the Esc hook and whether to put it back.
#[derive(Debug, Clone, Copy)]
pub struct HookWatchdog {
    last_check: Option<Instant>,
}

/// What the watchdog wants done.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HookAction {
    /// Nothing to do yet.
    Wait,
    /// The hook is present; checked.
    Healthy,
    /// The hook is missing; install it again.
    Reinstall,
}

impl Default for HookWatchdog {
    fn default() -> Self {
        Self::new()
    }
}

impl HookWatchdog {
    /// Watchdog that checks on the first tick.
    pub fn new() -> Self {
        Self { last_check: None }
    }

    /// Called on every timer tick with whether the hook still answers.
    pub fn tick(&mut self, now: Instant, hook_alive: bool) -> HookAction {
        if let Some(last) = self.last_check
            && now.saturating_duration_since(last) < HOOK_RECHECK
        {
            return HookAction::Wait;
        }
        self.last_check = Some(now);
        if hook_alive {
            HookAction::Healthy
        } else {
            HookAction::Reinstall
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn running(machine: &mut ControlMachine, session: &str) {
        machine
            .handle(ControlEvent::Start {
                session: session.into(),
            })
            .unwrap();
    }

    fn esc(injected: bool) -> ControlEvent {
        ControlEvent::Key {
            key: HookKey::Escape,
            injected,
        }
    }

    #[test]
    fn one_session_at_a_time() {
        let mut m = ControlMachine::new();
        assert_eq!(
            m.handle(ControlEvent::Start {
                session: "a".into()
            }),
            Ok(vec![ControlEffect::ShowIndicator("a".into())])
        );
        assert_eq!(
            m.handle(ControlEvent::Start {
                session: "a".into()
            }),
            Ok(vec![])
        );
        assert_eq!(
            m.handle(ControlEvent::Start {
                session: "b".into()
            }),
            Err(DesktopError::Busy)
        );
        assert_eq!(m.can_act("b"), Err(DesktopError::Busy));
        assert_eq!(m.enqueue("b"), Err(DesktopError::Busy));
        assert!(m.enqueue("a").is_ok());
        // Once a stops, b may start.
        m.handle(ControlEvent::SessionEnded {
            session: "a".into(),
        })
        .unwrap();
        assert!(
            m.handle(ControlEvent::Start {
                session: "b".into()
            })
            .is_ok()
        );
        assert_eq!(m.holder(), Some("b"));
    }

    #[test]
    fn esc_from_a_person_cancels_the_queue_and_releases_the_lease() {
        let mut m = ControlMachine::new();
        running(&mut m, "a");
        let ids: Vec<u64> = (0..3).map(|_| m.enqueue("a").unwrap()).collect();
        let effects = m.handle(esc(false)).unwrap();
        assert_eq!(
            effects,
            vec![
                ControlEffect::CancelActions(ids),
                ControlEffect::ReleaseLease("a".into()),
                ControlEffect::NotifyStopped("a".into()),
                ControlEffect::HideIndicator,
            ]
        );
        assert_eq!(m.queued(), 0);
        assert_eq!(m.next_to_run(), None);
        assert_eq!(m.can_act("a"), Err(DesktopError::StoppedByUser));
        assert_eq!(m.enqueue("a"), Err(DesktopError::StoppedByUser));
        assert_eq!(
            m.state(),
            &ControlState::Stopped {
                session: "a".into(),
                reason: StopReason::EscKey
            }
        );
    }

    #[test]
    fn injected_esc_and_other_keys_do_not_stop() {
        let mut m = ControlMachine::new();
        running(&mut m, "a");
        m.enqueue("a").unwrap();
        assert_eq!(m.handle(esc(true)), Ok(vec![]));
        assert_eq!(
            m.handle(ControlEvent::Key {
                key: HookKey::Other,
                injected: false
            }),
            Ok(vec![])
        );
        assert_eq!(m.can_act("a"), Ok(()));
        assert_eq!(m.queued(), 1);
    }

    #[test]
    fn esc_while_paused_still_stops() {
        let mut m = ControlMachine::new();
        running(&mut m, "a");
        m.handle(ControlEvent::InputDesktop {
            is_default: false,
            locked: false,
        })
        .unwrap();
        let effects = m.handle(esc(false)).unwrap();
        assert!(effects.contains(&ControlEffect::ReleaseLease("a".into())));
        assert!(matches!(m.state(), ControlState::Stopped { .. }));
    }

    #[test]
    fn lock_and_secure_desktop_pause_then_resume() {
        let mut m = ControlMachine::new();
        running(&mut m, "a");
        let id = m.enqueue("a").unwrap();
        m.handle(ControlEvent::InputDesktop {
            is_default: false,
            locked: true,
        })
        .unwrap();
        assert_eq!(
            m.state(),
            &ControlState::Paused {
                session: "a".into(),
                reason: PauseReason::ScreenLocked
            }
        );
        assert_eq!(m.can_act("a"), Err(DesktopError::Paused));
        assert_eq!(m.enqueue("a"), Err(DesktopError::Paused));
        // Nothing runs while paused, and the queued action is kept.
        assert_eq!(m.next_to_run(), None);
        m.handle(ControlEvent::InputDesktop {
            is_default: false,
            locked: false,
        })
        .unwrap();
        assert!(matches!(
            m.state(),
            ControlState::Paused {
                reason: PauseReason::SecureDesktop,
                ..
            }
        ));
        m.handle(ControlEvent::InputDesktop {
            is_default: true,
            locked: false,
        })
        .unwrap();
        assert_eq!(m.can_act("a"), Ok(()));
        assert_eq!(m.next_to_run(), Some(id));
    }

    #[test]
    fn stop_button_and_session_end() {
        let mut m = ControlMachine::new();
        running(&mut m, "a");
        let effects = m.handle(ControlEvent::StopButton).unwrap();
        assert!(effects.contains(&ControlEffect::NotifyStopped("a".into())));
        // A session that ended on its own is not told it was stopped.
        running(&mut m, "b");
        let effects = m
            .handle(ControlEvent::SessionEnded {
                session: "b".into(),
            })
            .unwrap();
        assert_eq!(
            effects,
            vec![
                ControlEffect::ReleaseLease("b".into()),
                ControlEffect::HideIndicator
            ]
        );
        // End of a session that does not hold the desktop changes nothing.
        running(&mut m, "c");
        assert_eq!(
            m.handle(ControlEvent::SessionEnded {
                session: "x".into()
            }),
            Ok(vec![])
        );
        assert_eq!(m.holder(), Some("c"));
    }

    #[test]
    fn esc_when_idle_does_nothing() {
        let mut m = ControlMachine::new();
        assert_eq!(m.handle(esc(false)), Ok(vec![]));
        assert_eq!(m.state(), &ControlState::Idle);
        assert_eq!(m.can_act("a"), Err(DesktopError::NotHolder));
    }

    #[test]
    fn hook_watchdog_checks_every_five_seconds_and_reinstalls() {
        let mut w = HookWatchdog::new();
        let t0 = Instant::now();
        assert_eq!(w.tick(t0, true), HookAction::Healthy);
        assert_eq!(w.tick(t0 + Duration::from_secs(4), false), HookAction::Wait);
        assert_eq!(
            w.tick(t0 + Duration::from_secs(5), false),
            HookAction::Reinstall
        );
        assert_eq!(w.tick(t0 + Duration::from_secs(6), true), HookAction::Wait);
        assert_eq!(
            w.tick(t0 + Duration::from_secs(10), true),
            HookAction::Healthy
        );
    }
}
