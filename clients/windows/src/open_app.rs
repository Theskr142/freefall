//! `freefall-windows --open NAME`: open one everyday app from the Start menu
//! after one question. No brain, no model and no screen take part.

use std::path::PathBuf;
use std::sync::atomic::{AtomicU8, Ordering::SeqCst};

use freefall_client_core::consent;

use crate::apps::{self, Refusal};

pub const OPEN: &str = "--open";

/// The file for apps the user allows besides the everyday ones, in
/// `~/.freefall`: one Start menu name a line, `#` for notes.
pub const ADDED_FILE: &str = "open-apps.txt";

/// What the Start menu does for [`run`]; the tests stand in for it.
pub trait StartMenu {
    /// The name on the Start menu of the app that `name` means.
    fn look_up(&self, name: &str, added: &[String]) -> Result<String, String>;
    fn open(&self, name: &str, added: &[String]) -> Result<(), String>;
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
}

/// Look `name` up, ask with the name the Start menu shows, and open the app
/// after a yes. `ask` answers None when no one is there to.
pub fn run(
    name: &str,
    added: &[String],
    start_menu: &dyn StartMenu,
    ask: impl FnOnce(&str) -> Option<bool>,
) -> Result<String, String> {
    if apps::allowed_name(name, added) == Err(Refusal::NotListed) {
        return Err(format!(
            "Freefall opens everyday apps, and this one is not on its list. To add it, write its Start menu name \
             on a line of its own in {}",
            added_path().map_or(ADDED_FILE.into(), |p| p.display().to_string())
        ));
    }
    let shown = start_menu.look_up(name, added)?;
    match ask(&format!("Open {shown} from the Start menu?")) {
        Some(true) => {}
        Some(false) => return Err("nothing opened: you did not say yes".into()),
        None => {
            return Err(
                "nothing opened: Freefall asks before it opens an app, and no one could answer (no terminal)".into(),
            );
        }
    }
    start_menu.open(&shown, added)?;
    Ok(format!("Opened {shown}."))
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
    use std::cell::RefCell;

    #[derive(Default)]
    struct Fake {
        opened: RefCell<Vec<String>>,
    }

    impl StartMenu for Fake {
        fn look_up(&self, name: &str, _: &[String]) -> Result<String, String> {
            match name {
                "edge" => Ok("Microsoft Edge".into()),
                "Paint.NET" => Ok(name.into()),
                _ => Err(Refusal::NotFound.to_string()),
            }
        }
        fn open(&self, name: &str, _: &[String]) -> Result<(), String> {
            self.opened.borrow_mut().push(name.into());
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
            assert!(menu.opened.borrow().is_empty(), "opened before the answer");
            Some(true)
        });
        assert_eq!(said.as_deref(), Ok("Opened Microsoft Edge."));
        assert_eq!(*menu.opened.borrow(), ["Microsoft Edge"]);
    }

    #[test]
    fn nothing_opens_without_a_yes() {
        let menu = Fake::default();
        assert!(run("edge", &[], &menu, |_| Some(false)).is_err());
        let nobody = run("edge", &[], &menu, |_| None).unwrap_err();
        assert!(nobody.contains("no terminal"), "{nobody}");
        assert!(menu.opened.borrow().is_empty());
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
        assert!(menu.opened.borrow().is_empty());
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
}
