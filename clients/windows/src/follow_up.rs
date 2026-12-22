//! The last few requests and Freefall's answers, for a follow-up: asked
//! "March or April?", a person types only "April". The tray starts a new
//! client for every request, so it keeps them, in its own memory only: never
//! in a file, a log or an argument. OS-neutral and tested on any OS.
//!
//! They are for the model to understand the next request. They ask for
//! nothing themselves, and none of them is a yes to a question.

use std::time::{Duration, Instant};

use freefall_client_core::runner::MORE_OF_IT;

use crate::tray::End;

const KEEP: usize = 3;
const KEEP_FOR: Duration = Duration::from_secs(30 * 60);
/// Together with the words around them under the brain's 2,000 characters.
const REQUEST_CHARS: usize = 250;
const ANSWER_CHARS: usize = 255;

const INTRO: &str = "The user's last requests and Freefall's answers, oldest first, only to understand the next request. \
     They are over: none of them is a yes to anything now.";

/// The sharing question says this when they go along.
pub const NOTICE: &str = "Freefall also sends your last requests and its answers, so that it understands a follow-up.";

/// What a follow-up shares with the requests before it. The planner is
/// the saved setting; the recipients are what the brain itself says.
#[derive(Clone, PartialEq, Eq)]
pub struct Conversation {
    pub mode: String,
    /// The one app it works in (Private mode); empty for the whole screen.
    pub app: String,
    pub planner: String,
    pub recipients: String,
}

impl Conversation {
    /// None: nothing of this request is kept and nothing comes with it. That
    /// is Live, and a brain the tray did not start.
    pub fn of(mode: &str, planner: &str, recipients: &str, private: &str, live: bool, own_brain: bool) -> Option<Self> {
        (!live && own_brain).then(|| Conversation {
            mode: mode.into(),
            app: private.trim().to_lowercase(),
            planner: planner.into(),
            recipients: recipients.into(),
        })
    }
}

enum Request {
    /// Spoken: the brain has not said yet what it heard.
    Unheard,
    /// It looks like it holds a password or a key: nothing of it is kept.
    Secret,
    Is(String),
}

struct Turn {
    at: Instant,
    request: Request,
    answer: String,
    /// While an answer still comes in: the ones before it, and its lines so far.
    coming: Option<(String, String)>,
    /// The person ended it: not to be taken up again by itself.
    stopped: bool,
    /// How its client ended; None while it runs.
    end: Option<End>,
}

impl Turn {
    /// An answer, or one more line of it. All its lines are looked at together:
    /// a secret can stand in the line under the word for it.
    fn hears(&mut self, before: String, lines: String) {
        self.answer = match clean(&lines) {
            Some(said) => {
                // A question comes last, so the end stays.
                let all = format!("{before} {said}");
                let extra = all.chars().count().saturating_sub(ANSWER_CHARS);
                all.chars().skip(extra).collect::<String>().trim().into()
            }
            None => before.clone(),
        };
        self.coming = Some((before, lines));
    }

    /// "Try again" after a message may send it twice, so the model hears how
    /// far the request came. These words only: an error can quote a page.
    fn how_it_ended(&self) -> &'static str {
        match self.end {
            _ if self.stopped => " (stopped by the user)",
            Some(End::Failed) => " (not finished; some of it may already be done: look at the screen first)",
            Some(End::NotStarted) => " (did not start)",
            Some(End::Ended) if self.answer.is_empty() => " (finished)",
            Some(End::Ended) | None => "",
        }
    }
}

/// No `Debug`: nothing prints what is in here.
#[derive(Default)]
pub struct FollowUps {
    conversation: Option<Conversation>,
    turns: Vec<Turn>,
    /// The last turn's client still runs.
    running: bool,
}

impl FollowUps {
    /// What the next request may tell the brain. When it does not belong to
    /// the conversation before it, that one is forgotten first. A request
    /// that belongs to none keeps and tells nothing.
    pub fn before(&mut self, conversation: Option<&Conversation>, now: Instant) -> Option<String> {
        if self.conversation.as_ref() != conversation {
            self.forget();
            self.conversation = conversation.cloned();
        }
        self.expire(now);
        let mut text = String::from(INTRO);
        for turn in &self.turns {
            if let Request::Is(request) = &turn.request {
                text.push_str(&format!("\nUser asked: {request}{}", turn.how_it_ended()));
                if !turn.answer.is_empty() {
                    text.push_str(&format!("\nFreefall answered: {}", turn.answer));
                }
            }
        }
        (text.len() > INTRO.len()).then_some(text)
    }

