//! Decisions for `freefall-tray`, the Windows tray app (the Mac menu bar
//! app's counterpart). OS-neutral and tested on any OS; the Win32 window,
//! tray icon and Credential Manager calls are in `src/bin/tray.rs`.
//!
//! The tray app does not run sessions itself: each task runs the
//! `freefall-windows` client next to it, so consent, the disclosure, Esc
//! twice, Private mode and the owner proof are the client's own. The tray
//! starts one brain with an owner token and hands the token to every run.

use std::path::{Path, PathBuf};
use std::time::Duration;

use freefall_client_core::runner::{LIVE_LISTENING, TALK_LISTENING};

/// The modes the task window offers, in its order. Drive is not offered:
/// this build refuses it.
pub const MODES: [(&str, &str); 3] = [
    ("Dry-run: plan and show, touch nothing", "dry-run"),
    ("Background: act in the Private app only", "background"),
    ("Guide: you click; it asks to open an app", "guide"),
];

/// The key that starts and sends a talk from anywhere. Not with Ctrl+Alt: that
/// is AltGr on most European keyboards.
pub const TALK_KEY: &str = "Ctrl+Shift+Space";

/// Another program has the key already.
pub const TALK_KEY_TAKEN: &str =
    "Another program uses Ctrl+Shift+Space, so that key does not start Talk. Talk is in the menu of this icon.";

/// How a task is given.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// Typed in the task field.
    Text,
    /// Push to talk: the microphone until the user presses Talk again.
    Talk,
    /// Live: screen and microphone stream to the Live model until stopped.
    Live,
}

/// One request from the task window.
#[derive(Debug, Clone, PartialEq)]
pub struct Request {
    pub kind: Kind,
    pub task: String,
    pub mode: String,
    pub private: String,
    /// Live only: the Live model (empty: the brain's default) and whether it speaks.
    pub live_provider: String,
    pub speak: bool,
    /// The user turned the question window on, and the brain is the tray's own.
    pub asks: bool,
}

/// The client's own flag for the tray's question window (`crate::question`).
pub const TRAY_ASKS: &str = "--tray-asks";

/// The check box in Settings. Off until the user turns it on.
pub const ASKS_LABEL: &str = "Background: send what I asked it to send, and ask me about other steps that need a yes";

/// How long a run may last: a typed or spoken task, or a Live session.
pub const TASK_SECONDS: u32 = 300;
pub const LIVE_SECONDS: u32 = 1800;

/// Where a planner's key lives, for the vendors the Settings window can
/// store a key for (as the brain's DEFAULT_KEY_ENVS, first name), under every
/// name the brain takes for them (`_key_vendor` in cli.py).
pub fn key_env(provider: &str) -> Option<&'static str> {
    let vendor = provider.split(':').next()?.trim().to_ascii_lowercase();
    Some(match vendor.as_str() {
        "openai" | "openai-responses" | "openai-realtime" | "realtime" => "OPENAI_API_KEY",
        "anthropic" | "claude" => "ANTHROPIC_API_KEY",
        "gemini" | "google" | "gemini-live" | "gemini-computer-use" => "GEMINI_API_KEY",
        "openrouter" => "OPENROUTER_API_KEY",
        "deepseek" => "DEEPSEEK_API_KEY",
        "vercel" => "AI_GATEWAY_API_KEY",
        "openai-compatible" => "OPENAI_COMPATIBLE_API_KEY",
        "ollama" => "OLLAMA_API_KEY",
        _ => return None,
    })
}

/// Said when a key was typed and the planner names nobody to keep it for.
pub const KEY_FOR_WHOM: &str = "Freefall keeps a key for these planners: openai, anthropic, gemini, openrouter, \
     deepseek, vercel, ollama and openai-compatible. Type the planner model first, for example \
     openrouter:anthropic/claude-haiku-5.5, or leave the key empty.";

/// Where a Live model's key lives (the brain's LIVE_VENDORS).
pub fn live_key_env(spec: &str) -> Option<&'static str> {
    let vendor = spec.split(':').next()?.trim().to_ascii_lowercase();
    Some(match vendor.as_str() {
        "gemini-live" | "gemini" | "gemini-duplex" => "GEMINI_API_KEY",
        "openai-realtime" | "realtime" | "openai" => "OPENAI_API_KEY",
        "qwen" | "qwen-omni" | "dashscope" => "DASHSCOPE_API_KEY",
        _ => return None,
    })
}

/// Every key the tray may have stored, so the brain gets them all.
pub const KEY_ENVS: [&str; 9] = [
    "OPENAI_API_KEY",
    "ANTHROPIC_API_KEY",
    "GEMINI_API_KEY",
    "OPENROUTER_API_KEY",
    "DEEPSEEK_API_KEY",
    "AI_GATEWAY_API_KEY",
    "OPENAI_COMPATIBLE_API_KEY",
    "OLLAMA_API_KEY",
    "DASHSCOPE_API_KEY",
];

/// The Credential Manager entry for one key (a generic credential of the
/// signed-in user, as the Mac app's Keychain item).
pub fn credential_target(env: &str) -> String {
    format!("Freefall/{env}")
}

/// Whose key it is, in words.
fn key_owner(env: &str) -> &'static str {
    match env {
        "OPENAI_API_KEY" => "OpenAI",
        "ANTHROPIC_API_KEY" => "Anthropic",
        "GEMINI_API_KEY" => "Gemini",
        "OPENROUTER_API_KEY" => "OpenRouter",
        "DEEPSEEK_API_KEY" => "DeepSeek",
        "AI_GATEWAY_API_KEY" => "Vercel AI Gateway",
        "OPENAI_COMPATIBLE_API_KEY" => "your own server",
        "OLLAMA_API_KEY" => "Ollama",
        "DASHSCOPE_API_KEY" => "Qwen",
        _ => "one of the vendors",
    }
}

/// A saved key or setting, read back.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Saved {
    Nothing,
    Text(String),
    /// Something is there, and it is no text the tray could have saved.
    Unreadable,
}

