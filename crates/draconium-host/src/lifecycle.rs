/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, you can obtain one at https://mozilla.org/MPL/2.0/. */

use std::cell::Cell;
use std::time::{Duration, Instant};

const TIMEOUT: Duration = Duration::from_secs(30);
pub(crate) const POLL_INTERVAL: Duration = Duration::from_millis(50);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Action {
    Close,
    Quit,
    Reload,
    HardReload,
}

impl Action {
    fn reason(self) -> &'static str {
        match self {
            Self::Close => "close",
            Self::Quit => "quit",
            Self::Reload => "reload",
            Self::HardReload => "hard-reload",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Phase {
    Installing,
    Waiting,
    Reading,
    Allowed,
    Denied,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Attempt {
    pub(crate) id: u64,
    pub(crate) action: Action,
    pub(crate) phase: Phase,
    deadline: Instant,
}

#[derive(Default)]
pub(crate) struct Lifecycle {
    serial: Cell<u64>,
    attempt: Cell<Option<Attempt>>,
}

impl Lifecycle {
    pub(crate) fn current(&self) -> Option<Attempt> {
        self.attempt.get()
    }

    pub(crate) fn begin(&self, action: Action, now: Instant) -> Option<Attempt> {
        if self.current().is_some() {
            return None;
        }
        let id = self.serial.get().checked_add(1)?;
        self.serial.set(id);
        let attempt = Attempt {
            id,
            action,
            phase: Phase::Installing,
            deadline: now + TIMEOUT,
        };
        self.attempt.set(Some(attempt));
        Some(attempt)
    }

    pub(crate) fn transition(&self, expected: Attempt, phase: Phase, now: Instant) {
        if self.current() == Some(expected) {
            self.attempt.set(Some(Attempt {
                phase: if now >= expected.deadline {
                    Phase::Denied
                } else {
                    phase
                },
                ..expected
            }));
        }
    }

    pub(crate) fn expire(&self, now: Instant) {
        if let Some(attempt) = self.current()
            && now >= attempt.deadline
        {
            self.transition(attempt, Phase::Denied, now);
        }
    }

    pub(crate) fn deny(&self) {
        if let Some(attempt) = self.current() {
            self.attempt.set(Some(Attempt {
                phase: Phase::Denied,
                ..attempt
            }));
        }
    }

    pub(crate) fn clear(&self) {
        self.attempt.set(None);
    }
}

const KEY: &str = "draconium.lifecycle.before-close";

pub(crate) fn install_script(attempt: Attempt) -> String {
    // Servo evaluation returns synchronously; keep only the settlement state in
    // this top-level JS realm and read it on the existing host tick.
    format!(
        r#"(() => {{
            if (window !== window.top) return false;
            const key = Symbol.for("{KEY}");
            if (window[key]?.result === 0) return false;
            const state = {{ id: "{id}", result: 0 }};
            window[key] = state;
            try {{
                if (typeof window.__draconiumBeforeCloseAsync === "function") {{
                    Promise.resolve(window.__draconiumBeforeCloseAsync("{reason}")).then(
                        value => {{ state.result = value === true ? 1 : -1; }},
                        () => {{ state.result = -1; }}
                    );
                }} else {{
                    state.result = typeof window.__draconiumBeforeClose !== "function"
                        || window.__draconiumBeforeClose() === true ? 1 : -1;
                }}
            }} catch (_) {{
                state.result = -1;
            }}
            return true;
        }})()"#,
        id = attempt.id,
        reason = attempt.action.reason(),
    )
}

pub(crate) fn read_script(attempt: Attempt) -> String {
    // Strings keep the protocol independent of Servo's numeric JSValue variants.
    format!(
        r#"(() => {{
            const state = window[Symbol.for("{KEY}")];
            if (window !== window.top || state?.id !== "{id}") return "denied";
            if (state.result === 0) return "waiting";
            return state.result === 1 ? "allowed" : "denied";
        }})()"#,
        id = attempt.id,
    )
}

pub(crate) fn cancel_script(attempt: Attempt) -> String {
    format!(
        r#"(() => {{
            if (window !== window.top || window[Symbol.for("{KEY}")]?.id !== "{id}") return;
            window.dispatchEvent(new CustomEvent("draconium:lifecycle-cancelled", {{
                detail: {{ reason: "{reason}" }}
            }}));
        }})()"#,
        id = attempt.id,
        reason = attempt.action.reason(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn duplicate_and_stale_attempts_cannot_change_a_new_request() {
        let now = Instant::now();
        let lifecycle = Lifecycle::default();
        let first = lifecycle.begin(Action::Quit, now).unwrap();
        assert!(lifecycle.begin(Action::Quit, now).is_none());
        lifecycle.clear();
        let second = lifecycle.begin(Action::Close, now).unwrap();
        lifecycle.transition(first, Phase::Allowed, now);
        assert_eq!(lifecycle.current(), Some(second));
    }

    #[test]
    fn late_completion_and_document_changes_deny() {
        let now = Instant::now();
        let lifecycle = Lifecycle::default();
        let first = lifecycle.begin(Action::Reload, now).unwrap();
        lifecycle.transition(first, Phase::Allowed, now + TIMEOUT);
        assert_eq!(lifecycle.current().unwrap().phase, Phase::Denied);
        lifecycle.clear();
        let second = lifecycle.begin(Action::HardReload, now).unwrap();
        lifecycle.deny();
        lifecycle.transition(second, Phase::Allowed, now);
        assert_eq!(lifecycle.current().unwrap().phase, Phase::Denied);
    }
}