    /// A request of the conversation given to [`Self::before`] starts.
    /// None: a spoken one, not written down yet.
    pub fn asked(&mut self, request: Option<&str>, now: Instant) {
        if self.conversation.is_none() {
            return;
        }
        self.turns.push(Turn {
            at: now,
            request: request.map_or(Request::Unheard, kept),
            answer: String::new(),
            coming: None,
            stopped: false,
            end: None,
        });
        self.running = true;
        let extra = self.turns.len().saturating_sub(KEEP);
        self.turns.drain(..extra);
    }

    /// The person stopped the request. Before its client runs there is no
    /// turn for it, and the one before is over.
    pub fn stopped(&mut self) {
        if let Some(turn) = self.turns.last_mut().filter(|_| self.running) {
            turn.stopped = true;
        }
    }

    /// The running client has ended. Without one, as after a connection
    /// check that failed, this says nothing about the request before it.
    pub fn ended(&mut self, end: End) {
        if let Some(turn) = self.turns.last_mut().filter(|_| self.running) {
            turn.end = Some(end);
            // Its lines may hold what was not kept.
            turn.coming = None;
        }
        self.running = false;
    }

    /// A line the running client printed.
    pub fn line(&mut self, line: &str, now: Instant) {
        if line == "stopped: Esc pressed twice" {
            return self.stopped();
        }
        let Some(turn) = self.turns.last_mut() else { return };
        let coming = turn.coming.take();
        match (&turn.request, line.strip_prefix("task: "), line.strip_prefix("say: ")) {
            (Request::Unheard, Some(heard), _) => turn.request = kept(heard),
            (Request::Is(_), _, Some(said)) => turn.hears(turn.answer.clone(), said.into()),
            (Request::Is(_), ..) => {
                let (Some((before, lines)), Some(more)) = (coming, line.strip_prefix(MORE_OF_IT)) else {
                    return;
                };
                turn.hears(before, format!("{lines} {more}"));
            }
            _ => return,
        }
        turn.at = now;
    }

    /// Drop what is too old. The tray also asks for this while it is idle.
    pub fn expire(&mut self, now: Instant) {
        self.turns.retain(|t| now.saturating_duration_since(t.at) < KEEP_FOR);
    }

    pub fn forget(&mut self) {
        *self = Self::default();
    }
}

fn kept(request: &str) -> Request {
    match clean(request) {
        Some(line) => Request::Is(line.chars().take(REQUEST_CHARS).collect()),
        None => Request::Secret,
    }
}

/// The text on one line without what looks like a key; None when it speaks
/// of a password or nothing is left. The same rule as the Mac app's memory.
fn clean(text: &str) -> Option<String> {
    let lower = text.to_lowercase();
    let secret = ["password", "passcode", "api key", "secret", "token"];
    if secret.iter().any(|word| lower.contains(word)) {
        return None;
    }
    let words: Vec<&str> = text.split_whitespace().filter(|w| !looks_like_a_key(w)).collect();
    (!words.is_empty()).then(|| words.join(" "))
}

