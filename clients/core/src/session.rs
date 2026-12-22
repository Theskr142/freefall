//! One client session with the brain: send frames and element tables, run the
//! brain's commands through the mode gate, answer confirmations and queries.
//!
//! Defaults are the safe ones: dry-run mode (plan, post nothing), full-screen
//! capture unless the user picks Private mode, confirmations denied by a
//! client without UI, Esc twice stops everything.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use serde::Serialize;
use serde_json::{Value, json};

use crate::ask::{self, AskEvent, Asks, Kind, Look, Outcome, Question};
use crate::backend::{AxAction, Backends};
use crate::guide_apps::{self, GuideApps, OneApp};
use crate::lines::{self, Line};
use crate::media::{self, MediaKind};
use crate::owner;
use crate::plan::{self, Mapping};
use crate::privacy::{self, CaptureScope, FrameGuard, TargetBinding};
use crate::protocol::*;
use crate::safety::{self, ConfirmPolicy, Decision, InputArbiter, UserEvent};
use crate::transport::{Incoming, Transport};
use crate::voice::Sound;

#[derive(Debug, Clone)]
pub struct ClientConfig {
    /// `client` in session.create, e.g. "freefall-windows/0.2".
    pub client_name: String,
    pub mode: Mode,
    pub scope: CaptureScope,
    pub drive_consent: bool,
    pub confirm: ConfirmPolicy,
    /// The brain listens for the answer to a question too, and then closes the
    /// question itself: the command that follows is its yes.
    pub voice_answers: bool,
    /// The launcher shows what goes ahead by itself (`ask::Question::goes_ahead`):
    /// a send the user asked for in so many words then needs no yes.
    pub sends_as_asked: bool,
    /// `platform` in session.create (macos, windows, linux): the brain plans
    /// ctrl shortcuts on Windows and Linux. From the client name by default.
    pub platform: Option<String>,
    /// The token the launcher started the brain with. Set: `start` sends
    /// the owner proof and fails unless the brain proves the same token, so
    /// nothing is captured for a program that only holds the port.
    pub owner_token: Option<String>,
    /// The session streams Live: `live` goes in the capabilities.
    pub live: bool,
    /// The session plays the Live model's voice: `voice.out` too.
    pub voice_out: bool,
}

impl ClientConfig {
    pub fn new(client_name: &str) -> Self {
        ClientConfig {
            client_name: client_name.to_string(),
            mode: Mode::DryRun,
            scope: CaptureScope::FullScreen { display: 1 },
            drive_consent: false,
            confirm: ConfirmPolicy::Deny,
            voice_answers: false,
            sends_as_asked: false,
            platform: platform_of(client_name).map(str::to_string),
            owner_token: None,
            live: false,
            voice_out: false,
        }
    }
}

/// Asks the user about one confirmation; true only for an explicit yes.
pub type Confirmer = Box<dyn FnMut(&ConfirmRequest) -> bool>;
/// Opens an app, a folder or a URL by name (the OS shell); returns how.
pub type Opener = Box<dyn FnMut(&str) -> Result<String, String>>;

/// The same number for the same picture: a frame of an unchanged screen has the same bytes.
fn picture(jpeg: &[u8]) -> u64 {
    use std::hash::{DefaultHasher, Hash, Hasher};
    let mut h = DefaultHasher::new();
    jpeg.hash(&mut h);
    h.finish()
}

/// The brain's label while it waits for the answer to a question.
const WAITING: &str = "Waiting for you";

/// `start` with an owner token, when the brain did not prove it holds it.
pub const NOT_OURS: &str = "brain not verified: the program at the brain's address did not prove it is the brain \
     this launch started, so nothing was sent. Another program may hold the port; close Freefall and start it again";

/// The brain's close reason when it serves only the app that started it
/// (in the brain's server/__init__.py).
const OWNER_ONLY_REASON: &str = "serves only the app that started it";

/// Said instead of a bare close when another Freefall's brain holds the port.
pub const ANOTHER_FREEFALL: &str = "another Freefall is running, and its brain serves only the Freefall that started it, \
     so this run sent nothing. Close that Freefall first (on Windows, the \"Freefall brain\" window on the taskbar), \
     then start Freefall again";

/// What the brain may send before the first frame: normally just a label.
const CONSENT_MESSAGES: usize = 64;
const CONSENT_BYTES: usize = 1024 * 1024;

fn closed(reason: Option<String>) -> String {
    match reason {
        Some(r) => format!("brain closed the session: {r}"),
        None => "brain closed the session".into(),
    }
}

/// A session refused because another Freefall started the brain gets the
/// plain words; any other error stays as it is.
fn another_freefall(error: String) -> String {
    if error.contains(OWNER_ONLY_REASON) {
        ANOTHER_FREEFALL.into()
    } else {
        error
    }
}

/// Drains the user's input since the last call (the OS monitor).
pub type UserMonitor = Box<dyn FnMut() -> Vec<UserEvent>>;

/// One frame goes out a second, and a line names the frame it was planned on:
/// two minutes, for a slow model.
const KEEP_FRAMES: usize = 128;
/// As long as the frames: an app whose table changes with every frame would
/// otherwise lose the one a slow model or a slow answer still points to.
const KEEP_TABLES: usize = KEEP_FRAMES;
/// Consecutive capture failures before the run ends: a capture that fails is
/// reported and retried (a device reset, a window being redrawn), but one
/// that never comes back ends the run with its reason instead of running out
/// the clock. About half a minute at the one-a-second capture cadence.
const MAX_CAPTURE_FAILURES: u32 = 30;

const POINTER_REFUSAL_HINT: &str =
    "Background pointer input refused. Check that the requested point is inside the target window and unobstructed.";
const KEYBOARD_REFUSAL_HINT: &str = "Background keyboard/text input refused. Check that the target window is still open and the intended field is selected.";

struct InputRefusal {
    cmd_id: String,
    hint: &'static str,
}

/// Only attribute refusals when the plan identifies exactly one input family.
fn refusal_hint(events: &[plan::PlannedEvent]) -> Option<&'static str> {
    let (mut pointer, mut keys) = (false, false);
    for e in events {
        match e {
            plan::PlannedEvent::MouseMove { .. }
            | plan::PlannedEvent::MouseDown { .. }
            | plan::PlannedEvent::MouseUp { .. }
            | plan::PlannedEvent::Scroll { .. } => pointer = true,
            plan::PlannedEvent::KeyDown { .. }
            | plan::PlannedEvent::KeyUp { .. }
            | plan::PlannedEvent::Unicode { .. } => keys = true,
            plan::PlannedEvent::Sleep { .. } => {}
        }
    }
    match (pointer, keys) {
        (true, false) => Some(POINTER_REFUSAL_HINT),
        (false, true) => Some(KEYBOARD_REFUSAL_HINT),
        _ => None,
    }
}

/// `press ctrl+a` (also `control+a`, in either order).
fn is_select_all(line: &Line) -> bool {
    match line {
        Line::Press { keys } if keys.len() == 2 => {
            let ctrl = |k: &str| k == "ctrl" || k == "control";
            (ctrl(&keys[0]) && keys[1] == "a") || (keys[0] == "a" && ctrl(&keys[1]))
        }
        _ => false,
    }
}

pub struct Client<T: Transport> {
    pub cfg: ClientConfig,
    t: T,
    /// Brain messages read for keepalive, in wire order, until consent is granted.
    pending: VecDeque<String>,
    b: Backends,
    started: Instant,
    ids: u64,
    pub session: Option<String>,
    background_actions: u8,
    seq: u32,
    /// The display bounds each kept frame was captured with, and in Private
    /// mode the target's windows in it, by frame seq: pushed and dropped
    /// together with `frames`.
    frame_bounds: VecDeque<(u32, [f64; 4], Vec<[f64; 4]>)>,
    /// A fingerprint of each kept frame's picture, by frame seq.
    pictures: VecDeque<(u32, u64)>,
    frames: VecDeque<(u32, Mapping)>,
    /// Consecutive capture failures (`grab` errors), reset by a good frame.
    capture_failures: u32,
    guard: FrameGuard,
    /// Each with the first frame it was sent for: it holds until the next one.
    /// Last, what the brain's list had no room for, when an approved click needs it.
    tables: VecDeque<(String, u32, Vec<AxElement>, Vec<AxElement>)>,
    last_table: Option<(Vec<AxElement>, [u32; 2])>,
    table_serial: u32,
    arbiter: InputArbiter,
    /// Commands not finished yet, the running one first.
    queue: VecDeque<WireCommand>,
    /// When the `wait` at the front of the queue is over.
    wake: Option<Instant>,
    /// The question that waits for the person, and the answers given.
    asks: Asks,
    /// Results not sent yet.
    finished: Vec<CommandResult>,
    stopped: bool,
    /// The last capture found no window of the shared app.
    hidden: bool,
    /// Background on Linux and Windows: `press ctrl+a` came last, so the
    /// next `type #N` replaces the field's text instead of adding to it.
    select_all: bool,
    /// The OS user-input monitor (low-level hooks on Windows), polled between
    /// brain messages and before every command, so takeover and Esc twice
    /// fire while a batch runs.
    monitor: Option<UserMonitor>,
    /// Local-only notes (never sent to the brain or a model).
    pub log: Vec<String>,
    pub said: Vec<String>,
    /// The model spoke and has sent no line for the app since.
    pub(crate) spoke_last: bool,
    pub labels: Vec<String>,
    pub results: Vec<CommandResult>,
    /// Local Windows diagnostics, kept separate from the session log and wire results.
    refusals: Vec<InputRefusal>,
    /// Why the target cannot be seen, as last told to the brain.
    frames_held: Option<&'static str>,
    /// Asks the user about a confirmation (a launcher with UI, or a terminal
    /// with `--confirm ask`). None: `cfg.confirm` answers.
    confirmer: Option<Confirmer>,
    /// Plays `voice_out` frames (Live with speech on).
    speaker: Option<crate::voice::AudioSink>,
    /// Sequence number of the next `audio_in` frame.
    audio_seq: u32,
    /// The OS launcher for `open` lines (Drive only).
    opener: Option<Opener>,
    /// Opens one app in Guide mode after a yes.
    guide_apps: Option<OneApp>,
}

