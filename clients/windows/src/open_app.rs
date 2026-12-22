//! One everyday app from the Start menu, after one question: for
//! `freefall-windows --open NAME`, where no brain, model or screen takes
//! part, and for Guide mode.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU8, Ordering::SeqCst};
use std::sync::mpsc::{Receiver, TryRecvError, channel};

use freefall_client_core::consent;
use freefall_client_core::guide_apps::{GuideApps, NotOpened};

use crate::apps::{self, Refusal};

pub const OPEN: &str = "--open";

/// The file for apps the user allows besides the everyday ones, in
/// `~/.freefall`: one Start menu name a line, `#` for notes.
pub const ADDED_FILE: &str = "open-apps.txt";

/// What [`run`] says after a no.
pub const DECLINED: &str = "nothing opened: you did not say yes";

/// What the Start menu does for [`run`]; the tests stand in for it.
pub trait StartMenu {
    /// The name on the Start menu of the app that `name` means.
    fn look_up(&self, name: &str, added: &[String]) -> Result<String, String>;
    /// Nothing opens once `go` is called off.
    fn open(&self, name: &str, added: &[String], go: &Arc<Start>) -> Result<(), String>;
}

/// Whether an app may still start. Reading the Start menu takes a moment, and
/// a stop or a time limit in that moment holds: either the start begins or it
/// is called off, never both.
#[derive(Default)]
pub struct Start(AtomicU8);

impl Start {
    const OPEN: u8 = 0;
    const BEGUN: u8 = 1;
    const OFF: u8 = 2;

    /// Take the start. False when it was called off, or was taken before.
    pub fn begin(&self) -> bool {
        self.0.compare_exchange(Self::OPEN, Self::BEGUN, SeqCst, SeqCst).is_ok()
    }

    /// Nothing starts after this returns true. False: the start has begun.
    pub fn call_off(&self) -> bool {
        self.0.compare_exchange(Self::OPEN, Self::OFF, SeqCst, SeqCst) != Err(Self::BEGUN)
    }

    pub fn is_off(&self) -> bool {
        self.0.load(SeqCst) == Self::OFF
    }
}

/// Look `name` up, ask with the name the Start menu shows, and open the app
/// after a yes. `ask` answers None when no one is there to.
pub fn run(
    name: &str,
    added: &[String],
    start_menu: &dyn StartMenu,
    ask: impl FnOnce(&str) -> Option<bool>,
) -> Result<String, String> {
    let shown = start_menu.look_up(name, added).map_err(how_to_add)?;
    match ask(&format!("Open {shown} from the Start menu?")) {
        Some(true) => {}
        Some(false) => return Err(DECLINED.into()),
        None => {
            return Err(
                "nothing opened: Freefall asks before it opens an app, and no one could answer (no terminal)".into(),
            );
        }
    }
    start_menu.open(&shown, added, &Arc::default())?;
    Ok(format!("Opened {shown}."))
}

/// What to do about an app that is not on the list; other notes as they are.
fn how_to_add(note: String) -> String {
    if note != Refusal::NotListed.to_string() {
        return note;
    }
    format!(
        "Freefall opens everyday apps, and this one is not on its list. To add it, write its Start menu name \
         on a line of its own in {}",
        added_path().map_or(ADDED_FILE.into(), |p| p.display().to_string())
    )
}

/// Asks for Guide: true only for a yes. `go` is called off when the user
/// stops the run or time is up; the question goes away then.
pub type Ask = Arc<dyn Fn(&str, &Start) -> bool + Send + Sync>;

/// Opens an app for Guide mode. The Start menu, the question and the start
/// run on a thread of their own, so the session goes on.
pub struct GuideOpener {
    added: Vec<String>,
    start_menu: Arc<dyn StartMenu + Send + Sync>,
    ask: Ask,
    go: Arc<Start>,
    end: Option<Receiver<Result<(), (NotOpened, String)>>>,
}

impl GuideOpener {
    /// `added` is read once, before the run: nothing saved during a run adds
    /// an app to it.
    pub fn new(added: Vec<String>, start_menu: Arc<dyn StartMenu + Send + Sync>, ask: Ask) -> Self {
        GuideOpener {
            added,
            start_menu,
            ask,
            go: Arc::default(),
            end: None,
        }
    }
}

impl GuideApps for GuideOpener {
    fn begin(&mut self, name: &str) {
        self.go = Arc::default();
        let (tx, rx) = channel();
        self.end = Some(rx);
        let (name, added) = (name.to_string(), self.added.clone());
        let (start_menu, ask, go) = (self.start_menu.clone(), self.ask.clone(), self.go.clone());
        std::thread::spawn(move || {
            let _ = tx.send(for_guide(&name, &added, &*start_menu, &*ask, &go));
        });
    }

    fn poll(&mut self) -> Option<Result<(), (NotOpened, String)>> {
        let end = match self.end.as_ref()?.try_recv() {
            Ok(end) => end,
            Err(TryRecvError::Empty) => return None,
            Err(TryRecvError::Disconnected) => Err((NotOpened::Failed, "the opener ended early".into())),
        };
        self.end = None;
        Some(end)
    }

