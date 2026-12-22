//! The command line both client binaries share.
//!
//! ```text
//! freefall-windows --fake [--brain ws://127.0.0.1:8765/v1/session] [--text "..."]
//!                  [--mode dry-run|background|guide] [--private NAME] [--seconds N]
//!                  [--voice | --voice-file WAV] [--live [--live-provider SPEC] [--speak]]
//!                  [--confirm deny] [--yes]
//! ```
//!
//! A task is typed (`--text`), spoken (`--voice`: the microphone until Enter
//! or the end of input; `--voice-file`: a WAV file) or Live (`--live`: the
//! screen and the microphone stream to the Live model until Enter, Esc twice
//! or `--seconds`). Drive is refused in this build.
//! Confirmations are denied: this build refuses `--confirm ask`, which prints
//! each one as an `ask` line and takes `answer <id> yes` on stdin (`crate::ask`).
//! `--tray-asks` is the tray's: it shows those lines in a window, and says
//! itself when something goes ahead that the person asked for.
//!
//! Dry-run is the default. `--fake` uses the fake backends (fixture frame,
//! scripted accessibility tree, input recorder): nothing on this machine is
//! captured or touched. Without `--fake` the OS backends are used once they
//! exist. A headless client denies every confirmation.

use std::time::{Duration, Instant};

use crate::ask::{self, Outcome};
use crate::backend::Backends;
use crate::consent;
use crate::disclosure;
use crate::earlier::Earlier;
use crate::fakes;
use crate::guide_apps::GuideApps;
use crate::owner;
use crate::privacy::{CaptureScope, TargetBinding, private_display};
use crate::protocol::{BrainEvent, CommandResult, DEFAULT_BRAIN_URL, Mode};
use crate::safety::ConfirmPolicy;
use crate::session::{ANOTHER_FREEFALL, Client, ClientConfig, UserMonitor};
use crate::spoken::{self, Answers, Do};
use crate::transport::{Transport, WsTransport};
use crate::voice::{self, AudioSink, Control, OpenMic};

/// Where a spoken task comes from.
#[derive(Debug, Clone, PartialEq)]
pub enum Voice {
    /// The default microphone, until Enter.
    Mic,
    /// A WAV file, played in real time.
    File(String),
}

#[derive(Debug, Clone, PartialEq)]
pub struct Args {
    pub brain: String,
    pub text: Option<String>,
    pub mode: Mode,
    pub private: Option<String>,
    pub fake: bool,
    pub seconds: u64,
    /// Accept the recipients the run names without being asked (real runs
    /// ask in the terminal before the first frame).
    pub yes: bool,
    /// Push to talk instead of `--text`.
    pub voice: Option<Voice>,
    /// Live mode instead of a task.
    pub live: bool,
    pub live_provider: Option<String>,
    /// Play the Live model's voice.
    pub speak: bool,
    /// The user allowed Drive (real clicks and keys) for this run.
    pub drive_consent: bool,
    /// Ask about each confirmation (stdout line, stdin answer) instead of denying.
    pub confirm_ask: bool,
    /// The requests before this one, from the launcher.
    pub earlier: Earlier,
    /// Read each question aloud and take a spoken answer too.
    pub ask_aloud: bool,
    /// What the person asked for goes ahead unless they stop it: the launcher
    /// shows it and counts (`crate::ask`).
    pub sends_as_asked: bool,
}

pub fn parse_args(args: &[String]) -> Result<Args, String> {
    parse_options(args, &[])
}

/// Each client-only operation in `locals` runs by itself: `Ok(None)` when
/// `args` is exactly one of them. Their names are still valid as option values.
pub fn parse_with_locals(args: &[String], locals: &[&str]) -> Result<Option<Args>, String> {
    if matches!(args, [arg] if locals.contains(&arg.as_str())) {
        return Ok(None);
    }
    parse_options(args, locals).map(Some)
}

fn parse_options(args: &[String], locals: &[&str]) -> Result<Args, String> {
    let mut a = Args {
        brain: DEFAULT_BRAIN_URL.into(),
        text: None,
        mode: Mode::DryRun,
        private: None,
        fake: false,
        seconds: 30,
        yes: false,
        voice: None,
        live: false,
        live_provider: None,
        speak: false,
        drive_consent: false,
        confirm_ask: false,
        earlier: Earlier::None,
        ask_aloud: false,
        sends_as_asked: false,
    };
    let mut tray_asks = false;
    let mut it = args.iter();
    while let Some(flag) = it.next() {
        let mut value = || it.next().cloned().ok_or(format!("{flag} needs a value"));
        match flag.as_str() {
            "--brain" => a.brain = value()?,
            "--text" => a.text = Some(value()?),
            "--mode" => a.mode = Mode::parse(&value()?).ok_or("mode is dry-run, background, guide or drive")?,
            "--private" => a.private = Some(value()?),
            "--seconds" => a.seconds = value()?.parse().map_err(|_| "seconds must be a number")?,
            "--fake" => a.fake = true,
            "--yes" => a.yes = true,
            "--earlier" => a.earlier = Earlier::OnInput,
            "--voice" => a.voice = Some(Voice::Mic),
            "--voice-file" => a.voice = Some(Voice::File(value()?)),
            "--live" => a.live = true,
            "--live-provider" => a.live_provider = Some(value()?),
            "--speak" => a.speak = true,
            "--drive-consent" => a.drive_consent = true,
            "--ask-aloud" => a.ask_aloud = true,
            "--tray-asks" => tray_asks = true,
            "--confirm" => {
                a.confirm_ask = match value()?.as_str() {
                    "ask" => true,
                    "deny" => false,
                    _ => return Err("confirm is ask or deny".into()),
                }
            }
            "--help" | "-h" => return Err(USAGE.into()),
            other if locals.contains(&other) => return Err(format!("use {other} on its own")),
            other => return Err(format!("unknown argument {other}\n{USAGE}")),
        }
    }
    // Community Windows build: Drive stays refused, with or without
    // --drive-consent, until the fork's maintainer turns it on. Upstream's
    // TODO(drive) still applies: the drive fixes from the #55 review (held
    // keys, takeover, Esc twice, a cut-short SendInput, Private-mode targets)
    // have not run on a real Windows desktop with a real planner.
    if a.mode == Mode::Drive {
        return Err("drive mode is off in this build: it would post real clicks and keys".into());
    }
    if a.drive_consent {
        return Err("--drive-consent goes with --mode drive, which is off in this build".into());
    }
    // Community Windows build: --confirm ask is refused too, so every
    // confirmation is denied, as in the tray and the headless client.
    if a.confirm_ask {
        return Err("--confirm ask is off in this build: every confirmation is denied".into());
    }
    if a.ask_aloud {
        return Err("--ask-aloud goes with --confirm ask, which is off in this build".into());
    }
    // The tray's questions, when its user turned them on in Settings.
    if tray_asks {
        if a.mode != Mode::Background || a.live {
            return Err("--tray-asks goes with a request in background mode".into());
        }
        (a.confirm_ask, a.ask_aloud, a.sends_as_asked) = (true, true, true);
    }
    // With --live, --voice-file stands in for the microphone.
    let tasks = [a.text.is_some(), a.voice.is_some() && !a.live, a.live]
        .iter()
        .filter(|t| **t)
        .count();
    if tasks > 1 {
        return Err("give one of --text, --voice, --voice-file or --live".into());
    }
    if (a.live_provider.is_some() || a.speak) && !a.live {
        return Err("--live-provider and --speak go with --live".into());
    }
    // Background acts only on a bound app, and only --private binds one: a full
    // screen session would answer every acting line with no_target_app (#1155).
    if a.mode == Mode::Background && a.private.is_none() {
        return Err("background mode acts on one app: add --private APP, for example --private notepad".into());
    }
    if a.text.as_ref().is_some_and(|text| text.trim().is_empty()) {
        return Err("--text needs a non-empty request".into());
    }
    // The consent question reads the input too, so not without --yes.
    let asks = a.text.is_some() || (a.voice.is_some() && !a.live);
    if a.earlier != Earlier::None && (!asks || !a.yes) {
        return Err("--earlier goes with a request and --yes".into());
    }
    Ok(a)
}

pub const USAGE: &str = "usage: --fake [--brain URL] [--text TEXT | --voice | --voice-file WAV | --live [--live-provider SPEC] [--speak]] [--mode dry-run|background|guide] [--private NAME] [--seconds N] [--confirm deny] [--yes]";

/// The fake app instance `--private` binds to in fake runs.
pub const FAKE_TARGET: TargetBinding = TargetBinding {
    pid: 4242,
    start_time: 1,
};
/// The shared app is gone, often because the request closed it.
const APP_CLOSED: &str = "The app you shared has closed.";
const APP_HIDDEN: &str = "The window you shared is minimized or closed, so Freefall can no longer see it.";
const TASK_TIMEOUT: &str = "timed out before the task ended";
/// This much sound missing between two reads of the Live microphone is told.
const MISSED: Duration = Duration::from_millis(300);
const MIC_GAP: &str = "live: the microphone was gone for a moment; say it again if Live missed it";
const NO_MICROPHONE: &str = "this client has no microphone backend";
/// Brain errors that refuse the request itself: the model has no key, or a
/// scripted demo model was asked to act outside dry-run.
/// Push-to-talk failures end the run too: nothing was transcribed, so no task will come.
/// A missing model name also prevents the task from starting.
const REFUSED_REQUEST: [&str; 6] = [
    "missing_key",
    "missing_model",
    "dry_run_only",
    "audio",
    "audio_empty",
    "audio_busy",
];
/// How the line starts that says the microphone is on (the tray looks for it):
/// words spoken before it are not heard.
pub const TALK_LISTENING: &str = "voice: listening";
pub const LIVE_LISTENING: &str = "live: listening";
/// What a run without `--text` prints: it captured nothing.
pub const NO_SCREEN_SENT: &str = "connected, no screen sent (no --text: connection check only)";
/// Printed for a brain this launch did not start: it holds no token we
/// gave it, so it cannot prove what it is.
pub const NOT_VERIFIED: &str = "brain not verified: this launch did not start the brain";

/// The binaries' exit code for a run: 0 when the task finished (or there was
/// no task, only a connection check), 3 when another Freefall's brain refused
/// the run, 1 with the reason on stderr otherwise.
/// Lines already went to stdout, so a failed task still shows its results.
pub fn exit_code(result: Result<(), String>) -> i32 {
    match result {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("error: {e}");
            if e.starts_with(ANOTHER_FREEFALL) {
                ANOTHER_FREEFALL_EXIT
            } else {
                1
            }
        }
    }
}

/// The exit code when another Freefall's brain refused this run: the Start
/// menu entry tells the user to close that Freefall instead of starting a
/// second brain that cannot get the port.
pub const ANOTHER_FREEFALL_EXIT: i32 = 3;

pub fn main(client_name: &str, real: fn() -> Result<Backends, String>) -> i32 {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let a = match parse_args(&args) {
        Ok(a) => a,
        Err(e) => {
            eprintln!("{e}");
            return 2;
        }
    };
    let backends = if a.fake {
        fakes::backends(a.private.as_ref().map(|_| FAKE_TARGET)).0
    } else {
        match real() {
            Ok(b) => b,
            Err(e) => {
                eprintln!("{e}");
                return 2;
            }
        }
    };
    let mut hooks = RunHooks::fake();
    if !a.fake {
        hooks.consent = Some(consent::Gate::terminal(a.yes));
    }
    exit_code(run_with_output(client_name, &a, backends, hooks, |line| {
        println!("{line}")
    }))
}