impl<T: Transport> Client<T> {
    pub fn new(cfg: ClientConfig, t: T, b: Backends) -> Self {
        let guard = FrameGuard::new(&cfg.scope);
        Client {
            cfg,
            t,
            pending: VecDeque::new(),
            b,
            started: Instant::now(),
            ids: 0,
            session: None,
            background_actions: 0,
            seq: 0,
            frame_bounds: VecDeque::new(),
            pictures: VecDeque::new(),
            frames: VecDeque::new(),
            capture_failures: 0,
            guard,
            tables: VecDeque::new(),
            last_table: None,
            table_serial: 0,
            arbiter: InputArbiter::new(),
            queue: VecDeque::new(),
            wake: None,
            asks: Asks::default(),
            finished: Vec::new(),
            stopped: false,
            hidden: false,
            select_all: false,
            monitor: None,
            log: Vec::new(),
            said: Vec::new(),
            spoke_last: false,
            labels: Vec::new(),
            results: Vec::new(),
            refusals: Vec::new(),
            frames_held: None,
            guide_apps: None,
            confirmer: None,
            speaker: None,
            audio_seq: 0,
            opener: None,
        }
    }

    /// Let `open` lines launch apps, folders and URLs (Drive mode only).
    pub fn set_opener(&mut self, opener: Opener) {
        self.opener = Some(opener);
    }

    /// Ask the user about confirmations instead of answering from the policy.
    pub fn set_confirmer(&mut self, confirmer: Confirmer) {
        self.confirmer = Some(confirmer);
    }

    /// Play the Live model's voice here.
    pub fn set_speaker(&mut self, speaker: crate::voice::AudioSink) {
        self.speaker = Some(speaker);
    }

    /// Send microphone samples (PCM16, 24 kHz, mono) as one `audio_in` frame.
    pub fn send_audio(&mut self, samples: &[i16]) -> Result<(), String> {
        if samples.is_empty() || self.stopped {
            return Ok(());
        }
        self.audio_seq = self.audio_seq.wrapping_add(1);
        let frame = media::encode(
            MediaKind::AudioIn,
            self.now(),
            self.audio_seq,
            &crate::voice::pcm_bytes(samples),
        );
        self.t.send_binary(frame)
    }

    /// The microphone is open for the answer to the question with this ID: the
    /// sound belongs to it until [`Client::end_audio`].
    pub fn listen_for(&mut self, id: &str) -> Result<(), String> {
        let confirm_id = id.to_string();
        self.send(ev::CONFIRM_LISTEN, &ConfirmListen { confirm_id })
    }

    /// The push to talk is over: the brain transcribes what it got and starts the task.
    pub fn end_audio(&mut self) -> Result<(), String> {
        self.send(ev::INPUT_AUDIO_END, &json!({}))
    }

    /// Start Live with `provider` (None: the brain's choice); `speak` plays its voice.
    pub fn live_start(&mut self, provider: Option<String>, speak: bool) -> Result<(), String> {
        self.send(
            ev::LIVE_START,
            &LiveStart {
                provider,
                speak: speak.then_some(true),
            },
        )
    }

    /// Live ends here. The model often sends its voice faster than it plays,
    /// so what is queued goes too: Stop Live is silent at once.
    pub fn live_stop(&mut self) -> Result<(), String> {
        self.speaker = None;
        self.send(ev::LIVE_STOP, &json!({}))
    }

    /// Let Guide mode open one app that the user agrees to. Call it before
    /// [`Client::start`]: the brain sends no `open` line unless the client
    /// says there that it can.
    pub fn set_guide_apps(&mut self, apps: Box<dyn GuideApps>) {
        self.guide_apps = Some(OneApp::new(apps));
    }

    /// Guide, full screen and an OS that can. In Private mode only one app
    /// is shared, so no other one opens.
    fn opens_in_guide(&self) -> bool {
        self.cfg.mode == Mode::Guide && matches!(self.cfg.scope, CaptureScope::FullScreen { .. })
    }

    pub fn now(&self) -> f64 {
        self.started.elapsed().as_secs_f64()
    }

    pub fn stopped(&self) -> bool {
        self.stopped
    }

    fn record_action(&mut self) {
        if self.cfg.mode == Mode::Background {
            self.background_actions = self.background_actions.saturating_add(1);
        }
    }

    /// Successful Background actions in the batch, including those before a refusal.
    pub(crate) fn take_background_actions(&mut self) -> u8 {
        std::mem::take(&mut self.background_actions)
    }

    fn send(&mut self, kind: &str, data: &impl Serialize) -> Result<(), String> {
        self.ids += 1;
        let text = encode(kind, self.session.as_deref(), self.now(), self.ids, data);
        self.t.send_text(text)
    }

    fn binding(&self) -> Option<TargetBinding> {
        self.cfg.scope.binding()
    }

    /// Send `session.create` and wait for `session.created`.
    pub fn start(&mut self, timeout: Duration) -> Result<SessionCreated, String> {
        let mut modes = vec![Mode::DryRun];
        if self.cfg.mode != Mode::DryRun {
            modes.push(self.cfg.mode);
        }
        let target_app = match &self.cfg.scope {
            CaptureScope::Private { name, .. } => Some(name.clone()),
            CaptureScope::FullScreen { .. } => None,
        };
        let mut capabilities = vec![CAPABILITIES[0].to_string()];
        if target_app.is_some() {
            capabilities.push(CAPABILITIES[1].to_string()); // element tables need a bound target
        }
        if self.cfg.live {
            capabilities.push(CAP_LIVE.to_string());
            if self.cfg.voice_out {
                capabilities.push(CAP_VOICE_OUT.to_string());
            }
        }
        if self.guide_apps.is_some() && self.opens_in_guide() {
            capabilities.push(CAP_APP_OPEN.to_string());
        }
        if self.cfg.voice_answers {
            capabilities.push(CAP_VOICE_ANSWER.to_string());
        }
        let asks = self.cfg.confirm == ConfirmPolicy::Ask && self.cfg.mode == Mode::Background;
        if self.cfg.sends_as_asked && asks && target_app.is_some() {
            capabilities.push("send.asked".into());
        }
        // The brain uses the first display until the frame metadata arrives.
        let mut displays = self.b.capture.displays();
        if self.cfg.platform.as_deref() == Some("windows")
            && let CaptureScope::Private { display, .. } = self.cfg.scope
            && let Some(index) = displays.iter().position(|d| d.id == display)
        {
            displays[..=index].rotate_right(1);
        }
        let mut create = SessionCreate {
            client: self.cfg.client_name.clone(),
            displays,
            modes,
            mode: self.cfg.mode,
            input_backend: if self.cfg.mode.posts_nothing() {
                "dry-run".into()
            } else {
                self.b.input.name().into()
            },
            target_app,
            capabilities,
            drive_consent: (self.cfg.mode == Mode::Drive).then_some(self.cfg.drive_consent),
            platform: self.cfg.platform.clone(),
            owner_nonce: None,
            owner_proof: None,
        };
        let mut expected = None;
        if let Some(token) = &self.cfg.owner_token {
            let nonce = owner::random_hex()?;
            create.owner_proof = Some(owner::proof(token, owner::Role::App, &nonce));
            expected = Some(owner::proof(token, owner::Role::Brain, &nonce));
            create.owner_nonce = Some(nonce);
        }
        self.send(ev::SESSION_CREATE, &create)?;
        let deadline = Instant::now() + timeout;
        let Some(expected) = expected else {
            while Instant::now() < deadline {
                let event = self.pump(deadline - Instant::now()).map_err(another_freefall)?;
                if let Some(BrainEvent::SessionCreated(c)) = event {
                    return Ok(c);
                }
            }
            return Err("no session.created from the brain".into());
        };
        // Until the brain proves the token, nothing it sends is acted on:
        // only session.created is read and every other event is dropped (no
        // command runs, no element table or confirmation reply goes out), as
        // in the Mac app. A brain started with a token closes a session that
        // does not prove it; one that does not answer is no more ours.
        while Instant::now() < deadline {
            let text = match self.t.recv(deadline - Instant::now()) {
                Ok(None) | Ok(Some(Incoming::Binary(_))) => continue,
                Ok(Some(Incoming::Text(t))) => t,
                Ok(Some(Incoming::Closed)) => {
                    let why = closed(self.t.close_reason());
                    return Err(another_freefall(format!("{NOT_OURS} ({why})")));
                }
                Err(e) => return Err(format!("{NOT_OURS} ({e})")),
            };
            let Ok(BrainEvent::SessionCreated(c)) = BrainEvent::parse(&text) else {
                continue;
            };
            if !c.owner_proof.as_deref().is_some_and(|p| owner::matches(p, &expected)) {
                return Err(NOT_OURS.into());
            }
            self.handle(&BrainEvent::SessionCreated(c.clone()))?;
            return Ok(c);
        }
        Err(format!("{NOT_OURS} (no session.created from the brain)"))
    }