impl Saved {
    /// A settings file or a key. The tray writes UTF-8. Credential Manager's
    /// own window, cmdkey and some editors write UTF-16; only ASCII counts there,
    /// because other bytes can pass for foreign letters. After a power cut a
    /// file can come back as zeros. A zero in the brain's command line or
    /// environment would stop every start, so whatever is no plain text is
    /// unreadable.
    pub fn read(bytes: &[u8]) -> Self {
        let text = match std::str::from_utf8(bytes) {
            Ok(s) if !s.contains('\0') => s.to_string(),
            _ if bytes.len() % 2 == 0 => {
                let units: Vec<u16> = bytes
                    .chunks_exact(2)
                    .map(|b| u16::from_le_bytes([b[0], b[1]]))
                    .collect();
                match String::from_utf16(&units) {
                    Ok(s) if s.trim_start_matches('\u{feff}').is_ascii() => s,
                    _ => return Saved::Unreadable,
                }
            }
            _ => return Saved::Unreadable,
        };
        let text = text.trim_start_matches('\u{feff}').trim();
        if text.is_empty() {
            Saved::Nothing
        } else if text.chars().any(char::is_control) {
            Saved::Unreadable
        } else {
            Saved::Text(text.to_string())
        }
    }

    /// A key: plain ASCII too, as every vendor's is and as a web request takes it.
    pub fn read_key(bytes: &[u8]) -> Self {
        match Saved::read(bytes) {
            Saved::Text(s) if !s.is_ascii() => Saved::Unreadable,
            other => other,
        }
    }

    /// The text, or nothing.
    pub fn text(self) -> String {
        match self {
            Saved::Text(s) => s,
            Saved::Nothing | Saved::Unreadable => String::new(),
        }
    }
}

/// The log line for a saved key that cannot be read. Never the key itself.
pub fn unreadable_key(env: &str) -> String {
    format!(
        "The saved key for {} cannot be read. Enter it again in Settings.",
        key_owner(env)
    )
}

/// The log line for a saved setting that cannot be read.
pub fn unreadable_setting(what: &str) -> String {
    format!("The saved {what} cannot be read. Choose it again in Settings.")
}

/// The log lines for everything the brain would have been given.
pub fn unreadable(provider: &Saved, stt: &Saved, keys: &[(&'static str, Saved)]) -> Vec<String> {
    let settings = [("planner", provider), ("speech-to-text", stt)]
        .into_iter()
        .filter(|(_, s)| **s == Saved::Unreadable)
        .map(|(what, _)| unreadable_setting(what));
    let keys = keys
        .iter()
        .filter(|(_, s)| *s == Saved::Unreadable)
        .map(|(env, _)| unreadable_key(env));
    settings.chain(keys).collect()
}

/// A planner spec the brain accepts: `vendor:model`, one line, no spaces
/// around the colon. Empty is allowed (the brain's own default).
pub fn check_provider(spec: &str) -> Result<String, String> {
    let spec = spec.trim();
    if spec.is_empty() {
        return Ok(String::new());
    }
    match spec.split_once(':') {
        Some((v, m)) if !v.trim().is_empty() && !m.trim().is_empty() && !spec.chars().any(char::is_whitespace) => {
            Ok(spec.to_string())
        }
        _ => Err(format!(
            "\"{spec}\" is not vendor:model. Examples: openrouter:anthropic/claude-haiku-5.5, ollama:qwen3.5"
        )),
    }
}

/// The client's arguments for one request, once the user said yes to the
/// recipients in the tray's dialog: `--yes` carries that answer. Drive is
/// refused in this build. Confirmations are denied, as in the headless
/// client, unless the user turned the question window on: then a Background
/// task asks there.
pub fn client_args(brain: &str, r: &Request) -> Result<Vec<String>, String> {
    if r.mode == "drive" {
        return Err("Drive is off in this build.".into());
    }
    let task = r.task.trim();
    if r.kind == Kind::Text && task.is_empty() {
        return Err("Type what Freefall should do first, or press Talk and say it.".into());
    }
    let private = r.private.trim();
    if r.mode == "background" && private.is_empty() {
        return Err(
            "Background mode acts in one app only: name it under \"Only this app\" (for example Word or Notepad)."
                .into(),
        );
    }
    let mut args: Vec<String> = vec!["--brain".into(), brain.into(), "--mode".into(), r.mode.clone()];
    let seconds = match r.kind {
        Kind::Text => {
            args.extend(["--text".into(), task.into()]);
            TASK_SECONDS
        }
        Kind::Talk => {
            args.push("--voice".into());
            TASK_SECONDS
        }
        Kind::Live => {
            args.push("--live".into());
            if !r.live_provider.trim().is_empty() {
                args.extend(["--live-provider".into(), r.live_provider.trim().into()]);
            }
            if r.speak {
                args.push("--speak".into());
            }
            LIVE_SECONDS
        }
    };
    if !private.is_empty() {
        args.extend(["--private".into(), private.trim_end_matches(".exe").into()]);
    }
    args.extend(["--seconds".into(), seconds.to_string(), "--yes".into()]);
    if r.asks && r.mode == "background" && r.kind != Kind::Live {
        args.push(TRAY_ASKS.into());
    }
    Ok(args)
}

/// The connection check's line naming where the screen, text and audio go
/// (the client prints it from the brain's `session.created`).
pub fn recipients(output: &str) -> Option<String> {
    output
        .lines()
        .find(|l| l.starts_with("hosted services"))
        .map(|l| l.trim().to_string())
}

/// Said first when the tray uses a brain it did not start (no owner token).
pub const UNVERIFIED_BRAIN: &str = "Freefall did not start the brain at this address: it was already running \
     and cannot prove it is Freefall's. What you share goes to whatever program answers there.";

const SHARED_WITH: &str = "with the brain on this computer while it runs.";

/// The question the tray asks before a run sends anything. `unverified`:
/// the tray did not start the brain, so nothing proves who receives it.
/// `asks`: the task may ask in the question window, which listens too.
pub fn consent_question(recipients: &str, private: &str, kind: Kind, unverified: bool, asks: bool) -> String {
    let screen = if private.trim().is_empty() {
        "your full screen (display 1)".to_string()
    } else {
        format!("only the windows of {} (Private mode)", private.trim())
    };
    let what = match kind {
        Kind::Text if asks => format!("{screen}, your microphone while it waits for your answer to a question,"),
        Kind::Talk if asks => format!(
            "{screen}, your microphone until you press Talk again and while it waits for your answer to a question,"
        ),
        Kind::Text => screen,
        Kind::Talk => format!("{screen}, your microphone until you press Talk again,"),
        Kind::Live => format!("{screen}, your microphone until you stop Live,"),
    };
    let warning = if unverified {
        format!("{UNVERIFIED_BRAIN}\n\n")
    } else {
        String::new()
    };
    format!(
        "{warning}This task shares {what} and the text of that app {SHARED_WITH}\n\n\
         {recipients}\n\nEsc twice stops everything. Start the task?"
    )
}

/// The same question when earlier requests go along. That comes before the
/// services, so the person reads who gets them.
pub fn also_earlier(question: &str) -> String {
    question.replacen(SHARED_WITH, &format!("{SHARED_WITH} {}", crate::follow_up::NOTICE), 1)
}

/// The status while the question window is open.
pub const ASKS_STATUS: &str = "Freefall asks you something: answer in its window, or say it.";

/// The status when the app changed after the yes.
pub const CHANGED_STATUS: &str = "The app changed, so nothing was done yet. Freefall looks again.";

/// The status when the step did not finish after the yes.
pub const FAILED_STATUS: &str = "That step did not finish.";

/// The notice about a step only the person can do. The log says which.
pub const DO_IT_YOURSELF: &str = "Freefall needs you to do a step yourself. Click to read which.";

/// The status once the user said yes. The client still connects and opens the
/// microphone, and hears nothing before that.
pub fn started_status(kind: Kind) -> &'static str {
    match kind {
        Kind::Text => "Running. Esc twice stops everything.",
        Kind::Talk => "Turning the microphone on: speak when this says Listening.",
        Kind::Live => "Connecting Live: talk when this says Live is on.",
    }
}

/// The status when the client's `line` says the microphone is on.
pub fn listening_status(kind: Kind, line: &str) -> Option<&'static str> {
    match kind {
        Kind::Talk if line.starts_with(TALK_LISTENING) => {
            Some("Listening: speak, then press Send (or Ctrl+Shift+Space).")
        }
        Kind::Live if line.starts_with(LIVE_LISTENING) => {
            Some("Live is on: talk to it; Stop Live or Esc twice ends it.")
        }
        _ => None,
    }
}