/// What an OS binary adds to [`run`]: the real Private-mode target and the
/// user-input monitor (low-level hooks on Windows).
pub struct RunHooks {
    /// The app instance `--private NAME` binds to.
    pub target: TargetBinding,
    /// User input from the OS monitor. The session owns it and polls it
    /// between brain messages and before every command (Esc twice stops
    /// everything, other input takes over).
    pub user_events: UserMonitor,
    /// The consent step before the first frame. None only for `--fake`
    /// runs, which send the fixture frame, never this computer's screen.
    pub consent: Option<consent::Gate>,
    /// The owner token of the brain this run started itself (Windows starts
    /// the bundled brain). None: the token a launcher put in the environment
    /// for this brain URL, if any (`owner::from_env`).
    pub owner_token: Option<String>,
    /// Opens the microphone for `--voice` and `--live` (after consent).
    pub mic: Option<OpenMic>,
    /// Plays the Live model's voice (`--live --speak`).
    pub speaker: Option<AudioSink>,
    /// Lines from the launcher. None: stdin, read once a run needs it.
    pub control: Option<Control>,
    /// Launches apps, folders and URLs for `open` lines in Drive mode.
    pub opener: Option<crate::session::Opener>,
    /// Finds and opens an app in Guide mode after asking the user.
    pub guide_apps: Option<Box<dyn GuideApps>>,
    /// Reads a question aloud and opens the microphone for its answer (`--ask-aloud`).
    pub answers: Option<Answers>,
}

impl RunHooks {
    /// The hooks of a `--fake` run: the fake target, no user input, no
    /// consent step.
    pub fn fake() -> Self {
        RunHooks {
            target: FAKE_TARGET,
            user_events: Box::new(Vec::new),
            consent: None,
            owner_token: None,
            mic: None,
            speaker: None,
            control: None,
            opener: None,
            guide_apps: None,
            answers: None,
        }
    }
}

/// Connect, send one request, answer the brain until the task ends or time is up.
/// A timeout or a task the brain stopped is an error; its lines are dropped
/// (the binaries use [`run_with_output`], which prints them first).
pub fn run(client_name: &str, a: &Args, backends: Backends) -> Result<Vec<String>, String> {
    run_with(client_name, a, backends, RunHooks::fake())
}

/// [`run`] with a real target and a user-input monitor.
pub fn run_with(client_name: &str, a: &Args, backends: Backends, hooks: RunHooks) -> Result<Vec<String>, String> {
    let mut lines = Vec::new();
    run_with_output(client_name, a, backends, hooks, |line| lines.push(line))?;
    Ok(lines)
}

/// [`run_with`] that hands each line to `output` as it comes, so command
/// results and replies stay visible even when the task fails.
pub fn run_with_output(
    client_name: &str,
    a: &Args,
    backends: Backends,
    mut hooks: RunHooks,
    mut output: impl FnMut(String),
) -> Result<(), String> {
    // What a model, an app or the brain wrote cannot start a line of its own.
    let mut output = |line: String| output(ask::one_line(&line));
    // Don't submit a task the client would abandon at once.
    if a.text.is_some() && a.seconds == 0 {
        return Err(TASK_TIMEOUT.into());
    }
    let earlier = a.earlier.text()?;
    // Refuse audio that cannot work before connecting: no frame leaves for a
    // run that could never start. The microphone itself opens after consent.
    let file = match &a.voice {
        Some(Voice::File(path)) => Some((path, voice::read_file(path)?)),
        Some(Voice::Mic) if hooks.mic.is_none() => return Err(NO_MICROPHONE.into()),
        None if a.live && hooks.mic.is_none() => return Err(NO_MICROPHONE.into()),
        _ => None,
    };
    if let Some((path, samples)) = &file
        && !a.live
        && samples.len() as u64 >= voice::MAX_TALK.as_secs() * u64::from(voice::RATE)
    {
        return Err(format!(
            "{path} is too long: a spoken task has to be shorter than {} s",
            voice::MAX_TALK.as_secs()
        ));
    }
    let mut cfg = ClientConfig::new(client_name);
    // A brain this launch started proves its token before anything is sent
    // (Session::start fails otherwise); any other brain is named unverified.
    cfg.owner_token = hooks.owner_token.clone().or_else(|| owner::from_env(&a.brain));
    let verified = cfg.owner_token.is_some();
    if a.sends_as_asked && !verified {
        return Err("--tray-asks needs the brain the tray started".into());
    }
    cfg.sends_as_asked = a.sends_as_asked;
    cfg.mode = a.mode;
    cfg.drive_consent = a.drive_consent;
    if a.confirm_ask {
        cfg.confirm = ConfirmPolicy::Ask;
    }
    // Live has the microphone and the speaker to itself.
    let mut answers = hooks.answers.take().filter(|_| a.ask_aloud && a.confirm_ask && !a.live);
    cfg.voice_answers = answers.is_some();
    cfg.live = a.live;
    cfg.voice_out = a.live && a.speak && hooks.speaker.is_some();
    if let Some(name) = &a.private {
        // Select once. Capture still checks the bound instance on every frame.
        let display = if cfg.platform.as_deref() == Some("windows") {
            match backends.capture.displays().as_slice() {
                [] => return Err("no display".into()),
                [only] => only.id,
                displays => private_display(hooks.target, displays, &backends.capture.windows())
                    .ok_or_else(|| format!("no visible window of {name:?} on any display"))?,
            }
        } else {
            1
        };
        cfg.scope = CaptureScope::Private {
            display,
            binding: hooks.target,
            name: name.clone(),
        };
    }
    let t = WsTransport::connect(&a.brain, Duration::from_secs(5))?;
    let mut c = Client::new(cfg, t, backends);
    c.set_user_monitor(hooks.user_events);
    if let Some(apps) = hooks.guide_apps.take() {
        c.set_guide_apps(apps);
    }
    let created = c.start(Duration::from_secs(5))?;
    output(format!("session {} with {}", created.session, created.brain));
    if verified {
        output("brain verified: it is the brain this launch started".into());
    } else {
        output(format!("{NOT_VERIFIED} at {}", a.brain));
    }
    output(disclosure::line(&created, &disclosure::env_base_url));
    // No request, no frame: a bare launch (the Linux menu entry, the Windows
    // Start menu check) only checks the connection and sends no frame. The
    // binaries give such a run the fake backends, so no screen backend (on
    // Wayland, the screen-share dialog) is even opened.
    if a.text.is_none() && a.voice.is_none() && !a.live {
        output(NO_SCREEN_SENT.into());
        return Ok(());
    }
    // Real runs: the user accepts the recipients before the first frame.
    if let Some(gate) = &mut hooks.consent {
        // A brain on another machine receives the screen itself.
        let mut recipients = disclosure::recipients(&created, &disclosure::env_base_url);
        recipients.extend(disclosure::brain_recipient(&a.brain));
        // Only a question that waits on the user needs the connection kept
        // answered meanwhile; --yes and an earlier yes go straight to the frame.
        if gate.will_ask(&recipients) {
            c.during_consent(|| gate.check(&recipients, &mut output))?;
        } else {
            gate.check(&recipients, &mut output)?;
        }
        // A brain that already closed, even behind a label, gets no frame.
        c.closed_before_capture()?;
    }
    if let Some(text) = &earlier {
        c.set_memory(text)?;
    }
    // Stdin lines: the end of a push to talk or of Live, and confirmation
    // answers. Read only after consent, which may read stdin itself.
    let needs_control = a.confirm_ask || a.voice == Some(Voice::Mic) || (a.live && a.voice.is_none());
    let control = hooks.control.take().or_else(|| needs_control.then(Control::stdin));
    if a.live
        && a.speak
        && let Some(play) = hooks.speaker.take()
    {
        c.set_speaker(play);
    }
    if let Some(open) = hooks.opener.take() {
        c.set_opener(open);
    }
    // For a talk the microphone comes first: without one no screen is sent, and
    // what the user says while the first frame is taken is kept.
    let mic = if a.voice == Some(Voice::Mic) && !a.live {
        let open = hooks.mic.take().ok_or(NO_MICROPHONE)?;
        let source = open()?;
        output(format!(
            "{TALK_LISTENING}; speak, then press Enter to send (Esc twice cancels)"
        ));
        Some(source)
    } else {
        None
    };
    let sent = c.capture_once()?;
    for line in log_lines("capture", c.log.drain(..)) {
        output(line);
    }
    if !sent {
        // A refused first capture (Private-mode plan or guard) used to leave
        // no trace: the run exited 0 with nothing on screen (#793).
        output("first capture sent no frame".into());
    }
    let outcome = if a.live {
        let mic: OpenMic = match file {
            Some((_, samples)) => Box::new(move || Ok(voice::file_source(samples))),
            None => hooks.mic.take().ok_or(NO_MICROPHONE)?,
        };
        live(&mut c, a, mic, control.as_ref(), &mut output)
    } else {
        // --seconds is the task's time. Talking has its own limit, MAX_TALK.
        let mut start = Instant::now();
        match &a.voice {
            Some(_) => {
                let mut source = match file {
                    Some((path, samples)) => {
                        output(format!("voice: sending {path} as push to talk"));
                        voice::file_source(samples)
                    }
                    None => mic.ok_or(NO_MICROPHONE)?,
                };
                talk(&mut c, &mut source, control.as_ref(), &mut output)?;
                start = Instant::now();
            }
            None => c.send_text(a.text.as_deref().unwrap_or_default())?,
        }
        if c.stopped() {
            Ok(())
        } else {
            wait_for_task(
                &mut c,
                Duration::from_secs(a.seconds),
                || start.elapsed(),
                &mut output,
                a.voice.is_some(),
                control.as_ref(),
                answers.as_mut(),
            )
        }
    };
    // The voice and the microphone go off with the run.
    drop(answers);
    // Nobody can answer a question once the run is over.
    let _ = c.close_question(Outcome::Gone);
    show_questions(&mut c, &mut output);
    // Exit: let go of anything the agent still holds (the Drop does it too,
    // for error paths; this one reports what was released).
    let released = c.release_input();
    for r in &c.results {
        output(format!(
            "{} ok={} {}",
            r.cmd_id,
            r.ok,
            r.error.as_deref().unwrap_or_default()
        ));
    }
    for s in &c.said {
        output(format!("say: {s}"));
    }
    if c.stopped() {
        output("stopped: Esc pressed twice".into());
    }
    if !released.is_empty() {
        output(format!("released: {}", released.join(", ")));
    }
    // Windows Background input refusals, one hint per command (public #900).
    for hint in c.refusal_hints() {
        output(hint);
    }
    // The rest of the session log: capture refusals, brain errors,
    // confirmations and release failures (public #907, #806).
    for line in log_lines("log", c.log.drain(..)) {
        output(line);
    }
    outcome.map_err(|e| ask::one_line(&e))
}

/// Read what the launcher typed: `answer <id> yes|no` goes to the question it
/// names and never does anything else. Returns the first other line.
fn typed<T: Transport>(c: &mut Client<T>, control: Option<&Control>) -> Result<Option<String>, String> {
    while let Some(line) = control.and_then(Control::try_line) {
        match ask::parse_answer(&line) {
            Some((id, yes)) => {
                c.answer(id, yes)?;
            }
            None => return Ok(Some(line)),
        }
    }
    Ok(None)
}

/// `ask <id> <seconds> <text>` and `asked <id> yes|no|gone`, for the launcher.
fn show_questions<T: Transport>(c: &mut Client<T>, output: &mut impl FnMut(String)) {
    for event in c.ask_events() {
        output(event.to_string());
    }
}