    /// Context for the next request. The brain keeps it for this connection
    /// only and marks it as untrusted for the model.
    pub fn set_memory(&mut self, text: &str) -> Result<(), String> {
        self.send(ev::MEMORY_SET, &json!({ "text": text }))
    }

    pub fn send_text(&mut self, text: &str) -> Result<(), String> {
        self.send(ev::INPUT_TEXT_APPEND, &json!({ "text": text }))
    }

    /// Capture and send one frame if the scope allows it, then the target's
    /// element table (Private mode). Returns whether a frame was sent.
    pub fn capture_once(&mut self) -> Result<bool, String> {
        if self.stopped || self.guard.tripped().is_some() {
            return Ok(false);
        }
        if self.t.behind() {
            self.log.push("no frame: the brain has not read the last one".into());
            return Ok(false);
        }
        // Live layout first (#748): bounds, windows and input must agree
        // with the OS right now, not with startup coordinates.
        self.b.capture.refresh();
        let display = self.cfg.scope.display();
        let bounds = self.b.capture.display_bounds(display).ok_or("unknown display")?;
        let windows = self.b.capture.windows();
        let plan = match privacy::plan_capture(&self.cfg.scope, bounds, &windows) {
            Ok(p) => p,
            Err(why) => {
                self.hidden = why == privacy::Refusal::NoTargetWindow;
                self.log.push(format!("no frame: {why:?}"));
                return Ok(false);
            }
        };
        // Commands run in this same loop, so every input acknowledged so far
        // was posted before this instant and none during the grab.
        let captured = self.now();
        // A capture that fails is reported and retried: the next cycle is a
        // second away, and a device reset or a window being redrawn clears.
        // One that never comes back ends the run with its reason instead of
        // running out the clock.
        let frame = match self.b.capture.grab(display, &plan) {
            Ok(frame) => frame,
            Err(why) => {
                self.capture_failures += 1;
                self.log.push(format!("no frame: {why}"));
                if self.capture_failures >= MAX_CAPTURE_FAILURES {
                    return Err(format!("capture failed {MAX_CAPTURE_FAILURES} times in a row: {why}"));
                }
                return Ok(false);
            }
        };
        self.capture_failures = 0;
        if !self.guard.allow(frame.owner, self.b.probe.as_ref()) {
            self.log
                .push(format!("capture stopped: {}", self.guard.tripped().unwrap_or("guard")));
            return Ok(false);
        }
        self.hold_frames(None)?; // the window is back: said before its picture
        self.hidden = false;
        self.seq += 1;
        let seq = self.seq;
        let size = [frame.width, frame.height];
        self.t
            .send_binary(media::encode(MediaKind::ScreenFrame, self.now(), seq, &frame.jpeg))?;
        let private = plan.keep.is_some();
        let meta = FrameMeta {
            seq,
            width: frame.width,
            height: frame.height,
            display,
            scale: frame.width as f64 / plan.region[2],
            changed_rect: None,
            region: private.then_some(plan.region),
            windows: plan.windows,
            captured: Some(captured),
        };
        self.send(ev::FRAME_META, &meta)?;
        self.frames.push_back((
            seq,
            Mapping {
                region: plan.region,
                frame: size,
            },
        ));
        self.frame_bounds
            .push_back((seq, bounds, plan.keep.unwrap_or_default()));
        while self.frames.len() > KEEP_FRAMES {
            self.frames.pop_front();
            self.frame_bounds.pop_front();
        }
        self.pictures.push_back((seq, picture(&frame.jpeg)));
        while self.pictures.len() > KEEP_FRAMES {
            self.pictures.pop_front();
        }
        if let Some(target) = self.binding() {
            self.send_table(target, seq, plan.region, size)?;
        }
        Ok(true)
    }

