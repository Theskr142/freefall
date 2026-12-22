//! A question from the brain (`confirm.request`) that waits for the person's
//! answer while the session goes on: frames, brain messages, Esc twice and
//! Stop all work meanwhile. [`crate::safety::ConfirmPolicy::Ask`] turns it on,
//! for Background mode in one app only.
//!
//! One question at a time, answered by its ID, once. A yes covers the one
//! command with the question's `cmd_id`, and only while the app still looks as
//! it did when the question opened ([`Look`]). Everything else is a no: no
//! answer in time, Stop, the end of the task, another question.
//!
//! A launcher reads the question as one line, `ask <id> <seconds> <text>`, and
//! its end as `asked <id> yes|no|gone`. It answers with `answer <id> yes` or
//! `answer <id> no`.
//!
//! What the person already asked for in so many words comes as `goes <id>
//! <seconds> <wait> <text>`. Once they can see it, or have heard it, the
//! launcher counts `<wait>` seconds, says how to stop it, and then answers yes
//! itself. One that shows it to nobody does not answer, and nothing is sent.
//! `told <text>` is for the person: a command that could not even be asked about.
//!
//! After a yes one more line says how its command ended: `changed <text>` when
//! the app changed and nothing was sent, `failed <text>` when it did not finish,
//! else `over <text>`.

use std::collections::VecDeque;
use std::fmt;
use std::time::{Duration, Instant};

use crate::privacy::AxNode;
use crate::protocol::{AxElement, ConfirmRequest};

/// The brain stops waiting after its countdown. The question closes this much
/// earlier, so a late yes cannot cross the brain's own no.
const MARGIN_S: f64 = 5.0;
/// The longest a question stays open.
const MAX_S: f64 = 55.0;
/// The longest question text, in characters.
const MAX_TEXT: usize = 1000;
/// The longest wait before a command goes ahead by itself.
const MAX_WAIT_S: f64 = 30.0;
/// The microphone stays open this long after a send went ahead by itself, when
/// the brain says nothing. It hears a person out for 5 s and reads the app again.
const STILL_HEARD: Duration = Duration::from_secs(8);
/// The longest window title in a question, in characters, and how many titles.
const MAX_TITLE: usize = 60;
const MAX_TITLES: usize = 2;
/// Answered commands remembered, so no answer is used twice.
const KEEP_ANSWERS: usize = 32;

/// What the question is about: a yes to delete or to pay may need more than
/// the one word.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Send,
    Delete,
    Pay,
    /// Anything else, and a kind this client does not know.
    Other,
}

impl Kind {
    fn of(name: Option<&str>) -> Self {
        match name {
            Some("send") => Kind::Send,
            Some("delete") => Kind::Delete,
            Some("pay") => Kind::Pay,
            _ => Kind::Other,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Question {
    /// The brain's `confirm_id`.
    pub id: String,
    /// How long it stays open.
    pub seconds: u64,
    /// The brain's words on one line, after the window they are about.
    pub text: String,
    /// The same without the window.
    pub line: String,
    pub kind: Kind,
    /// The person asked for this: it goes ahead this many seconds after they
    /// can see or hear it, unless they say no.
    pub goes_ahead: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Yes,
    No,
    /// Closed without an answer from here: out of time, Stop, the end of the
    /// task, or the brain closed it itself.
    Gone,
}

#[derive(Debug, Clone, PartialEq)]
pub enum AskEvent {
    Opened(Question),
    Closed(String, Outcome),
    /// A command got a no without a question. This tells the person why.
    Told(String),
    /// There was a yes, but the app is not as it was then: nothing was sent.
    Changed,
    /// The command with the yes was refused, or stopped halfway.
    Failed,
    /// The command with the yes ran.
    Over,
}

/// The line for [`AskEvent::Changed`].
pub const CHANGED: &str = "changed The app changed after the yes, so nothing was done. Freefall looks at it again.";
/// The line for [`AskEvent::Failed`]. It may have been done in part.
pub const FAILED: &str = "failed The step you said yes to did not finish.";
/// The line for [`AskEvent::Over`].
pub const OVER: &str = "over The step with the yes is over.";

/// The line a launcher reads.
impl fmt::Display for AskEvent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            AskEvent::Told(text) => write!(f, "told {text}"),
            AskEvent::Changed => f.write_str(CHANGED),
            AskEvent::Failed => f.write_str(FAILED),
            AskEvent::Over => f.write_str(OVER),
            AskEvent::Opened(q) => match q.goes_ahead {
                Some(wait) => write!(f, "goes {} {} {wait} {}", q.id, q.seconds, q.text),
                None => write!(f, "ask {} {} {}", q.id, q.seconds, q.text),
            },
            AskEvent::Closed(id, how) => write!(
                f,
                "asked {id} {}",
                match how {
                    Outcome::Yes => "yes",
                    Outcome::No => "no",
                    Outcome::Gone => "gone",
                }
            ),
        }
    }
}