/// Read the open question aloud and send what the microphone hears after it.
fn hear_answer<T: Transport>(
    c: &mut Client<T>,
    answers: &mut Answers,
    output: &mut impl FnMut(String),
) -> Result<(), String> {
    let app = match &c.cfg.scope {
        CaptureScope::Private { name, .. } => name.as_str(),
        CaptureScope::FullScreen { .. } => "",
    };
    let question = if answers.listening() {
        c.heard_question()
    } else {
        c.question()
    };
    let question = question.map(|q| (q.id.clone(), spoken::line(&q.line, app, q.goes_ahead.is_some())));
    let mut hint = None;
    if c.question().is_some() {
        // Shown now, so not again with the results at the end.
        for text in c.said.drain(..) {
            output(format!("say: {text}"));
            hint = Some(text);
        }
    }
    let question = question.as_ref().map(|(id, line)| (id.as_str(), line.as_str()));
    let todo = answers.step(question, hint.as_deref(), Instant::now());
    follow(c, todo, output)
}

fn follow<T: Transport>(c: &mut Client<T>, todo: Vec<Do>, output: &mut impl FnMut(String)) -> Result<(), String> {
    for next in todo {
        match next {
            Do::Listen(id) => c.listen_for(&id)?,
            Do::Audio(samples) => c.send_audio(&samples)?,
            Do::End => c.end_audio()?,
            Do::Show(line) => output(line),
        }
    }
    Ok(())
}

/// Whether the user sent the talk (Enter). One that ends any other way starts
/// nothing: the user may still be speaking, or be gone.
fn talk_sent(line: Option<&str>, talked: Duration) -> Result<bool, String> {
    match line {
        Some(voice::END) => Err("voice: the input closed before you sent it, so nothing was started.".into()),
        Some(_) => Ok(true),
        None if talked >= voice::MAX_TALK => Err(format!(
            "voice: {} s passed and you did not send it, so nothing was started. Say it again in shorter parts.",
            voice::MAX_TALK.as_secs()
        )),
        None => Ok(false),
    }
}

/// Stream a push to talk until Enter (or a file has played out), then
/// `input.audio.end`: the brain transcribes it and starts the task. Esc twice,
/// a microphone that fails and [`voice::MAX_TALK`] end it unsent.
fn talk<T: Transport>(
    c: &mut Client<T>,
    source: &mut voice::AudioSource,
    control: Option<&Control>,
    output: &mut impl FnMut(String),
) -> Result<(), String> {
    // Half a sentence is not a task: the brain drops what it got when this run ends.
    let mut source = || source().map_err(|e| format!("{e} What you said was cut off, so nothing was started."));
    let start = Instant::now();
    let (mut samples, mut peak) = (0usize, 0f32);
    let mut last_frame = Duration::ZERO;
    let mut send = |c: &mut Client<T>, chunk: &voice::Chunk| -> Result<(), String> {
        samples += chunk.samples.len();
        peak = peak.max(voice::level(&chunk.samples));
        c.send_audio(&chunk.samples)
    };
    loop {
        let chunk = source()?;
        send(c, &chunk)?;
        if chunk.done {
            break;
        }
        let line = typed(c, control)?;
        if talk_sent(line.as_deref(), start.elapsed())? {
            send(c, &source()?)?; // what the microphone still held
            break;
        }
        c.poll_user()?;
        if c.stopped() {
            output("voice: cancelled with Esc twice; nothing was transcribed".into());
            return Ok(());
        }
        c.pump(Duration::from_millis(20))?;
        if start.elapsed().saturating_sub(last_frame) >= Duration::from_secs(1) {
            c.capture_once()?;
            last_frame = start.elapsed();
        }
    }
    c.end_audio()?;
    let secs = samples as f64 / voice::RATE as f64;
    output(format!("voice: sent {secs:.1} s of audio, transcribing"));
    if samples > 0 && peak < 0.002 {
        output("voice: the microphone sent near silence; check the input device and its volume".into());
    }
    Ok(())
}

/// Live: the screen and the microphone stream to the Live model, which
/// talks back (transcripts, and its voice with `--speak`) and acts through
/// the same commands as a task, until Enter, Esc twice, the brain ends it, or
/// `--seconds` after it is on.
fn live<T: Transport>(
    c: &mut Client<T>,
    a: &Args,
    open: OpenMic,
    control: Option<&Control>,
    output: &mut impl FnMut(String),
) -> Result<(), String> {
    c.live_start(a.live_provider.clone(), a.speak)?;
    let deadline = Instant::now() + Duration::from_secs(30);
    let fps = loop {
        if Instant::now() >= deadline {
            return Err("live did not start: no live.state from the brain".into());
        }
        match c.pump(Duration::from_millis(200))? {
            Some(BrainEvent::LiveState(s)) if s.on => {
                output(format!(
                    "live: on with {} (Enter or Esc twice stops)",
                    s.provider.as_deref().unwrap_or("the brain's Live model")
                ));
                break s.fps.filter(|f| *f > 0.0).unwrap_or(1.0).min(4.0);
            }
            Some(BrainEvent::LiveState(s)) => {
                return Err(format!(
                    "live did not start: {}",
                    s.error.as_deref().unwrap_or("the brain turned it off")
                ));
            }
            _ => {}
        }
    };
    let start = Instant::now();
    let mut mic = open()?;
    output(format!("{LIVE_LISTENING}; talk to it"));
    let budget = Duration::from_secs(a.seconds);
    let every = Duration::from_secs_f64(1.0 / fps);
    // None: a fresh frame goes out at once, the first one predates the wait.
    let (mut last_frame, mut mic_done_at) = (None, None);
    let mut heard_at: Option<Instant> = None;
    let mut ended_by_brain = false;
    let mut sight = Sight::default();
    loop {
        let now = start.elapsed();
        if now >= budget.saturating_add(c.time_asked()) || typed(c, control)?.is_some() {
            break;
        }
        show_questions(c, output);
        // A file that played out: give the model a few seconds to answer.
        if mic_done_at.is_some_and(|t: Duration| now.saturating_sub(t) >= Duration::from_secs(8)) {
            break;
        }
        let chunk = mic()?;
        if !chunk.samples.is_empty() {
            // Less sound than time has passed: another microphone took over.
            let sound = Duration::from_secs_f64(chunk.samples.len() as f64 / f64::from(voice::RATE));
            if heard_at.is_some_and(|t| t.elapsed() >= sound + MISSED) {
                output(MIC_GAP.into());
            }
            heard_at = Some(Instant::now());
        }
        c.send_audio(&chunk.samples)?;
        if chunk.done && mic_done_at.is_none() {
            mic_done_at = Some(now);
        }
        c.poll_user()?;
        if c.stopped() {
            output("live: stopped with Esc twice".into());
            return Ok(());
        }
        match c.pump(Duration::from_millis(20))? {
            Some(BrainEvent::LiveTranscript(t)) if t.is_final != Some(false) => {
                let who = if t.role == "user" { "you" } else { "live" };
                output(format!("{who}: {}", t.text));
            }
            Some(BrainEvent::LiveState(s)) if !s.on => {
                output(format!(
                    "live: off{}",
                    s.error.map(|e| format!(" ({e})")).unwrap_or_default()
                ));
                ended_by_brain = true;
                break;
            }
            Some(BrainEvent::Say(_)) => {
                // Shown now, so not again with the results at the end.
                for text in c.said.drain(..) {
                    output(format!("say: {text}"));
                }
            }
            Some(BrainEvent::Error(e)) => output(format!("brain error {}: {}", e.code, e.message)),
            _ => {}
        }
        if let Some(line) = sight.changed(c.frames_held()) {
            output(line);
        }
        if last_frame.is_none_or(|t| start.elapsed().saturating_sub(t) >= every) {
            c.capture_once()?;
            last_frame = Some(start.elapsed());
        }
    }
    drop(mic); // off before the brain has said its last word
    if !ended_by_brain {
        c.live_stop()?;
        // The brain says live.state off; read it so the run ends cleanly.
        let until = Instant::now() + Duration::from_secs(3);
        while Instant::now() < until {
            if let Some(BrainEvent::LiveState(s)) = c.pump(Duration::from_millis(100))?
                && !s.on
            {
                break;
            }
        }
        output("live: off".into());
    }
    Ok(())
}

/// Session log lines for the terminal, each with `prefix`. A run whose
/// target stays hidden logs the same refusal on every capture, so repeats
/// in a row print once with a count.
pub fn log_lines(prefix: &str, log: impl IntoIterator<Item = String>) -> Vec<String> {
    let mut runs: Vec<(String, usize)> = Vec::new();
    for line in log {
        match runs.last_mut() {
            Some((last, n)) if *last == line => *n += 1,
            _ => runs.push((line, 1)),
        }
    }
    runs.into_iter()
        .map(|(line, n)| match n {
            1 => format!("{prefix}: {line}"),
            n => format!("{prefix}: {line} (x{n})"),
        })
        .collect()
}