    /// While the target cannot be seen: why.
    pub fn frames_held(&self) -> Option<&'static str> {
        self.frames_held
    }

    /// Tell the brain that no frames come, and why, or that they come again.
    fn hold_frames(&mut self, why: Option<&'static str>) -> Result<(), String> {
        if self.frames_held == why {
            return Ok(());
        }
        self.frames_held = why;
        self.send_state(Vec::new(), Point { x: 0.0, y: 0.0 }, None)
    }

    /// Background: the user may put the target's window away while a task
    /// runs. Then nothing is posted, and the brain hears why first: it waits
    /// for the window instead of ending the task. Asked only before input, so
    /// a task that minimizes or closes the window itself still ends as done.
    fn in_sight(&mut self) -> Result<(), String> {
        if self.cfg.mode != Mode::Background {
            return Ok(());
        }
        let Some(bounds) = self.b.capture.display_bounds(self.cfg.scope.display()) else {
            return Ok(());
        };
        let windows = self.b.capture.windows();
        match privacy::out_of_sight(&self.cfg.scope, bounds, &windows) {
            None => Ok(()),
            why => {
                self.hold_frames(why)?;
                Err("off_target_window".into())
            }
        }
    }

    /// The shared app has ended.
    pub fn app_closed(&self) -> bool {
        self.binding()
            .is_some_and(|t| self.b.probe.start_time(t.pid) != Some(t.start_time))
    }

    /// The shared app runs and shows no window: closed to the tray, minimized
    /// or hidden, as the last capture found it.
    pub fn app_hidden(&self) -> bool {
        self.hidden && !self.app_closed()
    }

    fn send_table(&mut self, target: TargetBinding, seq: u32, region: [f64; 4], size: [u32; 2]) -> Result<(), String> {
        let tree = self.b.ax.tree(target, region, size)?;
        let mut elements = privacy::every_element(&tree, target, size);
        let truncated = elements.len() > privacy::MAX_ELEMENTS;
        // The check before an approved click needs the rest of its row too.
        let rest = elements.split_off(elements.len().min(privacy::MAX_ELEMENTS));
        let rest = if self.cfg.confirm == ConfirmPolicy::Ask {
            rest
        } else {
            Vec::new()
        };
        if self.last_table.as_ref() == Some(&(elements.clone(), size))
            && let Some((table, .., before)) = self.tables.back()
            && *before == rest
        {
            let table = table.clone();
            return self.send(
                ev::AX_ELEMENTS,
                &AxElements {
                    table,
                    frame_seq: seq,
                    frame: size,
                    elements: None,
                    truncated: None,
                    unchanged: Some(true),
                },
            );
        }
        self.table_serial += 1;
        let table = format!("t{}", self.table_serial);
        self.tables.push_back((table.clone(), seq, elements.clone(), rest));
        while self.tables.len() > KEEP_TABLES {
            self.tables.pop_front();
        }
        self.last_table = Some((elements.clone(), size));
        self.send(
            ev::AX_ELEMENTS,
            &AxElements {
                table,
                frame_seq: seq,
                frame: size,
                elements: Some(elements),
                truncated: truncated.then_some(true),
                unchanged: None,
            },
        )
    }

    /// Reading the WebSocket answers pings. Borrow just the transport while
    /// the terminal blocks, never the OS backends or the command dispatcher.
    pub(crate) fn during_consent(&mut self, ask: impl FnOnce() -> Result<(), String>) -> Result<(), String>
    where
        T: Send,
    {
        let (transport, pending) = (&mut self.t, &mut self.pending);
        std::thread::scope(|scope| {
            // Dropping the sender also stops the reader if the prompt unwinds.
            let (done, waiting) = std::sync::mpsc::channel::<()>();
            let reader = std::thread::Builder::new()
                .spawn_scoped(scope, move || {
                    // Normally just the initial label. Bound both bytes and
                    // message count even if the question stays open indefinitely.
                    let mut remaining = CONSENT_BYTES;
                    loop {
                        match transport.recv(Duration::from_millis(50))? {
                            Some(Incoming::Closed) => return Err(closed(transport.close_reason())),
                            Some(Incoming::Text(text)) => {
                                if pending.len() >= CONSENT_MESSAGES || text.len() > remaining {
                                    return Err("too much data while waiting for consent".into());
                                }
                                remaining -= text.len();
                                pending.push_back(text);
                            }
                            // As in pump, audio is unused by this client.
                            Some(Incoming::Binary(_)) | None => {}
                        }
                        if !matches!(waiting.try_recv(), Err(std::sync::mpsc::TryRecvError::Empty)) {
                            return Ok(());
                        }
                    }
                })
                .map_err(|e| format!("cannot start consent reader: {e}"))?;
            let decision = ask();
            drop(done);
            decision.and(reader.join().expect("consent reader panicked"))
        })
    }

    /// One bounded pass over what the brain already sent, before the first
    /// frame: a close queued behind a label stops the run here. A close that
    /// arrives later is handled where it arrives.
    pub(crate) fn closed_before_capture(&mut self) -> Result<(), String> {
        let mut remaining = CONSENT_BYTES.saturating_sub(self.pending.iter().map(String::len).sum());
        let mut seen = self.pending.len();
        loop {
            let incoming = self.t.recv(Duration::ZERO)?;
            if incoming.is_some() {
                seen += 1;
            }
            match incoming {
                None => return Ok(()),
                Some(Incoming::Closed) => return Err(closed(self.t.close_reason())),
                _ if seen > CONSENT_MESSAGES => return Err("too much data while waiting for consent".into()),
                Some(Incoming::Text(text)) => {
                    if text.len() > remaining {
                        return Err("too much data while waiting for consent".into());
                    }
                    remaining -= text.len();
                    self.pending.push_back(text);
                }
                // As in pump, audio is unused by this client.
                Some(Incoming::Binary(_)) => {}
            }
        }
    }

    /// Receive and handle at most one message, and carry on after a `wait`
    /// that is over. Returns early when a `wait` ends before `timeout`.
    pub fn pump(&mut self, timeout: Duration) -> Result<Option<BrainEvent>, String> {
        let left = |t: Instant| t.saturating_duration_since(Instant::now());
        let timeout = self.wake.map_or(timeout, |t| timeout.min(left(t)));
        let timeout = self.asks.until().map_or(timeout, |t| timeout.min(left(t)));
        let incoming = match self.pending.pop_front() {
            Some(text) => Some(Incoming::Text(text)),
            None => self.t.recv(timeout)?,
        };
        let text = match incoming {
            // Only when nothing has arrived: a stop already sent comes first.
            None => {
                self.close_late_question()?;
                return self.run_queue().map(|_| None);
            }
            Some(Incoming::Binary(frame)) => {
                // The Live model's voice: played when this session asked for it, dropped otherwise.
                if let Ok((MediaKind::VoiceOut, _, _, pcm)) = media::decode(&frame)
                    && let Some(play) = self.speaker.as_mut()
                    && !self.stopped
                {
                    play(Sound::Play(pcm));
                }
                return Ok(None);
            }
            Some(Incoming::Closed) => {
                self.asks.close(Outcome::Gone, Instant::now());
                return Err(closed(self.t.close_reason()));
            }
            Some(Incoming::Text(t)) => t,
        };
        self.close_late_question()?;
        // An event this client cannot read is reported and dropped: the
        // macOS client ignores a payload it cannot decode too, and ending the
        // session over one bad frame loses the user's task.
        let event = match BrainEvent::parse(&text) {
            Ok(event) => event,
            Err(why) => {
                // It may have been the end of the task: a label that cannot
                // be read, or a message that does not say what it is.
                if why.starts_with("bad envelope") || why.contains(ev::LABEL_UPDATED) {
                    self.end_queue()?;
                }
                self.log.push(format!("bad event: {why}"));
                return Ok(None);
            }
        };
        self.handle(&event)?;
        Ok(Some(event))
    }

    /// What is left of the task's commands never runs, and nothing stays held.
    /// A question to the person ends with it, and so does a yes not used yet.
    fn end_queue(&mut self) -> Result<(), String> {
        self.queue.clear();
        self.wake = None;
        self.no_app_opens();
        self.release_input();
        self.close_question(Outcome::Gone)?;
        self.asks.forget_yes();
        Ok(())
    }

    fn handle(&mut self, event: &BrainEvent) -> Result<(), String> {
        match event {
            BrainEvent::SessionCreated(c) => self.session = Some(c.session.clone()),
            BrainEvent::Label(l) => {
                if matches!(l.label.as_str(), "Paused" | "Listening") {
                    // The task ended. As on macOS, what is left never runs and
                    // nothing stays held; the brain forgets its holds here too.
                    self.end_queue()?;
                } else if l.label != WAITING {
                    self.asks.closed_by_brain(self.cfg.voice_answers, Instant::now());
                }
                self.labels.push(l.label.clone());
            }
            BrainEvent::Say(s) => {
                self.said.push(s.text.clone());
                self.spoke_last = true;
            }
            BrainEvent::Error(e) => self.log.push(format!("brain error {}: {}", e.code, e.message)),
            BrainEvent::Commands(c) => {
                // The brain sends what it says as a line too, behind the event.
                self.spoke_last &= c.cmds.iter().all(|c| {
                    let verb = c.line.split_whitespace().next();
                    matches!(verb, Some("say" | "done" | "note" | "task"))
                });
                self.queue.extend(c.cmds.iter().cloned());
                if self.wake.is_some() {
                    // A stop may already be behind this batch. Even an expired
                    // wait resumes only when pump finds the inbox empty.
                    self.poll_user()?;
                } else {
                    self.run_queue()?;
                }
            }
            BrainEvent::ConfirmRequest(r) if self.cfg.confirm == ConfirmPolicy::Ask => self.ask(r)?,
            BrainEvent::ConfirmRequest(r) => {
                let approved = !self.stopped
                    && match self.confirmer.as_mut() {
                        Some(ask) => ask(r),
                        None => self.cfg.confirm == ConfirmPolicy::Approve,
                    };
                self.log.push(format!("confirm {:?}: {}", approved, r.summary));
                self.send(
                    ev::CONFIRM_REPLY,
                    &ConfirmReply {
                        confirm_id: r.confirm_id.clone(),
                        approved,
                    },
                )?;
            }
            BrainEvent::AxQuery(q) => {
                // Only the bound target's elements; without one, nothing (no other app is read).
                let (elements, frame) = match (self.binding(), self.frames.back().map(|(_, m)| *m)) {
                    (Some(target), Some(m)) => match self.b.ax.tree(target, m.region, m.frame) {
                        Ok(tree) => (privacy::element_table(&tree, target, m.frame).0, Some(m.frame)),
                        // The question is answered with no elements rather
                        // than ending the session; the caller falls back.
                        Err(why) => {
                            self.log.push(format!("no elements: {why}"));
                            (Vec::new(), Some(m.frame))
                        }
                    },
                    _ => (Vec::new(), None),
                };
                let app = match &self.cfg.scope {
                    CaptureScope::Private { name, .. } => Some(name.clone()),
                    CaptureScope::FullScreen { .. } => None,
                };
                self.send(
                    ev::AX_RESULT,
                    &AxResult {
                        query_id: q.query_id.clone(),
                        app,
                        elements,
                        frame,
                    },
                )?;
            }
            BrainEvent::LiveActivity(a) => {
                // The user talked over the agent, or said stop: as on macOS,
                // the rest of that reply is not played.
                if a.interrupted == Some(true)
                    && let Some(play) = self.speaker.as_mut()
                {
                    play(Sound::Hush);
                }
            }
            BrainEvent::TaskUpdated(_)
            | BrainEvent::LiveState(_)
            | BrainEvent::LiveTranscript(_)
            | BrainEvent::Other(_) => {}
        }
        Ok(())
    }

    /// Open the brain's question, or answer no when it cannot be asked here.
    fn ask(&mut self, r: &ConfirmRequest) -> Result<(), String> {
        // The brain asks one thing at a time: the one before is over for it.
        // About the same command: it heard a yes, found the app changed and
        // asks again (`ask_again`).
        if self.cfg.voice_answers && r.cmd_id.as_deref().is_some_and(|c| self.asks.is_open_for(c)) {
            self.asks.closed_by_brain(true, Instant::now());
        }
        self.close_question(Outcome::Gone)?;
        let asked = if self.stopped {
            Err("stopped by the user".to_string())
        } else if self.cfg.mode != Mode::Background || self.binding().is_none() {
            Err("only Background mode in one app asks".into())
        } else {
            Asks::question(r).map_err(str::to_string)
        };
        let asked = asked.and_then(|(mut q, cmd_id)| {
            if self.asks.knows(&cmd_id) && !self.asks.ask_again(&cmd_id, &q) {
                return Err("this command was asked about before".into());
            }
            let look = self.look().and_then(|mut look| {
                q.text = look.question(&q.line).ok_or("it cannot be shown in full")?;
                Ok(look)
            });
            let look = look.inspect_err(|_| {
                let step = if q.kind == Kind::Send {
                    "press Send"
                } else {
                    "do this step"
                };
                self.asks.tell(&format!(
                    "Freefall cannot check this window well enough to ask you. Please {step} yourself."
                ));
            })?;
            if q.goes_ahead.is_some() {
                self.asks.counts(&cmd_id);
            }
            // Only words the person can see go ahead without a yes.
            q.goes_ahead = q.goes_ahead.filter(|_| look.words_asked && self.cfg.sends_as_asked);
            Ok((q, cmd_id, look))
        });
        match asked {
            Ok((question, cmd_id, look)) => {
                self.asks.open(question, cmd_id, look, Instant::now());
                Ok(())
            }
            Err(why) => {
                if let Some(cmd_id) = r.cmd_id.as_deref().filter(|c| !c.is_empty()) {
                    self.asks.refuse(cmd_id);
                }
                self.log
                    .push(format!("confirm no ({why}): {}", ask::one_line(&r.summary)));
                self.reply(&r.confirm_id, false)
            }
        }
    }

    fn reply(&mut self, confirm_id: &str, approved: bool) -> Result<(), String> {
        self.send(
            ev::CONFIRM_REPLY,
            &ConfirmReply {
                confirm_id: confirm_id.to_string(),
                approved,
            },
        )
    }

    /// The question that waits for an answer now.
    pub fn question(&self) -> Option<&Question> {
        self.asks.current()
    }

    /// The question the microphone is open for: the one that waits, or one that
    /// went ahead by itself until the brain goes on. The person may have been
    /// speaking just then.
    pub fn heard_question(&self) -> Option<&Question> {
        self.asks.current().or_else(|| self.asks.still_heard(Instant::now()))
    }

    /// The person's answer to the question with this ID, spoken or typed.
    /// False when it changed nothing: another ID, a question that is closed,
    /// or Esc twice before the answer.
    pub fn answer(&mut self, id: &str, yes: bool) -> Result<bool, String> {
        self.close_late_question()?;
        self.poll_user()?;
        if self.question().is_none_or(|q| q.id != id) {
            return Ok(false);
        }
        self.close_question(if yes { Outcome::Yes } else { Outcome::No })?;
        Ok(true)
    }

    /// Close the open question, if there is one, and tell the brain. The run
    /// calls it with [`Outcome::Gone`] when it ends.
    pub fn close_question(&mut self, how: Outcome) -> Result<(), String> {
        let Some(q) = self.asks.close(how, Instant::now()) else {
            return Ok(());
        };
        let word = match how {
            Outcome::Yes => "yes",
            Outcome::No => "no",
            Outcome::Gone => "gone",
        };
        self.log.push(format!("confirm {word}: {}", q.text));
        self.reply(&q.id, how == Outcome::Yes)
    }

    fn close_late_question(&mut self) -> Result<(), String> {
        if self.asks.until().is_some_and(|t| Instant::now() >= t) {
            self.close_question(Outcome::Gone)?;
        }
        Ok(())
    }

    /// Questions opened and closed since the last call.
    pub fn ask_events(&mut self) -> Vec<AskEvent> {
        self.asks.events()
    }

    /// How long questions have waited for the person in this session. A
    /// run's time limit leaves it out.
    pub fn time_asked(&self) -> Duration {
        self.asks.waited(Instant::now())
    }

    /// The target app as it is now, for the check before an approved command.
    fn look(&mut self) -> Result<Look, String> {
        let target = self.binding().ok_or("no_target_app")?;
        let m = self.frames.back().map(|(_, m)| *m).ok_or("no_frame_mapping")?;
        self.b.capture.refresh();
        let bounds = self.b.capture.display_bounds(self.cfg.scope.display());
        let windows = self.b.capture.windows();
        let plan = privacy::plan_capture(&self.cfg.scope, bounds.ok_or("unknown display")?, &windows)
            .map_err(|_| "the app has no window")?;
        let tree = self.b.ax.tree(target, m.region, m.frame)?;
        let typed = self.b.ax.typed()?;
        let control = self.b.input.focus(target);
        let focus = control.and_then(|c| Some((c, self.b.ax.focused(target, c)?)));
        let elements = privacy::every_element(&tree, target, m.frame);
        Ok(Look::new(plan.keep.unwrap_or_default(), focus, typed, &tree, &elements))
    }

    /// The person said yes to what they saw. Look again: other words in the
    /// app's boxes or dialogs, or another control for a key, and nothing is
    /// sent. `stale_target` makes the brain plan, and ask, again. A click by
    /// position (`same_place`) and a numbered press check the row they are on too.
    fn as_approved(&mut self, then: Look, line: &Line) -> Result<[Look; 2], String> {
        let now = self.look().map_err(|_| "stale_target")?;
        let place = line.is_element() || line.point().is_some();
        if !then.same_words(&now) || !place && (now.focus.is_none() || now.focus != then.focus) {
            return Err("stale_target".into());
        }
        Ok([then, now])
    }

    /// A click by position the person said yes to: what is at the point must be
    /// what the model saw there. The row it is on is read again, and where the
    /// app names nothing at the point, its whole picture must be the same.
    fn same_place(&mut self, seq: u32, m: Mapping, line: &Line) -> Result<(), String> {
        const STALE: &str = "stale_target";
        let target = self.binding().ok_or("no_target_app")?;
        let mut points: Vec<[i64; 2]> = line.point().into_iter().map(|(x, y)| [x, y]).collect();
        if let Line::Drag { x2, y2, .. } = *line {
            points.push([x2, y2]);
        }
        let tree = self.b.ax.tree(target, m.region, m.frame)?;
        let now = privacy::every_element(&tree, target, m.frame);
        let then = self.tables.iter().rev().find(|(_, first, ..)| *first <= seq);
        let (.., then, rest) = then.ok_or(STALE)?;
        let then = [then.as_slice(), rest].concat();
        let rows: Vec<Option<bool>> = points.iter().map(|p| ask::same_row(&then, &now, *p)).collect();
        if rows.contains(&Some(false)) {
            return Err(STALE.into());
        }
        if rows.iter().all(Option::is_some) {
            return Ok(());
        }
        let display = self.cfg.scope.display();
        let bounds = self.b.capture.display_bounds(display).ok_or(STALE)?;
        let windows = self.b.capture.windows();
        let plan = privacy::plan_capture(&self.cfg.scope, bounds, &windows).map_err(|_| STALE)?;
        if plan.region != m.region {
            return Err(STALE.into());
        }
        // Compared here and thrown away.
        let frame = self.b.capture.grab(display, &plan)?;
        let same = self.guard.allow(frame.owner, self.b.probe.as_ref())
            && self.pictures.iter().any(|p| *p == (seq, picture(&frame.jpeg)));
        if same { Ok(()) } else { Err(STALE.into()) }
    }

    /// Run queued commands up to a `wait` that is not over, and send their
    /// results. It never sleeps: frames, queries and stop go on meanwhile.
    fn run_queue(&mut self) -> Result<(), String> {
        while let Some(c) = self.queue.front().cloned() {
            // The user moves first: a takeover or Esc twice since the last
            // command NACKs the rest, which then never run.
            if self.poll_user()? != Decision::Ignore {
                break;
            }
            if let Ok(Line::Wait { ms }) = lines::parse(&c.line)
                && !self.stopped
            {
                let now = Instant::now();
                if now < *self.wake.get_or_insert(now + Duration::from_millis(ms)) {
                    break;
                }
                self.wake = None;
            }
            let result = match self.open_in_guide(&c) {
                Some(None) => {
                    self.wake = Some(Instant::now() + guide_apps::POLL);
                    break;
                }
                Some(Some(outcome)) => {
                    self.wake = None;
                    self.result(&c, outcome)
                }
                None => self.execute(&c),
            };
            self.finished.push(result);
            self.queue.pop_front();
        }
        self.send_results()
    }

    fn send_results(&mut self) -> Result<(), String> {
        if self.finished.is_empty() {
            return Ok(());
        }
        let results = std::mem::take(&mut self.finished);
        self.results.extend(results.iter().cloned());
        self.send(ev::COMMAND_RESULTS, &CommandResults { results })
    }

    fn execute(&mut self, c: &WireCommand) -> CommandResult {
        let outcome = self.run(c);
        self.asks.ran(&c.cmd_id, outcome.as_ref().err().map(String::as_str));
        self.result(c, outcome)
    }

    fn result(&self, c: &WireCommand, outcome: Result<Value, String>) -> CommandResult {
        let at = self.now();
        match outcome {
            Ok(observed) => CommandResult {
                cmd_id: c.cmd_id.clone(),
                ok: true,
                at,
                error: None,
                observed: Some(observed),
            },
            Err(error) => CommandResult {
                cmd_id: c.cmd_id.clone(),
                ok: false,
                at,
                error: Some(error),
                observed: None,
            },
        }
    }

    /// A pointer line names a frame, and that frame's pixels map to the
    /// screen through the display bounds it was captured with. A display
    /// that moved, changed size or went away since then puts the same pixels
    /// somewhere else, so the whole line is refused before anything is
    /// posted: `stale_target`, the screen changed, and the brain plans again
    /// on a newer frame. The layout is read live, as each capture cycle
    /// reads it (#748). Only lines with a frame point come here: keys, holds
    /// and releases carry none and never read the display.
    ///
    /// A Private frame is cut to the target's windows, so it looks the same
    /// after its window moved and the brain cannot tell. There the target's
    /// window under both ends of the line must still be where the frame had it.
    fn frame_in_place(&mut self, seq: u32, events: &[plan::PlannedEvent]) -> Result<(), String> {
        let stale = || "stale_target".to_string();
        let (_, bounds, before) = self.frame_bounds.iter().find(|(s, ..)| *s == seq).ok_or_else(stale)?;
        self.b.capture.refresh();
        if self.b.capture.display_bounds(self.cfg.scope.display()) != Some(*bounds) {
            return Err(stale());
        }
        if self.binding().is_none() {
            return Ok(());
        }
        let windows = self.b.capture.windows();
        let now = privacy::plan_capture(&self.cfg.scope, *bounds, &windows).map_err(|_| stale())?;
        let now = now.keep.unwrap_or_default();
        let mut points = events.iter().filter_map(|e| match e {
            plan::PlannedEvent::MouseMove { x, y } => Some([*x, *y]),
            _ => None,
        });
        let start = points.next();
        let end = points.next_back();
        if [start, end]
            .into_iter()
            .flatten()
            .any(|p| privacy::window_at(before, p) != privacy::window_at(&now, p))
        {
            return Err(stale());
        }
        Ok(())
    }

    fn run(&mut self, c: &WireCommand) -> Result<Value, String> {
        if self.stopped {
            return Err("bad_command: stopped by the user".into());
        }
        let line = lines::parse(&c.line).map_err(|e| format!("bad_command: {e}"))?;
        if !line.posts_input() {
            return Ok(json!({ "via": "noop" }));
        }
        let target = self.binding();
        safety::check_mode(self.cfg.mode, c.mode, self.cfg.drive_consent, target.is_some())?;
        // A select-all holds for the very next input line only, a refused one too.
        let select_all = std::mem::take(&mut self.select_all);
        // A command the person was asked about runs once, on their yes.
        if self.cfg.voice_answers && self.asks.is_open_for(&c.cmd_id) {
            self.asks.closed_by_brain(true, Instant::now());
        }
        let look = match self.asks.take(&c.cmd_id) {
            None => None,
            Some(None) => return Err("bad_command: the person did not say yes to this".into()),
            Some(look) => look,
        };
        // Said before the look: a window put away is no other answer to wait for.
        if !matches!(&line, Line::Release { .. } | Line::Open { .. }) {
            self.in_sight()?;
        }
        let approved = look.map(|look| self.as_approved(look, &line)).transpose()?;
        if self.holds_select_all() && is_select_all(&line) {
            // No key reaches the app here: remember it, and let the next
            // `type #N` set the field's whole text through accessibility.
            self.select_all = true;
            return Ok(json!({ "via": "ax-select-all" }));
        }
        if line.is_element() {
            return self.run_element(c, &line, select_all, approved.as_ref());
        }
        // Nothing is selected in the app: `press delete` would remove one
        // character and `type "..."` would add to the text.
        if select_all
            && self.cfg.platform.as_deref() == Some("windows")
            && matches!(&line, Line::Press { .. } | Line::Type { .. })
        {
            return Err("background_modifiers: after press ctrl+a only type #N replaces a field's text".into());
        }
        if matches!(&line, Line::Release { key } if key == "all") {
            if self.cfg.mode == Mode::DryRun {
                return Ok(json!({ "via": "dry-run", "planned": ["release all"] }));
            }
            // The brain's own `release all` ends a drag where the pointer is.
            let released = self.release(false);
            return Ok(json!({ "via": "hid-events", "released": released }));
        }
        if let Line::Open { target } = &line {
            return self.open(target);
        }
        let seq = c.frame_seq.or(c.seq).ok_or("no_frame_mapping")?;
        let mapping = self
            .frames
            .iter()
            .find(|(s, _)| *s == seq)
            .map(|(_, m)| *m)
            .ok_or("no_frame_mapping")?;
        let events = plan::plan(&line, &mapping)?;
        if self.cfg.mode == Mode::DryRun {
            let planned: Vec<String> = events.iter().map(ToString::to_string).collect();
            return Ok(json!({ "via": "dry-run", "planned": planned }));
        }
        if line.point().is_some() {
            self.frame_in_place(seq, &events)?;
            if approved.is_some() {
                self.same_place(seq, mapping, &line)?;
            }
        }
        match self.b.input.post(&events, self.cfg.mode, target) {
            Ok(via) => {
                if !matches!(
                    line,
                    Line::Move { .. } | Line::Release { .. } | Line::Scroll { dx: 0, dy: 0, .. }
                ) {
                    self.record_action();
                }
                Ok(json!({ "via": via }))
            }
            Err(e) => {
                // Part of the events may have gone out: let go of anything
                // the agent still holds before reporting the failure.
                let released = self.release_input();
                if !released.is_empty() {
                    self.log.push(format!("released after a failed post: {released:?}"));
                }
                if self.cfg.platform.as_deref() == Some("windows")
                    && self.cfg.mode == Mode::Background
                    && e == "off_target_window"
                    && let Some(hint) = refusal_hint(&events)
                {
                    self.refusals.push(InputRefusal {
                        cmd_id: c.cmd_id.clone(),
                        hint,
                    });
                }
                Err(e)
            }
        }
    }

    /// Let go of every key and button the agent holds (drive mode), as a stop
    /// does: a held mouse button goes back to where it went down first.
    /// Returns the names released; a failure is logged, never fatal. A held
    /// select-all goes too: it never reaches the next request.
    pub fn release_input(&mut self) -> Vec<String> {
        self.select_all = false;
        self.release(true)
    }

    fn release(&mut self, back: bool) -> Vec<String> {
        if self.cfg.mode.posts_nothing() {
            return Vec::new();
        }
        let res = if back {
            self.b.input.let_go()
        } else {
            self.b.input.release_all()
        };
        match res {
            Ok(names) => names,
            Err(e) => {
                self.log.push(format!("release failed: {e}"));
                Vec::new()
            }
        }
    }

    /// The OS user-input monitor, polled between brain messages and before
    /// every command.
    pub fn set_user_monitor(&mut self, monitor: UserMonitor) {
        self.monitor = Some(monitor);
    }

    /// Feed everything the user did since the last poll to the session.
    /// Returns the strongest decision (KillAll over Interrupt over Ignore).
    pub fn poll_user(&mut self) -> Result<Decision, String> {
        let events = match self.monitor.as_mut() {
            Some(m) => m(),
            None => return Ok(Decision::Ignore),
        };
        let mut strongest = Decision::Ignore;
        for e in events {
            match self.on_user_event(e)? {
                Decision::KillAll => strongest = Decision::KillAll,
                Decision::Interrupt if strongest == Decision::Ignore => strongest = Decision::Interrupt,
                _ => {}
            }
        }
        Ok(strongest)
    }

    /// An `open` line in Guide mode, when this client can: None for any other
    /// line, which `execute` handles; Some(None) while the user is asked.
    fn open_in_guide(&mut self, c: &WireCommand) -> Option<Option<Result<Value, String>>> {
        if self.stopped || !self.opens_in_guide() || !matches!(c.mode, None | Some(Mode::Guide)) {
            return None;
        }
        let Ok(Line::Open { target }) = lines::parse(&c.line) else {
            return None;
        };
        let done = self.guide_apps.as_mut()?.step(&target);
        Some(done.map(|opened| match opened {
            Ok(()) => Ok(json!({ "open": "app" })),
            Err((why, note)) => {
                self.log.push(format!("no app opened: {note}"));
                Err(why.wire().into())
            }
        }))
    }

    fn no_app_opens(&mut self) {
        if let Some(apps) = self.guide_apps.as_mut() {
            apps.stop();
        }
    }

    /// `open "name"`: no input events. A session with a target app opens only
    /// that app (`Notepad` is `notepad.exe`). Dry-run plans it; the clients
    /// have no launcher yet, so acting says so instead of acknowledging it.
    fn open(&mut self, name: &str) -> Result<Value, String> {
        let app = |s: &str| s.trim().to_lowercase().trim_end_matches(".exe").to_string();
        if let CaptureScope::Private { name: target, .. } = &self.cfg.scope
            && app(name) != app(target)
        {
            return Err("off_target_app".into());
        }
        if self.cfg.mode == Mode::DryRun {
            return Ok(json!({ "via": "dry-run", "planned": ["open"] }));
        }
        // Opening brings the app to the front: Background must never take
        // the foreground (#747), so only Drive opens.
        if self.cfg.mode != Mode::Drive {
            return Err("background_focus: opening an app takes the foreground; use Drive mode".into());
        }
        match self.opener.as_mut() {
            Some(open) => open(name).map(|how| json!({ "via": how })),
            None => Err("bad_command: this client cannot open apps or folders yet".into()),
        }
    }

    /// Background mode on Linux and Windows cannot post `ctrl+a` (Linux posts
    /// no key; Windows posts no modifiers), so a select-all is held for the
    /// next `type #N`, which then sets the field's whole text by element.
    fn holds_select_all(&self) -> bool {
        self.cfg.mode == Mode::Background && matches!(self.cfg.platform.as_deref(), Some("linux" | "windows"))
    }

    /// `approved`: the app as it looks now and as the person saw it, when they
    /// said yes to this press.
    fn run_element(
        &mut self,
        c: &WireCommand,
        line: &Line,
        select_all: bool,
        approved: Option<&[Look; 2]>,
    ) -> Result<Value, String> {
        let target = self.binding().ok_or("no_target_app")?;
        let r = c.element.as_ref().ok_or("bad_command: element line without a table")?;
        let n = match line {
            Line::PressElement { n } | Line::TypeElement { n, .. } | Line::FocusElement { n } => *n,
            _ => unreachable!(),
        };
        if n != r.n {
            return Err("bad_command: element id differs from the table reference".into());
        }
        let (.., table, rest) = self.tables.iter().find(|(t, ..)| *t == r.table).ok_or("stale_target")?;
        let el = table.iter().find(|e| e.n == Some(n)).cloned().ok_or("stale_target")?;
        // Re-read: the element must still be there with the same role, name
        // and frame, in the same window. Two windows of one app can look alike.
        let m = self.frames.back().map(|(_, m)| *m).ok_or("no_frame_mapping")?;
        let tree = self.b.ax.tree(target, m.region, m.frame)?;
        let fresh = privacy::every_element(&tree, target, m.frame);
        let same = |e: &AxElement| {
            e.role == el.role
                && e.window == el.window
                && (
                    e.title.as_ref(),
                    e.label.as_ref(),
                    e.placeholder.as_ref(),
                    e.id.as_ref(),
                ) == (
                    el.title.as_ref(),
                    el.label.as_ref(),
                    el.placeholder.as_ref(),
                    el.id.as_ref(),
                )
                && (e.x - el.x).abs() <= 1
                && (e.y - el.y).abs() <= 1
                && (e.w - el.w).abs() <= 1
                && (e.h - el.h).abs() <= 1
        };
        let listed = &fresh[..fresh.len().min(privacy::MAX_ELEMENTS)];
        let mut live = listed.iter().filter(|e| same(e));
        let current = live.next().cloned().ok_or("stale_target")?;
        // A row has to name one control. Twins with the same role, names and
        // frame cannot be told apart, in the table the planner read or on
        // this re-read, so the line is refused before anything is acted on.
        if live.next().is_some() || table.iter().filter(|e| same(e)).count() > 1 {
            return Err("off_target_element: more than one element matches".into());
        }
        if let Some([then, now]) = approved {
            // A look-alike in another window, or the same button under other words.
            let at = m.to_global(current.x + current.w / 2, current.y + current.h / 2)?;
            let at = [at.0, at.1];
            let row = [current.x + current.w / 2, current.y + current.h / 2];
            if ask::same_row(&[table.as_slice(), rest].concat(), &fresh, row) == Some(false)
                || current.dialog != el.dialog
                || privacy::window_at(&then.windows, at) != privacy::window_at(&now.windows, at)
            {
                return Err("stale_target".into());
            }
        }
        let action = match line {
            Line::PressElement { .. } => AxAction::Press,
            Line::FocusElement { .. } => AxAction::Focus,
            Line::TypeElement { text, .. } if select_all => AxAction::Replace(text.clone()),
            Line::TypeElement { text, .. } => AxAction::Insert(text.clone()),
            _ => unreachable!(),
        };
        if current.enabled == Some(false) && action != AxAction::Focus {
            return Err("element_disabled".into());
        }
        // Background mode must not steal foreground focus (#747): a Focus
        // action (or Press on a text field, which focuses) is refused
        // recoverably so the planner can use coordinates or ask for Drive.
        // Dry-run above already planned it without posting anything.
        if self.cfg.mode == Mode::Background
            && (matches!(action, AxAction::Focus)
                || (matches!(action, AxAction::Press)
                    && matches!(current.role.as_str(), "field" | "combobox" | "document")))
        {
            return Err(
                "background_focus: focusing would steal the foreground in Background mode; use coordinates or Drive mode"
                    .into(),
            );
        }
        let read_back = json!({ "role": current.role, "title": current.title, "label": current.label });
        if self.cfg.mode == Mode::DryRun {
            let verb = match action {
                AxAction::Press => "press",
                AxAction::Focus => "focus",
                AxAction::Insert(_) => "insert",
                AxAction::Replace(_) => "replace",
            };
            return Ok(json!({ "via": "dry-run", "planned": [format!("ax {verb} #{n}")], "element": read_back }));
        }
        self.b.input.before_action(target);
        let via = self.b.ax.act(target, &current, &action)?;
        self.record_action();
        if let Some(window) = current.window
            && let Ok(at) = m.to_global(current.x + current.w / 2, current.y + current.h / 2)
        {
            self.b.input.acted_in(window, at);
        }
        Ok(json!({ "via": via, "element": read_back }))
    }

    /// Feed one user input event from the OS monitor. Esc twice stops the
    /// session for good; other user input NACKs what is in flight.
    ///
    /// Takeover follows the macOS client: it applies while commands are in
    /// flight or the agent holds a key or button, and not in background or
    /// guide mode (the user keeps working elsewhere there). Esc twice applies
    /// in every mode. Both let go of whatever the agent holds.
    pub fn on_user_event(&mut self, e: UserEvent) -> Result<Decision, String> {
        // The Windows preview never moves the pointer. Incidental motion
        // should not cancel its queue. Clicks, scrolls and keys still can.
        if self.cfg.mode == Mode::DryRun
            && self.cfg.platform.as_deref() == Some("windows")
            && e.kind == safety::UserEventKind::MouseMove
        {
            return Ok(Decision::Ignore);
        }
        let interrupts = !matches!(self.cfg.mode, Mode::Background | Mode::Guide);
        let busy = interrupts && (!self.queue.is_empty() || !self.b.input.held().is_empty());
        let d = self.arbiter.observe(e, busy);
        let scope = match d {
            Decision::Ignore => return Ok(d),
            Decision::Interrupt => NackScope::UserInput,
            Decision::KillAll => {
                self.stopped = true;
                // Let go of the speaker: its stream stops and the Live voice
                // already queued is dropped, so nothing more is said.
                self.speaker = None;
                NackScope::Escape
            }
        };
        let released = self.release_input();
        self.wake = None;
        self.no_app_opens();
        let cmd_ids: Vec<String> = self.queue.drain(..).map(|c| c.cmd_id).collect();
        let at = self.now();
        self.finished.extend(cmd_ids.iter().map(|id| CommandResult {
            cmd_id: id.clone(),
            ok: false,
            at,
            error: Some("bad_command: interrupted by the user".into()),
            observed: None,
        }));
        // The wire error also covers a cancelled preview (#2178). Show the trigger
        // locally without repeating command text or recording input details.
        if self.cfg.mode == Mode::DryRun && d == Decision::Interrupt && !cmd_ids.is_empty() {
            use safety::UserEventKind::*;
            let reason = match e.kind {
                MouseMove => "mouse movement",
                MouseDown | MouseUp => "a mouse click",
                KeyDown { .. } | KeyUp => "a key press",
                Scroll => "scrolling",
            };
            self.log.push(format!(
                "dry-run: {reason} interrupted the preview. Queued commands were cancelled."
            ));
        }
        let nack = InputNack {
            scope,
            cmd_ids,
            released,
        };
        self.send(ev::INPUT_NACK, &nack)?;
        self.send_results()?;
        self.close_question(Outcome::Gone)?;
        self.asks.forget_yes();
        Ok(d)
    }

    /// `client.state` with the pointer and held keys. `frontmost` is the
    /// frontmost app instance; only the target's name is ever sent.
    pub fn send_state(
        &mut self,
        held: Vec<String>,
        pointer: Point,
        frontmost: Option<TargetBinding>,
    ) -> Result<(), String> {
        let state = ClientState {
            held,
            frontmost_app: privacy::frontmost_for_wire(frontmost, &self.cfg.scope),
            pointer,
            drive_consent: (self.cfg.mode == Mode::Drive).then_some(self.cfg.drive_consent),
            frames_held: self.frames_held.map(str::to_string),
        };
        self.send(ev::CLIENT_STATE, &state)
    }

    /// The CLI prints these once at exit, after releasing input.
    pub fn refusal_hints(&self) -> impl Iterator<Item = String> + '_ {
        self.refusals.iter().map(|r| format!("{}: {}", r.cmd_id, r.hint))
    }
}