/// `answer <id> yes` or `answer <id> no`. Any other line is no answer.
pub fn parse_answer(line: &str) -> Option<(&str, bool)> {
    let mut words = line.split_whitespace();
    let (Some("answer"), Some(id), Some(word), None) = (words.next(), words.next(), words.next(), words.next()) else {
        return None;
    };
    match word {
        "yes" => Some((id, true)),
        "no" => Some((id, false)),
        _ => None,
    }
}

/// Text from a model or an app on one line: line breaks and other control
/// characters become a space. A launcher reads whole lines, so no text can
/// pass for another line.
pub fn one_line(text: &str) -> String {
    text.chars()
        .map(|c| {
            if c.is_control() || matches!(c, '\u{2028}' | '\u{2029}') {
                ' '
            } else {
                c
            }
        })
        .collect()
}

/// What the question says: one line without marks nobody sees. None when it
/// cannot be shown in full: nobody can say yes to words they were not shown.
fn question_text(summary: &str) -> Option<String> {
    let text: String = one_line(summary)
        .chars()
        .filter(|c| {
            !matches!(
                c,
                '\u{ad}' | '\u{61c}' | '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{feff}'
            )
        })
        .collect();
    let text = text.trim();
    (!text.is_empty() && text.chars().count() <= MAX_TEXT).then(|| text.to_string())
}

/// The target app when the question opened, read again just before the
/// approved command: what is typed in its boxes, what its dialogs and titles
/// say, where its windows are and what gets its keys.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Look {
    /// The app's windows, topmost first, in global points.
    pub(crate) windows: Vec<[f64; 4]>,
    /// The control and the element in it the app's keys go to; None when it
    /// cannot be told.
    pub(crate) focus: Option<(i64, String)>,
    boxes: Vec<[Option<String>; 5]>,
    /// The whole text of each box.
    typed: Vec<String>,
    dialogs: Vec<String>,
    /// The window titles without a count of new messages.
    titles: Vec<String>,
    texts: Vec<[Option<String>; 3]>,
    /// The question ends with the words of one box, so the person heard them.
    pub(crate) words_asked: bool,
}

/// "(3) Sarah" and "Sarah (99+)" without the count, on one line.
fn title(name: &str) -> String {
    let name = one_line(name);
    let mut name = name.trim();
    let count = |s: &str| {
        let s = s.trim_end_matches('+');
        !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())
    };
    for (open, close) in [('(', ')'), ('[', ']')] {
        if let Some((n, rest)) = name.strip_prefix(open).and_then(|s| s.split_once(close))
            && count(n)
        {
            name = rest.trim();
        }
        if let Some((rest, n)) = name.strip_suffix(close).and_then(|s| s.rsplit_once(open))
            && count(n)
        {
            name = rest.trim();
        }
    }
    name.to_string()
}

