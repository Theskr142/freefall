//! The brain's question read aloud, and the microphone open for its answer.
//! The brain decides what an answer is; here is only when to read, when to
//! listen and when to stop. The microphone is never on while Freefall speaks,
//! so its own voice is no answer. Whatever fails, the question stays on the
//! screen and can be answered there.

use std::time::{Duration, Instant};

use crate::voice::AudioSource;

/// Reads a line aloud on this computer. Dropping it stops the voice.
pub trait Reader {
    /// Start to read `text`; it does not wait for the end.
    fn read(&mut self, text: &str) -> Result<(), String>;
    /// Whether it still speaks. An error: it could not be heard.
    fn reading(&mut self) -> Result<bool, String>;
    fn hush(&mut self);
}

/// Opens the microphone, once for every answer.
pub type OpenAnswerMic = Box<dyn FnMut() -> Result<AudioSource, String>>;

/// From the last word to the microphone, so the room is quiet again.
const PAUSE: Duration = Duration::from_millis(300);
/// A line takes a few seconds: a voice that never ends is broken.
const MAX_READING: Duration = Duration::from_secs(20);
/// The longest line read aloud, in characters. A longer one is on the screen.
const MAX_LINE: usize = 200;

pub const LISTENING: &str = "answer: listening";
pub const MICROPHONE_OFF: &str = "answer: microphone off";
/// Only that there is a question was read: it has to be seen.
pub const NOT_READ: &str = "answer: on the screen only";
const ON_SCREEN: &str = "Freefall has a question. It is on the screen.";

/// What the run does next, in this order.
#[derive(Debug, Clone, PartialEq)]
pub enum Do {
    /// The microphone is open for the question with this ID.
    Listen(String),
    Audio(Vec<i16>),
    /// The microphone is closed again.
    End,
    /// A line for the launcher.
    Show(String),
}

enum State {
    /// Nothing to do for this question any more.
    Off,
    Reading(Instant),
    /// It was read; the microphone opens then.
    Pause(Instant),
    Listening(AudioSource),
}

pub struct Answers {
    reader: Box<dyn Reader>,
    open: OpenAnswerMic,
    id: Option<String>,
    state: State,
    /// The brain cannot hear answers: questions are only read.
    unheard: bool,
}

impl Answers {
    pub fn new(reader: Box<dyn Reader>, open: OpenAnswerMic) -> Self {
        Answers {
            reader,
            open,
            id: None,
            state: State::Off,
            unheard: false,
        }
    }

    /// Whether it needs the next [`Answers::step`] soon.
    pub fn busy(&self) -> bool {
        !matches!(self.state, State::Off)
    }

    pub fn listening(&self) -> bool {
        matches!(self.state, State::Listening(_))
    }

    /// Call often. `question`: the open one, its ID and its [`line`]. `hint`:
    /// what the brain said since the last call, when the answer it heard was
    /// not enough.
    pub fn step(&mut self, question: Option<(&str, &str)>, hint: Option<&str>, now: Instant) -> Vec<Do> {
        let mut todo = Vec::new();
        if self.id.as_deref() != question.map(|(id, _)| id) {
            self.quiet(&mut todo);
            self.id = question.map(|(id, _)| id.to_string());
            if let Some((_, line)) = question {
                self.read(line, now, &mut todo);
            }
            return todo;
        }
        let Some(id) = self.id.clone() else { return todo };
        if let (State::Listening(_), Some(hint)) = (&self.state, hint) {
            self.quiet(&mut todo);
            self.read(hint, now, &mut todo);
            return todo;
        }
        match &mut self.state {
            State::Off => {}
            State::Reading(since) => match self.reader.reading() {
                Ok(true) if now.saturating_duration_since(*since) < MAX_READING => {}
                Ok(true) => self.fail("the voice did not end.", &mut todo),
                Ok(false) if self.unheard => {
                    self.state = State::Off;
                    todo.push(Do::Show(MICROPHONE_OFF.into()));
                }
                Ok(false) => self.state = State::Pause(now + PAUSE),
                Err(e) => self.fail(&e, &mut todo),
            },
            State::Pause(until) if now < *until => {}
            State::Pause(_) => match (self.open)() {
                Ok(mic) => {
                    self.state = State::Listening(mic);
                    todo.push(Do::Listen(id));
                    todo.push(Do::Show(LISTENING.into()));
                }
                Err(e) => self.fail(&e, &mut todo),
            },
            State::Listening(mic) => match mic() {
                Ok(chunk) => {
                    if !chunk.samples.is_empty() {
                        todo.push(Do::Audio(chunk.samples));
                    }
                    if chunk.done {
                        self.quiet(&mut todo);
                    }
                }
                Err(e) => self.fail(&e, &mut todo),
            },
        }
        todo
    }

