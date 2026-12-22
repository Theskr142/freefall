//! Guide mode opens one app the user agrees to. It is the only thing Guide
//! does besides showing: the OS client finds the app and asks, and the
//! session decides whether an `open` line gets that far.

use std::time::{Duration, Instant};

/// How long the user has to answer. The brain waits 60 s for the result.
pub const ANSWER_TIME: Duration = Duration::from_secs(45);
/// How often a session looks for the answer.
pub const POLL: Duration = Duration::from_millis(50);

/// Why nothing opened. The brain gets only this, never what the user typed,
/// a path or a system message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NotOpened {
    Declined,
    NotFound,
    Refused,
    Failed,
}

impl NotOpened {
    pub fn wire(self) -> &'static str {
        match self {
            NotOpened::Declined => "open_declined: the user did not agree to open it",
            NotOpened::NotFound => "open_not_found: no app by that name",
            NotOpened::Refused => "open_refused: Guide does not open that",
            NotOpened::Failed => "bad_command: the app did not open",
        }
    }
}

/// What the OS client does for one `open` line: find the app, ask with the
/// name it has on this computer, and open it after a yes. None of it blocks
/// the session.
pub trait GuideApps {
    fn begin(&mut self, name: &str);
    /// The end of what `begin` started, once: Err with a note for this
    /// computer only.
    fn poll(&mut self) -> Option<Result<(), (NotOpened, String)>>;
    /// Take the question away. Nothing opens after this returns true; false
    /// means that the app is already starting.
    fn call_off(&mut self) -> bool;
}

/// One app a run: one question and at most one start.
pub(crate) struct OneApp {
    apps: Box<dyn GuideApps>,
    begun: bool,
    since: Option<Instant>,
}

impl OneApp {
    pub fn new(apps: Box<dyn GuideApps>) -> Self {
        OneApp {
            apps,
            begun: false,
            since: None,
        }
    }

    /// Carry on with the `open` line at the front of the queue. None: not
    /// over yet. A second line in the same run gets nothing, not even a
    /// question.
    pub fn step(&mut self, name: &str) -> Option<Result<(), (NotOpened, String)>> {
        let since = match self.since {
            Some(since) => since,
            None if self.begun => {
                let why = "Guide opens one app in a run, and this was the second".to_string();
                return Some(Err((NotOpened::Refused, why)));
            }
            None => {
                self.begun = true;
                self.apps.begin(name);
                *self.since.insert(Instant::now())
            }
        };
        let mut done = self.apps.poll();
        if done.is_none() && since.elapsed() >= ANSWER_TIME && self.apps.call_off() {
            done = Some(Err((NotOpened::Declined, "no answer in time".into())));
        }
        if done.is_some() {
            self.since = None;
        }
        done
    }

    /// Esc twice, a stop, or the end of the session.
    pub fn stop(&mut self) {
        if self.since.take().is_some() {
            self.apps.call_off();
        }
    }
}

impl Drop for OneApp {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The user does not answer; `starting`: they did, and the app is on its way.
    struct Silent {
        starting: bool,
    }

    impl GuideApps for Silent {
        fn begin(&mut self, _: &str) {}
        fn poll(&mut self) -> Option<Result<(), (NotOpened, String)>> {
            None
        }
        fn call_off(&mut self) -> bool {
            !self.starting
        }
    }

    #[test]
    fn no_answer_in_time_is_a_no() {
        for starting in [false, true] {
            let mut one = OneApp::new(Box::new(Silent { starting }));
            assert!(one.step("Calculator").is_none());
            one.since = one.since.and_then(|t| t.checked_sub(ANSWER_TIME));
            let over = one.step("Calculator");
            if starting {
                assert!(over.is_none(), "the app is starting: wait for how it ends");
            } else {
                assert!(matches!(over, Some(Err((NotOpened::Declined, _)))));
            }
        }
    }
}