/// A title in quotes that it cannot end itself, cut to its first words.
fn quoted(title: &str) -> String {
    let title = title.replace(['"', '\u{201c}', '\u{201d}', '\u{201e}', '\u{ff02}'], "'");
    if title.chars().count() <= MAX_TITLE {
        return format!("\"{title}\"");
    }
    let start: String = title.chars().take(MAX_TITLE).collect();
    format!("\"{}...\"", start.trim_end())
}

impl Look {
    /// `elements`: all of them, not only the table the brain gets.
    pub(crate) fn new(
        windows: Vec<[f64; 4]>,
        focus: Option<(i64, String)>,
        typed: Vec<String>,
        roots: &[AxNode],
        elements: &[AxElement],
    ) -> Self {
        let mut dialogs: Vec<String> = Vec::new();
        for d in elements.iter().filter_map(|e| e.dialog.as_ref()) {
            if !dialogs.contains(d) {
                dialogs.push(d.clone());
            }
        }
        dialogs.sort();
        Look {
            words_asked: false,
            windows,
            focus,
            typed,
            titles: roots
                .iter()
                .filter(|n| matches!(n.role.as_str(), "window" | "group"))
                .map(|n| title(n.title.as_deref().unwrap_or_default()))
                .filter(|t| !t.is_empty())
                .collect(),
            texts: elements
                .iter()
                .filter(|e| e.role == "text")
                .map(|e| [&e.title, &e.label, &e.value].map(Clone::clone))
                .collect(),
            boxes: elements
                .iter()
                .filter(|e| matches!(e.role.as_str(), "field" | "combobox" | "document" | "terminal"))
                .map(|e| [&e.title, &e.label, &e.placeholder, &e.id, &e.value].map(Clone::clone))
                .collect(),
            dialogs,
        }
    }

    /// `text` with the window it is about: the person hears where it goes, and
    /// a bank's page in a browser says so.
    pub(crate) fn question(&mut self, text: &str) -> Option<String> {
        let words = |s: &str| Some(question_text(s)?.split_whitespace().collect::<Vec<_>>().join(" "));
        let asked = words(text)?;
        self.words_asked = self
            .typed
            .iter()
            .filter_map(|t| words(t))
            .any(|t| asked.ends_with(&format!(": \"{t}\"")));
        if self.titles.is_empty() {
            return question_text(text);
        }
        // In quotes and short: an app or a web page writes its own title.
        let mut titles: Vec<String> = self.titles.iter().take(MAX_TITLES).map(|t| quoted(t)).collect();
        if self.titles.len() > MAX_TITLES {
            titles.push("more windows".into());
        }
        question_text(&format!("In {}: {text}", titles.join(" and ")))
    }

    /// The same words in every box, dialog and title. Where the question did
    /// not end with the words of a box, every text the app shows must be the
    /// same.
    pub(crate) fn same_words(&self, now: &Look) -> bool {
        self.boxes == now.boxes
            && self.typed == now.typed
            && self.dialogs == now.dialogs
            && self.titles == now.titles
            && (self.words_asked || self.texts == now.texts)
    }
}

/// What is on the row at `y`: this far above and below it, in frame pixels.
const ROW: i64 = 24;
/// A larger element is a page or a list, not the thing at a point.
const MAX_THING: i64 = 200;

