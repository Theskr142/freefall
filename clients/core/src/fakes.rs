//! Fake OS backends: a fixture frame, a scripted accessibility tree, an input
//! recorder. They run on any OS and never touch the real screen, pointer or
//! keyboard, so the whole client is testable on a Mac.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use crate::backend::{Accessibility, AxAction, Backends, Capture, Frame, Input, NOT_RESPONDING};
use crate::plan::{Held, PlannedEvent};
use crate::privacy::{AxNode, CapturePlan, ProcessProbe, TargetBinding, WindowInfo};
use crate::protocol::{AxElement, DisplayInfo, Mode};

/// 1280x800 JPEG: white, a blue button-sized block in the middle.
pub const FIXTURE_JPEG: &[u8] = include_bytes!("../fixtures/frame.jpg");
pub const FIXTURE_SIZE: [u32; 2] = [1280, 800];

pub struct FakeCapture {
    pub display: DisplayInfo,
    pub windows: Vec<WindowInfo>,
    /// The owner the next frames report (Private mode). None = full screen.
    pub owner: Option<TargetBinding>,
    pub window_queries: Rc<RefCell<u32>>,
    /// Every window is out of sight.
    pub hide: Rc<Cell<bool>>,
    pub grabs: Rc<RefCell<u32>>,
    /// What the next frames show.
    pub jpeg: Rc<RefCell<Vec<u8>>>,
}

impl FakeCapture {
    pub fn new() -> Self {
        FakeCapture {
            display: DisplayInfo {
                id: 1,
                width_pt: 1280.0,
                height_pt: 800.0,
                scale: 1.0,
                origin: [0.0, 0.0],
            },
            windows: Vec::new(),
            owner: None,
            window_queries: Rc::new(RefCell::new(0)),
            hide: Rc::default(),
            grabs: Rc::new(RefCell::new(0)),
            jpeg: Rc::new(RefCell::new(FIXTURE_JPEG.to_vec())),
        }
    }
}

impl Default for FakeCapture {
    fn default() -> Self {
        Self::new()
    }
}

impl Capture for FakeCapture {
    fn displays(&self) -> Vec<DisplayInfo> {
        vec![self.display.clone()]
    }
    fn display_bounds(&self, display: u32) -> Option<[f64; 4]> {
        (display == self.display.id).then_some([
            self.display.origin[0],
            self.display.origin[1],
            self.display.width_pt,
            self.display.height_pt,
        ])
    }
    fn windows(&self) -> Vec<WindowInfo> {
        *self.window_queries.borrow_mut() += 1;
        if self.hide.get() {
            return Vec::new();
        }
        self.windows.clone()
    }
    fn grab(&mut self, _display: u32, plan: &CapturePlan) -> Result<Frame, String> {
        *self.grabs.borrow_mut() += 1;
        // The fixture stands in for whatever the plan allows; Private-mode
        // frames report the owner the test set.
        let owner = if plan.keep.is_some() { self.owner } else { None };
        Ok(Frame {
            jpeg: self.jpeg.borrow().clone(),
            width: FIXTURE_SIZE[0],
            height: FIXTURE_SIZE[1],
            owner,
        })
    }
}

#[derive(Default)]
pub struct FakeAccessibility {
    /// Reads stop at the backend's limit.
    pub cut_short: Rc<Cell<bool>>,
    pub tree: Rc<RefCell<Vec<AxNode>>>,
    pub acted: Rc<RefCell<Vec<(String, AxAction)>>>,
    /// The `other_window` of what was acted on.
    pub acted_windows: Rc<RefCell<Vec<Option<String>>>>,
    pub reads: Rc<RefCell<Vec<TargetBinding>>>,
    /// The app is frozen.
    pub frozen: Rc<RefCell<bool>>,
}

impl Accessibility for FakeAccessibility {
    fn tree(&mut self, target: TargetBinding, _region: [f64; 4], _frame: [u32; 2]) -> Result<Vec<AxNode>, String> {
        self.reads.borrow_mut().push(target);
        if *self.frozen.borrow() {
            return Err(NOT_RESPONDING.into());
        }
        Ok(self.tree.borrow().clone())
    }
    fn cut_short(&self) -> bool {
        self.cut_short.get()
    }
    fn act(&mut self, _target: TargetBinding, element: &AxElement, action: &AxAction) -> Result<&'static str, String> {
        let name = element.title.clone().or(element.label.clone()).unwrap_or_default();
        self.acted.borrow_mut().push((name, action.clone()));
        self.acted_windows.borrow_mut().push(element.other_window.clone());
        Ok(match action {
            AxAction::Press => "ax-press",
            AxAction::Focus => "ax-focus",
            AxAction::Insert(_) => "ax-insert",
        })
    }
}

/// Records what would be posted and what the agent would hold. `fail_after`
/// makes the next post stop after that many events, like a SendInput call
/// that Windows cuts short; the fake then releases, as a real backend must.
#[derive(Default)]
pub struct FakeInput {
    pub posted: Rc<RefCell<Vec<(Mode, PlannedEvent)>>>,
    pub held: Rc<RefCell<Held>>,
    /// Every release, with what it let go of.
    pub released: Rc<RefCell<Vec<Vec<String>>>>,
    pub fail_after: Rc<RefCell<Option<usize>>>,
    /// The windows numbered lines acted in.
    pub acted_in: Rc<RefCell<Vec<i64>>>,
}