/// Tells the user once when the app they put away holds the task up, so they
/// can bring it back in time, and once when it can be seen again.
#[derive(Default)]
struct Sight(Option<&'static str>);

impl Sight {
    fn changed(&mut self, now: Option<&'static str>) -> Option<String> {
        if self.0 == now {
            return None;
        }
        self.0 = now;
        Some(match now {
            Some(why) => format!("waiting: the app cannot be seen ({why}); bring it back to go on"),
            None => "the app can be seen again".into(),
        })
    }
}

/// The line reached the app; `say` and `wait` do not. An app that quits inside
/// its own Exit button never answers the press, so that comes back as a failed act.
fn reached_the_app(r: &CommandResult) -> bool {
    let nothing = |o: &serde_json::Value| matches!(o["via"].as_str(), Some("noop" | "dry-run"));
    match &r.error {
        None => r.ok && !r.observed.as_ref().is_some_and(nothing),
        Some(e) => e.starts_with("uia: act:"),
    }
}

/// How a run ends once nothing of the shared app is left to see. "Close
/// Notepad" did what was asked, so after a line that reached the app this is
/// no error; the lines above it say what was done.
fn end_without_app<T: Transport>(c: &mut Client<T>, why: &str) -> Result<(), String> {
    if c.results.iter().any(reached_the_app) {
        c.said.push(why.into());
        return Ok(());
    }
    Err(why.into())
}

/// Answer the brain until the task ends. `Ok` when it is done or the user
/// pressed Esc twice (their own stop, reported as a line); an error when the
/// brain stopped it or `budget` ran out. Polls take the remaining budget, so a
/// huge `--seconds` never overflows an `Instant`. Time the person takes to
/// answer a question is not the task's.
fn wait_for_task<T: Transport>(
    c: &mut Client<T>,
    budget: Duration,
    mut elapsed: impl FnMut() -> Duration,
    output: &mut impl FnMut(String),
    spoken: bool,
    control: Option<&Control>,
    mut answers: Option<&mut Answers>,
) -> Result<(), String> {
    // Allow one repaint at the 4 fps cadence of the Swift and Python clients.
    const REPAINT: Duration = Duration::from_millis(250);
    const PERIOD: Duration = Duration::from_secs(1);
    let mut response: Option<Duration> = None;
    // After talking a fresh frame goes out at once, not a second later.
    let mut regular = if spoken { Duration::ZERO } else { PERIOD };
    let mut last_frame = (!spoken).then_some(Duration::ZERO);
    let mut sight = Sight::default();
    let mut title = String::new();
    let mut label = String::new();
    loop {
        // The launcher that would answer is gone: so is its question.
        while let Some(line) = typed(c, control)? {
            if line == voice::END {
                c.close_question(Outcome::Gone)?;
            }
        }
        show_questions(c, output);
        if let Some(answers) = answers.as_deref_mut() {
            hear_answer(c, answers, output)?;
        }
        let now = elapsed();
        let remaining = budget.saturating_add(c.time_asked()).saturating_sub(now);
        if remaining.is_zero() {
            break;
        }
        c.poll_user()?;
        if c.stopped() {
            return Ok(());
        }
        // Coalesce a burst after its latest action. Let the regular check wait
        // at most one repaint, and never capture two frames back to back.
        let due = |response: Option<Duration>| {
            response
                .unwrap_or(regular)
                .min(regular.saturating_add(REPAINT))
                .max(last_frame.map_or(Duration::ZERO, |t| t.saturating_add(REPAINT)))
        };
        let timeout = remaining.min(due(response).saturating_sub(now));
        // The sound of an answer goes out as it comes, like a push to talk.
        let hearing = answers.as_deref().is_some_and(Answers::busy);
        let wait = Duration::from_millis(if hearing { 20 } else { 100 });
        let event = c.pump(timeout.min(wait))?;
        // An answer shows when it comes, not once the task is over. While a
        // question is read aloud it is the hint for it: hear_answer takes it.
        if answers.is_none() || c.question().is_none() {
            for text in c.said.drain(..) {
                output(format!("say: {text}"));
            }
        }
        if c.stopped() {
            return Ok(()); // Esc twice while a batch ran
        }
        if let Some(line) = sight.changed(c.frames_held()) {
            output(line);
        }
        match event {
            Some(BrainEvent::Label(l)) if l.label != label => {
                label = l.label.clone();
                output(format!("state: {label}"));
                // A spoken "stop" (in any language) stops like Esc twice and
                // starts nothing: the brain goes back to Paused before any task.
                if spoken && title.is_empty() && label == "Paused" {
                    output("voice: heard \"stop\"; nothing started".into());
                    return Ok(());
                }
            }
            Some(BrainEvent::TaskUpdated(t)) => {
                // What the brain understood (a spoken task's transcript, for one).
                if !t.title.is_empty() && t.title != title {
                    title = t.title.clone();
                    output(format!("task: {title}"));
                }
                match t.state.as_str() {
                    "done" => {
                        // An answer may be only in `done "..."`. Right after a `say`
                        // the answer is out, and `done` only sums up.
                        if let (false, Some(words)) = (c.spoke_last, t.closing_words()) {
                            output(format!("say: {words}"));
                        }
                        return Ok(());
                    }
                    "stopped" if c.app_closed() => return end_without_app(c, APP_CLOSED),
                    "stopped" if c.app_hidden() => return end_without_app(c, APP_HIDDEN),
                    "stopped" => return Err("task stopped".into()),
                    _ => {}
                }
            }
            // The brain refused the request before any task existed: no task
            // will ever end, so stop now with its words instead of waiting
            // out --seconds and saying "timed out".
            Some(BrainEvent::Error(e)) if REFUSED_REQUEST.contains(&e.code.as_str()) => return Err(e.message),
            // The brain cannot hear answers here (no speech model).
            Some(BrainEvent::Error(e)) if e.code == "voice_answer" => {
                if let Some(answers) = answers.as_deref_mut() {
                    let todo = answers.give_up(&e.message);
                    follow(c, todo, output)?;
                }
            }
            _ => {}
        }
        // A read can cross both the refresh interval and the task timeout.
        let now = elapsed();
        if now >= budget.saturating_add(c.time_asked()) {
            break;
        }
        let actions = c.take_background_actions();
        if actions != 0 {
            // In a burst the first visible change can belong to the preceding
            // command. Give the last one a second frame interval to show up.
            let delay = if actions > 1 || response.is_some() {
                REPAINT * 2
            } else {
                REPAINT
            };
            response = Some(now.saturating_add(delay));
        }
        if now >= due(response) {
            c.poll_user()?;
            if c.stopped() {
                return Ok(());
            }
            let captured = c.capture_once();
            if c.app_closed() {
                return end_without_app(c, APP_CLOSED);
            }
            captured?;
            // A regular capture may have preceded the last action's repaint.
            response = response.filter(|at| *at > now);
            let sent = elapsed();
            last_frame = Some(sent);
            if now >= regular {
                regular = sent.saturating_add(PERIOD);
            }
        }
    }
    Err(TASK_TIMEOUT.into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::safety::{UserEvent, UserEventKind};

    #[test]
    fn an_app_out_of_sight_is_said_once_and_once_when_it_is_back() {
        let mut sight = Sight::default();
        assert_eq!(sight.changed(None), None);
        let line = sight.changed(Some("its window is minimized")).unwrap();
        assert!(line.contains("(its window is minimized)"), "{line}");
        assert_eq!(sight.changed(Some("its window is minimized")), None);
        assert_eq!(sight.changed(None).unwrap(), "the app can be seen again");
    }

    #[test]
    fn log_lines_prefix_each_line_and_count_repeats() {
        // public #907: a hidden Private-mode target logs one refusal per
        // capture; the exit print says it once with a count.
        let log = [
            "no frame: NoTargetWindow",
            "no frame: NoTargetWindow",
            "brain error x: y",
            "no frame: NoTargetWindow",
        ];
        assert_eq!(
            log_lines("log", log.map(String::from)),
            [
                "log: no frame: NoTargetWindow (x2)",
                "log: brain error x: y",
                "log: no frame: NoTargetWindow",
            ]
        );
        assert!(log_lines("capture", Vec::new()).is_empty());
    }

    #[test]
    fn a_talk_nobody_sent_in_time_starts_nothing() {
        let (early, late) = (Duration::from_secs(1), voice::MAX_TALK);
        assert_eq!(talk_sent(None, early), Ok(false));
        assert_eq!(talk_sent(Some(""), early), Ok(true));
        assert_eq!(talk_sent(Some(""), late), Ok(true));
        for (line, talked) in [(None, late), (Some(voice::END), early)] {
            assert!(talk_sent(line, talked).unwrap_err().contains("nothing was started"));
        }
    }

    #[test]
    fn a_session_with_an_owner_token_needs_the_brains_matching_proof() {
        use crate::protocol::{encode, ev};
        use crate::transport::{Incoming, mem_pair};
        use serde_json::{Value, json};

        let token = "k".repeat(64);
        // `answer`: what the brain puts in owner_proof for the nonce it got.
        let start = |answer: fn(&str, &str) -> Option<String>| {
            let (transport, mut brain) = mem_pair();
            let brain_token = token.clone();
            let brain_side = std::thread::spawn(move || {
                let Ok(Some(Incoming::Text(create))) = brain.recv(Duration::from_secs(5)) else {
                    panic!("no session.create");
                };
                let create: Value = serde_json::from_str(&create).unwrap();
                let data = &create["data"];
                let nonce = data["owner_nonce"].as_str().unwrap().to_string();
                assert_eq!(nonce.len(), 64);
                assert_eq!(
                    data["owner_proof"].as_str().unwrap(),
                    owner::proof(&brain_token, owner::Role::App, &nonce),
                    "the client proves the token, never sends it"
                );
                assert!(!create.to_string().contains(&brain_token));
                let mut created = json!({"session": "s_1", "brain": "test"});
                if let Some(p) = answer(&brain_token, &nonce) {
                    created["owner_proof"] = p.into();
                }
                brain
                    .send_text(encode(ev::SESSION_CREATED, Some("s_1"), 0.0, 1, &created))
                    .unwrap();
            });
            let mut cfg = ClientConfig::new("test");
            cfg.owner_token = Some(token.clone());
            let mut c = Client::new(cfg, transport, fakes::backends(None).0);
            let result = c.start(Duration::from_secs(5)).map(|_| ());
            brain_side.join().unwrap();
            result
        };
        assert_eq!(start(|t, n| Some(owner::proof(t, owner::Role::Brain, n))), Ok(()));
        let not_ours = Err(crate::session::NOT_OURS.to_string());
        assert_eq!(start(|_, _| None), not_ours, "a brain without the token");
        // The app's proof sent back (a replay) is not the brain's.
        assert_eq!(start(|t, n| Some(owner::proof(t, owner::Role::App, n))), not_ours);
    }

    #[test]
    fn nothing_the_brain_sends_before_its_proof_is_acted_on() {
        use crate::protocol::{encode, ev};
        use crate::transport::{Incoming, mem_pair};
        use serde_json::{Value, json};

        let token = "k".repeat(64);
        let (transport, mut brain) = mem_pair();
        let brain_token = token.clone();
        let brain_side = std::thread::spawn(move || {
            let Ok(Some(Incoming::Text(create))) = brain.recv(Duration::from_secs(5)) else {
                panic!("no session.create");
            };
            let create: Value = serde_json::from_str(&create).unwrap();
            let nonce = create["data"]["owner_nonce"].as_str().unwrap().to_string();
            // Before session.created: a click, an element query and a
            // confirmation. A brain that is not ours must not get any of them run.
            let click = json!({"cmds": [{"cmd_id": "c_1", "line": "click 10 10", "mode": "background"}]});
            brain
                .send_text(encode(ev::COMMANDS, Some("s_1"), 0.0, 1, &click))
                .unwrap();
            let query = json!({"query_id": "q_1"});
            brain
                .send_text(encode(ev::AX_QUERY, Some("s_1"), 0.0, 2, &query))
                .unwrap();
            let confirm = json!({"confirm_id": "k_1", "summary": "send it", "countdown_s": 5.0});
            brain
                .send_text(encode(ev::CONFIRM_REQUEST, Some("s_1"), 0.0, 3, &confirm))
                .unwrap();
            let proof = owner::proof(&brain_token, owner::Role::Brain, &nonce);
            let created = json!({"session": "s_1", "brain": "test", "owner_proof": proof});
            brain
                .send_text(encode(ev::SESSION_CREATED, Some("s_1"), 0.0, 4, &created))
                .unwrap();
            // Everything the client sent after its session.create.
            let mut sent = Vec::new();
            while let Ok(Some(Incoming::Text(t))) = brain.recv(Duration::from_millis(300)) {
                sent.push(t);
            }
            sent
        });
        let (backends, h) = fakes::backends(Some(FAKE_TARGET));
        let mut cfg = ClientConfig::new("test");
        cfg.owner_token = Some(token);
        cfg.mode = Mode::Background;
        cfg.confirm = crate::safety::ConfirmPolicy::Approve;
        let mut c = Client::new(cfg, transport, backends);
        let created = c.start(Duration::from_secs(5)).unwrap();
        assert_eq!(created.session, "s_1");
        drop(c);
        let sent = brain_side.join().unwrap();
        assert!(sent.is_empty(), "nothing went back to the brain: {sent:?}");
        assert!(h.posted.borrow().is_empty(), "no input was posted");
        assert!(h.ax_reads.borrow().is_empty(), "no element table was read");
    }

    #[test]
    fn voice_live_and_confirm_flags() {
        let v = parse_args(&s(&["--voice"])).unwrap();
        assert_eq!(v.voice, Some(Voice::Mic));
        let f = parse_args(&s(&["--voice-file", "a.wav", "--confirm", "deny"])).unwrap();
        assert!(f.voice == Some(Voice::File("a.wav".into())) && !f.confirm_ask);
        assert!(
            parse_args(&s(&["--voice-file", "a.wav", "--confirm", "ask"])).is_err(),
            "--confirm ask is refused in this build"
        );
        assert!(
            parse_args(&s(&["--text", "hi", "--voice"])).is_err(),
            "one task at a time"
        );
        assert!(parse_args(&s(&["--text", "hi", "--live"])).is_err());
        let l = parse_args(&s(&[
            "--live",
            "--live-provider",
            "fake",
            "--speak",
            "--voice-file",
            "a.wav",
        ]))
        .unwrap();
        assert!(
            l.live && l.speak && l.live_provider.as_deref() == Some("fake"),
            "a file stands in for the mic"
        );
        assert!(parse_args(&s(&["--speak"])).is_err(), "--speak goes with --live");
        assert!(parse_args(&s(&["--confirm", "maybe"])).is_err());
        assert!(parse_args(&s(&["--ask-aloud"])).is_err(), "off in this build");
        // The tray's own way to ask: Background in one app, and never Live.
        let tray = |more: &[&str]| parse_args(&s(&[&["--tray-asks", "--private", "notepad"], more].concat()));
        let asks = tray(&["--mode", "background", "--text", "hi"]).unwrap();
        assert!(asks.confirm_ask && asks.ask_aloud && asks.sends_as_asked);
        for other in [
            &["--text", "hi"][..],
            &["--mode", "guide", "--text", "hi"],
            &["--mode", "background", "--live"],
        ] {
            assert!(tray(other).is_err(), "{other:?}");
        }
        let plain = parse_args(&s(&["--mode", "background", "--private", "notepad", "--text", "hi"])).unwrap();
        assert!(!plain.confirm_ask && !plain.ask_aloud && !plain.sends_as_asked);
        assert!(
            !parse_args(&s(&[])).unwrap().confirm_ask,
            "a client without UI denies by default"
        );
    }

    #[test]
    fn a_confirmer_answers_for_the_user_and_a_stop_denies() {
        use crate::protocol::{encode, ev};
        use crate::transport::{Incoming, mem_pair};
        use serde_json::{Value, json};

        for answer in [true, false] {
            let (transport, mut brain) = mem_pair();
            let brain_side = std::thread::spawn(move || {
                let _create = brain.recv(Duration::from_secs(5)).unwrap();
                let created = json!({"session": "s_1", "brain": "test"});
                brain
                    .send_text(encode(ev::SESSION_CREATED, Some("s_1"), 0.0, 1, &created))
                    .unwrap();
                let confirm = json!({"confirm_id": "k_1", "summary": "send it", "countdown_s": 5.0});
                brain
                    .send_text(encode(ev::CONFIRM_REQUEST, Some("s_1"), 0.0, 2, &confirm))
                    .unwrap();
                loop {
                    match brain.recv(Duration::from_secs(5)) {
                        Ok(Some(Incoming::Text(t))) => {
                            let v: Value = serde_json::from_str(&t).unwrap();
                            if v["type"] == ev::CONFIRM_REPLY {
                                return v["data"].clone();
                            }
                        }
                        other => panic!("no confirm.reply: {other:?}"),
                    }
                }
            });
            let mut c = Client::new(ClientConfig::new("test"), transport, fakes::backends(None).0);
            let asked = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
            let log = asked.clone();
            c.set_confirmer(Box::new(move |r| {
                log.borrow_mut().push(r.summary.clone());
                answer
            }));
            c.start(Duration::from_secs(5)).unwrap();
            while let Ok(Some(_)) = c.pump(Duration::from_millis(50)) {}
            let reply = brain_side.join().unwrap();
            assert_eq!(reply, json!({"confirm_id": "k_1", "approved": answer}));
            assert_eq!(*asked.borrow(), ["send it"]);
        }
    }

    #[test]
    fn a_question_waits_for_its_answer_line_outside_the_tasks_time() {
        use crate::protocol::{encode, ev};
        use crate::transport::{Incoming, mem_pair};
        use serde_json::{Value, json};

        const APP: TargetBinding = TargetBinding { pid: 7, start_time: 1 };
        // What the launcher types after the question, and the answer the brain gets.
        for (typed, word, approved) in [
            (vec!["answer k_1 yes"], "yes", true),
            (
                vec!["", "yes", "answer k_0 yes", "answer k_1 no", "answer k_1 yes"],
                "no",
                false,
            ),
            (vec![voice::END], "gone", false),
        ] {
            let (transport, mut brain) = mem_pair();
            let brain_side = std::thread::spawn(move || {
                let send = |brain: &mut crate::transport::MemTransport, kind: &str, data: Value| {
                    brain.send_text(encode(kind, Some("s_1"), 0.0, 1, &data)).unwrap();
                };
                let _create = brain.recv(Duration::from_secs(5)).unwrap();
                send(
                    &mut brain,
                    ev::SESSION_CREATED,
                    json!({"session": "s_1", "brain": "test"}),
                );
                let mut reply = None;
                while reply.is_none() {
                    let Ok(Some(message)) = brain.recv(Duration::from_secs(5)) else {
                        panic!("no confirm.reply");
                    };
                    let Incoming::Text(text) = message else { continue };
                    let v: Value = serde_json::from_str(&text).unwrap();
                    if v["type"] == ev::INPUT_TEXT_APPEND {
                        send(
                            &mut brain,
                            ev::CONFIRM_REQUEST,
                            json!({"confirm_id": "k_1", "cmd_id": "c1", "summary": "press #1\n(button \"Send\")",
                                   "countdown_s": 60}),
                        );
                    } else if v["type"] == ev::CONFIRM_REPLY {
                        reply = Some(v["data"].clone());
                    }
                }
                send(
                    &mut brain,
                    ev::TASK_UPDATED,
                    json!({"task_id": "t1", "title": "x", "state": "done"}),
                );
                (reply.unwrap(), brain)
            });
            let mut cfg = ClientConfig::new("test");
            cfg.mode = Mode::Background;
            cfg.confirm = ConfirmPolicy::Ask;
            cfg.scope = CaptureScope::Private {
                display: 1,
                binding: APP,
                name: "FixtureApp".into(),
            };
            let mut c = Client::new(cfg, transport, fakes::backends(Some(APP)).0);
            c.start(Duration::from_secs(5)).unwrap();
            c.capture_once().unwrap();
            c.send_text("send it").unwrap();
            let (tx, rx) = std::sync::mpsc::channel();
            let mut lines = Vec::new();
            let start = Instant::now();
            // The answer takes longer than the whole task may.
            let budget = Duration::from_millis(400);
            let outcome = wait_for_task(
                &mut c,
                budget,
                || start.elapsed(),
                &mut |line| {
                    if line.starts_with("ask ") {
                        let (tx, typed) = (tx.clone(), typed.clone());
                        std::thread::spawn(move || {
                            std::thread::sleep(Duration::from_millis(700));
                            for line in typed {
                                let _ = tx.send(line.to_string());
                            }
                        });
                    }
                    lines.push(line);
                },
                false,
                Some(&Control::from(rx)),
                None,
            );
            assert_eq!(outcome, Ok(()), "{lines:?}");
            let (reply, _brain) = brain_side.join().unwrap();
            assert_eq!(reply, json!({"confirm_id": "k_1", "approved": approved}));
            lines.retain(|l| l.starts_with("ask"));
            assert_eq!(
                lines,
                [
                    "ask k_1 55 press #1 (button \"Send\")".to_string(),
                    format!("asked k_1 {word}")
                ]
            );
        }
    }

    #[test]
    fn who_speaks_as_a_send_goes_ahead_is_still_heard() {
        use crate::privacy::AxNode;
        use crate::protocol::{encode, ev};
        use crate::transport::mem_pair;
        use serde_json::json;

        struct Silent;
        impl spoken::Reader for Silent {
            fn read(&mut self, _: &str) -> Result<(), String> {
                Ok(())
            }
            fn reading(&mut self) -> Result<bool, String> {
                Ok(false)
            }
            fn hush(&mut self) {}
        }

        const APP: TargetBinding = TargetBinding { pid: 7, start_time: 1 };
        // The count can end while the question is still read out: then no
        // microphone opens after it.
        for listening in [true, false] {
            let (end, mut brain) = mem_pair();
            let mut say = |kind: &str, data: serde_json::Value| {
                brain.send_text(encode(kind, Some("s_1"), 0.0, 1, &data)).unwrap()
            };
            say(ev::SESSION_CREATED, json!({"session": "s_1", "brain": "test"}));
            let (backends, h) = fakes::backends(Some(APP));
            h.tree.borrow_mut().push(AxNode {
                role: "field".into(),
                title: Some("Message Sarah".into()),
                value: Some("Hi".into()),
                enabled: true,
                owner: Some(APP),
                rect: [100, 400, 400, 30],
                ..Default::default()
            });
            let mut cfg = ClientConfig::new("test");
            cfg.mode = Mode::Background;
            cfg.confirm = ConfirmPolicy::Ask;
            (cfg.voice_answers, cfg.sends_as_asked) = (true, true);
            cfg.scope = CaptureScope::Private {
                display: 1,
                binding: APP,
                name: "Outlook".into(),
            };
            let mut c = Client::new(cfg, end, backends);
            c.start(Duration::from_secs(1)).unwrap();
            c.capture_once().unwrap();
            say(ev::LABEL_UPDATED, json!({"label": "Waiting for you"}));
            let summary = "press #1 (button \"Send\"), Message Sarah: \"Hi\"";
            let ask = json!({"confirm_id": "k_1", "cmd_id": "c1", "summary": summary, "countdown_s": 60,
                             "about": "send", "goes_ahead_s": 3.0});
            say(ev::CONFIRM_REQUEST, ask);
            for _ in 0..2 {
                c.pump(Duration::from_secs(1)).unwrap();
            }
            let open: spoken::OpenAnswerMic = Box::new(|| {
                let chunk = || voice::Chunk {
                    samples: vec![9; 480],
                    done: false,
                };
                Ok(Box::new(move || Ok(chunk())))
            });
            let mut answers = Answers::new(Box::new(Silent), open);
            let mut lines = Vec::new();
            hear_answer(&mut c, &mut answers, &mut |line| lines.push(line)).unwrap();
            if listening {
                let start = Instant::now();
                while !answers.listening() && start.elapsed() < Duration::from_secs(5) {
                    hear_answer(&mut c, &mut answers, &mut |line| lines.push(line)).unwrap();
                    std::thread::sleep(Duration::from_millis(10));
                }
            }
            assert!(c.answer("k_1", true).unwrap());
            for _ in 0..3 {
                hear_answer(&mut c, &mut answers, &mut |line| lines.push(line)).unwrap();
            }
            assert_eq!(answers.listening(), listening);
            say(ev::LABEL_UPDATED, json!({"label": "Working"}));
            c.pump(Duration::from_secs(1)).unwrap();
            hear_answer(&mut c, &mut answers, &mut |line| lines.push(line)).unwrap();
            assert!(!answers.busy());
            let want: &[&str] = match listening {
                true => &[spoken::LISTENING, spoken::MICROPHONE_OFF],
                false => &[],
            };
            assert_eq!(lines, want);
        }
    }

    #[test]
    fn a_question_read_aloud_opens_the_microphone_for_its_answer_only() {
        use crate::protocol::{encode, ev};
        use crate::transport::{Incoming, mem_pair};
        use crate::voice::Chunk;
        use serde_json::{Value, json};

        struct Voice(std::sync::mpsc::Sender<String>, u32);
        impl spoken::Reader for Voice {
            fn read(&mut self, text: &str) -> Result<(), String> {
                self.1 = 3; // still speaking for the next looks
                self.0.send(text.into()).map_err(|e| e.to_string())
            }
            fn reading(&mut self) -> Result<bool, String> {
                self.1 = self.1.saturating_sub(1);
                Ok(self.1 > 0)
            }
            fn hush(&mut self) {}
        }

        const APP: TargetBinding = TargetBinding { pid: 7, start_time: 1 };
        // The brain asks again for a clearer yes, or it has no speech model.
        for model in [true, false] {
            let (transport, mut brain) = mem_pair();
            let brain_side = std::thread::spawn(move || {
                let send = |brain: &mut crate::transport::MemTransport, kind: &str, data: Value| {
                    brain.send_text(encode(kind, Some("s_1"), 0.0, 1, &data)).unwrap();
                };
                let Ok(Some(Incoming::Text(create))) = brain.recv(Duration::from_secs(5)) else {
                    panic!("no session.create");
                };
                let create: Value = serde_json::from_str(&create).unwrap();
                let caps = create["data"]["capabilities"].as_array().unwrap();
                assert!(caps.contains(&json!("voice.answer")));
                send(
                    &mut brain,
                    ev::SESSION_CREATED,
                    json!({"session": "s_1", "brain": "test"}),
                );
                // What came for the question, sound once until something else comes.
                let mut got: Vec<String> = Vec::new();
                let mut heard = 0;
                let done = json!({"task_id": "t1", "title": "x", "state": "done"});
                while let Ok(Some(message)) = brain.recv(Duration::from_secs(5)) {
                    let text = match message {
                        Incoming::Text(text) => text,
                        Incoming::Binary(b) => {
                            let (kind, ..) = crate::media::decode(&b).unwrap();
                            if kind != crate::media::MediaKind::AudioIn {
                                continue;
                            }
                            heard += 1;
                            if got.last().unwrap() != "sound" {
                                got.push("sound".into());
                            }
                            if heard == 3 && model {
                                send(&mut brain, ev::SAY, json!({"text": "Say yes, send it."}));
                            } else if heard == 3 {
                                let none =
                                    json!({"code": "voice_answer", "message": "No speech model. Type the answer."});
                                send(&mut brain, ev::ERROR, none);
                            }
                            continue;
                        }
                        Incoming::Closed => break,
                    };
                    let v: Value = serde_json::from_str(&text).unwrap();
                    match v["type"].as_str().unwrap() {
                        ev::INPUT_TEXT_APPEND => {
                            send(&mut brain, ev::LABEL_UPDATED, json!({"label": "Waiting for you"}));
                            let ask = json!({"confirm_id": "k_1", "cmd_id": "c1", "summary": "press #1 (button \"Send\")",
                                             "countdown_s": 60});
                            send(&mut brain, ev::CONFIRM_REQUEST, ask);
                        }
                        ev::CONFIRM_LISTEN => {
                            assert_eq!(v["data"], json!({"confirm_id": "k_1"}));
                            got.push("listen".into());
                            if got.len() > 1 {
                                // The second time the answer is a clear one.
                                send(&mut brain, ev::LABEL_UPDATED, json!({"label": "Working"}));
                            }
                        }
                        ev::INPUT_AUDIO_END => {
                            got.push("end".into());
                            if !model || got.iter().filter(|g| *g == "end").count() == 2 {
                                send(&mut brain, ev::TASK_UPDATED, done.clone());
                            }
                        }
                        ev::CONFIRM_REPLY => got.push(format!("reply {}", v["data"]["approved"])),
                        _ => {}
                    }
                }
                got
            });
            let mut cfg = ClientConfig::new("test");
            cfg.mode = Mode::Background;
            cfg.confirm = ConfirmPolicy::Ask;
            cfg.voice_answers = true;
            cfg.scope = CaptureScope::Private {
                display: 1,
                binding: APP,
                name: "Outlook".into(),
            };
            let mut c = Client::new(cfg, transport, fakes::backends(Some(APP)).0);
            c.start(Duration::from_secs(5)).unwrap();
            c.capture_once().unwrap();
            c.send_text("send it").unwrap();
            let (tx, read) = std::sync::mpsc::channel();
            let open: spoken::OpenAnswerMic = Box::new(|| {
                Ok(Box::new(|| {
                    Ok(Chunk {
                        samples: vec![9; 480],
                        done: false,
                    })
                }))
            });
            let mut answers = Answers::new(Box::new(Voice(tx, 0)), open);
            let mut lines = Vec::new();
            let start = Instant::now();
            let budget = Duration::from_secs(5);
            let outcome = wait_for_task(
                &mut c,
                budget,
                || start.elapsed(),
                &mut |line| lines.push(line),
                false,
                None,
                Some(&mut answers),
            );
            assert_eq!(outcome, Ok(()), "{lines:?}");
            drop(c);
            let mut got = brain_side.join().unwrap();
            let read: Vec<String> = read.try_iter().collect();
            lines.retain(|l| l.starts_with("answer") || l.starts_with("say"));
            if model {
                got.dedup();
                // Sound may still come in the second time, before the question closes.
                got.retain(|g| g != "sound");
                assert_eq!(got, ["listen", "end", "listen", "end"]);
                assert_eq!(
                    read,
                    ["Freefall wants to press Send in Outlook. Okay?", "Say yes, send it."]
                );
                assert_eq!(
                    lines,
                    [
                        spoken::LISTENING,
                        "say: Say yes, send it.",
                        spoken::MICROPHONE_OFF,
                        spoken::LISTENING,
                        spoken::MICROPHONE_OFF
                    ]
                );
            } else {
                // The question is still open: it can be answered on the screen.
                assert_eq!(got, ["listen", "sound", "end"]);
                assert_eq!(read.len(), 1);
                assert_eq!(
                    lines,
                    [
                        spoken::LISTENING,
                        spoken::MICROPHONE_OFF,
                        "answer: No speech model. Type the answer."
                    ]
                );
            }
        }
    }

    #[test]
    fn a_brain_that_serves_another_freefall_is_named_plainly() {
        use crate::session::ANOTHER_FREEFALL;
        assert_eq!(exit_code(Err(ANOTHER_FREEFALL.into())), ANOTHER_FREEFALL_EXIT);
        assert_eq!(exit_code(Err("cannot reach the brain: refused".into())), 1);
    }

    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|x| x.to_string()).collect()
    }

    /// What a stub brain received: frames, and the kinds of text messages.
    struct Received {
        frames: usize,
        kinds: Vec<String>,
        /// What each `memory.set` said.
        memory: Vec<String>,
    }

    /// A WebSocket brain on a free loopback port that answers
    /// `session.created` with `created` and ends any task at once.
    fn stub_brain(created: serde_json::Value) -> (String, std::thread::JoinHandle<Received>) {
        use crate::protocol::{encode, ev};
        use tungstenite::Message;

        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("ws://{}/v1/session", listener.local_addr().unwrap());
        let handle = std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            stream.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
            let mut ws = tungstenite::accept(stream).unwrap();
            let mut got = Received {
                frames: 0,
                kinds: Vec::new(),
                memory: Vec::new(),
            };
            while let Ok(msg) = ws.read() {
                match msg {
                    Message::Binary(_) => got.frames += 1,
                    Message::Text(text) => {
                        let v: serde_json::Value = serde_json::from_str(&text).unwrap();
                        let kind = v["type"].as_str().unwrap_or_default().to_string();
                        if kind == ev::MEMORY_SET {
                            got.memory.push(v["data"]["text"].as_str().unwrap().to_string());
                        }
                        let reply = match kind.as_str() {
                            ev::SESSION_CREATE => Some(encode(ev::SESSION_CREATED, Some("s_1"), 0.0, 1, &created)),
                            ev::INPUT_TEXT_APPEND => {
                                let task = serde_json::json!({"task_id": 1, "state": "done", "title": "t"});
                                Some(encode(ev::TASK_UPDATED, Some("s_1"), 1.0, 2, &task))
                            }
                            _ => None,
                        };
                        got.kinds.push(kind);
                        if let Some(reply) = reply {
                            ws.send(Message::text(reply)).unwrap();
                        }
                    }
                    Message::Close(_) => break,
                    _ => {}
                }
            }
            got
        });
        (url, handle)
    }

    fn anthropic_brain() -> serde_json::Value {
        serde_json::json!({
            "session": "s_1", "brain": "freefall/0.2",
            "provider": "anthropic:claude-sonnet-5", "decider": "local", "stt": "off", "voice_local": false
        })
    }

    /// The hooks of a real run, with a consent gate that answers `answers`
    /// in order and records each question.
    fn real_hooks(
        path: &std::path::Path,
        answers: &[Option<&str>],
    ) -> (RunHooks, std::rc::Rc<std::cell::RefCell<Vec<String>>>) {
        let asked = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let log = asked.clone();
        let mut answers: Vec<Option<String>> = answers.iter().rev().map(|a| a.map(String::from)).collect();
        let gate = consent::Gate::new(
            Some(path.to_path_buf()),
            false,
            Box::new(move |q: &str| {
                log.borrow_mut().push(q.to_string());
                answers.pop().flatten()
            }),
        );
        let hooks = RunHooks {
            consent: Some(gate),
            ..RunHooks::fake()
        };
        (hooks, asked)
    }

    fn consent_file(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("freefall-runner-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir.join(consent::FILE)
    }

    #[test]
    fn a_bare_launch_connects_and_sends_no_frame() {
        // The Linux menu entry runs `freefall` with no arguments: it used to
        // send one full-screen frame before looking at --text.
        let (url, brain) = stub_brain(anthropic_brain());
        let a = parse_args(&s(&["--brain", &url])).unwrap();
        let path = consent_file("bare");
        let (hooks, asked) = real_hooks(&path, &[]);
        let mut out = Vec::new();
        run_with_output("test", &a, fakes::backends(None).0, hooks, |l| out.push(l)).unwrap();
        let got = brain.join().unwrap();
        assert_eq!(got.frames, 0, "{out:?}");
        assert_eq!(got.kinds, [crate::protocol::ev::SESSION_CREATE]);
        assert!(
            out.iter().any(|l| l.starts_with("connected, no screen sent")),
            "{out:?}"
        );
        assert!(asked.borrow().is_empty(), "nothing to consent to");
    }

    #[test]
    fn a_real_run_names_the_recipients_and_waits_for_a_yes_before_the_first_frame() {
        let path = consent_file("ask");
        let args = |url: &str| parse_args(&s(&["--brain", url, "--text", "hi", "--seconds", "5"])).unwrap();

        // No one answers (no terminal): no frame, no request.
        let (url, brain) = stub_brain(anthropic_brain());
        let (hooks, asked) = real_hooks(&path, &[None]);
        let err = run_with_output("test", &args(&url), fakes::backends(None).0, hooks, |_| {}).unwrap_err();
        let got = brain.join().unwrap();
        assert!(err.starts_with("no screen sent"), "{err}");
        assert_eq!(got.frames, 0);
        assert_eq!(got.kinds, [crate::protocol::ev::SESSION_CREATE]);
        assert!(asked.borrow()[0].contains("to Anthropic"), "{:?}", asked.borrow());
        assert!(!path.exists());

        // Enter: the frame and the request go out, and the yes is kept.
        let (url, brain) = stub_brain(anthropic_brain());
        let (hooks, _) = real_hooks(&path, &[Some("\n")]);
        let mut out = Vec::new();
        run_with_output("test", &args(&url), fakes::backends(None).0, hooks, |l| out.push(l)).unwrap();
        let got = brain.join().unwrap();
        assert!(got.frames >= 1, "{out:?}");
        assert!(out.contains(&"consent: accepted for Anthropic".to_string()), "{out:?}");

        // The same recipients on the next run: no question.
        let (url, brain) = stub_brain(anthropic_brain());
        let (hooks, asked) = real_hooks(&path, &[]);
        run_with_output("test", &args(&url), fakes::backends(None).0, hooks, |_| {}).unwrap();
        assert!(brain.join().unwrap().frames >= 1);
        assert!(asked.borrow().is_empty());

        // A hosted safety check adds OpenAI: ask again before any frame.
        let mut more = anthropic_brain();
        more["decider"] = "openai:gpt-6-luna".into();
        let (url, brain) = stub_brain(more);
        let (hooks, asked) = real_hooks(&path, &[Some("n\n")]);
        let err = run_with_output("test", &args(&url), fakes::backends(None).0, hooks, |_| {}).unwrap_err();
        assert_eq!(err, "no screen sent: you did not accept");
        assert_eq!(brain.join().unwrap().frames, 0);
        assert!(asked.borrow()[0].contains("OpenAI is new"), "{:?}", asked.borrow());
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn earlier_requests_reach_the_brain_after_the_yes_and_before_the_new_one() {
        use crate::protocol::ev;
        let earlier = "User asked: Rename the invoice\nFreefall answered: Which one, March or April?";
        let run = |text: Option<&str>, answers: &[Option<&str>]| {
            let (url, brain) = stub_brain(anthropic_brain());
            let mut a = parse_args(&s(&["--brain", &url, "--text", "April", "--seconds", "5"])).unwrap();
            a.earlier = text.map_or(Earlier::None, |t| Earlier::Text(t.into()));
            let (hooks, _) = real_hooks(&consent_file("earlier"), answers);
            let mut out = Vec::new();
            let end = run_with_output("test", &a, fakes::backends(None).0, hooks, |l| out.push(l));
            assert!(!out.join("\n").contains("invoice"), "never printed: {out:?}");
            (end.is_ok(), brain.join().unwrap())
        };
        let (ran, got) = run(Some(earlier), &[Some("yes")]);
        assert!(ran);
        assert_eq!(got.memory, [earlier]);
        let at = |kind: &str| got.kinds.iter().position(|k| k == kind).unwrap();
        assert!(at(ev::MEMORY_SET) < at(ev::INPUT_TEXT_APPEND), "{:?}", got.kinds);
        let (ran, got) = run(Some(earlier), &[Some("no")]);
        assert!(!ran && got.memory.is_empty(), "no yes, no context");
        let (ran, got) = run(None, &[Some("yes")]);
        assert!(ran && !got.kinds.iter().any(|k| k == ev::MEMORY_SET));
    }

    #[test]
    fn earlier_requests_come_with_a_request_and_a_yes() {
        let parse = |args: &[&str]| parse_args(&s(args)).map(|a| a.earlier);
        let request = ["--earlier", "--yes", "--text", "April"];
        assert_eq!(parse(&request), Ok(Earlier::OnInput));
        assert_eq!(parse(&request[1..]), Ok(Earlier::None));
        for args in [
            &["--earlier"][..],
            &["--earlier", "--yes"],
            &["--earlier", "--text", "April"],
        ] {
            assert!(parse(args).unwrap_err().starts_with("--earlier goes with"), "{args:?}");
        }
    }

    #[test]
    fn yes_is_a_flag() {
        assert!(parse_args(&s(&["--yes"])).unwrap().yes);
        assert!(!parse_args(&s(&[])).unwrap().yes);
    }

    #[test]
    fn a_refused_request_ends_at_once_with_the_brains_words() {
        use crate::protocol::{encode, ev};
        use crate::transport::mem_pair;
        use serde_json::json;

        let cases = [
            (
                "freefall-windows/0.2",
                "missing_model",
                "Set the provider to gemini:<model> and restart the brain.",
            ),
            (
                "freefall-windows/0.2",
                "missing_key",
                "No key for OpenRouter. Run setx OPENROUTER_API_KEY <your key> in a terminal, then start Freefall again.",
            ),
            (
                "freefall-linux/0.2",
                "missing_key",
                "No key for OpenRouter. Run export OPENROUTER_API_KEY=<your key>, then start Freefall from that terminal.",
            ),
            (
                "freefall-linux/0.2",
                "dry_run_only",
                "The demo model only runs in dry run.",
            ),
        ];
        for (client, code, message) in cases {
            let (transport, mut brain) = mem_pair();
            let mut c = Client::new(ClientConfig::new(client), transport, fakes::backends(None).0);
            let created = json!({"session": "s_1", "brain": "test"});
            brain
                .send_text(encode(ev::SESSION_CREATED, Some("s_1"), 0.0, 1, &created))
                .unwrap();
            c.start(Duration::from_secs(1)).unwrap();
            let error = json!({"code": code, "message": message});
            brain.send_text(encode(ev::ERROR, Some("s_1"), 1.0, 2, &error)).unwrap();
            // The clock stands still for a few reads: without the fix the
            // loop waits out the whole budget and says "timed out".
            let budget = Duration::from_secs(30);
            let mut clock = [0, 0, 0, 0].into_iter().map(Duration::from_secs);
            let outcome = wait_for_task(
                &mut c,
                budget,
                || clock.next().unwrap_or(budget),
                &mut |_| {},
                false,
                None,
                None,
            );
            assert_eq!(outcome, Err(message.to_string()), "{client} {code}");
        }
    }

    #[test]
    fn an_answer_shows_while_the_task_goes_on() {
        use crate::protocol::{encode, ev};
        use crate::transport::mem_pair;
        use serde_json::json;

        let (transport, mut brain) = mem_pair();
        let mut c = Client::new(ClientConfig::new("test"), transport, fakes::backends(None).0);
        let mut send = |event: &str, n: u64, data: serde_json::Value| {
            brain.send_text(encode(event, Some("s_1"), 0.0, n, &data)).unwrap()
        };
        send(ev::SESSION_CREATED, 1, json!({"session": "s_1", "brain": "test"}));
        send(
            ev::TASK_UPDATED,
            2,
            json!({"task_id": 1, "state": "active", "title": "add"}),
        );
        send(ev::SAY, 3, json!({"text": "Press 2, plus, 2."}));
        c.start(Duration::from_secs(1)).unwrap();
        // The task never ends; what is out by then was not kept for its end.
        let budget = Duration::from_secs(30);
        let mut clock = [0, 0, 0, 0, 0, 0].into_iter().map(Duration::from_secs);
        let mut lines = Vec::new();
        let outcome = wait_for_task(
            &mut c,
            budget,
            || clock.next().unwrap_or(budget),
            &mut |line| lines.push(line),
            false,
            None,
            None,
        );
        assert_eq!(outcome, Err(TASK_TIMEOUT.into()));
        assert_eq!(lines, ["task: add", "say: Press 2, plus, 2."]);
        assert!(c.said.is_empty(), "once");
    }

    #[test]
    fn refresh_only_while_the_task_is_pending() {
        use crate::protocol::{encode, ev};
        use crate::transport::mem_pair;
        use serde_json::json;

        let check = |states: &[&str], seconds, expected, frames| {
            let (transport, mut brain) = mem_pair();
            let (backends, h) = fakes::backends(Some(FAKE_TARGET));
            let mut cfg = ClientConfig::new("test");
            cfg.scope = CaptureScope::Private {
                display: 1,
                binding: FAKE_TARGET,
                name: "Fixture".into(),
            };
            let mut c = Client::new(cfg, transport, backends);
            let created = json!({"session": "s_1", "brain": "test"});
            brain
                .send_text(encode(ev::SESSION_CREATED, Some("s_1"), 0.0, 1, &created))
                .unwrap();
            c.start(Duration::from_secs(1)).unwrap();
            c.capture_once().unwrap();
            for (i, state) in states.iter().enumerate() {
                let task = json!({"task_id": 1, "state": state, "title": "test"});
                brain
                    .send_text(encode(ev::TASK_UPDATED, Some("s_1"), 1.0, i as u64 + 2, &task))
                    .unwrap();
            }
            // The first read reaches the one-second refresh boundary.
            let budget = Duration::from_secs(seconds);
            let mut clock = [0, 1, 1, 1].into_iter().map(Duration::from_secs);
            let outcome = wait_for_task(
                &mut c,
                budget,
                || clock.next().unwrap_or(budget),
                &mut |_| {},
                false,
                None,
                None,
            );
            assert_eq!(outcome, expected);
            assert_eq!(*h.grabs.borrow(), frames);
            assert_eq!(h.ax_reads.borrow().len(), frames as usize);
        };
        check(&["done"], u64::MAX, Ok(()), 1);
        check(&["stopped"], 2, Err("task stopped".into()), 1);
        check(&["active"], 1, Err(TASK_TIMEOUT.into()), 1);
        check(&["active", "done"], 2, Ok(()), 2);
    }

    /// One run in Background: the brain sends `line` (`say`: what it says; more
    /// lines with a line break between), then `notes` with `state`. `after`
    /// happens to the shared app once the lines have run.
    fn end_of_task(
        lines: &str,
        state: &str,
        notes: serde_json::Value,
        after: fn(&fakes::FakeHandles),
    ) -> (Result<(), String>, Vec<String>) {
        use crate::protocol::{encode, ev};
        use crate::transport::mem_pair;
        use serde_json::json;

        let (transport, mut brain) = mem_pair();
        let (backends, h) = fakes::backends(Some(FAKE_TARGET));
        let mut cfg = ClientConfig::new("test");
        cfg.mode = Mode::Background;
        cfg.scope = CaptureScope::Private {
            display: 1,
            binding: FAKE_TARGET,
            name: "Fixture".into(),
        };
        let mut c = Client::new(cfg, transport, backends);
        let mut send = |kind, id, data| brain.send_text(encode(kind, Some("s_1"), 1.0, id, &data)).unwrap();
        send(ev::SESSION_CREATED, 1, json!({"session": "s_1", "brain": "test"}));
        c.start(Duration::from_secs(1)).unwrap();
        c.capture_once().unwrap();
        for (i, line) in (1..).zip(lines.lines()) {
            // The brain sends what it says as an event and then as a line.
            let mut line = line.to_string();
            if let Some(text) = line.strip_prefix("say ") {
                send("say", i * 10, json!({"text": text}));
                line = format!("say {}", json!(text));
            }
            let cmd = json!({"cmd_id": format!("c_{i}"), "line": line, "mode": "background", "frame_seq": 1});
            send(ev::COMMANDS, i * 10 + 1, json!({"cmds": [cmd]}));
            c.pump(Duration::from_secs(1)).unwrap();
            assert!(c.results.iter().all(|r| r.ok), "{:?}", c.results);
        }
        after(&h);
        c.capture_once().ok();
        if !state.is_empty() {
            let task = json!({"task_id": 1, "state": state, "title": "test", "notes": notes});
            send(ev::TASK_UPDATED, 1000, task);
        }
        let budget = Duration::from_secs(9);
        let mut clock = (0..9).map(Duration::from_secs);
        let mut lines = Vec::new();
        let outcome = wait_for_task(
            &mut c,
            budget,
            || clock.next().unwrap_or(budget),
            &mut |line| lines.push(line),
            false,
            None,
            None,
        );
        // What `run_with_output` prints as "say: ".
        let mut said: Vec<String> = lines
            .iter()
            .filter_map(|l| l.strip_prefix("say: ").map(String::from))
            .collect();
        said.append(&mut c.said);
        (outcome, said)
    }

    #[test]
    fn a_request_that_closes_the_app_ends_without_an_error() {
        let closed = |h: &fakes::FakeHandles| h.alive.borrow_mut().clear();
        let none = serde_json::Value::Null;
        for state in ["", "active", "stopped"] {
            let got = end_of_task("click 200 200", state, none.clone(), closed);
            assert_eq!(got, (Ok(()), vec![APP_CLOSED.to_string()]), "{state:?}");
            // Nothing was done yet: somebody else closed it, or it crashed.
            for (lines, said) in [
                ("", vec![]),
                ("wait 1\nsay One moment.", vec!["One moment.".to_string()]),
            ] {
                let got = end_of_task(lines, state, none.clone(), closed);
                assert_eq!(got, (Err(APP_CLOSED.to_string()), said), "{state:?}");
            }
        }
    }

    #[test]
    fn a_window_that_is_out_of_sight_is_named_when_the_task_stops() {
        let hidden = |h: &fakes::FakeHandles| h.hide.set(true);
        let none = serde_json::Value::Null;
        let got = end_of_task("click 200 200", "stopped", none.clone(), hidden);
        assert_eq!(got, (Ok(()), vec![APP_HIDDEN.to_string()]));
        // It may come back, so only the brain ends the task.
        assert_eq!(
            end_of_task("click 200 200", "active", none.clone(), hidden).0,
            Err(TASK_TIMEOUT.into())
        );
        assert_eq!(
            end_of_task("click 200 200", "stopped", none, |_| {}).0,
            Err("task stopped".into())
        );
    }

    #[test]
    fn an_answer_that_is_only_in_done_is_shown() {
        use serde_json::json;
        let said = |notes| end_of_task("", "done", notes, |_| {}).1;
        assert_eq!(
            said(json!(["step one", "The meeting is on Friday at 12."])),
            ["The meeting is on Friday at 12."]
        );
        assert_eq!(said(json!("On Friday.")), ["On Friday."]);
        for nothing in [
            json!(null),
            json!([]),
            json!(["done"]),
            json!(["instant: press down"]),
            json!([" "]),
        ] {
            assert!(said(nothing.clone()).is_empty(), "{nothing}");
        }
        // What was said before the work is no answer. What is said last is.
        let after = |lines| end_of_task(lines, "done", json!("Your name is Dana."), |_| {}).1;
        let first = "say Let me look at the form.\nwait 1";
        assert_eq!(after(first), ["Let me look at the form.", "Your name is Dana."]);
        assert_eq!(after("wait 1\nsay It is Dana."), ["It is Dana."]);
    }

    #[test]
    fn a_press_that_ends_the_app_before_it_answers_counts_as_done() {
        let result = |ok, error: &str| CommandResult {
            cmd_id: "c_1".into(),
            ok,
            at: 1.0,
            error: (!ok).then(|| error.to_string()),
            observed: None,
        };
        assert!(reached_the_app(&result(true, "")));
        assert!(reached_the_app(&result(
            false,
            "uia: act: Catastrophic failure (0x8000FFFF)"
        )));
        for refused in [
            "stale_target",
            "off_target_window",
            "bad_command: the field is read-only",
        ] {
            assert!(!reached_the_app(&result(false, refused)), "{refused}");
        }
    }

    fn frame_times(mode: Mode, batches: &[(u64, &[&str])], done: u64) -> Vec<u128> {
        frame_times_with(mode, batches, done, &[])
    }

    // A transport on the runner's clock. A read advances to the next event
    // or its timeout, so a second of idle time needs no wall-clock sleep.
    // The user monitor reports each scripted input once the clock reaches it.
    fn frame_times_with(mode: Mode, batches: &[(u64, &[&str])], done: u64, user: &[(u64, UserEventKind)]) -> Vec<u128> {
        use crate::privacy::AxNode;
        use crate::protocol::{encode, ev};
        use crate::transport::Incoming;
        use serde_json::json;
        use std::cell::Cell;
        use std::collections::VecDeque;
        use std::rc::Rc;

        struct Script<'a> {
            now: Rc<Cell<Duration>>,
            events: VecDeque<(Duration, String)>,
            frames: &'a mut Vec<u128>,
        }
        impl Transport for Script<'_> {
            fn send_text(&mut self, _: String) -> Result<(), String> {
                Ok(())
            }
            fn send_binary(&mut self, _: Vec<u8>) -> Result<(), String> {
                self.frames.push(self.now.get().as_millis());
                Ok(())
            }
            fn recv(&mut self, timeout: Duration) -> Result<Option<Incoming>, String> {
                let until = self.now.get() + timeout;
                if self.events.front().is_some_and(|(at, _)| *at <= until) {
                    let (at, event) = self.events.pop_front().unwrap();
                    self.now.set(at);
                    return Ok(Some(Incoming::Text(event)));
                }
                self.now.set(until);
                Ok(None)
            }
        }

        let now = Rc::new(Cell::new(Duration::ZERO));
        let mut frames = Vec::new();
        let mut events = VecDeque::new();
        let mut queue = |ms, kind, data| {
            let event = encode(kind, Some("s_1"), 0.0, events.len() as u64 + 1, &data);
            events.push_back((Duration::from_millis(ms), event));
        };
        queue(0, ev::SESSION_CREATED, json!({"session":"s_1","brain":"test"}));
        for (ms, lines) in batches {
            let cmds: Vec<_> = lines
                .iter()
                .enumerate()
                .map(|(i, line)| {
                    let mut cmd = json!({"cmd_id":format!("c_{ms}_{i}"), "line":line, "frame_seq":1});
                    if *line == "press #1" {
                        cmd["element"] = json!({"table":"t1", "n":1});
                    }
                    cmd
                })
                .collect();
            queue(*ms, ev::COMMANDS, json!({"cmds":cmds}));
        }
        queue(
            done,
            ev::TASK_UPDATED,
            json!({"task_id":1, "state":"done", "title":"test"}),
        );
        let (backends, h) = fakes::backends(Some(FAKE_TARGET));
        h.tree.borrow_mut().push(AxNode {
            role: "button".into(),
            title: Some("Test".into()),
            owner: Some(FAKE_TARGET),
            rect: [30, 30, 100, 50],
            enabled: true,
            ..Default::default()
        });
        let mut cfg = ClientConfig::new("test");
        cfg.mode = mode;
        cfg.scope = CaptureScope::Private {
            display: 1,
            binding: FAKE_TARGET,
            name: "Fixture".into(),
        };
        let t = Script {
            now: now.clone(),
            events,
            frames: &mut frames,
        };
        let mut c = Client::new(cfg, t, backends);
        let (clock, mut inputs) = (now.clone(), user.to_vec());
        c.set_user_monitor(Box::new(move || {
            let reached = inputs
                .iter()
                .take_while(|(ms, _)| clock.get() >= Duration::from_millis(*ms))
                .count();
            let event = |(ms, kind): (u64, UserEventKind)| UserEvent {
                kind,
                tag: 0,
                t: ms as f64 / 1000.0,
            };
            inputs.drain(..reached).map(event).collect()
        }));
        c.start(Duration::from_secs(1)).unwrap();
        c.capture_once().unwrap();
        wait_for_task(
            &mut c,
            Duration::from_secs(2),
            || now.get(),
            &mut |_| {},
            false,
            None,
            None,
        )
        .unwrap();
        drop(c);
        frames
    }

    #[test]
    fn background_refresh_follows_the_last_action_and_keeps_the_regular_check() {
        let run = |batches: &[(u64, &[&str])]| frame_times(Mode::Background, batches, 1150);
        assert_eq!(run(&[(50, &["click 44 44", "done", "invalid"])]), [0, 300, 1000]);
        assert_eq!(run(&[(50, &["press #1"])]), [0, 300, 1000]);
        assert_eq!(run(&[(0, &["press tab"]), (50, &["press #1"])]), [0, 550, 1000]);
        assert_eq!(run(&[(50, &["press #1", "press tab"])]), [0, 550, 1000]);
        assert_eq!(run(&[(850, &["press tab"])]), [0, 1100]);
        // A sustained burst cannot starve the regular check. Its last post
        // still gets a chance to repaint if that check fires a millisecond later.
        let burst: &[(u64, &[&str])] = &[(990, &["press x"]), (1190, &["press y"]), (1249, &["press z"])];
        assert_eq!(frame_times(Mode::Background, burst, 1800), [0, 1250, 1749]);
    }

    #[test]
    fn esc_twice_before_the_early_frame_stops_without_capturing_it() {
        // The click at 50 ms asks for a frame at 300 ms. The last poll before
        // that read is at 250 ms, so only the check before the capture sees
        // Esc twice at 260 and 270 ms.
        let click: &[(u64, &[&str])] = &[(50, &["click 44 44"])];
        let esc = UserEventKind::KeyDown { escape: true };
        assert_eq!(
            frame_times_with(Mode::Background, click, 1150, &[(260, esc), (270, esc)]),
            [0]
        );
        // Background never hands control to the user, so a click of theirs in
        // the same window keeps the frame. Without input the run is unchanged.
        let own = [(260, UserEventKind::MouseDown), (270, UserEventKind::MouseUp)];
        assert_eq!(frame_times_with(Mode::Background, click, 1150, &own), [0, 300, 1000]);
        assert_eq!(frame_times(Mode::Background, click, 1150), [0, 300, 1000]);
    }

    #[test]
    fn an_action_after_a_late_regular_check_still_waits_one_repaint() {
        // Actions 100 ms apart ask for a frame at 1400 ms, past the regular
        // check's last chance at 1250 ms. That check runs first, and the next
        // frame keeps one repaint after it.
        let pair: &[(u64, &[&str])] = &[(800, &["press x"]), (900, &["press y"])];
        let frames = frame_times(Mode::Background, pair, 1600);
        assert_eq!(frames, [0, 1250, 1500]);
        assert!(frames.windows(2).all(|w| w[1] - w[0] >= 250), "{frames:?}");
    }

    #[test]
    fn no_extra_frame_for_finished_refused_or_simulated_actions() {
        let click = &[(0, &["click 44 44"][..])];
        assert_eq!(frame_times(Mode::Background, click, 250), [0]);
        for mode in [Mode::DryRun, Mode::Guide] {
            assert_eq!(frame_times(mode, click, 1100), [0, 1000]);
        }
        let lines = &[
            "invalid",
            "click -1 -1",
            "move 5 5",
            "scroll 5 5 0 0",
            "release all",
            "wait 5",
            "done",
        ];
        assert_eq!(frame_times(Mode::Background, &[(0, lines)], 1100), [0, 1000]);
    }

    #[test]
    fn dry_run_is_the_default_and_drive_is_refused() {
        let a = parse_args(&s(&["--fake", "--text", "hi"])).unwrap();
        assert_eq!(
            (a.mode, a.fake, a.brain.as_str()),
            (Mode::DryRun, true, DEFAULT_BRAIN_URL)
        );
        assert!(parse_args(&s(&["--text", "  "])).is_err());
        assert!(parse_args(&s(&["--mode", "drive"])).is_err());
        assert!(
            parse_args(&s(&["--mode", "drive", "--drive-consent", "--text", "hi"])).is_err(),
            "drive stays refused in this build, consent or not"
        );
        assert!(
            parse_args(&s(&["--drive-consent"])).is_err(),
            "consent only goes with drive"
        );
        assert!(
            parse_args(&s(&["--mode", "background"]))
                .unwrap_err()
                .contains("--private"),
            "full screen binds no app, so background could never act"
        );
        for mode in ["dry-run", "guide"] {
            assert!(parse_args(&s(&["--mode", mode])).is_ok(), "{mode} needs no --private");
        }
        assert!(parse_args(&s(&["--mode"])).is_err());
        assert!(parse_args(&s(&["--bogus"])).is_err());
        assert_eq!(
            parse_args(&s(&["--mode", "background", "--private", "FixtureApp"]))
                .unwrap()
                .private
                .as_deref(),
            Some("FixtureApp")
        );
    }
}