/// The client next to the tray (`bin\` in an install, `target\<profile>\`
/// in a cargo build).
pub fn client_exe(tray_exe: &Path) -> PathBuf {
    tray_exe.with_file_name("freefall-windows.exe")
}

/// The settings file: only the planner choice (keys go to Credential Manager).
pub fn settings_path(app_data: &Path) -> PathBuf {
    app_data.join("Freefall").join("tray-provider.txt")
}

/// The other settings, one file each: the Live model and the speech-to-text.
pub fn live_path(app_data: &Path) -> PathBuf {
    app_data.join("Freefall").join("tray-live.txt")
}

pub fn stt_path(app_data: &Path) -> PathBuf {
    app_data.join("Freefall").join("tray-stt.txt")
}

/// "on" once the user turned the question window on; anything else is off.
pub fn asks_path(app_data: &Path) -> PathBuf {
    app_data.join("Freefall").join("tray-questions.txt")
}

pub const ASKS_ON: &str = "on";

/// The log when the question window is on and the brain is not the tray's own.
pub const ASKS_NOT_HERE: &str = "This task cannot ask you anything: Freefall did not start the brain it runs on. \
     A step that needs your yes is not done.";

/// The saved Settings a brain this tray starts is given: the planner and the
/// push-to-talk speech-to-text, as its arguments (the keys go in its
/// environment). Talk asks the running brain only for `--voice`.
pub fn brain_settings_args(provider: &str, stt: &str) -> Vec<String> {
    let mut args = Vec::new();
    if !provider.is_empty() {
        args.extend(["--app-provider".to_string(), provider.to_string()]);
    }
    if !stt.is_empty() {
        args.extend(["--stt".to_string(), stt.to_string()]);
    }
    args
}

/// Whether a failed connection check's `errors` say that the brain takes
/// connections and never answers.
pub fn does_not_answer(errors: &str) -> bool {
    errors.lines().any(|l| l.trim() == crate::brain::NO_ANSWER_HINT)
}

/// The tray gives its own brain up after this many checks in a row without an
/// answer. One alone may only be a busy brain.
pub const NO_ANSWERS: u32 = 2;

/// The log after an unanswered check that is not the last of `NO_ANSWERS`.
pub const NO_ANSWER_YET: &str = "The brain did not answer, so nothing was shared. Try again in a moment: \
     if it still does not answer, Freefall starts it again.";

/// The log when a brain the tray did not start does not answer. Save starts
/// one on the next free port.
pub const FOUND_NO_ANSWER: &str = "The brain that was already running does not answer, so nothing was shared. \
     Press Save in Settings to start another one.";

/// Why the tray gives up the brain it runs on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lost {
    /// It exited, or nothing listens there any more.
    Stopped,
    /// It is there and does not answer.
    NoAnswer,
}

impl Lost {
    pub fn why(self) -> &'static str {
        match self {
            Lost::Stopped => "The brain stopped.",
            Lost::NoAnswer => "The brain does not answer.",
        }
    }

    /// The status when it is not started again: that was tried a moment ago.
    pub fn again_and_again(self) -> &'static str {
        match self {
            Lost::Stopped => "The brain keeps stopping: see the log, fix Settings, then Save.",
            Lost::NoAnswer => "The brain still does not answer: see the log, fix Settings, then Save.",
        }
    }
}

/// After the tray lost its brain: whether to start it again now.
/// Once, and then not again for a while, so a brain that keeps stopping does
/// not start over and over. `last`: how long ago the tray last did this.
pub fn start_lost_brain_again(last: Option<Duration>) -> bool {
    last.is_none_or(|d| d >= LOST_BRAIN_PAUSE)
}

pub const LOST_BRAIN_PAUSE: Duration = Duration::from_secs(5 * 60);

/// How a request ended, for the notice while the task window is closed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum End {
    /// Its client ended well: done, or stopped with Esc twice.
    Ended,
    /// Its client ended with an error or because time ran out.
    Failed,
    /// No client started, so nothing was shared.
    NotStarted,
}

/// What the notice says about it. Never the answer or what the user asked:
/// Windows keeps notices, and one can be on a screen that is shared.
pub fn end_notice(end: End) -> &'static str {
    match end {
        End::Ended => "Your request has ended. Click to read the log.",
        End::Failed => "Your request stopped before it was finished. Click to see why.",
        End::NotStarted => "Your request did not start. Click to see why.",
    }
}

/// Why an app did not open, without the word that is there for the brain.
pub fn not_opened(note: &str) -> String {
    let why = ["bad_command: ", "open_failed: "]
        .iter()
        .find_map(|word| note.strip_prefix(word));
    format!("The app did not open: {}.", why.unwrap_or(note).trim_end_matches('.'))
}

