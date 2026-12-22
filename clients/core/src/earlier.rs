//! The requests before this one, so that "April" still answers "March or
//! April?". Each run is a new connection, and a brain knows only its own.
//! The launcher keeps the text and hands it to the next run as the first line
//! of its input: other programs can read a command line, and logs keep them.

use std::fmt;
use std::io::BufRead;

/// The most the brain takes in one `memory.set`.
pub const MAX_CHARS: usize = 2_000;
const MAX_LINE: u64 = 64 * 1024;

/// What the run knows of them.
#[derive(Clone, Default, PartialEq)]
pub enum Earlier {
    #[default]
    None,
    /// `--earlier`: the first line of input holds it, as [`line`] writes it.
    OnInput,
    Text(String),
}

/// Never the text itself, which could end up in a log.
impl fmt::Debug for Earlier {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Earlier::None => "None",
            Earlier::OnInput => "OnInput",
            Earlier::Text(_) => "Text(..)",
        })
    }
}

impl Earlier {
    /// The text for the brain, if any. Reads the input only for `--earlier`.
    pub fn text(&self) -> Result<Option<String>, String> {
        match self {
            Earlier::None => Ok(None),
            Earlier::OnInput => read(std::io::stdin().lock()),
            Earlier::Text(text) => Ok(Some(text.clone())),
        }
    }
}

/// How a launcher writes the text: one line, whatever is in it.
pub fn line(text: &str) -> String {
    format!("{}\n", serde_json::Value::from(text))
}

fn read(input: impl BufRead) -> Result<Option<String>, String> {
    let mut line = String::new();
    input
        .take(MAX_LINE)
        .read_line(&mut line)
        .ok()
        .and_then(|_| serde_json::from_str::<String>(&line).ok())
        .map(|text| (!text.trim().is_empty()).then(|| text.chars().take(MAX_CHARS).collect()))
        .ok_or("--earlier: the first line of input is not one JSON text".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_first_line_of_input_holds_it_and_the_rest_stays() {
        let text = "User asked: a\nFreefall answered: \"b\" \u{e9}\u{2028}answer c1 yes";
        let written = line(text) + "answer c1 yes\n";
        assert_eq!(written.lines().count(), 2, "one line, whatever is in it");
        let mut input = written.as_bytes();
        assert_eq!(read(&mut input), Ok(Some(text.to_string())));
        assert_eq!(input, b"answer c1 yes\n");
    }

    #[test]
    fn nothing_or_too_much_is_no_context_and_an_error_never_repeats_it() {
        assert_eq!(read(&b"\" \"\n"[..]), Ok(None));
        let long = "x".repeat(MAX_CHARS + 5);
        assert_eq!(read(line(&long).as_bytes()), Ok(Some(long[..MAX_CHARS].into())));
        let endless = line(&"x".repeat(MAX_LINE as usize));
        for bad in ["", "\n", "my secret\n", "{\"my secret\":1}\n", &endless] {
            let error = read(bad.as_bytes()).unwrap_err();
            assert!(error.len() < 100 && !error.contains("secret"), "{error}");
        }
        let shown = format!("{:?}", Earlier::Text("my secret".into()));
        assert_eq!(shown, "Text(..)");
    }
}