    /// The brain cannot hear answers, and says `why`: the microphone stays
    /// closed from now on, for the later questions too.
    pub fn give_up(&mut self, why: &str) -> Vec<Do> {
        let mut todo = Vec::new();
        self.unheard = true;
        self.quiet(&mut todo);
        todo.push(Do::Show(format!("answer: {why}")));
        todo
    }

    /// No spoken answer to this question.
    fn fail(&mut self, why: &str, todo: &mut Vec<Do>) {
        self.quiet(todo);
        todo.push(Do::Show(format!("answer: {why} Answer on the screen.")));
    }

    fn read(&mut self, text: &str, now: Instant, todo: &mut Vec<Do>) {
        if text == ON_SCREEN {
            todo.push(Do::Show(NOT_READ.into()));
        }
        match self.reader.read(text) {
            Ok(()) => self.state = State::Reading(now),
            Err(e) => self.fail(&e, todo),
        }
    }

    /// Voice and microphone off. The brain always hears that the sound ended:
    /// until then what comes in belongs to the question.
    fn quiet(&mut self, todo: &mut Vec<Do>) {
        match std::mem::replace(&mut self.state, State::Off) {
            State::Listening(mic) => {
                drop(mic);
                todo.push(Do::End);
                todo.push(Do::Show(MICROPHONE_OFF.into()));
            }
            State::Reading(_) => self.reader.hush(),
            State::Pause(_) | State::Off => {}
        }
    }
}

impl Drop for Answers {
    fn drop(&mut self) {
        self.reader.hush();
    }
}

/// The question as one short spoken line: a press or a click on a named thing
/// (`press #12 (button "Send")`), or on a key, and for a send the box and its
/// words (`, Message Sarah: "I am late"`). For everything else only that there
/// is a question: a typed text can be long, or a password. `goes_ahead`: the
/// person asked for this send, so only a no is needed. In a browser the page
/// matters more than the app, so it is only on the screen.
pub fn line(text: &str, app: &str, goes_ahead: bool) -> String {
    said(text, app, goes_ahead)
        .filter(|_| is_name(app) && !is_browser(app))
        .filter(|s| s.chars().count() <= MAX_LINE)
        .unwrap_or_else(|| ON_SCREEN.into())
}

/// Only letters every voice reads: an English one skips Hebrew, Arabic or
/// Chinese and does not say so.
fn readable(text: &str) -> bool {
    let latin = |c: char| c < '\u{250}' || matches!(c, '\u{1e00}'..='\u{1eff}');
    text.chars().all(|c| latin(c) || !c.is_alphanumeric())
}

/// A name that is read in full, and that cannot sound like the end of the
/// question ("Cancel. Okay? Now").
fn is_name(name: &str) -> bool {
    let mut before_the_last = name.split_whitespace().rev().skip(1);
    has_words(name) && !before_the_last.any(|w| w.contains(['.', '?', '!']))
}

fn is_browser(app: &str) -> bool {
    const BROWSERS: [&str; 10] = [
        "arc", "brave", "browser", "chrome", "chromium", "edge", "firefox", "msedge", "opera", "vivaldi",
    ];
    app.to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .any(|w| BROWSERS.contains(&w))
}

