//! One request at a time for the tray app, from the press of Run, Talk or
//! Live until its client has ended. OS-neutral and tested on any OS.
//!
//! A request starts as a connection check, then a question to the user, and
//! only after a yes the client that shares the screen. Stop must reach all of
//! it. So a client is started and stored under one lock: a Stop either comes
//! first, and then nothing starts, or it finds the client and ends it. Every
//! request has its own number, so a finished one never touches the next.

use std::io;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

/// A started client process (a stand-in in the tests).
pub trait Client {
    /// End it now. Ending one that is already gone does nothing.
    fn kill(&mut self);
    /// None while it runs; then its exit code, if it has one.
    fn ended(&mut self) -> Option<Option<i32>>;
}

/// What became of a request to start a client.
#[derive(Debug)]
pub enum Start {
    /// It runs, and Stop reaches it.
    Started,
    /// The user stopped the request first: nothing was started.
    Stopped,
    /// It could not be started.
    Failed(io::Error),
}

enum State<C> {
    Idle,
    /// The connection check (with its client while that runs), then the
    /// question. After `stopped` no client starts any more.
    Starting {
        check: Option<C>,
        stopped: bool,
    },
    /// The user said yes and the client runs.
    Running(C),
}

struct Slot<C> {
    number: u64,
    state: State<C>,
}

/// The one request the tray may have. Clones share it.
pub struct Runs<C>(Arc<Mutex<Slot<C>>>);

impl<C> Clone for Runs<C> {
    fn clone(&self) -> Self {
        Runs(self.0.clone())
    }
}

impl<C: Client> Default for Runs<C> {
    fn default() -> Self {
        Self::new()
    }
}

impl<C: Client> Runs<C> {
    /// How often a wait looks whether the client has ended.
    const POLL: Duration = Duration::from_millis(50);

    pub fn new() -> Self {
        Runs(Arc::new(Mutex::new(Slot {
            number: 0,
            state: State::Idle,
        })))
    }

    fn slot(&self) -> MutexGuard<'_, Slot<C>> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Take the slot for a new request and return its number. None while an
    /// earlier one is being checked, asked about or running.
    pub fn begin(&self) -> Option<u64> {
        let mut slot = self.slot();
        if !matches!(slot.state, State::Idle) {
            return None;
        }
        slot.number += 1;
        slot.state = State::Starting {
            check: None,
            stopped: false,
        };
        Some(slot.number)
    }

    /// Start the connection check's client. Unless it started, the request is over.
    pub fn check(&self, number: u64, spawn: impl FnOnce() -> io::Result<C>) -> Start {
        self.start(number, spawn, |c| State::Starting {
            check: Some(c),
            stopped: false,
        })
    }

    /// After the user's yes: start the client. Unless it started, the request is over.
    pub fn run(&self, number: u64, spawn: impl FnOnce() -> io::Result<C>) -> Start {
        self.start(number, spawn, State::Running)
    }

    fn start(&self, number: u64, spawn: impl FnOnce() -> io::Result<C>, next: impl FnOnce(C) -> State<C>) -> Start {
        let mut slot = self.slot();
        if slot.number != number {
            return Start::Stopped;
        }
        // Only a request that is waiting, with no client of its own, starts one.
        match slot.state {
            State::Starting {
                check: None,
                stopped: false,
            } => {}
            State::Starting { check: None, .. } => {
                slot.state = State::Idle;
                return Start::Stopped;
            }
            _ => return Start::Stopped,
        }
        // The lock is held until the client is stored, so no Stop is lost.
        match spawn() {
            Ok(client) => {
                slot.state = next(client);
                Start::Started
            }
            Err(e) => {
                slot.state = State::Idle;
                Start::Failed(e)
            }
        }
    }

    /// Wait until this request's client has ended, and return its exit code.
    /// Stop reaches the client until then. After a run the next request may
    /// begin; after a check the question comes next.
    pub fn wait(&self, number: u64) -> Option<i32> {
        loop {
            let mut slot = self.slot();
            if slot.number != number {
                return None;
            }
            match &mut slot.state {
                State::Running(client) => {
                    if let Some(code) = client.ended() {
                        slot.state = State::Idle;
                        return code;
                    }
                }
                State::Starting { check, .. } => {
                    let code = check.as_mut()?.ended();
                    if let Some(code) = code {
                        *check = None;
                        return code;
                    }
                }
                State::Idle => return None,
            }
            drop(slot);
            std::thread::sleep(Self::POLL);
        }
    }

    /// The request ends without a run: a No, or a failed check.
    pub fn give_up(&self, number: u64) {
        let mut slot = self.slot();
        if slot.number == number && matches!(slot.state, State::Starting { check: None, .. }) {
            slot.state = State::Idle;
        }
    }