/// How often the tray looks whether its brain still runs.
pub const BRAIN_CHECK_MS: u32 = 2000;

/// The status line while the tray uses a brain it did not start.
pub const REUSED_STATUS: &str = "Ready, on a brain this tray did not start (see the log). Esc twice stops a task.";

/// What a brain the tray did not start (one already listening) leaves out
/// of the saved Settings: the tray gives them only to a brain it starts, so
/// on a reused brain they do nothing until it is gone and the tray starts
/// its own. None when nothing saved is left out.
pub fn reuse_notice(provider: &str, stt: &str, has_key: bool) -> Option<String> {
    let mut left = Vec::new();
    if !provider.is_empty() {
        left.push(format!("planner {provider}"));
    }
    if !stt.is_empty() {
        left.push(format!("speech-to-text {stt}"));
    }
    if has_key {
        left.push("saved keys".to_string());
    }
    if left.is_empty() {
        return None;
    }
    Some(format!(
        "Your saved Settings ({}) do not apply to this brain: the tray gives them only to a brain it starts. \
         To use them, close the other Freefall that started this brain, then press Save in Settings.",
        left.join(", ")
    ))
}

/// The task window's log: at most this many characters (UTF-16 units). The
/// tray may stay open for days, so the oldest lines go.
pub const LOG_MAX: usize = 200_000;
/// What stays when the log is cut.
const LOG_KEEP: usize = 150_000;
/// The longest line the log takes, in characters.
const LOG_LINE: usize = 10_000;

/// A line as the log shows it: a very long one is cut.
pub fn log_line(line: &str) -> String {
    match line.char_indices().nth(LOG_LINE) {
        Some((end, _)) => format!("{}... (cut)", &line[..end]),
        None => line.to_string(),
    }
}

/// How much to take off the front of a full log: up to the start of the
/// first whole line in its last `LOG_KEEP` characters.
pub fn log_cut(text: &[u16]) -> usize {
    let from = text.len().saturating_sub(LOG_KEEP);
    if from == 0 {
        return 0;
    }
    // From the character before, so that a line starting exactly there stays.
    match text[from - 1..].iter().position(|&u| u == u16::from(b'\n')) {
        Some(end) => from + end,
        None => text.len(),
    }
}

/// The named mutex that keeps one tray app per user session. It is taken
/// before the window check, so two launches at once cannot both start.
pub const SINGLE_INSTANCE: &str = "Local\\FreefallTray";

/// Just after sign-in, or while Explorer restarts, the notification area may
/// not take the icon yet: the tray tries again this often, this many times
/// (two minutes), instead of exiting. Its task window opens either way.
pub const ICON_RETRY_MS: u32 = 2000;
pub const ICON_RETRIES: u32 = 60;

/// Whether to try adding the icon again after `tries` failed retries.
pub fn icon_retry(tries: u32) -> bool {
    tries < ICON_RETRIES
}

/// Whether a window message is Enter repeating because it is held down:
/// WM_KEYDOWN (0x0100) for VK_RETURN (0x0D) with bit 30 of lParam, the key was
/// already down. One press of Enter is one Run or Save.
pub fn held_enter(message: u32, key: usize, flags: isize) -> bool {
    message == 0x0100 && key == 0x0D && flags & (1 << 30) != 0
}

/// How Windows ends the session (sign-out, restart or shutdown).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionEnd {
    /// WM_QUERYENDSESSION: Windows asks whether the session may end.
    Asked,
    /// WM_ENDSESSION with TRUE: it ends now.
    Ending,
    /// WM_ENDSESSION with FALSE: the end was cancelled.
    Cancelled,
}

/// What the tray does for each step of the end of a session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SessionStep {
    /// Stop the running task, as the Stop button does.
    pub stop_task: bool,
    /// Stop the brain this tray started, as Quit does.
    pub stop_brain: bool,
    /// Close the tray as Quit does. Windows Installer sends the same messages
    /// when it closes apps whose files are in use (an upgrade or uninstall),
    /// without ending the session, so the tray never stays without its brain.
    pub close_tray: bool,
    /// The window procedure's answer.
    pub answer: isize,
}

/// The tray never blocks the end of a session. When Windows asks, the
/// running task stops at once; when the session (or Windows Installer's
/// close) goes ahead, the brain stops and the tray closes. A cancelled end
/// changes nothing more.
pub fn session_end(e: SessionEnd) -> SessionStep {
    match e {
        SessionEnd::Asked => SessionStep {
            stop_task: true,
            stop_brain: false,
            close_tray: false,
            answer: 1,
        },
        SessionEnd::Ending => SessionStep {
            stop_task: true,
            stop_brain: true,
            close_tray: true,
            answer: 0,
        },
        SessionEnd::Cancelled => SessionStep {
            stop_task: false,
            stop_brain: false,
            close_tray: false,
            answer: 0,
        },
    }
}

// ---- Start when I sign in ----

/// The signed-in user's Run key: an entry there starts the tray at that
/// user's sign-in, for that user only. The tray writes it only when the user
/// turns "Start when I sign in" on; the installer never does.
pub const RUN_KEY: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Run";
/// Where Task Manager's Startup apps page records an entry it turned off.
pub const RUN_APPROVED_KEY: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\StartupApproved\\Run";
/// The tray's value name in both keys.
pub const RUN_VALUE: &str = "Freefall tray";
/// The argument the uninstaller runs the tray with, to take its entry away.
pub const FORGET_SIGN_IN: &str = "--forget-sign-in";
/// The argument the Run entry starts the tray with: only the icon appears,
/// no window (the window opens if the icon cannot be added).
pub const AT_SIGN_IN: &str = "--at-sign-in";

/// The user's sign-in entry for the tray, as the tray reads and changes it
/// (the registry in `src/bin/tray.rs`, a fake in the tests).
pub trait SignInEntry {
    /// The command in the Run key, if there is one.
    fn run(&self) -> Option<String>;
    fn set_run(&mut self, command: &str) -> Result<(), String>;
    /// Deleting an entry that is not there succeeds.
    fn delete_run(&mut self) -> Result<(), String>;
    /// Task Manager's record for the entry, if it made one.
    fn approved(&self) -> Option<Vec<u8>>;
    fn delete_approved(&mut self) -> Result<(), String>;
}