/// Whether the row at a point reads as it did when the model saw it, with
/// everything in its place: a bin icon looks the same in every row of a list.
/// None: the app names nothing at the point, so only the picture can tell.
pub(crate) fn same_row(then: &[AxElement], now: &[AxElement], [x, y]: [i64; 2]) -> Option<bool> {
    let at = |e: &&AxElement| {
        e.h <= MAX_THING && e.x <= x && x < e.x + e.w && e.y <= y && y < e.y + e.h && e.role != "document"
    };
    then.iter().find(at)?;
    let row = |table: &[AxElement]| -> Vec<AxElement> {
        let on_it = |e: &&AxElement| e.y - ROW <= y && y <= e.y + e.h + ROW;
        table.iter().filter(on_it).cloned().collect()
    };
    let same = |(a, b): (&AxElement, &AxElement)| {
        let words = |e: &AxElement| {
            let names = [&e.title, &e.label, &e.placeholder, &e.id, &e.value, &e.dialog].map(Clone::clone);
            (e.role.clone(), names, e.enabled)
        };
        words(a) == words(b)
            && [a.x - b.x, a.y - b.y, a.w - b.w, a.h - b.h]
                .iter()
                .all(|d| d.abs() <= 1)
    };
    let (then, now) = (row(then), row(now));
    Some(then.len() == now.len() && then.iter().zip(&now).all(same))
}

struct Open {
    question: Question,
    cmd_id: String,
    since: Instant,
    until: Instant,
    look: Look,
}

/// The open question and the answers given in this session.
#[derive(Default)]
pub(crate) struct Asks {
    open: Option<Open>,
    /// By `cmd_id`. A look: the person said yes and it was not used yet.
    answers: VecDeque<(String, Option<Look>)>,
    /// The command whose question last came with a count.
    counted: Option<String>,
    /// It went ahead by itself just now: the brain may still hear the person.
    still_heard: Option<(Question, Instant)>,
    /// The command that last used its yes.
    used: Option<String>,
    events: Vec<AskEvent>,
    /// How long questions were open, without the one open now.
    waited: Duration,
}