    fn call_off(&mut self) -> bool {
        self.go.call_off()
    }
}

fn for_guide(
    name: &str,
    added: &[String],
    start_menu: &dyn StartMenu,
    ask: &dyn Fn(&str, &Start) -> bool,
    go: &Arc<Start>,
) -> Result<(), (NotOpened, String)> {
    let failed = |note: String| {
        let why = if note == Refusal::NotFound.to_string() {
            NotOpened::NotFound
        } else if note.starts_with("open_failed") {
            NotOpened::Failed
        } else {
            NotOpened::Refused
        };
        (why, how_to_add(note))
    };
    apps::app_name(name).map_err(|why| (NotOpened::Refused, why.to_string()))?;
    let shown = start_menu.look_up(name, added).map_err(failed)?;
    let question = format!(
        "Open {shown} from the Start menu?\n\nGuide can open an app you agree to. It never clicks or types: you do that."
    );
    if go.is_off() || !ask(&question, go) {
        return Err((NotOpened::Declined, "you did not say yes".into()));
    }
    start_menu.open(&shown, added, go).map_err(failed)
}

/// Only a written yes: Enter alone is a no.
pub fn is_yes(typed: &str) -> bool {
    matches!(typed.trim().to_ascii_lowercase().as_str(), "y" | "yes")
}

/// The names in the text of [`ADDED_FILE`].
pub fn added_names(text: &str) -> Vec<String> {
    text.trim_start_matches('\u{feff}')
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .map(str::to_string)
        .collect()
}

pub fn added_path() -> Option<PathBuf> {
    consent::default_path().map(|p| p.with_file_name(ADDED_FILE))
}

/// The apps this user added; none when there is no such file.
pub fn added() -> Vec<String> {
    let file = added_path().and_then(|p| std::fs::read(p).ok());
    added_names(&text_of(&file.unwrap_or_default()))
}