/// Exit, an error or a panic: never leave a key or button down.
impl<T: Transport> Drop for Client<T> {
    fn drop(&mut self) {
        let _ = self.release_input();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fakes::{self, FakeHandles};
    use crate::transport::{MemTransport, mem_pair};

    #[test]
    fn a_refusal_hint_needs_one_unambiguous_input_family() {
        use crate::lines::parse;
        use crate::plan::plan;
        let m = Mapping {
            region: [0.0, 0.0, 10.0, 10.0],
            frame: [10, 10],
        };
        let planned = |l: &str| plan(&parse(l).unwrap(), &m).unwrap();
        assert_eq!(refusal_hint(&planned("click 1 1")), Some(POINTER_REFUSAL_HINT));
        assert_eq!(refusal_hint(&planned(r#"type "x""#)), Some(KEYBOARD_REFUSAL_HINT));
        assert_eq!(refusal_hint(&planned("press a")), Some(KEYBOARD_REFUSAL_HINT));
        assert_eq!(refusal_hint(&planned("wait 10")), None, "sleeps only");
        assert_eq!(refusal_hint(&[]), None, "nothing to post");
        let mixed = [planned("click 1 1"), planned("press a")].concat();
        assert_eq!(refusal_hint(&mixed), None, "both families: no guess");
    }

    #[test]
    fn the_pass_before_the_first_frame_keeps_order_and_its_budget() {
        use crate::transport::mem_pair;

        let too_much = Err("too much data while waiting for consent".to_string());
        // `pending`: what the consent reader already queued. `queued`: what the
        // brain already sent. Whole messages, so nothing depends on timing.
        let pass = |pending: &[String], queued: &[String], close: bool| {
            let (transport, mut brain) = mem_pair();
            for text in queued {
                brain.send_text(text.clone()).unwrap();
            }
            let mut c = Client::new(ClientConfig::new("test"), transport, crate::fakes::backends(None).0);
            c.pending.extend(pending.iter().cloned());
            if close {
                drop(brain);
                (c.closed_before_capture(), Vec::from(std::mem::take(&mut c.pending)))
            } else {
                let result = c.closed_before_capture();
                drop(brain);
                (result, Vec::from(std::mem::take(&mut c.pending)))
            }
        };
        let x = |n: usize| "x".repeat(n);
        let s = |v: &[&str]| v.iter().map(|t| t.to_string()).collect::<Vec<_>>();

        // In wire order after what the reader queued; nothing left to read is fine.
        let (result, pending) = pass(&s(&["a"]), &s(&["b", "c"]), false);
        assert_eq!(result, Ok(()));
        assert_eq!(pending, s(&["a", "b", "c"]));
        assert_eq!(pass(&[], &[], false).0, Ok(()));

        // A close behind a text stops the run; the text was still kept.
        let (result, pending) = pass(&[], &s(&["label"]), true);
        assert_eq!(result, Err("brain closed the session".to_string()));
        assert_eq!(pending, s(&["label"]));

        // Bytes: exactly the budget is fine, one more is refused, counted
        // together with what the reader queued.
        assert_eq!(pass(&[], &[x(CONSENT_BYTES)], false).0, Ok(()));
        assert_eq!(pass(&[], &[x(CONSENT_BYTES + 1)], false).0, too_much);
        assert_eq!(pass(&[x(CONSENT_BYTES - 10)], &[x(10)], false).0, Ok(()));
        assert_eq!(pass(&[x(CONSENT_BYTES - 10)], &[x(11)], false).0, too_much);

        // Messages: the same combined count.
        let reader = vec![x(1); CONSENT_MESSAGES - 1];
        assert_eq!(pass(&reader, &[x(1)], false).0, Ok(()));
        assert_eq!(pass(&reader, &[x(1), x(1)], false).0, too_much);
    }

    const APP: TargetBinding = TargetBinding { pid: 7, start_time: 1 };

    /// The Save button of one of the app's windows. All of them look alike.
    fn save(window: Option<i64>) -> privacy::AxNode {
        privacy::AxNode {
            role: "button".into(),
            title: Some("Save".into()),
            enabled: true,
            owner: Some(APP),
            rect: [600, 300, 80, 30],
            window,
            ..Default::default()
        }
    }

    fn press(table: &str) -> WireCommand {
        serde_json::from_value(json!({
            "cmd_id": "c1", "line": "press #1", "frame_seq": 1, "mode": "background",
            "element": {"table": table, "n": 1}
        }))
        .unwrap()
    }

    fn background() -> (Client<MemTransport>, MemTransport, FakeHandles) {
        let (end, brain) = mem_pair();
        let (backends, h) = fakes::backends(Some(APP));
        let mut cfg = ClientConfig::new("freefall-test/0.1");
        cfg.mode = Mode::Background;
        cfg.scope = CaptureScope::Private {
            display: 1,
            binding: APP,
            name: "FixtureApp".into(),
        };
        (Client::new(cfg, end, backends), brain, h)
    }

    #[test]
    fn a_numbered_press_stays_in_the_window_it_was_planned_for() {
        const A: Option<i64> = Some(0xA0);
        const B: Option<i64> = Some(0xB0);
        for (planned, now, pressed) in [
            (A, vec![A], true),
            // The window closed or was minimized; another one is behind it.
            (A, vec![B], false),
            (A, vec![], false),
            // Both are open, whichever is in front.
            (A, vec![A, B], true),
            (A, vec![B, A], true),
            // A backend that does not know the window works as before.
            (None, vec![None], true),
        ] {
            let (mut c, _brain, h) = background();
            h.tree.borrow_mut().push(save(planned));
            assert!(c.capture_once().unwrap());
            *h.tree.borrow_mut() = now.iter().copied().map(save).collect();
            let r = c.run(&press("t1")).map(|v| v["via"].clone());
            let want = if pressed {
                Ok(json!("ax-press"))
            } else {
                Err("stale_target".to_string())
            };
            assert_eq!(r, want, "{planned:?} -> {now:?}");
            assert_eq!(h.acted.borrow().len(), usize::from(pressed));
            // The next keys belong to the window that was acted in.
            let told: Vec<i64> = planned.filter(|_| pressed).into_iter().collect();
            assert_eq!(*h.acted_in.borrow(), told);
        }
    }

    #[test]
    fn a_lookalike_window_gets_its_own_table_and_its_handle_stays_local() {
        let (mut c, mut brain, h) = background();
        let mut tables = Vec::new();
        for window in [0xA0, 0xA0, 0xB0] {
            *h.tree.borrow_mut() = vec![save(Some(window))];
            assert!(c.capture_once().unwrap());
            while let Some(message) = brain.recv(Duration::ZERO).unwrap() {
                let Incoming::Text(text) = message else { continue };
                let event: Value = serde_json::from_str(&text).unwrap();
                if event["type"] == ev::AX_ELEMENTS {
                    tables.push(event["data"].clone());
                }
            }
        }
        // Reusing the first table would refuse every press in the window now shown.
        assert_eq!([0, 1, 2].map(|i| tables[i]["table"].clone()), ["t1", "t1", "t2"]);
        assert_eq!(tables[1]["unchanged"], true);
        assert!(c.run(&press("t2")).is_ok());
        assert_eq!(tables[0]["elements"], tables[2]["elements"]);
        assert_eq!(tables[0]["elements"][0].get("window"), None, "never sent");
    }
}