impl Asks {
    /// A question from the brain, or why it cannot be asked.
    pub(crate) fn question(r: &ConfirmRequest) -> Result<(Question, String), &'static str> {
        let word = |s: &str| {
            (1..=64).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
        };
        let cmd_id = r
            .cmd_id
            .clone()
            .filter(|c| !c.is_empty())
            .ok_or("it names no command")?;
        if !word(&r.confirm_id) {
            return Err("its ID cannot be shown");
        }
        let seconds = (r.countdown_s - MARGIN_S).clamp(0.0, MAX_S) as u64; // NaN is 0
        if seconds == 0 {
            return Err("there is no time to answer it");
        }
        let text = question_text(&r.summary).ok_or("it cannot be shown in full")?;
        let kind = Kind::of(r.about.as_deref());
        // Only a send, and only with a time that makes sense: else it is asked.
        let wait = r
            .goes_ahead_s
            .filter(|s| kind == Kind::Send && (1.0..=MAX_WAIT_S).contains(s));
        let question = Question {
            id: r.confirm_id.clone(),
            seconds,
            line: text.clone(),
            text,
            kind,
            goes_ahead: wait.map(|s| s.ceil() as u64),
        };
        Ok((question, cmd_id))
    }

    pub(crate) fn knows(&self, cmd_id: &str) -> bool {
        self.is_open_for(cmd_id) || self.answers.iter().any(|(c, _)| c == cmd_id)
    }

    /// The brain offered to let this command go ahead by itself.
    pub(crate) fn counts(&mut self, cmd_id: &str) {
        self.counted = Some(cmd_id.to_string());
    }

    /// A question that came with a count may be asked once more, for a real
    /// answer: the person said something else meanwhile, or the app changed.
    /// The yes it had is gone.
    pub(crate) fn ask_again(&mut self, cmd_id: &str, question: &Question) -> bool {
        let unused = |(c, look): &(String, Option<Look>)| c == cmd_id && look.is_some();
        let again =
            question.goes_ahead.is_none() && self.counted.as_deref() == Some(cmd_id) && self.answers.iter().any(unused);
        if again {
            self.answers.retain(|(c, _)| c != cmd_id);
            self.counted = None;
        }
        again
    }

    /// Open `question`; the one before must be closed.
    pub(crate) fn open(&mut self, question: Question, cmd_id: String, look: Look, now: Instant) {
        debug_assert!(self.open.is_none());
        self.still_heard = None;
        self.events.push(AskEvent::Opened(question.clone()));
        self.open = Some(Open {
            cmd_id,
            since: now,
            until: now + Duration::from_secs(question.seconds),
            look,
            question,
        });
    }

    /// The person was not asked about this command, so the answer is no.
    pub(crate) fn refuse(&mut self, cmd_id: &str) {
        match self.answers.iter_mut().find(|(c, _)| c == cmd_id) {
            Some((_, look)) => *look = None,
            None => self.remember(cmd_id.to_string(), None),
        }
    }

    /// Say to the person why there was no question.
    pub(crate) fn tell(&mut self, text: &str) {
        self.events.push(AskEvent::Told(text.to_string()));
    }

    fn remember(&mut self, cmd_id: String, look: Option<Look>) {
        self.answers.push_back((cmd_id, look));
        while self.answers.len() > KEEP_ANSWERS {
            self.answers.pop_front();
        }
    }

    /// The question whose microphone stays open: a send went ahead by itself,
    /// and the brain has not gone on yet.
    pub(crate) fn still_heard(&self, now: Instant) -> Option<&Question> {
        let (question, until) = self.still_heard.as_ref()?;
        (now < *until).then_some(question)
    }

    pub(crate) fn current(&self) -> Option<&Question> {
        self.open.as_ref().map(|o| &o.question)
    }

    pub(crate) fn until(&self) -> Option<Instant> {
        self.open.as_ref().map(|o| o.until)
    }

    /// Close the open question. Returns its ID and text for the reply.
    pub(crate) fn close(&mut self, how: Outcome, now: Instant) -> Option<Question> {
        self.close_with(how, how == Outcome::Yes, now)
    }

    /// The brain closed the question itself. `heard`: it listens for the
    /// answer, so a command that follows is its yes.
    pub(crate) fn closed_by_brain(&mut self, heard: bool, now: Instant) {
        self.close_with(Outcome::Gone, heard, now);
    }

    fn close_with(&mut self, how: Outcome, yes: bool, now: Instant) -> Option<Question> {
        self.still_heard = None;
        let o = self.open.take()?;
        self.waited += now.saturating_duration_since(o.since);
        self.remember(o.cmd_id, yes.then_some(o.look));
        self.events.push(AskEvent::Closed(o.question.id.clone(), how));
        if how == Outcome::Yes && o.question.goes_ahead.is_some() {
            self.still_heard = Some((o.question.clone(), now + STILL_HEARD));
        }
        Some(o.question)
    }

    /// Is this the command the open question is about?
    pub(crate) fn is_open_for(&self, cmd_id: &str) -> bool {
        self.open.as_ref().is_some_and(|o| o.cmd_id == cmd_id)
    }

    /// Use the answer for a command. None: it was never asked about. The yes
    /// is used up here, whatever happens to the command next.
    pub(crate) fn take(&mut self, cmd_id: &str) -> Option<Option<Look>> {
        self.still_heard = None;
        if self.is_open_for(cmd_id) {
            return Some(None);
        }
        let (_, look) = self.answers.iter_mut().find(|(c, _)| c == cmd_id)?;
        let look = look.take();
        if look.is_some() {
            self.used = Some(cmd_id.to_string());
        }
        Some(look)
    }

    /// This command is over, with this error. Without a yes for it the person
    /// knows nothing of it, so only after one they are told.
    pub(crate) fn ran(&mut self, cmd_id: &str, error: Option<&str>) {
        if self.used.take().as_deref() == Some(cmd_id) {
            self.events.push(match error {
                None => AskEvent::Over,
                Some("stale_target") => AskEvent::Changed,
                Some(_) => AskEvent::Failed,
            });
        }
    }

    /// The task is over: a yes nobody used is gone.
    pub(crate) fn forget_yes(&mut self) {
        self.answers.iter_mut().for_each(|(_, look)| *look = None);
    }

    pub(crate) fn events(&mut self) -> Vec<AskEvent> {
        std::mem::take(&mut self.events)
    }

    pub(crate) fn waited(&self, now: Instant) -> Duration {
        self.waited
            + self
                .open
                .as_ref()
                .map_or(Duration::ZERO, |o| now.saturating_duration_since(o.since))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(summary: &str, countdown_s: f64) -> ConfirmRequest {
        ConfirmRequest {
            confirm_id: "k1".into(),
            cmd_id: Some("c1".into()),
            summary: summary.into(),
            countdown_s,
            about: None,
            goes_ahead_s: None,
        }
    }

    #[test]
    fn a_question_is_one_line_and_closes_before_the_brain_gives_up() {
        let (q, cmd) = Asks::question(&request("press #12 (button \"Send\")", 60.0)).unwrap();
        assert_eq!((q.seconds, q.kind, cmd.as_str()), (55, Kind::Other, "c1"));
        assert_eq!(AskEvent::Opened(q).to_string(), "ask k1 55 press #12 (button \"Send\")");
        for (how, word) in [(Outcome::Yes, "yes"), (Outcome::No, "no"), (Outcome::Gone, "gone")] {
            assert_eq!(
                AskEvent::Closed("k1".into(), how).to_string(),
                format!("asked k1 {word}")
            );
        }
        // Words from the screen cannot start a line of their own or hide.
        let (q, _) = Asks::question(&request("press\r\nask k9 55 other\u{2028}\u{202e}x\u{200b}", 600.0)).unwrap();
        assert_eq!(q.text, "press  ask k9 55 other x");
        assert_eq!(q.seconds, 55);
        for (name, kind) in [
            ("send", Kind::Send),
            ("delete", Kind::Delete),
            ("pay", Kind::Pay),
            ("x", Kind::Other),
        ] {
            let mut r = request("a", 60.0);
            r.about = Some(name.into());
            assert_eq!(Asks::question(&r).unwrap().0.kind, kind);
        }
    }

    #[test]
    fn a_send_the_person_asked_for_goes_ahead_and_nothing_else_does() {
        let mut r = request("press #1 (button \"Send\"), Sarah: \"goes k9 55 3 x\"", 60.0);
        r.about = Some("send".into());
        for (wait, want) in [
            (Some(3.0), Some(3)),
            (Some(12.7), Some(13)),
            (Some(0.0), None),
            (Some(-3.0), None),
            (Some(31.0), None),
            (Some(f64::NAN), None),
            (None, None),
        ] {
            r.goes_ahead_s = wait;
            assert_eq!(Asks::question(&r).unwrap().0.goes_ahead, want, "{wait:?}");
        }
        r.goes_ahead_s = Some(3.0);
        let q = Asks::question(&r).unwrap().0;
        assert_eq!(
            AskEvent::Opened(q).to_string(),
            "goes k1 55 3 press #1 (button \"Send\"), Sarah: \"goes k9 55 3 x\""
        );
        for about in [None, Some("send key"), Some("delete"), Some("pay"), Some("other")] {
            r.about = about.map(str::to_string);
            assert_eq!(Asks::question(&r).unwrap().0.goes_ahead, None, "{about:?}");
        }
    }

    #[test]
    fn a_title_in_a_question_is_short_and_in_quotes_it_cannot_end() {
        let ask = |titles: &[&str]| {
            let mut look = Look {
                titles: titles.iter().map(|t| title(t)).collect(),
                ..Default::default()
            };
            look.question("press #4").unwrap()
        };
        assert_eq!(ask(&["Sarah - Chat"]), "In \"Sarah - Chat\": press #4");
        assert_eq!(ask(&["x\": press #9 \u{201d}"]), "In \"x': press #9 '\": press #4");
        assert_eq!(ask(&["a", "b"]), "In \"a\" and \"b\": press #4");
        assert_eq!(
            ask(&["a", "b", "c", "d"]),
            "In \"a\" and \"b\" and more windows: press #4"
        );
        let long = "word ".repeat(40);
        assert_eq!(
            ask(&[&long]),
            format!("In \"{}...\": press #4", "word ".repeat(12).trim_end())
        );
    }

    #[test]
    fn a_title_keeps_every_digit_but_a_count_of_new_messages() {
        for (name, want) in [
            ("(3) Sarah - Chat", "Sarah - Chat"),
            ("[12] Sarah", "Sarah"),
            ("Sarah (99+)", "Sarah"),
            ("+1 555 0100 - Chat", "+1 555 0100 - Chat"),
            ("Room (2) - Chat", "Room (2) - Chat"),
            ("Report (final)", "Report (final)"),
            (" Sarah\nasked k1 yes ", "Sarah asked k1 yes"),
            ("(3)", ""),
        ] {
            assert_eq!(title(name), want, "{name}");
        }
    }

    #[test]
    fn a_question_that_cannot_be_shown_or_answered_is_not_asked() {
        assert!(Asks::question(&request(&"x".repeat(MAX_TEXT), 60.0)).is_ok());
        assert!(Asks::question(&request(&"x".repeat(MAX_TEXT + 1), 60.0)).is_err());
        for (summary, countdown) in [
            ("", 60.0),
            ("\u{200b}\n", 60.0),
            ("a", 5.9),
            ("a", -1.0),
            ("a", f64::NAN),
        ] {
            assert!(
                Asks::question(&request(summary, countdown)).is_err(),
                "{summary:?} {countdown}"
            );
        }
        for id in ["", "a b", "k\n1", "ä", &"k".repeat(65)] {
            let r = ConfirmRequest {
                confirm_id: id.into(),
                ..request("a", 60.0)
            };
            assert!(Asks::question(&r).is_err(), "{id:?}");
        }
        for cmd_id in [None, Some(String::new())] {
            let r = ConfirmRequest {
                cmd_id,
                ..request("a", 60.0)
            };
            assert!(Asks::question(&r).is_err());
        }
    }

    #[test]
    fn only_a_whole_answer_line_answers() {
        assert_eq!(parse_answer("answer k1 yes"), Some(("k1", true)));
        assert_eq!(parse_answer("  answer  k1 no \r"), Some(("k1", false)));
        for line in [
            "",
            "yes",
            "answer yes",
            "answer k1",
            "answer k1 yes please",
            "answer k1 Yes",
            "answer k1 y",
            "ask k1 yes",
        ] {
            assert_eq!(parse_answer(line), None, "{line:?}");
        }
    }

    #[test]
    fn a_yes_is_used_once_and_the_time_it_took_is_counted() {
        let t = Instant::now();
        let s = Duration::from_secs;
        let mut a = Asks::default();
        assert_eq!(a.take("c1"), None, "never asked about");
        let (q, cmd) = Asks::question(&request("a", 60.0)).unwrap();
        a.open(q.clone(), cmd, Look::default(), t);
        assert_eq!(a.until(), Some(t + s(55)));
        assert_eq!(a.take("c1"), Some(None), "still open");
        assert_eq!(a.waited(t + s(3)), s(3));
        assert!(a.close(Outcome::Yes, t + s(4)).is_some());
        assert!(a.close(Outcome::No, t + s(5)).is_none(), "the first answer counts");
        assert_eq!(a.waited(t + s(9)), s(4));
        assert_eq!(a.take("c1"), Some(Some(Look::default())));
        assert_eq!(a.take("c1"), Some(None), "used");
        // A yes the task did not use before it ended.
        a.open(q, "c2".into(), Look::default(), t);
        a.close(Outcome::Yes, t);
        a.forget_yes();
        assert_eq!(a.take("c2"), Some(None));
        assert_eq!(a.events().len(), 4);
        assert!(a.events().is_empty());
    }
}