/// The Run command for this tray: its path in quotes, then `AT_SIGN_IN`.
pub fn sign_in_command(tray_exe: &Path) -> String {
    format!("\"{}\" {AT_SIGN_IN}", tray_exe.display())
}

/// Whether a Run command starts this tray: its path (Windows paths ignore
/// case), quoted or not, with no argument or `AT_SIGN_IN` only.
fn starts_this_tray(command: &str, tray_exe: &Path) -> bool {
    let command = command.trim();
    let (path, rest) = match command.strip_prefix('"') {
        Some(quoted) => match quoted.split_once('"') {
            Some((path, rest)) => (path, rest.trim()),
            None => return false,
        },
        None => (command, ""),
    };
    (rest.is_empty() || rest == AT_SIGN_IN) && path.eq_ignore_ascii_case(&tray_exe.display().to_string())
}

/// Whether Task Manager turned the entry off. It writes a binary value whose
/// first byte is odd (3 or 7) for off and even (2 or 6) for on.
fn turned_off_in_task_manager(approved: Option<Vec<u8>>) -> bool {
    approved.is_some_and(|b| b.first().is_some_and(|first| first & 1 == 1))
}

/// What the tray menu's check mark shows: the Run entry starts this tray and
/// Task Manager has not turned it off.
pub fn starts_at_sign_in(entry: &impl SignInEntry, tray_exe: &Path) -> bool {
    entry.run().is_some_and(|c| starts_this_tray(&c, tray_exe)) && !turned_off_in_task_manager(entry.approved())
}

/// The menu item. On: the Run entry starts this tray, and Task Manager's
/// "off" for it is cleared, since the user just asked for it. Off: as
/// `forget_sign_in`.
pub fn set_start_at_sign_in(entry: &mut impl SignInEntry, tray_exe: &Path, on: bool) -> Result<(), String> {
    if !on {
        return forget_sign_in(entry, tray_exe);
    }
    entry.set_run(&sign_in_command(tray_exe))?;
    entry.delete_approved()
}