/// Words that sound like something: "...", an icon or an emoji alone may not.
fn has_words(text: &str) -> bool {
    readable(text) && text.chars().any(char::is_alphanumeric)
}

fn said(text: &str, app: &str, goes_ahead: bool) -> Option<String> {
    // Where the command ends: at its button's name, or after the key.
    let (command, message) = match text.split_once("\"), ") {
        Some((command, message)) => (format!("{command}\")"), Some(message)),
        None if text.contains(" #") => (text.to_string(), None),
        None => match text.split_once(", ") {
            Some((command, message)) => (command.to_string(), Some(message)),
            None => (text.to_string(), None),
        },
    };
    let what = what(&command)?;
    let Some(message) = message else {
        return (!goes_ahead).then(|| format!("Freefall wants to {what} in {app}. Okay?"));
    };
    // The box and all its words. A long text comes only with its start. With
    // the same mark in the words nobody can tell where they begin.
    let (to, words) = message.strip_suffix('"')?.split_once(": \"")?;
    if to.contains('"') || words.contains(": \"") || !is_name(to) || !has_words(words) {
        return None;
    }
    let words = words.trim_end_matches('.');
    Some(if goes_ahead {
        format!("Freefall sends this in {app}. {to}: {words}. Say no to stop it.")
    } else {
        format!("Freefall wants to {what} in {app}. {to}: {words}. Okay?")
    })
}