/// Text as the usual Windows tools save it: UTF-8, or the UTF-16 that `>`
/// writes in Windows PowerShell.
fn text_of(file: &[u8]) -> String {
    match file.strip_prefix(&[0xff, 0xfe]) {
        Some(utf16) => {
            let units: Vec<u16> = utf16
                .chunks_exact(2)
                .map(|b| u16::from_le_bytes([b[0], b[1]]))
                .collect();
            String::from_utf16_lossy(&units)
        }
        None => String::from_utf8_lossy(file).into_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;
    use std::time::{Duration, Instant};

    #[derive(Default)]
    struct Fake {
        opened: Mutex<Vec<String>>,
    }

    impl StartMenu for Fake {
        fn look_up(&self, name: &str, added: &[String]) -> Result<String, String> {
            apps::app_name(name).map_err(|why| why.to_string())?;
            match name {
                "edge" => Ok("Microsoft Edge".into()),
                "Paint.NET" if added.iter().any(|a| a == name) => Ok(name.into()),
                "Paint.NET" => Err(Refusal::NotListed.to_string()),
                _ => Err(Refusal::NotFound.to_string()),
            }
        }
        fn open(&self, name: &str, _: &[String], go: &Arc<Start>) -> Result<(), String> {
            assert!(go.begin());
            self.opened.lock().unwrap().push(name.into());
            Ok(())
        }
    }

    fn unasked(question: &str) -> Option<bool> {
        panic!("asked {question:?}")
    }

    #[test]
    fn one_yes_opens_the_app_the_question_named() {
        let menu = Fake::default();
        let said = run("edge", &[], &menu, |question| {
            assert_eq!(question, "Open Microsoft Edge from the Start menu?");
            assert!(menu.opened.lock().unwrap().is_empty(), "opened before the answer");
            Some(true)
        });
        assert_eq!(said.as_deref(), Ok("Opened Microsoft Edge."));
        assert_eq!(*menu.opened.lock().unwrap(), ["Microsoft Edge"]);
    }

    #[test]
    fn nothing_opens_without_a_yes() {
        let menu = Fake::default();
        assert!(run("edge", &[], &menu, |_| Some(false)).is_err());
        let nobody = run("edge", &[], &menu, |_| None).unwrap_err();
        assert!(nobody.contains("no terminal"), "{nobody}");
        assert!(menu.opened.lock().unwrap().is_empty());
        for yes in ["y", "Y\r\n", " yes \n"] {
            assert!(is_yes(yes), "{yes:?}");
        }
        for other in ["", "\r\n", "n", "no", "yep", "Microsoft Edge"] {
            assert!(!is_yes(other), "{other:?}");
        }
    }

    #[test]
    fn a_name_that_opens_nothing_is_not_asked_about() {
        let menu = Fake::default();
        let unlisted = run("Paint.NET", &[], &menu, unasked).unwrap_err();
        assert!(unlisted.contains(ADDED_FILE), "says how to add it: {unlisted}");
        for name in ["Spotify", "cmd", r"C:\Windows\System32\calc.exe", ""] {
            assert!(run(name, &[], &menu, unasked).is_err(), "{name:?}");
        }
        assert!(menu.opened.lock().unwrap().is_empty());
        let added = added_names("Paint.NET");
        assert_eq!(
            run("Paint.NET", &added, &menu, |_| Some(true)).as_deref(),
            Ok("Opened Paint.NET.")
        );
    }

    #[test]
    fn the_added_names_are_one_a_line() {
        let text = "\u{feff}# my apps\r\nPaint.NET\r\n\r\n  Notepad++  \n";
        assert_eq!(added_names(text), ["Paint.NET", "Notepad++"]);
        assert!(added_names("").is_empty());
        let utf16: Vec<u8> = text.encode_utf16().flat_map(u16::to_le_bytes).collect();
        for file in [text.as_bytes(), &utf16] {
            assert_eq!(added_names(&text_of(file)), ["Paint.NET", "Notepad++"]);
        }
    }

    #[test]
    fn a_start_begins_or_is_called_off() {
        let start = Start::default();
        assert!(start.call_off() && start.call_off());
        assert!(!start.begin(), "called off");
        let start = Start::default();
        assert!(start.begin());
        assert!(!start.call_off(), "it has begun");
        assert!(!start.begin(), "once");
    }

    /// Guide's opener on a thread, until it ends.
    fn guide(name: &str, added: &[&str], menu: &Arc<Fake>, ask: Ask) -> Result<(), NotOpened> {
        let added = added.iter().map(|s| s.to_string()).collect();
        let mut opener = GuideOpener::new(added, menu.clone(), ask);
        opener.begin(name);
        ended(&mut opener).map_err(|(why, _)| why)
    }

    fn ended(opener: &mut GuideOpener) -> Result<(), (NotOpened, String)> {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            if let Some(end) = opener.poll() {
                assert!(opener.poll().is_none(), "told once");
                return end;
            }
            assert!(Instant::now() < deadline, "no end");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn guide_asks_with_the_start_menu_name_and_opens_after_a_yes() {
        let menu = Arc::new(Fake::default());
        let yes: Ask = Arc::new(|question, _| {
            assert!(
                question.starts_with("Open Microsoft Edge from the Start menu?"),
                "{question}"
            );
            assert!(question.contains("never clicks or types"));
            true
        });
        assert_eq!(guide("edge", &[], &menu, yes), Ok(()));
        assert_eq!(*menu.opened.lock().unwrap(), ["Microsoft Edge"]);
        let menu = Arc::new(Fake::default());
        assert_eq!(
            guide("edge", &[], &menu, Arc::new(|_, _| false)),
            Err(NotOpened::Declined)
        );
        assert!(menu.opened.lock().unwrap().is_empty());
    }

    #[test]
    fn guide_asks_about_nothing_but_a_listed_app() {
        let menu = Arc::new(Fake::default());
        let unasked: Ask = Arc::new(|question, _| panic!("asked {question:?}"));
        for (name, why) in [
            ("Paint.NET", NotOpened::Refused),
            ("cmd", NotOpened::Refused),
            (r"C:\Windows\System32\calc.exe", NotOpened::Refused),
            ("Calculator /x", NotOpened::Refused),
            ("https://calculator.example", NotOpened::Refused),
            ("Spotify", NotOpened::NotFound),
        ] {
            assert_eq!(guide(name, &[], &menu, unasked.clone()), Err(why), "{name}");
        }
        assert_eq!(guide("cmd", &["cmd"], &menu, unasked), Err(NotOpened::Refused));
        assert_eq!(guide("Paint.NET", &["Paint.NET"], &menu, Arc::new(|_, _| true)), Ok(()));
        assert_eq!(*menu.opened.lock().unwrap(), ["Paint.NET"]);
    }

    /// The yes comes after the stop: the opening is refused where it begins.
    #[test]
    fn a_stop_while_guide_asks_opens_nothing() {
        struct Menu(Fake);
        impl StartMenu for Menu {
            fn look_up(&self, name: &str, added: &[String]) -> Result<String, String> {
                self.0.look_up(name, added)
            }
            fn open(&self, name: &str, added: &[String], go: &Arc<Start>) -> Result<(), String> {
                if go.is_off() {
                    return Err("open_failed: called off".into());
                }
                self.0.open(name, added, go)
            }
        }
        let menu = Arc::new(Menu(Fake::default()));
        let (asked, question) = channel();
        let late: Ask = Arc::new(move |_, go| {
            asked.send(()).unwrap();
            while !go.is_off() {
                std::thread::sleep(Duration::from_millis(1));
            }
            true
        });
        let mut opener = GuideOpener::new(Vec::new(), menu.clone(), late);
        opener.begin("edge");
        question.recv_timeout(Duration::from_secs(20)).unwrap();
        assert!(opener.poll().is_none());
        assert!(opener.call_off());
        assert_eq!(ended(&mut opener).unwrap_err().0, NotOpened::Failed);
        assert!(menu.0.opened.lock().unwrap().is_empty());
    }
}