    /// Whether the user stopped this request before its client started.
    pub fn stopped(&self, number: u64) -> bool {
        let slot = self.slot();
        slot.number != number || !matches!(slot.state, State::Starting { stopped: false, .. } | State::Running(_))
    }

    /// Stop, Quit, a Settings save or the end of the session: end the client
    /// that runs, and let none start for this request any more. False when
    /// there was nothing to stop.
    pub fn stop(&self) -> bool {
        match &mut self.slot().state {
            State::Idle => return false,
            State::Starting { check, stopped } => {
                *stopped = true;
                if let Some(client) = check {
                    client.kill();
                }
            }
            State::Running(client) => client.kill(),
        }
        true
    }

    /// Whether a request is being checked, asked about or running.
    pub fn busy(&self) -> bool {
        !matches!(self.slot().state, State::Idle)
    }

    /// Something for the client that runs after a yes, such as a line on its
    /// input. None when none runs.
    pub fn tell<R>(&self, f: impl FnOnce(&mut C) -> R) -> Option<R> {
        match &mut self.slot().state {
            State::Running(client) => Some(f(client)),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    /// Counts the clients started, and holds what each one does.
    #[derive(Default)]
    struct Lab {
        started: AtomicUsize,
        alive: AtomicUsize,
        finish: AtomicBool,
    }

    struct Fake {
        lab: Arc<Lab>,
        gone: Option<Option<i32>>,
    }

    impl Fake {
        fn end(&mut self, code: Option<i32>) {
            if self.gone.is_none() {
                self.gone = Some(code);
                self.lab.alive.fetch_sub(1, Ordering::SeqCst);
            }
        }
    }

    impl Client for Fake {
        fn kill(&mut self) {
            self.end(None);
        }
        fn ended(&mut self) -> Option<Option<i32>> {
            if self.lab.finish.load(Ordering::SeqCst) {
                self.end(Some(0));
            }
            self.gone
        }
    }

    impl Lab {
        fn spawn(self: &Arc<Self>) -> io::Result<Fake> {
            self.started.fetch_add(1, Ordering::SeqCst);
            self.alive.fetch_add(1, Ordering::SeqCst);
            Ok(Fake {
                lab: self.clone(),
                gone: None,
            })
        }
        fn counts(&self) -> (usize, usize) {
            (self.started.load(Ordering::SeqCst), self.alive.load(Ordering::SeqCst))
        }
    }

    fn setup() -> (Runs<Fake>, Arc<Lab>, Arc<Lab>) {
        (Runs::new(), Arc::default(), Arc::default())
    }

    /// A request whose connection check has passed: the question is open.
    fn asked(runs: &Runs<Fake>, checks: &Arc<Lab>) -> u64 {
        let n = runs.begin().expect("a free slot");
        assert!(matches!(runs.check(n, || checks.spawn()), Start::Started));
        checks.finish.store(true, Ordering::SeqCst);
        assert_eq!(runs.wait(n), Some(0));
        checks.finish.store(false, Ordering::SeqCst);
        n
    }

    #[test]
    fn a_request_goes_from_the_check_to_the_question_to_one_client() {
        let (runs, checks, clients) = setup();
        let n = asked(&runs, &checks);
        assert!(!runs.stopped(n));
        assert_eq!(runs.tell(|_| ()), None, "the question is open: no client to tell");
        assert!(matches!(runs.run(n, || clients.spawn()), Start::Started));
        assert_eq!(runs.tell(|_| 7), Some(7));
        clients.finish.store(true, Ordering::SeqCst);
        assert_eq!(runs.wait(n), Some(0));
        assert!(!runs.busy());
        assert!(!runs.stop(), "nothing left to stop");
        assert_eq!((checks.counts(), clients.counts()), ((1, 0), (1, 0)));
    }

    #[test]
    fn two_presses_give_one_question_and_one_client() {
        let (runs, checks, clients) = setup();
        let n = runs.begin().unwrap();
        assert_eq!(runs.begin(), None, "before the check's client starts");
        assert!(matches!(runs.check(n, || checks.spawn()), Start::Started));
        assert_eq!(runs.begin(), None, "during the check");
        checks.finish.store(true, Ordering::SeqCst);
        runs.wait(n);
        assert_eq!(runs.begin(), None, "during the question");
        assert!(matches!(runs.run(n, || clients.spawn()), Start::Started));
        assert_eq!(runs.begin(), None, "during the run");
        // One yes starts one client, however often it is given.
        assert!(matches!(runs.run(n, || clients.spawn()), Start::Stopped));
        assert_eq!((checks.counts(), clients.counts()), ((1, 0), (1, 1)));
        assert!(runs.stop());
        assert_eq!(clients.counts(), (1, 0), "Stop reaches the one client");
    }

    #[test]
    fn stop_during_the_check_ends_it_and_no_client_starts() {
        let (runs, checks, clients) = setup();
        let n = runs.begin().unwrap();
        runs.check(n, || checks.spawn());
        assert!(runs.stop());
        assert_eq!(checks.counts(), (1, 0), "the check's own client ends too");
        assert_eq!(runs.wait(n), None);
        assert!(runs.stopped(n));
        assert!(matches!(runs.run(n, || clients.spawn()), Start::Stopped));
        assert_eq!(clients.counts(), (0, 0));
        assert!(runs.begin().is_some(), "the next request may begin");
    }

    #[test]
    fn stop_before_the_check_starts_leaves_no_client() {
        let (runs, checks, _) = setup();
        let n = runs.begin().unwrap();
        assert!(runs.stop());
        assert!(matches!(runs.check(n, || checks.spawn()), Start::Stopped));
        assert_eq!(checks.counts(), (0, 0));
        assert!(!runs.busy());
    }

    #[test]
    fn stop_during_the_question_or_right_after_yes_leaves_no_client() {
        let (runs, checks, clients) = setup();
        let n = asked(&runs, &checks);
        assert!(runs.stop());
        assert_eq!(runs.begin(), None, "the question is still on screen");
        assert!(runs.stopped(n));
        // The yes was already on its way.
        assert!(matches!(runs.run(n, || clients.spawn()), Start::Stopped));
        assert_eq!(clients.counts(), (0, 0));
        assert!(runs.begin().is_some());
    }

    #[test]
    fn a_stop_while_the_client_is_being_started_waits_for_it_and_ends_it() {
        let (runs, checks, clients) = setup();
        let n = asked(&runs, &checks);
        let (entered, inside) = std::sync::mpsc::channel();
        let stopper = std::thread::spawn({
            let runs = runs.clone();
            move || {
                inside.recv().unwrap();
                runs.stop()
            }
        });
        let started = runs.run(n, || {
            entered.send(()).unwrap();
            // The Stop comes now, while the process is being created.
            std::thread::sleep(Duration::from_millis(200));
            clients.spawn()
        });
        assert!(matches!(started, Start::Started));
        assert!(stopper.join().unwrap());
        assert_eq!(clients.counts(), (1, 0), "started, then ended by the Stop");
        assert_eq!(runs.wait(n), None);
        assert!(!runs.busy());
    }

    #[test]
    fn stops_at_any_moment_never_leave_a_client_running() {
        for delay in 0..60u64 {
            let (runs, checks, clients) = setup();
            checks.finish.store(true, Ordering::SeqCst);
            let n = runs.begin().unwrap();
            let worker = std::thread::spawn({
                let (runs, checks, clients) = (runs.clone(), checks.clone(), clients.clone());
                move || {
                    if matches!(runs.check(n, || checks.spawn()), Start::Started) {
                        runs.wait(n);
                        if matches!(runs.run(n, || clients.spawn()), Start::Started) {
                            runs.wait(n);
                        }
                    }
                }
            });
            std::thread::sleep(Duration::from_micros(delay * 20));
            assert!(runs.stop());
            worker.join().unwrap();
            assert_eq!((checks.counts().1, clients.counts().1), (0, 0), "delay {delay}");
            assert!(!runs.busy(), "delay {delay}");
        }
    }

    #[test]
    fn a_no_a_failed_check_and_a_failed_start_each_allow_the_next_request() {
        let (runs, checks, clients) = setup();
        let broken = || Err(io::Error::other("no such file"));
        runs.give_up(asked(&runs, &checks)); // No
        let n = runs.begin().expect("after a no");
        assert!(matches!(runs.check(n, broken), Start::Failed(_)));
        let n = asked(&runs, &checks); // after a check that could not start
        assert!(matches!(runs.run(n, broken), Start::Failed(_)));
        let n = runs.begin().expect("after a client that could not start");
        runs.check(n, || checks.spawn());
        runs.stop();
        runs.wait(n);
        runs.give_up(n); // a check that ended badly
        let n = asked(&runs, &checks);
        assert!(matches!(runs.run(n, || clients.spawn()), Start::Started));
        assert_eq!(clients.counts(), (1, 1));
    }

    #[test]
    fn a_finished_request_never_touches_the_next_one() {
        let (runs, checks, clients) = setup();
        let old = asked(&runs, &checks);
        runs.give_up(old);
        let new = asked(&runs, &checks);
        assert_ne!(old, new);
        // What the old one still does after its end.
        assert!(matches!(runs.run(old, || clients.spawn()), Start::Stopped));
        runs.give_up(old);
        assert!(runs.stopped(old) && !runs.stopped(new));
        assert_eq!(clients.counts(), (0, 0));
        assert!(matches!(runs.run(new, || clients.spawn()), Start::Started));
        assert_eq!(runs.wait(old), None);
        assert_eq!(clients.counts(), (1, 1), "the new client still runs");
        assert!(runs.stop());
        assert_eq!(clients.counts(), (1, 0), "and Stop still reaches it");
    }
}