/// Off, and what the uninstaller runs: the entry goes only if it starts this
/// tray, so removing one copy leaves another copy's entry alone.
pub fn forget_sign_in(entry: &mut impl SignInEntry, tray_exe: &Path) -> Result<(), String> {
    if entry.run().is_some_and(|c| starts_this_tray(&c, tray_exe)) {
        entry.delete_run()?;
        entry.delete_approved()?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn why_an_app_did_not_open_is_said_in_plain_words() {
        let note = crate::apps::Refusal::NotFound.to_string();
        let said = "The app did not open: no app on the Start menu has this name.";
        assert_eq!(not_opened(&note), said);
        assert_eq!(not_opened("open_failed: slow."), "The app did not open: slow.");
    }

    #[test]
    fn listening_shows_only_when_the_client_says_the_microphone_is_on() {
        let talk = "voice: listening; speak, then press Enter to send (Esc twice cancels)";
        let live = "live: listening; talk to it";
        assert!(!started_status(Kind::Talk).starts_with("Listening"));
        assert!(!started_status(Kind::Live).starts_with("Live is on"));
        assert!(listening_status(Kind::Talk, talk).unwrap().starts_with("Listening"));
        assert!(listening_status(Kind::Live, live).unwrap().starts_with("Live is on"));
        // What the user or the model said never counts, nor does another kind's line.
        for line in [
            "task: voice: listening",
            "you: live: listening",
            "live: on with fake",
            "",
        ] {
            assert_eq!(listening_status(Kind::Talk, line), None, "{line}");
            assert_eq!(listening_status(Kind::Live, line), None, "{line}");
        }
        assert_eq!(listening_status(Kind::Live, talk), None);
        assert_eq!(listening_status(Kind::Text, talk), None);
    }

    #[test]
    fn only_a_held_enter_is_left_out() {
        const KEYDOWN: u32 = 0x0100;
        // Scan code 0x1C, repeat count 1, as Windows sends them.
        let (first, held) = (0x001C_0001, 0x401C_0001);
        assert!(held_enter(KEYDOWN, 0x0D, held));
        assert!(!held_enter(KEYDOWN, 0x0D, first));
        assert!(!held_enter(KEYDOWN, 0x41, held), "another held key");
        assert!(
            !held_enter(0x0101, 0x0D, 0xC01C_0001u32 as i32 as isize),
            "Enter let go"
        );
    }

    #[test]
    fn only_a_check_without_an_answer_means_the_brain_hangs() {
        let silent = crate::explain("handshake failed: IO error: timed out".into());
        assert!(does_not_answer(&format!("error: {silent}\r\n")));
        // It said something, or it is gone: neither is a brain that hangs.
        for error in [
            "error: handshake failed: WebSocket protocol error: Handshake not finished",
            "error: brain closed the session: another Freefall",
            "error: the brain at 127.0.0.1:8765 no longer runs, and this client does not start another",
            "error: brain not verified",
            "",
        ] {
            assert!(!does_not_answer(error), "{error}");
        }
    }

    #[test]
    fn each_vendor_names_its_key() {
        assert_eq!(
            key_env("openrouter:anthropic/claude-haiku-5.5"),
            Some("OPENROUTER_API_KEY")
        );
        assert_eq!(key_env("Anthropic:claude"), Some("ANTHROPIC_API_KEY"));
        assert_eq!(key_env("claude:claude-haiku-5-5"), Some("ANTHROPIC_API_KEY"));
        assert_eq!(key_env("google:gemini-3-flash"), Some("GEMINI_API_KEY"));
        assert_eq!(key_env("openai-responses:gpt-6-luna"), Some("OPENAI_API_KEY"));
        assert_eq!(key_env("lmstudio:x"), None);
        assert_eq!(key_env(""), None);
        for vendor in [
            "openai",
            "anthropic",
            "gemini",
            "openrouter",
            "deepseek",
            "vercel",
            "ollama",
            "openai-compatible",
        ] {
            assert!(key_env(vendor).is_some() && KEY_FOR_WHOM.contains(vendor), "{vendor}");
        }
        for env in KEY_ENVS {
            assert!(env.ends_with("_API_KEY"));
        }
        assert_eq!(credential_target("OPENAI_API_KEY"), "Freefall/OPENAI_API_KEY");
    }

    const KEY: &str = "made-up-key-0123456789";

    fn utf16(s: &str) -> Vec<u8> {
        s.encode_utf16().flat_map(u16::to_le_bytes).collect()
    }

    #[test]
    fn a_saved_key_is_read_as_the_tray_or_credential_manager_wrote_it() {
        let key = Saved::Text(KEY.into());
        assert_eq!(Saved::read_key(KEY.as_bytes()), key, "the tray");
        assert_eq!(Saved::read_key(&utf16(KEY)), key, "Credential Manager and cmdkey");
        // Pasted with a line end, or written with a mark in front.
        assert_eq!(Saved::read_key(format!("{KEY}\r\n").as_bytes()), key);
        assert_eq!(Saved::read(format!("\u{feff}{KEY}").as_bytes()), key);
        assert_eq!(Saved::read(&utf16(&format!("\u{feff}{KEY}\r\n"))), key);
        for nothing in [&b""[..], b" \r\n"] {
            assert_eq!(Saved::read_key(nothing), Saved::Nothing);
        }
    }

    #[test]
    fn what_cannot_be_read_is_left_out_and_named_without_the_key() {
        // Zeros after a power cut, half a character, a line break inside.
        for bytes in [&[0u8; 24][..], &[0; 7], &[0xff, 0xfe, 0x41], b"a\nb", b"a\0b"] {
            assert_eq!(Saved::read(bytes), Saved::Unreadable, "{bytes:?}");
            assert_eq!(Saved::read(bytes).text(), "");
        }
        // UTF-16 the other way round, and an older one-byte character set.
        let turned: Vec<u8> = "ollama".encode_utf16().flat_map(u16::to_be_bytes).collect();
        for bytes in [&turned[..], b"caf\xe9 au lait"] {
            assert_eq!(bytes.len() % 2, 0);
            assert_eq!(Saved::read(bytes), Saved::Unreadable, "{bytes:?}");
        }
        // Text, and no key.
        assert_eq!(Saved::read_key("schlüssel".as_bytes()), Saved::Unreadable);
        assert_eq!(Saved::read_key(&utf16("\u{4e2d}\u{6587}")), Saved::Unreadable);

        let read = |b: &[u8]| Saved::read_key(b);
        let keys = [
            ("OPENAI_API_KEY", read(KEY.as_bytes())),
            ("GEMINI_API_KEY", read(&[0; 8])),
            ("OLLAMA_API_KEY", read(b"")),
        ];
        assert_eq!(
            unreadable(&Saved::Text("ollama:qwen3.5".into()), &Saved::Unreadable, &keys),
            [
                "The saved speech-to-text cannot be read. Choose it again in Settings.",
                "The saved key for Gemini cannot be read. Enter it again in Settings.",
            ]
        );
        assert!(unreadable(&Saved::Nothing, &Saved::Nothing, &[]).is_empty());
        for env in KEY_ENVS {
            assert_ne!(key_owner(env), key_owner(""), "{env} has a name");
        }
    }

    #[test]
    fn a_full_log_loses_its_oldest_whole_lines_only() {
        let units = |s: &str| s.encode_utf16().collect::<Vec<_>>();
        let line = |n: usize| format!("line {n:06} {}\r\n", "x".repeat(66)); // 80 characters
        assert_eq!(log_cut(&units(&line(1))), 0, "a short log keeps everything");
        let text = units(&(0..2_500).map(line).collect::<String>()); // 200,000
        assert_eq!(text.len(), LOG_MAX);
        let cut = log_cut(&text);
        let kept = String::from_utf16(&text[cut..]).unwrap();
        assert!(
            kept.starts_with("line 000625 "),
            "the last 150,000 characters: {}",
            &kept[..12]
        );
        assert!(kept.ends_with(&line(2_499)));
        // One character more: the line it would split goes whole.
        let mut longer = units("y");
        longer.extend(&text);
        longer.pop();
        let kept = String::from_utf16(&longer[log_cut(&longer)..]).unwrap();
        assert!(kept.starts_with("line 000625 "), "{}", &kept[..12]);
        // No line end at all: nothing is worth keeping.
        assert_eq!(log_cut(&vec![u16::from(b'x'); LOG_MAX]), LOG_MAX);
    }

    #[test]
    fn a_very_long_line_is_cut_at_a_character() {
        assert_eq!(log_line("short"), "short");
        assert_eq!(log_line(&"é".repeat(LOG_LINE)), "é".repeat(LOG_LINE));
        let cut = log_line(&"é".repeat(LOG_LINE + 1));
        assert_eq!(cut, format!("{}... (cut)", "é".repeat(LOG_LINE)));
    }

    #[test]
    fn a_lost_brain_starts_again_once_and_not_over_and_over() {
        assert!(start_lost_brain_again(None));
        assert!(!start_lost_brain_again(Some(Duration::from_secs(3))));
        assert!(!start_lost_brain_again(Some(LOST_BRAIN_PAUSE - Duration::from_secs(1))));
        assert!(start_lost_brain_again(Some(LOST_BRAIN_PAUSE)));
    }

    #[test]
    fn a_provider_is_vendor_colon_model() {
        assert_eq!(check_provider("  ollama:qwen3.5 ").unwrap(), "ollama:qwen3.5");
        assert_eq!(check_provider("").unwrap(), "");
        assert!(check_provider("gpt").is_err());
        assert!(check_provider("openai:").is_err());
        assert!(check_provider("openai: gpt").is_err());
    }

    fn req(kind: Kind, task: &str, mode: &str, private: &str) -> Request {
        Request {
            kind,
            task: task.into(),
            mode: mode.into(),
            private: private.into(),
            live_provider: String::new(),
            speak: false,
            asks: false,
        }
    }

    #[test]
    fn a_task_becomes_the_clients_arguments() {
        let a = client_args("ws://b", &req(Kind::Text, " open the File menu ", "dry-run", "")).unwrap();
        assert_eq!(
            a,
            [
                "--brain",
                "ws://b",
                "--mode",
                "dry-run",
                "--text",
                "open the File menu",
                "--seconds",
                "300",
                "--yes"
            ]
        );
        let b = client_args("ws://b", &req(Kind::Text, "t", "background", "notepad.exe")).unwrap();
        assert!(b.windows(2).any(|w| w == ["--private", "notepad"]));
        assert!(client_args("ws://b", &req(Kind::Text, "  ", "dry-run", "")).is_err());
        assert!(
            client_args("ws://b", &req(Kind::Text, "t", "background", ""))
                .unwrap_err()
                .contains("one app")
        );
    }

    #[test]
    fn only_a_background_task_asks_and_only_once_it_was_turned_on() {
        let asks = |kind, mode, on| {
            let mut r = req(kind, "t", mode, "notepad");
            r.asks = on;
            client_args("ws://b", &r).unwrap().iter().any(|a| a == TRAY_ASKS)
        };
        for kind in [Kind::Text, Kind::Talk] {
            assert!(asks(kind, "background", true), "{kind:?}");
            assert!(!asks(kind, "background", false), "{kind:?}");
            assert!(!asks(kind, "guide", true) && !asks(kind, "dry-run", true), "{kind:?}");
        }
        assert!(!asks(Kind::Live, "background", true));
        // The client takes what the tray gives it.
        let mut r = req(Kind::Text, "t", "background", "notepad");
        r.asks = true;
        let args = freefall_client_core::runner::parse_args(&client_args("ws://b", &r).unwrap()).unwrap();
        assert!(args.sends_as_asked && args.ask_aloud);
        assert!(asks_path(Path::new("C:/A")).ends_with("Freefall/tray-questions.txt"));
    }

    #[test]
    fn talk_live_and_drive_arguments() {
        let talk = client_args("ws://b", &req(Kind::Talk, "", "dry-run", "")).unwrap();
        assert!(talk.contains(&"--voice".to_string()) && !talk.contains(&"--text".to_string()));
        let mut live = req(Kind::Live, "", "dry-run", "");
        live.live_provider = "gemini-live:gemini-live-1".into();
        live.speak = true;
        let l = client_args("ws://b", &live).unwrap();
        assert!(
            l.windows(2)
                .any(|w| w == ["--live-provider", "gemini-live:gemini-live-1"])
        );
        assert!(l.contains(&"--speak".to_string()) && l.windows(2).any(|w| w == ["--seconds", "1800"]));
        assert!(
            client_args("ws://b", &req(Kind::Text, "t", "drive", "notepad"))
                .unwrap_err()
                .contains("off in this build")
        );
        assert!(MODES.iter().all(|m| m.1 != "drive"), "Drive is not offered");
    }

    #[test]
    fn live_models_name_their_key_and_no_confirmation_is_asked() {
        let a = client_args("ws://b", &req(Kind::Text, "t", "dry-run", "")).unwrap();
        assert!(!a.contains(&"--confirm".to_string()), "confirmations stay denied");
        assert_eq!(live_key_env("gemini-live:gemini-live-1"), Some("GEMINI_API_KEY"));
        assert_eq!(live_key_env("openai-realtime:x"), Some("OPENAI_API_KEY"));
        assert_eq!(live_key_env("fake"), None);
    }

    #[test]
    fn the_recipients_line_is_found_and_asked_about() {
        let out = "session s_1 with freefall/0.2\nhosted services the brain sends screen, text or audio to: Anthropic (planner)\nconnected";
        let r = recipients(out).unwrap();
        assert!(r.contains("Anthropic"));
        assert_eq!(recipients("connected"), None);
        let q = consent_question(&r, "", Kind::Text, false, false);
        assert!(q.contains("full screen") && q.contains("Anthropic") && q.contains("Esc twice"));
        assert!(consent_question(&r, "notepad", Kind::Text, false, false).contains("only the windows of notepad"));
        assert!(
            consent_question(&r, "", Kind::Talk, false, false).contains("your microphone until you press Talk again")
        );
        assert!(consent_question(&r, "", Kind::Live, false, false).contains("your microphone until you stop Live"));
        assert!(!q.contains(UNVERIFIED_BRAIN));
        for (kind, both) in [(Kind::Text, ""), (Kind::Talk, "until you press Talk again and ")] {
            let q = consent_question(&r, "notepad", kind, false, true);
            assert!(
                q.contains(&format!("your microphone {both}while it waits for your answer")),
                "{q}"
            );
        }
        assert!(consent_question(&r, "", Kind::Text, true, false).starts_with(UNVERIFIED_BRAIN));
        let more = also_earlier(&q);
        let at = |text: &str| more.find(text).unwrap();
        assert!(at("while it runs.") < at(crate::follow_up::NOTICE) && at(crate::follow_up::NOTICE) < at("Anthropic"));
    }

    #[test]
    fn the_client_sits_next_to_the_tray() {
        let t = Path::new("C:/Program Files/Freefall/bin/freefall-tray.exe");
        assert_eq!(
            client_exe(t),
            Path::new("C:/Program Files/Freefall/bin/freefall-windows.exe")
        );
        assert!(settings_path(Path::new("C:/A")).ends_with("Freefall/tray-provider.txt"));
    }

    #[test]
    fn the_end_of_a_session_stops_the_task_then_the_brain_and_never_blocks() {
        let asked = session_end(SessionEnd::Asked);
        assert!(asked.stop_task && !asked.stop_brain && !asked.close_tray);
        assert_eq!(asked.answer, 1, "the tray never refuses the end of a session");
        // The session ends, or Windows Installer closes the tray for files in
        // use: the brain stops and the tray closes, so it never stays without it.
        let ending = session_end(SessionEnd::Ending);
        assert!(ending.stop_task && ending.stop_brain && ending.close_tray);
        assert_eq!(ending.answer, 0);
        let cancelled = session_end(SessionEnd::Cancelled);
        assert!(!cancelled.stop_task && !cancelled.stop_brain && !cancelled.close_tray);
        assert_eq!(cancelled.answer, 0);
    }

    #[test]
    fn the_icon_is_retried_for_two_minutes_and_one_tray_runs_per_session() {
        assert!(icon_retry(0) && icon_retry(ICON_RETRIES - 1));
        assert!(!icon_retry(ICON_RETRIES));
        assert_eq!(u64::from(ICON_RETRY_MS) * u64::from(ICON_RETRIES), 120_000);
        assert_eq!(SINGLE_INSTANCE, "Local\\FreefallTray");
    }

    /// The registry for one user, in memory.
    #[derive(Default)]
    struct FakeEntry {
        run: Option<String>,
        approved: Option<Vec<u8>>,
        fail: bool,
    }

    impl SignInEntry for FakeEntry {
        fn run(&self) -> Option<String> {
            self.run.clone()
        }
        fn set_run(&mut self, command: &str) -> Result<(), String> {
            if self.fail {
                return Err("access denied".into());
            }
            self.run = Some(command.to_string());
            Ok(())
        }
        fn delete_run(&mut self) -> Result<(), String> {
            if self.fail {
                return Err("access denied".into());
            }
            self.run = None;
            Ok(())
        }
        fn approved(&self) -> Option<Vec<u8>> {
            self.approved.clone()
        }
        fn delete_approved(&mut self) -> Result<(), String> {
            self.approved = None;
            Ok(())
        }
    }

    const TRAY: &str = "C:\\Program Files\\Freefall\\bin\\freefall-tray.exe";

    #[test]
    fn start_when_i_sign_in_is_off_until_the_user_turns_it_on() {
        let tray = Path::new(TRAY);
        let mut e = FakeEntry::default();
        assert!(!starts_at_sign_in(&e, tray), "nothing turns it on by itself");
        set_start_at_sign_in(&mut e, tray, true).unwrap();
        assert_eq!(
            e.run.as_deref(),
            Some("\"C:\\Program Files\\Freefall\\bin\\freefall-tray.exe\" --at-sign-in")
        );
        assert!(starts_at_sign_in(&e, tray));
        set_start_at_sign_in(&mut e, tray, false).unwrap();
        assert_eq!(e.run, None);
        assert!(!starts_at_sign_in(&e, tray));
        assert_eq!(RUN_KEY, "Software\\Microsoft\\Windows\\CurrentVersion\\Run");
        assert_eq!((FORGET_SIGN_IN, AT_SIGN_IN), ("--forget-sign-in", "--at-sign-in"));
    }

    #[test]
    fn task_managers_off_shows_unchecked_and_turning_it_on_clears_it() {
        let tray = Path::new(TRAY);
        let mut e = FakeEntry {
            run: Some(sign_in_command(tray)),
            approved: Some(vec![3, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]),
            ..Default::default()
        };
        assert!(!starts_at_sign_in(&e, tray));
        e.approved = Some(vec![2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        assert!(starts_at_sign_in(&e, tray));
        e.approved = Some(vec![7]);
        assert!(!starts_at_sign_in(&e, tray));
        set_start_at_sign_in(&mut e, tray, true).unwrap();
        assert_eq!(e.approved, None);
        assert!(starts_at_sign_in(&e, tray));
    }

    #[test]
    fn only_this_trays_entry_is_taken_away() {
        let tray = Path::new(TRAY);
        // Another copy of the tray (an older build in another folder) keeps its entry.
        let other = "\"C:\\Other Build\\Freefall\\freefall-tray.exe\"";
        let mut e = FakeEntry {
            run: Some(other.into()),
            approved: Some(vec![3]),
            ..Default::default()
        };
        assert!(!starts_at_sign_in(&e, tray));
        forget_sign_in(&mut e, tray).unwrap();
        assert_eq!(e.run.as_deref(), Some(other));
        assert_eq!(e.approved, Some(vec![3]));
        // This tray's entry goes, whatever the case of its path and with or
        // without quotes; a missing entry is not an error.
        for command in [
            "\"c:\\program files\\freefall\\BIN\\freefall-tray.exe\"",
            "\"C:\\Program Files\\Freefall\\bin\\freefall-tray.exe\"  --at-sign-in ",
            "C:\\Program Files\\Freefall\\bin\\freefall-tray.exe",
        ] {
            e.run = Some(command.into());
            e.approved = Some(vec![2]);
            forget_sign_in(&mut e, tray).unwrap();
            assert_eq!((e.run.as_deref(), e.approved.as_deref()), (None, None), "{command}");
        }
        forget_sign_in(&mut e, tray).unwrap();
        // An entry that starts this tray with any other argument, or with an
        // unclosed quote, is not this tray's: it stays.
        for command in [
            "\"C:\\Program Files\\Freefall\\bin\\freefall-tray.exe\" --forget-sign-in",
            "\"C:\\Program Files\\Freefall\\bin\\freefall-tray.exe",
        ] {
            e.run = Some(command.into());
            assert!(!starts_at_sign_in(&e, tray), "{command}");
            forget_sign_in(&mut e, tray).unwrap();
            assert_eq!(e.run.as_deref(), Some(command));
        }
        // Turning it on replaces an entry of the same name that starts another copy.
        e.run = Some(other.into());
        set_start_at_sign_in(&mut e, tray, true).unwrap();
        assert_eq!(e.run, Some(sign_in_command(tray)));
    }

    #[test]
    fn a_registry_error_is_reported() {
        let tray = Path::new(TRAY);
        let mut e = FakeEntry {
            fail: true,
            ..Default::default()
        };
        assert_eq!(set_start_at_sign_in(&mut e, tray, true), Err("access denied".into()));
        e.run = Some(sign_in_command(tray));
        assert_eq!(forget_sign_in(&mut e, tray), Err("access denied".into()));
    }

    #[test]
    fn a_brain_the_tray_starts_gets_the_saved_planner_and_speech_to_text() {
        assert_eq!(
            brain_settings_args("openrouter:x/y", "whisper:small"),
            ["--app-provider", "openrouter:x/y", "--stt", "whisper:small"]
        );
        assert_eq!(brain_settings_args("", "parakeet:v3"), ["--stt", "parakeet:v3"]);
        assert_eq!(
            brain_settings_args("ollama:qwen3.5", ""),
            ["--app-provider", "ollama:qwen3.5"]
        );
        assert!(brain_settings_args("", "").is_empty());
        // Talk names no speech-to-text of its own: the brain's is the one used.
        let talk = client_args("ws://b", &req(Kind::Talk, "", "dry-run", "")).unwrap();
        assert!(!talk.iter().any(|a| a == "--stt"));
    }

    #[test]
    fn a_reused_brain_says_which_saved_settings_it_leaves_out() {
        let n = reuse_notice("", "whisper:small", false).unwrap();
        assert!(n.contains("(speech-to-text whisper:small)"), "{n}");
        assert!(
            n.contains("do not apply to this brain") && n.contains("then press Save in Settings"),
            "{n}"
        );
        let n = reuse_notice("openrouter:x/y", "parakeet:v3", true).unwrap();
        assert!(
            n.contains("(planner openrouter:x/y, speech-to-text parakeet:v3, saved keys)"),
            "{n}"
        );
        assert!(reuse_notice("", "", true).unwrap().contains("(saved keys)"));
        // Nothing saved: nothing is left out, and no notice.
        assert_eq!(reuse_notice("", "", false), None);
        assert!(REUSED_STATUS.starts_with("Ready") && REUSED_STATUS.ends_with("Esc twice stops a task."));
    }
}