impl Input for FakeInput {
    fn acted_in(&mut self, window: i64, _: (f64, f64)) {
        self.acted_in.borrow_mut().push(window);
    }
    fn name(&self) -> &'static str {
        "fake"
    }
    fn post(
        &mut self,
        events: &[PlannedEvent],
        mode: Mode,
        target: Option<TargetBinding>,
    ) -> Result<&'static str, String> {
        assert!(
            !mode.posts_nothing(),
            "dry-run and guide must never reach an input backend"
        );
        let cut = self.fail_after.borrow_mut().take();
        for e in events.iter().take(cut.unwrap_or(usize::MAX)) {
            self.posted.borrow_mut().push((mode, e.clone()));
            self.held.borrow_mut().apply(e);
        }
        if cut.is_some_and(|n| n < events.len()) {
            self.release_all()?;
            return Err("input: blocked part way (fake)".into());
        }
        Ok(if mode == Mode::Background && target.is_some() {
            "pid-events"
        } else {
            "hid-events"
        })
    }
    fn held(&self) -> Vec<String> {
        self.held.borrow().names()
    }
    fn release_all(&mut self) -> Result<Vec<String>, String> {
        let ups = self.held.borrow().release_events();
        self.release_with(ups)
    }
    fn let_go(&mut self) -> Result<Vec<String>, String> {
        let ups = self.held.borrow().let_go_events();
        self.release_with(ups)
    }
}

impl FakeInput {
    fn release_with(&mut self, ups: Vec<PlannedEvent>) -> Result<Vec<String>, String> {
        let names = self.held.borrow().names();
        let mode = self.posted.borrow().last().map(|(m, _)| *m).unwrap_or(Mode::Drive);
        self.posted.borrow_mut().extend(ups.into_iter().map(|e| (mode, e)));
        self.held.borrow_mut().clear();
        self.released.borrow_mut().push(names.clone());
        Ok(names)
    }
}

#[derive(Default, Clone)]
pub struct FakeProbe {
    pub alive: Rc<RefCell<HashMap<u32, u64>>>,
    pub crashed: Rc<Cell<bool>>,
}

impl ProcessProbe for FakeProbe {
    fn start_time(&self, pid: u32) -> Option<u64> {
        self.alive.borrow().get(&pid).copied()
    }

    fn crashed(&self, _: TargetBinding) -> bool {
        self.crashed.get()
    }
}

/// Handles to inspect the fakes after they are boxed into `Backends`.
pub struct FakeHandles {
    pub jpeg: Rc<RefCell<Vec<u8>>>,
    pub hide: Rc<Cell<bool>>,
    pub grabs: Rc<RefCell<u32>>,
    pub tree: Rc<RefCell<Vec<AxNode>>>,
    pub cut_short: Rc<Cell<bool>>,
    pub acted_windows: Rc<RefCell<Vec<Option<String>>>>,
    pub acted: Rc<RefCell<Vec<(String, AxAction)>>>,
    pub ax_reads: Rc<RefCell<Vec<TargetBinding>>>,
    pub window_queries: Rc<RefCell<u32>>,
    pub frozen: Rc<RefCell<bool>>,
    pub posted: Rc<RefCell<Vec<(Mode, PlannedEvent)>>>,
    pub held: Rc<RefCell<Held>>,
    pub released: Rc<RefCell<Vec<Vec<String>>>>,
    pub fail_after: Rc<RefCell<Option<usize>>>,
    pub crashed: Rc<Cell<bool>>,
    pub acted_in: Rc<RefCell<Vec<i64>>>,
    pub alive: Rc<RefCell<HashMap<u32, u64>>>,
}

/// Fake backends. `target` makes the fake capture report frames from that
/// app instance and lists one window for it; it is also alive in the probe.
pub fn backends(target: Option<TargetBinding>) -> (Backends, FakeHandles) {
    let mut capture = FakeCapture::new();
    let probe = FakeProbe::default();
    if let Some(t) = target {
        capture.owner = Some(t);
        capture.windows.push(WindowInfo {
            owner: t,
            rect: [100.0, 100.0, 800.0, 500.0],
            on_screen: true,
        });
        probe.alive.borrow_mut().insert(t.pid, t.start_time);
    }
    let ax = FakeAccessibility::default();
    let input = FakeInput::default();
    let handles = FakeHandles {
        jpeg: capture.jpeg.clone(),
        hide: capture.hide.clone(),
        grabs: capture.grabs.clone(),
        tree: ax.tree.clone(),
        cut_short: ax.cut_short.clone(),
        acted: ax.acted.clone(),
        acted_windows: ax.acted_windows.clone(),
        ax_reads: ax.reads.clone(),
        window_queries: capture.window_queries.clone(),
        frozen: ax.frozen.clone(),
        posted: input.posted.clone(),
        held: input.held.clone(),
        released: input.released.clone(),
        fail_after: input.fail_after.clone(),
        acted_in: input.acted_in.clone(),
        alive: probe.alive.clone(),
        crashed: probe.crashed.clone(),
    };
    (
        Backends {
            capture: Box::new(capture),
            ax: Box::new(ax),
            input: Box::new(input),
            probe: Box::new(probe),
        },
        handles,
    )
}