fn what(text: &str) -> Option<String> {
    let (verb, rest) = text.split_once(' ')?;
    if !matches!(verb, "press" | "click") {
        return None;
    }
    let Some(numbered) = rest.strip_prefix('#') else {
        let key = |c: char| c.is_ascii_alphanumeric() || matches!(c, '+' | '_');
        // `click 100 200` says nothing; `press ctrl+w` does.
        return (verb == "press" && rest.len() <= 30 && rest.chars().all(key)).then(|| format!("press {rest}"));
    };
    // 12 (button "Send") or 12 (button "OK" in dialog "Delete 3 files?")
    let (_, named) = numbered.split_once(" (")?;
    let mut parts = named.strip_suffix("\")")?.split('"');
    let (role, name, between, dialog, more) = (parts.next()?, parts.next()?, parts.next(), parts.next(), parts.next());
    // `button in "Message actions"`: the name is not the button's.
    if role.ends_with(" in ") || !is_name(name) || name.contains('\\') || more.is_some() {
        return None;
    }
    match (between, dialog) {
        (None, None) => Some(format!("press {name}")),
        (Some(" in dialog "), Some(d)) if is_name(d) && !d.contains('\\') => {
            Some(format!("press {name}, in the box {d},"))
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::voice::Chunk;
    use std::cell::RefCell;
    use std::rc::Rc;

    /// What the voice and the microphone did, and what they do next.
    #[derive(Default)]
    struct Room {
        log: Vec<String>,
        speaking: bool,
        voice: Option<&'static str>,
        mic: Option<&'static str>,
    }
    type Shared = Rc<RefCell<Room>>;

    struct Voice(Shared);
    impl Reader for Voice {
        fn read(&mut self, text: &str) -> Result<(), String> {
            let mut room = self.0.borrow_mut();
            room.log.push(format!("read {text}"));
            room.speaking = true;
            Ok(())
        }
        fn reading(&mut self) -> Result<bool, String> {
            let room = self.0.borrow();
            room.voice.map_or(Ok(room.speaking), |e| Err(e.into()))
        }
        fn hush(&mut self) {
            let mut room = self.0.borrow_mut();
            room.speaking = false;
            room.log.push("hush".into());
        }
    }

    /// The microphone: closed again when it is dropped.
    struct Open(Shared);
    impl Drop for Open {
        fn drop(&mut self) {
            self.0.borrow_mut().log.push("mic closed".into());
        }
    }

    fn answers() -> (Answers, Shared) {
        let room: Shared = Rc::default();
        let (voice, mic) = (room.clone(), room.clone());
        let open: OpenAnswerMic = Box::new(move || {
            assert!(!mic.borrow().speaking, "the microphone never hears Freefall");
            mic.borrow_mut().log.push("mic open".into());
            let on = Open(mic.clone());
            Ok(Box::new(move || match on.0.borrow().mic {
                Some(e) => Err(e.into()),
                None => Ok(Chunk {
                    samples: vec![7; 480],
                    done: false,
                }),
            }))
        });
        (Answers::new(Box::new(Voice(voice)), open), room)
    }

    const Q: Option<(&str, &str)> = Some(("k_1", "Send it?"));
    const MS: Duration = Duration::from_millis(1);

    fn show(text: &str) -> Do {
        Do::Show(text.into())
    }

    /// To the open microphone.
    fn listening(a: &mut Answers, room: &Shared, now: Instant) -> Instant {
        assert_eq!(a.step(Q, None, now), []);
        room.borrow_mut().speaking = false;
        assert_eq!(a.step(Q, None, now + MS), []);
        assert_eq!(a.step(Q, None, now + PAUSE), []);
        let now = now + PAUSE + MS;
        assert_eq!(a.step(Q, None, now), [Do::Listen("k_1".into()), show(LISTENING)]);
        now
    }

    #[test]
    fn it_reads_then_listens_and_closes_with_the_question() {
        let (mut a, room) = answers();
        let now = Instant::now();
        assert_eq!(a.step(None, None, now), []);
        assert!(!a.busy());
        a.step(Q, None, now);
        for t in 1..10 {
            assert_eq!(a.step(Q, None, now + t * 100 * MS), [], "still speaking");
        }
        assert_eq!(room.borrow().log, ["read Send it?"]);
        let (mut a, room) = answers();
        let now = listening(&mut a, &room, now);
        assert!(a.busy());
        assert_eq!(a.step(Q, None, now), [Do::Audio(vec![7; 480])]);
        assert_eq!(a.step(None, None, now), [Do::End, show(MICROPHONE_OFF)]);
        assert_eq!(room.borrow().log, ["read Send it?", "mic open", "mic closed"]);
        assert!(!a.busy());
        assert_eq!(a.step(None, None, now), []);
    }

    #[test]
    fn a_hint_is_read_with_the_microphone_off_and_then_it_listens_again() {
        let (mut a, room) = answers();
        let start = Instant::now();
        assert_eq!(a.step(Q, Some("said before the question"), start), []);
        assert_eq!(a.step(Q, Some("said while it reads"), start), []);
        room.borrow_mut().speaking = false;
        a.step(Q, None, start);
        a.step(Q, None, start + PAUSE);
        let now = start + PAUSE;
        let off = [Do::End, show(MICROPHONE_OFF)];
        assert_eq!(a.step(Q, Some("Say delete it."), now), off);
        assert_eq!(a.step(Q, None, now), []);
        room.borrow_mut().speaking = false;
        a.step(Q, None, now);
        assert_eq!(a.step(Q, None, now + PAUSE)[0], Do::Listen("k_1".into()));
        assert_eq!(
            room.borrow().log,
            [
                "read Send it?",
                "mic open",
                "mic closed",
                "read Say delete it.",
                "mic open"
            ]
        );
    }

    #[test]
    fn the_next_question_starts_over() {
        let (mut a, room) = answers();
        let now = listening(&mut a, &room, Instant::now());
        let next = Some(("k_2", "Delete it?"));
        assert_eq!(a.step(next, None, now), [Do::End, show(MICROPHONE_OFF)]);
        // Answered on the screen while it still reads.
        assert_eq!(a.step(None, None, now), []);
        assert_eq!(
            room.borrow().log,
            ["read Send it?", "mic open", "mic closed", "read Delete it?", "hush"]
        );
    }

    #[test]
    fn whatever_fails_the_question_stays_on_the_screen() {
        // The voice, before anything was heard.
        let (mut a, room) = answers();
        let now = Instant::now();
        a.step(Q, None, now);
        room.borrow_mut().voice = Some("no speaker.");
        assert_eq!(
            a.step(Q, None, now),
            [show("answer: no speaker. Answer on the screen.")]
        );
        assert_eq!(a.step(Q, None, now + MAX_READING), [], "said once");
        // A voice that never ends.
        let (mut a, _room) = answers();
        a.step(Q, None, now);
        assert_eq!(
            a.step(Q, None, now + MAX_READING),
            [show("answer: the voice did not end. Answer on the screen.")]
        );
        // The microphone, unplugged in the middle.
        let (mut a, room) = answers();
        let now = listening(&mut a, &room, now);
        room.borrow_mut().mic = Some("unplugged.");
        assert_eq!(
            a.step(Q, None, now),
            [
                Do::End,
                show(MICROPHONE_OFF),
                show("answer: unplugged. Answer on the screen.")
            ]
        );
        assert_eq!(a.step(Q, Some("a hint"), now), []);
        // The next question tries again.
        assert_eq!(a.step(Some(("k_2", "Go?")), None, now), []);
        assert_eq!(room.borrow().log.last().unwrap(), "read Go?");
        drop(a);
        assert_eq!(room.borrow().log.last().unwrap(), "hush");
    }

    #[test]
    fn a_brain_that_cannot_hear_gets_no_more_sound() {
        let (mut a, room) = answers();
        let now = listening(&mut a, &room, Instant::now());
        let off = [Do::End, show(MICROPHONE_OFF), show("answer: Type it.")];
        assert_eq!(a.give_up("Type it."), off);
        for id in ["k_2", "k_3"] {
            let next = Some((id, "Delete it?"));
            assert_eq!(a.step(next, None, now), []);
            room.borrow_mut().speaking = false;
            assert_eq!(a.step(next, None, now), [show(MICROPHONE_OFF)], "read to its end");
            for t in 1..5 {
                assert_eq!(a.step(next, None, now + t * PAUSE), []);
            }
            assert!(!a.busy());
        }
        assert_eq!(
            room.borrow().log,
            [
                "read Send it?",
                "mic open",
                "mic closed",
                "read Delete it?",
                "read Delete it?"
            ]
        );
    }

    #[test]
    fn the_line_says_the_action_or_that_there_is_a_question() {
        for (text, want) in [
            (
                "press #12 (button \"Send\")",
                "Freefall wants to press Send in Outlook. Okay?",
            ),
            ("press ctrl+w", "Freefall wants to press ctrl+w in Outlook. Okay?"),
            (
                "press #2 (button \"OK\" in dialog \"Delete 3 files?\")",
                "Freefall wants to press OK, in the box Delete 3 files?, in Outlook. Okay?",
            ),
            // Never read aloud: typed text, a place, a held key, a name with a quote in it.
            ("type #7 \"hunter2\" (field \"Password\")", ON_SCREEN),
            ("type \"hello\"", ON_SCREEN),
            ("click 100 200", ON_SCREEN),
            ("press #12", ON_SCREEN),
            ("press #12 (button \"\")", ON_SCREEN),
            ("press #12 (button in \"Message actions\")", ON_SCREEN),
            ("press #12 (button \"Send\") (held: shift)", ON_SCREEN),
            ("press #12 (button \"Say \\\"hi\\\"\")", ON_SCREEN),
            ("open \"notes.txt\"", ON_SCREEN),
            ("", ON_SCREEN),
        ] {
            assert_eq!(line(text, "Outlook", false), want, "{text}");
            assert_eq!(line(text, "Outlook", true), ON_SCREEN, "no message to read: {text}");
        }
        let long = format!("press #1 (button \"{}\")", "a".repeat(200));
        assert_eq!(line(&long, "Outlook", false), ON_SCREEN);
    }

    #[test]
    fn a_send_is_read_with_its_box_and_all_its_words() {
        let send = "press #12 (button \"Send\"), Message Sarah: \"I am late, sorry.\"";
        assert_eq!(
            line(send, "Slack", false),
            "Freefall wants to press Send in Slack. Message Sarah: I am late, sorry. Okay?"
        );
        assert_eq!(
            line(send, "Slack", true),
            "Freefall sends this in Slack. Message Sarah: I am late, sorry. Say no to stop it."
        );
        assert_eq!(
            line("press enter, Sarah: \"on my way\"", "Slack", false),
            "Freefall wants to press enter in Slack. Sarah: on my way. Okay?"
        );
        let long = format!("press #12 (button \"Send\"), Sarah: \"{}\"", "word ".repeat(50));
        for text in [
            // Not all of it, or not to be told apart.
            "press #12 (button \"Send\"), Sarah: a long text that starts with \"Dear all\"",
            "press #12 (button \"Send\"), \"Sarah\": \"hi\"",
            "press #12 (button \"Send\"), Sarah",
            "press #12 (button \"Send\"), Sarah: \"\"",
            "press #12 (button \"Send\") (held: shift), Sarah: \"hi\"",
            "type \"a\", Sarah: \"hi\"",
            &long,
        ] {
            assert_eq!(line(text, "Slack", false), ON_SCREEN, "{text}");
            assert_eq!(line(text, "Slack", true), ON_SCREEN, "{text}");
        }
    }

    #[test]
    fn what_a_voice_skips_or_blurs_is_only_on_the_screen() {
        let press = |name: &str| format!("press #4 (button \"{name}\")");
        let send = |to: &str, words: &str| format!("press #12 (button \"Send\"), {to}: \"{words}\"");
        for name in [
            "Senden",
            "Envoyé",
            "Gönder",
            "Đồng ý",
            "Save As...",
            "Delete 3 files?",
            "v1.2",
            "Send 👍",
        ] {
            assert!(line(&press(name), "Paint.NET", false).contains(name), "{name}");
        }
        for name in [
            "שלח",
            "إرسال",
            "Отправить",
            "发送",
            "OK שלח",
            "Cancel in Outlook. Okay? Now",
            "\u{2715}",
            "\u{e10f}",
            "👍",
            "...",
        ] {
            assert_eq!(line(&press(name), "Outlook", false), ON_SCREEN, "{name}");
            assert_eq!(line(&press("Send"), name, false), ON_SCREEN, "{name}");
            let dialog = format!("press #2 (button \"OK\" in dialog \"{name}\")");
            assert_eq!(line(&dialog, "Outlook", false), ON_SCREEN, "{name}");
            assert_eq!(line(&send(name, "hi"), "Slack", true), ON_SCREEN, "{name}");
        }
        for words in ["ok", "On my way. Two minutes!", "ok 👍", "ça va"] {
            assert!(line(&send("Sarah", words), "Slack", true).contains(words), "{words}");
        }
        for words in ["ok לא", "...", "?", "👍", "没问题", "a: \"b"] {
            assert_eq!(line(&send("Sarah", words), "Slack", true), ON_SCREEN, "{words}");
            assert_eq!(line(&send("Sarah", words), "Slack", false), ON_SCREEN, "{words}");
        }
        for app in ["Google Chrome", "msedge.exe", "Mozilla Firefox", "Brave", ""] {
            assert_eq!(line(&press("Send"), app, false), ON_SCREEN, "{app}");
        }
        assert_ne!(line(&press("Send"), "Archive Manager", false), ON_SCREEN);
    }

    #[test]
    fn a_question_that_is_not_read_out_says_so() {
        let (mut a, room) = answers();
        let now = Instant::now();
        assert_eq!(a.step(Some(("k_1", ON_SCREEN)), None, now), [show(NOT_READ)]);
        room.borrow_mut().speaking = false;
        a.step(Some(("k_1", ON_SCREEN)), None, now);
        let next = a.step(Some(("k_1", ON_SCREEN)), None, now + PAUSE);
        assert_eq!(next, [Do::Listen("k_1".into()), show(LISTENING)]);
    }
}
