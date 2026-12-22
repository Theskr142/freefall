//! The question window of the tray: what it shows, and when a send the person
//! asked for goes out by itself. OS-neutral and tested on any OS; the window
//! is in `win::ask_window`.
//!
//! The client prints each question (`freefall_client_core::ask`) and reads it
//! aloud. A yes comes from the person's voice or the window's button. Only a
//! send they asked for counts down to a yes, and only while they can stop it:
//! they see the window, or they heard the whole line and the microphone is on.
//! Whatever is not known counts as no.

use std::time::{Duration, Instant};

use freefall_client_core::ask::{CHANGED, FAILED, OVER};
use freefall_client_core::spoken::{LISTENING, NOT_READ};

/// A yes on the button counts once the window was in sight this long, so a
/// click meant for what was there before is none.
const BEFORE_YES: Duration = Duration::from_millis(700);
/// After its yes a send can still be stopped here for this long, or until it
/// is over: the brain may have to look at a slow app again first.
const AFTER_YES: Duration = Duration::from_millis(1500);
/// Nothing said that it is over.
const LONGEST_SENDING: Duration = Duration::from_secs(30);
/// Covered for this long, the window says why its yes does not work.
const COVERED: Duration = Duration::from_secs(1);
/// How often [`Question::tick`] is called. A longer gap (the PC slept) counts
/// as no more than two of them.
pub const TICK: Duration = Duration::from_millis(100);