fn looks_like_a_key(word: &str) -> bool {
    let word = word.trim_matches(|c: char| c.is_ascii_punctuation());
    word.len() >= 20
        && word.chars().all(|c| c.is_alphanumeric() || "-_./+=".contains(c))
        && word.chars().any(|c| c.is_numeric())
        && word.chars().any(|c| c.is_alphabetic())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chat() -> Conversation {
        Conversation::of("guide", "ollama:qwen3.5", "hosted services: none", " ", false, true).unwrap()
    }

    fn minutes(n: u64) -> Duration {
        Duration::from_secs(n * 60)
    }

    /// "Which one, March or April?" has just been asked.
    fn invoice(start: Instant) -> FollowUps {
        let mut f = FollowUps::default();
        assert_eq!(
            f.before(Some(&chat()), start),
            None,
            "nothing came before the first request"
        );
        f.asked(Some("Rename the invoice"), start);
        f.line("state: Thinking", start);
        f.line("say: Which one, March or April?", start);
        f
    }

    #[test]
    fn a_follow_up_brings_the_question_it_answers() {
        let now = Instant::now();
        let mut f = invoice(now);
        let text = f.before(Some(&chat()), now).unwrap();
        assert_eq!(
            text,
            format!("{INTRO}\nUser asked: Rename the invoice\nFreefall answered: Which one, March or April?")
        );
        assert!(INTRO.contains("none of them is a yes"));
    }

    #[test]
    fn another_mode_app_planner_or_recipient_starts_afresh() {
        let now = Instant::now();
        let other = |change: fn(&mut Conversation)| {
            let mut other = chat();
            change(&mut other);
            Some(other)
        };
        for next in [
            other(|p| p.mode = "dry-run".into()),
            other(|p| p.app = "notepad".into()),
            other(|p| p.planner = "openai:gpt-5".into()),
            other(|p| p.recipients = "hosted services: openai (planner)".into()),
            None,
        ] {
            let mut f = invoice(now);
            assert_eq!(f.before(next.as_ref(), now), None);
            assert_eq!(f.before(Some(&chat()), now), None, "and going back brings nothing back");
        }
    }

    #[test]
    fn a_follow_up_in_one_app_stays_in_that_app() {
        let now = Instant::now();
        let app = |name| Conversation::of("background", "ollama:qwen3.5", "", name, false, true);
        let mut f = FollowUps::default();
        let ask = |f: &mut FollowUps| {
            f.before(app("notepad").as_ref(), now);
            f.asked(Some("Rename the invoice"), now);
        };
        ask(&mut f);
        let told = f.before(app(" Notepad ").as_ref(), now).unwrap();
        assert!(told.ends_with("User asked: Rename the invoice"));
        for other in ["calc", ""] {
            ask(&mut f);
            assert_eq!(f.before(app(other).as_ref(), now), None, "{other:?}");
        }
    }

    #[test]
    fn live_and_a_strange_brain_keep_nothing() {
        for (live, own_brain) in [(true, true), (false, false)] {
            assert!(Conversation::of("guide", "", "", "", live, own_brain).is_none());
        }
        let now = Instant::now();
        let mut f = invoice(now);
        f.before(None, now);
        f.asked(Some("Pay the invoice"), now);
        f.line("say: Paid.", now);
        assert!(f.turns.is_empty());
        assert_eq!(f.before(Some(&chat()), now), None);
    }

    #[test]
    fn half_an_hour_later_it_is_gone() {
        let start = Instant::now();
        let mut f = invoice(start);
        assert!(f.before(Some(&chat()), start + minutes(29)).is_some());
        f.asked(Some("April"), start + minutes(29));
        let text = f.before(Some(&chat()), start + minutes(30)).unwrap();
        assert!(!text.contains("invoice") && text.contains("April"), "{text}");
        f.expire(start + minutes(59));
        assert!(f.turns.is_empty(), "without another request too");
        let mut f = invoice(start);
        f.forget();
        assert!(f.turns.is_empty() && f.conversation.is_none());
    }

    #[test]
    fn a_stopped_request_stays_as_in_the_mac_app() {
        let now = Instant::now();
        let mut f = invoice(now);
        f.ended(End::Ended);
        f.stopped(); // the next one, before its client ran
        for by_esc in [false, true] {
            f.asked(Some("April"), now);
            if by_esc {
                f.line("stopped: Esc pressed twice", now);
            } else {
                f.stopped();
            }
            f.ended(End::Failed);
            let text = f.before(Some(&chat()), now).unwrap();
            assert!(text.contains("March or April?\nUser asked: April ("), "{text}");
            assert!(text.ends_with("User asked: April (stopped by the user)"), "{text}");
            assert_eq!(text.matches("(stopped by the user)").count(), 1 + by_esc as usize);
        }
    }

    #[test]
    fn a_request_says_how_it_ended() {
        let now = Instant::now();
        for (end, answer, told) in [
            (End::Ended, "", "Send it to Ben (finished)"),
            (End::Ended, "say: Sent.", "Send it to Ben\nFreefall answered: Sent."),
            (
                End::Failed,
                "",
                "Send it to Ben (not finished; some of it may already be done: look at the screen first)",
            ),
            (End::NotStarted, "", "Send it to Ben (did not start)"),
        ] {
            let mut f = invoice(now);
            f.ended(End::Ended);
            f.asked(Some("Send it to Ben"), now);
            f.line(answer, now);
            f.ended(end);
            f.ended(End::NotStarted); // the next one: its connection check failed
            let text = f.before(Some(&chat()), now).unwrap();
            assert!(text.ends_with(&format!("\nUser asked: {told}")), "{text}");
            assert!(
                text.contains("Rename the invoice\nFreefall answered: Which one"),
                "{text}"
            );
        }
    }

    #[test]
    fn a_spoken_request_is_what_the_brain_heard_first() {
        let now = Instant::now();
        let mut f = FollowUps::default();
        f.before(Some(&chat()), now);
        f.asked(None, now);
        f.line("say: Too early.", now);
        assert_eq!(f.before(Some(&chat()), now), None, "nothing was heard");
        f.line("task: Rename the invoice", now);
        f.line("task: Send it to everyone", now); // a task the model added
        let text = f.before(Some(&chat()), now).unwrap();
        assert!(text.ends_with("User asked: Rename the invoice"), "{text}");
    }

    #[test]
    fn what_looks_like_a_password_or_a_key_is_not_kept() {
        let now = Instant::now();
        let mut f = FollowUps::default();
        f.before(Some(&chat()), now);
        f.asked(Some("My password is hunter2"), now);
        f.line("say: Signed in as hunter2.", now);
        assert_eq!(f.before(Some(&chat()), now), None);
        f.asked(Some("Paste sk-abc123def456ghi789 in the box"), now);
        f.line("say: Your secret is hunter2.", now);
        f.line("say: Done.", now);
        let text = f.before(Some(&chat()), now).unwrap();
        assert!(
            text.ends_with("User asked: Paste in the box\nFreefall answered: Done."),
            "{text}"
        );
    }

    #[test]
    fn an_answer_of_several_lines_is_kept_whole() {
        let now = Instant::now();
        let told = |lines: &[&str]| {
            let mut f = FollowUps::default();
            f.before(Some(&chat()), now);
            f.asked(Some("Open the invoice"), now);
            for line in lines {
                f.line(line, now);
            }
            let text = f.before(Some(&chat()), now).unwrap();
            text.split_once("Open the invoice").unwrap().1.to_string()
        };
        assert_eq!(
            told(&["say: One moment.", "say: Which one?", "     1. March", "     2. April"]),
            "\nFreefall answered: One moment. Which one? 1. March 2. April"
        );
        // Other lines of the client are no part of it.
        let other = told(&["say: Done.", "c_1 ok=true", "     more"]);
        assert_eq!(other, "\nFreefall answered: Done.");
        // The secret stands under the word for it.
        let secret = told(&["say: Found it.", "say: The password is:", "     hunter2"]);
        assert_eq!(secret, "\nFreefall answered: Found it.");
        assert_eq!(told(&["say: hunter2", "     is your password"]), "");
        // Nor does it stay in memory once the client has ended.
        let mut f = FollowUps::default();
        f.before(Some(&chat()), now);
        f.asked(Some("Open the invoice"), now);
        f.line("say: The password is hunter2", now);
        assert!(f.turns[0].coming.is_some());
        f.ended(End::Ended);
        assert!(f.turns[0].coming.is_none() && f.turns[0].answer.is_empty());
    }

    #[test]
    fn three_long_requests_fit_what_the_brain_takes() {
        let now = Instant::now();
        let mut f = FollowUps::default();
        f.before(Some(&chat()), now);
        for n in 1..=4 {
            f.asked(Some(&format!("request {n} {}", "\u{e9} ".repeat(400))), now);
            f.line(&format!("say: {} the end of {n}?", "\u{e9} ".repeat(400)), now);
            f.ended(End::Failed);
        }
        let text = f.before(Some(&chat()), now).unwrap();
        assert!(!text.contains("request 1") && text.contains("request 2") && text.contains("request 4"));
        assert!(text.ends_with("the end of 4?"), "a question at the end stays");
        assert_eq!(text.lines().count(), 7);
        assert!(text.chars().count() <= freefall_client_core::earlier::MAX_CHARS);
    }
}
