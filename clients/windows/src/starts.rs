//! The tray's brain, one at a time: which start is the latest, and the brain
//! it left. OS-neutral and tested on any OS.
//!
//! Settings can be saved while the first brain still starts. Every start has
//! a number, and only the latest one counts: an earlier one gives up, its
//! brain is stopped, and nothing it still reports is taken for the new one.
//! A start waits until the one before it has let go, so two brains never
//! want the same port.

use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;

struct Slot<B> {
    number: u64,
    brain: Option<B>,
    /// The latest start's thread.
    worker: Option<JoinHandle<()>>,
}

/// The one brain the tray may have. Dropping a `B` stops that brain. Clones
/// share it.
pub struct Brains<B>(Arc<Mutex<Slot<B>>>);

impl<B> Clone for Brains<B> {
    fn clone(&self) -> Self {
        Brains(self.0.clone())
    }
}

impl<B: Send + 'static> Default for Brains<B> {
    fn default() -> Self {
        Self::new()
    }
}

impl<B: Send + 'static> Brains<B> {
    pub fn new() -> Self {
        Brains(Arc::new(Mutex::new(Slot {
            number: 0,
            brain: None,
            worker: None,
        })))
    }

    fn slot(&self) -> MutexGuard<'_, Slot<B>> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Stop the brain there is, then start one with `make` on a thread of its
    /// own. `make` returns the brain it started (None: it found one that
    /// already runs) and what to tell the window; it is asked to look at its
    /// argument while it waits, and to give up once that says false. `done`
    /// gets the start's number and result, unless a newer start or a stop
    /// came first. Called from one thread only, the window's.
    pub fn restart<T>(
        &self,
        make: impl FnOnce(&dyn Fn() -> bool) -> Result<(Option<B>, T), String> + Send + 'static,
        done: impl FnOnce(u64, Result<T, String>) + Send + 'static,
    ) {
        let (number, old, before) = {
            let mut slot = self.slot();
            slot.number += 1;
            (slot.number, slot.brain.take(), slot.worker.take())
        };
        let brains = self.clone();
        let worker = std::thread::spawn(move || {
            // Here and not in the window: stopping a brain can take a moment.
            drop(old);
            if let Some(before) = before {
                let _ = before.join();
            }
            let wanted = || brains.is_latest(number);
            if !wanted() {
                return;
            }
            let result = match make(&wanted) {
                Ok((brain, told)) => {
                    if !brains.keep(number, brain) {
                        return;
                    }
                    Ok(told)
                }
                Err(e) => Err(e),
            };
            if wanted() {
                done(number, result);
            }
        });
        self.slot().worker = Some(worker);
    }

    /// Keep the brain start `number` made. False, and the brain is stopped,
    /// when that start is no longer the latest.
    fn keep(&self, number: u64, brain: Option<B>) -> bool {
        let mut slot = self.slot();
        if slot.number == number {
            slot.brain = brain;
            return true;
        }
        drop(slot);
        drop(brain);
        false
    }

    /// Whether this is still the latest start. The window asks before it acts
    /// on what a start reported, since a newer one may have come meanwhile.
    pub fn is_latest(&self, number: u64) -> bool {
        self.slot().number == number
    }

    /// Something with the brain the tray started, if it has one.
    pub fn with<R>(&self, f: impl FnOnce(&mut B) -> R) -> Option<R> {
        self.slot().brain.as_mut().map(f)
    }

    /// Stop the brain, and let no pending start leave one.
    pub fn stop(&self) {
        let old = {
            let mut slot = self.slot();
            slot.number += 1;
            slot.brain.take()
        };
        drop(old);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::mpsc::{Receiver, Sender, channel};
    use std::time::Duration;

    /// The one port: counts the brains on it, and remembers two at once.
    #[derive(Default)]
    struct Port {
        on_it: AtomicUsize,
        shared: AtomicBool,
        ever: AtomicUsize,
    }

    struct Fake {
        port: Arc<Port>,
        name: &'static str,
    }

    impl Fake {
        fn on(port: &Arc<Port>, name: &'static str) -> Self {
            if port.on_it.fetch_add(1, Ordering::SeqCst) > 0 {
                port.shared.store(true, Ordering::SeqCst);
            }
            port.ever.fetch_add(1, Ordering::SeqCst);
            Fake {
                port: port.clone(),
                name,
            }
        }
    }

    impl Drop for Fake {
        fn drop(&mut self) {
            // A brain needs a moment to end; the port is taken until then.
            std::thread::sleep(Duration::from_millis(5));
            self.port.on_it.fetch_sub(1, Ordering::SeqCst);
        }
    }

    type Told = (u64, Result<&'static str, String>);

    fn setup() -> (Brains<Fake>, Arc<Port>, Sender<Told>, Receiver<Told>) {
        let (tell, told) = channel();
        (Brains::new(), Arc::default(), tell, told)
    }

    /// Start a brain that listens after `wait` milliseconds, giving up when told.
    fn start(brains: &Brains<Fake>, port: &Arc<Port>, tell: &Sender<Told>, name: &'static str, wait: u64) {
        let (port, tell) = (port.clone(), tell.clone());
        brains.restart(
            move |wanted| {
                let brain = Fake::on(&port, name);
                for _ in 0..wait {
                    if !wanted() {
                        return Err(format!("{name} gave up"));
                    }
                    std::thread::sleep(Duration::from_millis(1));
                }
                Ok((Some(brain), name))
            },
            move |number, result| tell.send((number, result)).unwrap(),
        );
    }

    fn next(told: &Receiver<Told>) -> Told {
        told.recv_timeout(Duration::from_secs(20)).expect("an answer")
    }

    fn name(brains: &Brains<Fake>) -> Option<&'static str> {
        brains.with(|b| b.name)
    }

    #[test]
    fn a_save_during_a_slow_start_leaves_only_the_new_brain() {
        let (brains, port, tell, told) = setup();
        start(&brains, &port, &tell, "first", 10_000);
        std::thread::sleep(Duration::from_millis(30));
        start(&brains, &port, &tell, "second", 1);
        assert_eq!(next(&told), (2, Ok("second")), "the first one reports nothing");
        assert!(brains.is_latest(2) && !brains.is_latest(1));
        assert_eq!(name(&brains), Some("second"));
        assert_eq!(port.on_it.load(Ordering::SeqCst), 1);
        assert!(!port.shared.load(Ordering::SeqCst), "never two brains on the port");
        assert!(told.try_recv().is_err());
    }

    #[test]
    fn a_save_right_after_a_start_replaces_its_brain() {
        let (brains, port, tell, told) = setup();
        start(&brains, &port, &tell, "first", 0);
        let (first, result) = next(&told);
        assert_eq!(result, Ok("first"));
        // The window has not read that answer yet when Settings are saved.
        start(&brains, &port, &tell, "second", 0);
        assert!(!brains.is_latest(first), "the window ignores it");
        assert_eq!(next(&told), (2, Ok("second")));
        assert_eq!(name(&brains), Some("second"));
        assert_eq!(port.ever.load(Ordering::SeqCst), 2);
        assert!(!port.shared.load(Ordering::SeqCst));
    }

    #[test]
    fn starts_that_cross_at_any_moment_keep_the_last_brain_only() {
        for delay in 0..40u64 {
            let (brains, port, tell, told) = setup();
            start(&brains, &port, &tell, "first", 3);
            std::thread::sleep(Duration::from_micros(delay * 200));
            start(&brains, &port, &tell, "second", 3);
            start(&brains, &port, &tell, "third", 3);
            let last = loop {
                let (number, result) = next(&told);
                if brains.is_latest(number) {
                    break result;
                }
            };
            assert_eq!(last, Ok("third"), "delay {delay}");
            assert_eq!(name(&brains), Some("third"), "delay {delay}");
            assert_eq!(port.on_it.load(Ordering::SeqCst), 1, "delay {delay}");
            assert!(!port.shared.load(Ordering::SeqCst), "delay {delay}");
        }
    }

    #[test]
    fn an_old_failure_does_not_reach_the_window() {
        let (brains, port, tell, told) = setup();
        let (go, wait) = channel::<()>();
        let (begin, begun) = channel::<()>();
        let old = tell.clone();
        brains.restart(
            move |_| {
                begin.send(()).unwrap();
                wait.recv().unwrap();
                Err::<(Option<Fake>, &'static str), _>("the port is taken".into())
            },
            move |number, result| old.send((number, result)).unwrap(),
        );
        // One that has not begun gives up at once and would never fail.
        begun.recv_timeout(Duration::from_secs(20)).expect("a first start");
        start(&brains, &port, &tell, "second", 0);
        go.send(()).unwrap();
        assert_eq!(next(&told), (2, Ok("second")));
        assert!(told.try_recv().is_err(), "nothing from the first");
    }

    #[test]
    fn a_failure_of_the_latest_start_is_reported() {
        let (brains, _, tell, told) = setup();
        brains.restart(
            |_| Err::<(Option<Fake>, &'static str), _>("no Python".into()),
            move |number, result| tell.send((number, result)).unwrap(),
        );
        assert_eq!(next(&told), (1, Err("no Python".into())));
        assert_eq!(name(&brains), None);
    }

    #[test]
    fn stop_ends_the_brain_and_a_pending_start() {
        let (brains, port, tell, told) = setup();
        start(&brains, &port, &tell, "first", 0);
        assert_eq!(next(&told), (1, Ok("first")));
        brains.stop();
        assert_eq!((name(&brains), port.on_it.load(Ordering::SeqCst)), (None, 0));
        start(&brains, &port, &tell, "second", 10_000);
        std::thread::sleep(Duration::from_millis(30));
        brains.stop();
        let worker = brains.slot().worker.take().unwrap();
        worker.join().unwrap();
        assert_eq!((name(&brains), port.on_it.load(Ordering::SeqCst)), (None, 0));
        assert!(told.try_recv().is_err());
    }
}