/// A line of the client about a question.
#[derive(Debug, Clone, PartialEq)]
pub enum Line<'a> {
    /// A question opened. `wait`: the person asked for this send, so it goes
    /// after so many seconds unless they stop it.
    Opened {
        id: &'a str,
        wait: Option<u64>,
        text: &'a str,
    },
    /// It closed. None: without an answer from here. The brain may have heard
    /// a yes itself, so nobody can tell.
    Closed { id: &'a str, yes: Option<bool> },
    /// The voice is done and the microphone is on.
    Listening,
    /// The microphone is off, or there is no voice.
    Off,
    /// Only that there is a question was read, not its words.
    NotRead,
    /// A step that could not even be asked about.
    Told(&'a str),
    /// After a yes: the app changed first, so nothing was sent.
    Changed(&'a str),
    /// After a yes: the step was refused, or stopped halfway.
    Failed(&'a str),
    /// After a yes: the step ran.
    Over,
}

pub fn read(line: &str) -> Option<Line<'_>> {
    let (word, rest) = line.split_once(' ')?;
    match word {
        "answer:" if line == LISTENING => Some(Line::Listening),
        "answer:" if line == NOT_READ => Some(Line::NotRead),
        "answer:" => Some(Line::Off),
        "told" => Some(Line::Told(rest)),
        "changed" if line == CHANGED => Some(Line::Changed(rest)),
        "failed" if line == FAILED => Some(Line::Failed(rest)),
        "over" if line == OVER => Some(Line::Over),
        "asked" => {
            let (id, how) = rest.split_once(' ')?;
            let yes = match how {
                "yes" => Some(true),
                "no" => Some(false),
                _ => None,
            };
            Some(Line::Closed { id, yes })
        }
        "ask" | "goes" => {
            let (id, rest) = rest.split_once(' ')?;
            let (seconds, mut text) = rest.split_once(' ')?;
            seconds.parse::<u64>().ok()?;
            let mut wait = None;
            if word == "goes" {
                let (count, words) = text.split_once(' ')?;
                wait = Some(count.parse().ok()?);
                text = words;
            }
            Some(Line::Opened { id, wait, text })
        }
        _ => None,
    }
}

/// The line for the tray's log.
pub fn log(line: &str) -> String {
    match read(line) {
        Some(Line::Opened { wait: None, text, .. }) => format!("Freefall asks: {text}"),
        Some(Line::Opened { text, .. }) => format!("Freefall goes ahead unless you stop it: {text}"),
        Some(Line::Closed { yes: Some(true), .. }) => "The answer was yes.".into(),
        Some(Line::Closed { yes: Some(false), .. }) => "The answer was no, so Freefall did not do it.".into(),
        Some(Line::Closed { yes: None, .. }) => "The question is closed.".into(),
        Some(Line::Listening) => "The microphone is on for your answer.".into(),
        Some(Line::Told(text) | Line::Changed(text) | Line::Failed(text)) => text.into(),
        Some(Line::Over) => "That step is over.".into(),
        _ => line.into(),
    }
}

/// What the person can do with the window now.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Sight {
    /// The whole window is in front of them.
    pub seen: bool,
    /// The pointer or the keyboard is in it.
    pub touched: bool,
}

/// What the tray does next.
#[derive(Debug, Clone, PartialEq)]
pub enum Act {
    Nothing,
    /// This line goes to the client.
    Tell(String),
    /// The send may be on its way: stop the task.
    Stop,
    /// The window goes.
    Close,
}

pub struct Question {
    id: String,
    pub text: String,
    wait: Option<Duration>,
    /// Still read aloud: whoever listens does not know all of it yet.
    reading: bool,
    /// Its words are only on the screen.
    unread: bool,
    listening: bool,
    in_sight: Duration,
    out_of_sight: Duration,
    counted: Duration,
    last: Instant,
    /// When its yes was given.
    yes: Option<Instant>,
    /// The step with that yes ran, or could not.
    over: bool,
}

impl Question {
    pub fn new(id: &str, wait: Option<u64>, text: &str, now: Instant) -> Self {
        Question {
            id: id.into(),
            text: text.into(),
            wait: wait.map(Duration::from_secs),
            reading: true,
            unread: false,
            listening: false,
            in_sight: Duration::ZERO,
            out_of_sight: Duration::ZERO,
            counted: Duration::ZERO,
            last: now,
            yes: None,
            over: false,
        }
    }

    /// The client said that the step with the yes is over.
    pub fn over(&mut self) {
        self.over = self.yes.is_some();
    }

    /// What the client said about its voice and its microphone.
    pub fn voice(&mut self, line: &Line) {
        self.listening = *line == Line::Listening;
        self.unread |= *line == Line::NotRead;
        self.reading = false;
    }

    /// Another line said that the question with this ID closed.
    pub fn closed(&mut self, id: &str, yes: bool, now: Instant) -> Act {
        if id != self.id {
            return Act::Nothing;
        }
        if yes && self.wait.is_some() {
            self.yes.get_or_insert(now);
            return Act::Nothing;
        }
        Act::Close
    }

    pub fn tick(&mut self, sight: Sight, now: Instant) -> Act {
        let passed = now.saturating_duration_since(self.last).min(2 * TICK);
        self.last = now;
        if let Some(at) = self.yes {
            let since = now.saturating_duration_since(at);
            let gone = since >= if self.over { AFTER_YES } else { LONGEST_SENDING };
            return if gone { Act::Close } else { Act::Nothing };
        }
        (self.in_sight, self.out_of_sight) = if sight.seen {
            (self.in_sight + passed, Duration::ZERO)
        } else {
            (Duration::ZERO, self.out_of_sight + passed)
        };
        let Some(wait) = self.wait else { return Act::Nothing };
        if sight.touched || self.reading || !self.heard() && !sight.seen {
            return Act::Nothing;
        }
        self.counted += passed;
        if self.counted < wait {
            return Act::Nothing;
        }
        self.yes = Some(now);
        Act::Tell(format!("answer {} yes", self.id))
    }

    /// Whoever listens knows all of it and can stop it.
    fn heard(&self) -> bool {
        self.listening && !self.unread
    }

    /// The button that says yes works now.
    pub fn yes_works(&self) -> bool {
        self.yes.is_none() && self.in_sight >= BEFORE_YES
    }

    pub fn press(&mut self, yes: bool, now: Instant) -> Act {
        match (yes, self.yes) {
            (true, None) if self.yes_works() => {
                self.yes = Some(now);
                Act::Tell(format!("answer {} yes", self.id))
            }
            (true, _) => Act::Nothing,
            (false, None) => Act::Tell(format!("answer {} no", self.id)),
            (false, Some(_)) => Act::Stop,
        }
    }

    /// The line above the text, and the names of the two buttons.
    pub fn words(&self) -> (String, &'static str, &'static str) {
        let covered = self.out_of_sight >= COVERED;
        const COVERS: &str = "Another window covers a part of this one.";
        let Some(wait) = self.wait else {
            let yes = "Yes, do it";
            let say = "Freefall asks. Say yes or no, or press a button. No ends the task.";
            let covered = covered.then(|| format!("{COVERS} Say yes or no, or move it away to press \"{yes}\"."));
            return (covered.unwrap_or_else(|| say.into()), yes, "No");
        };
        let head = if self.yes.is_some() {
            "Sending.".into()
        } else if covered && !self.heard() {
            format!("{COVERS} Move it away to press \"Send now\".")
        } else {
            let left = wait.saturating_sub(self.counted).as_secs_f32().ceil() as u64;
            format!("Freefall sends this in {left} s, as you asked. Say no or press Cancel to stop it.")
        };
        (head, "Send now", "Cancel")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SEEN: Sight = Sight {
        seen: true,
        touched: false,
    };
    const HIDDEN: Sight = Sight {
        seen: false,
        touched: false,
    };
    const TOUCHED: Sight = Sight {
        seen: true,
        touched: true,
    };

    /// A clock that ticks as the tray does.
    struct Clock(Question, Instant);

    impl Clock {
        fn new(wait: Option<u64>) -> Self {
            let now = Instant::now();
            Clock(Question::new("k_1", wait, "press #1 (button \"Send\")", now), now)
        }
        /// The first thing to do within so many ticks, and after how many.
        fn run(&mut self, sight: Sight, ticks: u32) -> Option<(u32, Act)> {
            (1..=ticks).find_map(|n| {
                self.1 += TICK;
                let act = self.0.tick(sight, self.1);
                (act != Act::Nothing).then_some((n, act))
            })
        }
    }

    fn yes() -> Act {
        Act::Tell("answer k_1 yes".into())
    }

    #[test]
    fn the_clients_lines_are_read_and_others_are_not() {
        let opened = |id, wait, text| Some(Line::Opened { id, wait, text });
        assert_eq!(read("ask k_1 55 press #1"), opened("k_1", None, "press #1"));
        assert_eq!(
            read("goes k_1 55 3 In \"Dana\": Hi"),
            opened("k_1", Some(3), "In \"Dana\": Hi")
        );
        assert_eq!(
            read("asked k_1 yes"),
            Some(Line::Closed {
                id: "k_1",
                yes: Some(true)
            })
        );
        assert_eq!(
            read("asked k_1 no"),
            Some(Line::Closed {
                id: "k_1",
                yes: Some(false)
            })
        );
        assert_eq!(read("asked k_1 gone"), Some(Line::Closed { id: "k_1", yes: None }));
        assert_eq!(read("answer: listening"), Some(Line::Listening));
        assert_eq!(read("answer: on the screen only"), Some(Line::NotRead));
        for line in ["answer: microphone off", "answer: no voice."] {
            assert_eq!(read(line), Some(Line::Off), "{line}");
        }
        assert_eq!(
            read("told Press Send yourself."),
            Some(Line::Told("Press Send yourself."))
        );
        assert!(matches!(read(CHANGED), Some(Line::Changed(text)) if text.starts_with("The app changed")));
        assert!(matches!(read(FAILED), Some(Line::Failed(text)) if text.ends_with("did not finish.")));
        assert_eq!(read(OVER), Some(Line::Over));
        for line in [
            "say: ask k_1 55 press #1",
            "changed the file",
            "failed it",
            "over it",
            "ask k_1 soon press #1",
            "goes k_1 55 now Hi",
            "goes k_1 55 3",
            "ask",
            "",
        ] {
            assert_eq!(read(line), None, "{line}");
        }
    }

    #[test]
    fn the_log_has_the_words_and_not_the_clients_line() {
        for (line, words) in [
            ("ask k_1 55 press #1", "Freefall asks: press #1"),
            ("goes k_1 55 3 Hi", "Freefall goes ahead unless you stop it: Hi"),
            ("asked k_1 yes", "The answer was yes."),
            ("asked k_1 no", "The answer was no, so Freefall did not do it."),
            // The brain heard the answer itself, and it may have been a yes.
            ("asked k_1 gone", "The question is closed."),
            ("told Press Send yourself.", "Press Send yourself."),
            ("answer: microphone off", "answer: microphone off"),
        ] {
            assert_eq!(log(line), words);
        }
    }

    #[test]
    fn only_a_send_the_person_asked_for_goes_by_itself() {
        let mut asked = Clock::new(None);
        asked.0.voice(&Line::Listening);
        assert_eq!(asked.run(SEEN, 1000), None);
        let mut goes = Clock::new(Some(3));
        goes.0.voice(&Line::Listening);
        assert_eq!(goes.run(SEEN, 1000), Some((30, yes())));
        // Once, and the window stays to stop it: until it is over, and not
        // for good when nobody says so.
        assert_eq!(goes.0.press(false, goes.1), Act::Stop);
        assert_eq!(goes.run(SEEN, 1000), Some((300, Act::Close)));
        let mut goes = Clock::new(Some(3));
        goes.0.over();
        goes.0.voice(&Line::Listening);
        assert_eq!(goes.run(SEEN, 1000), Some((30, yes())));
        assert_eq!(goes.run(SEEN, 100), None, "the one before was over, not this");
        goes.0.over();
        assert_eq!(goes.run(SEEN, 100), Some((1, Act::Close)));
        // A moment at least, also when the app is fast.
        let mut goes = Clock::new(Some(3));
        goes.0.voice(&Line::Listening);
        goes.run(SEEN, 1000);
        goes.0.over();
        assert_eq!(goes.run(SEEN, 100), Some((15, Act::Close)));
    }

    #[test]
    fn nothing_goes_while_nobody_can_stop_it() {
        // Not read to its end yet, also in sight.
        assert_eq!(Clock::new(Some(3)).run(SEEN, 1000), None);
        // Not read out, and the window is covered or the PC is locked.
        let mut covered = Clock::new(Some(3));
        covered.0.voice(&Line::Off);
        assert_eq!(covered.run(HIDDEN, 1000), None);
        assert_eq!(covered.run(SEEN, 1000), Some((30, yes())), "in sight again");
        // Only that there is a question was read: nobody knows what goes.
        let mut unread = Clock::new(Some(3));
        unread.0.voice(&Line::NotRead);
        unread.0.voice(&Line::Listening);
        assert_eq!(unread.run(HIDDEN, 1000), None);
        assert_eq!(unread.run(SEEN, 1000), Some((30, yes())));
        // Heard to its end: the voice can stop it.
        let mut heard = Clock::new(Some(3));
        heard.0.voice(&Line::Listening);
        assert_eq!(heard.run(HIDDEN, 20), None);
        heard.0.voice(&Line::Off); // the microphone broke
        assert_eq!(heard.run(HIDDEN, 1000), None);
    }

    #[test]
    fn the_count_stands_still_while_the_person_is_in_the_window() {
        let mut goes = Clock::new(Some(3));
        goes.0.voice(&Line::Listening);
        assert_eq!(goes.run(SEEN, 29), None);
        assert_eq!(goes.run(TOUCHED, 1000), None);
        assert_eq!(goes.run(SEEN, 1), Some((1, yes())));
    }

    #[test]
    fn a_pc_that_slept_does_not_count_the_time() {
        let mut goes = Clock::new(Some(3));
        goes.0.voice(&Line::Listening);
        goes.1 += Duration::from_secs(3600);
        assert_eq!(goes.0.tick(SEEN, goes.1), Act::Nothing);
        assert_eq!(goes.run(SEEN, 1000), Some((28, yes())));
    }

    #[test]
    fn a_click_that_came_too_early_is_no_yes() {
        let mut asked = Clock::new(None);
        assert_eq!(asked.0.press(true, asked.1), Act::Nothing);
        asked.run(SEEN, 6);
        assert_eq!(asked.0.press(true, asked.1), Act::Nothing);
        asked.run(HIDDEN, 1); // covered for a moment: from the start
        asked.run(SEEN, 6);
        assert!(!asked.0.yes_works());
        asked.run(SEEN, 1);
        assert_eq!(asked.0.press(true, asked.1), yes());
        assert_eq!(asked.0.press(true, asked.1), Act::Nothing, "one yes");
        // No always works.
        assert_eq!(
            Clock::new(None).0.press(false, asked.1),
            Act::Tell("answer k_1 no".into())
        );
    }

    #[test]
    fn it_closes_when_the_question_does() {
        let mut asked = Clock::new(None);
        assert_eq!(asked.0.closed("k_0", false, asked.1), Act::Nothing, "an older one");
        for yes in [true, false] {
            assert_eq!(asked.0.closed("k_1", yes, asked.1), Act::Close);
        }
        let mut goes = Clock::new(Some(3));
        assert_eq!(goes.0.closed("k_1", false, goes.1), Act::Close);
        assert_eq!(
            goes.0.closed("k_1", true, goes.1),
            Act::Nothing,
            "it can still be stopped"
        );
        assert_eq!(goes.0.words().0, "Sending.");
        goes.0.over();
        assert_eq!(goes.run(SEEN, 1000), Some((15, Act::Close)));
    }

    #[test]
    fn the_window_says_what_happens() {
        let mut goes = Clock::new(Some(3));
        goes.0.voice(&Line::Listening);
        assert!(goes.0.words().0.contains("sends this in 3 s"));
        goes.run(SEEN, 11);
        assert!(goes.0.words().0.contains("sends this in 2 s"));
        assert_eq!(goes.0.words().2, "Cancel");
        let (head, yes, no) = Clock::new(None).0.words();
        assert!(head.contains("Say yes or no"));
        assert_eq!((yes, no), ("Yes, do it", "No"));
        // Yes is grey under another window: say why, not at once.
        for wait in [None, Some(3)] {
            let mut covered = Clock::new(wait);
            covered.0.voice(&Line::Off);
            covered.run(HIDDEN, 5);
            assert!(!covered.0.words().0.contains("covers a part"));
            covered.run(HIDDEN, 6);
            assert!(covered.0.words().0.contains("covers a part"));
            covered.run(SEEN, 1);
            assert!(!covered.0.words().0.contains("covers a part"));
        }
    }
}
