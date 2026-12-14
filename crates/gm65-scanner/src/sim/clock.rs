//! Virtual time: the `embassy-time` driver of the `sim` feature, and the
//! executor that runs a future on it.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::future::Future;
use std::pin::pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::task::{Context, Poll, Wake, Waker};

use embassy_time::Duration;

/// Virtual time on one thread, with the timers `embassy-time` armed.
#[derive(Debug, Default)]
struct ClockState {
    /// Now, in `embassy-time` ticks, since this thread first asked the time.
    now: u64,
    /// Wake-ups `embassy-time` asked for, in the order it asked.
    wakeups: Vec<(u64, Waker)>,
}

/// Events to run, by the tick they are due.
type Events = BTreeMap<u64, Vec<Box<dyn FnMut()>>>;

thread_local! {
    static CLOCK: RefCell<ClockState> = RefCell::new(ClockState::default());
    static EVENTS: RefCell<Events> = RefCell::new(BTreeMap::new());
}

// The `embassy-time` driver, as `embassy-time-driver` declares it: the time
// in ticks, and a wake-up to fire at a tick. `Duration::from_ticks` and
// `as_ticks` keep the tick rate out of the rest of this module.
#[no_mangle]
extern "Rust" fn _embassy_time_now() -> u64 {
    VirtualClock::now_ticks()
}

#[no_mangle]
extern "Rust" fn _embassy_time_schedule_wake(at: u64, waker: &Waker) {
    let now = VirtualClock::now_ticks();

    if at <= now {
        waker.wake_by_ref();
        return;
    }
    CLOCK.with(|clock| clock.borrow_mut().wakeups.push((at, waker.clone())));
}

/// The virtual clock and event queue of the thread that runs [`run`].
///
/// Time moves only when [`run`] or [`VirtualClock::advance`] moves it, so a
/// two second command timeout costs no real time at all.
///
/// The clock is per thread: libtest runs tests on their own threads, and
/// they do not see each other's time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VirtualClock;

impl VirtualClock {
    /// How much virtual time has passed on this thread. Tests measure with
    /// a difference: `VirtualClock::now() - before`.
    pub fn now() -> Duration {
        Duration::from_ticks(Self::now_ticks())
    }

    /// Move the clock forward by `by` right now: timers fire, and events
    /// from [`after`](Self::after) that came due run.
    pub fn advance(by: Duration) {
        let target = Self::now_ticks() + by.as_ticks();
        Self::advance_to(target);
        while fire_due_events() > 0 {}
    }

    /// Run `event` once the clock has moved `delay` further.
    pub fn after(delay: Duration, event: impl FnMut() + 'static) {
        let at = Self::now_ticks() + delay.as_ticks();
        EVENTS.with(|events| {
            events
                .borrow_mut()
                .entry(at)
                .or_default()
                .push(Box::new(event))
        });
    }

    pub(crate) fn now_ticks() -> u64 {
        CLOCK.with(|clock| clock.borrow().now)
    }

    pub(crate) fn advance_to(at: u64) {
        let due: Vec<Waker> = CLOCK.with(|clock| {
            let mut clock = clock.borrow_mut();
            clock.now = clock.now.max(at);
            let now = clock.now;
            let (due, rest) = clock
                .wakeups
                .drain(..)
                .partition(|(fires, _)| *fires <= now);
            clock.wakeups = rest;
            due.into_iter().map(|(_, waker)| waker).collect()
        });
        for waker in due {
            waker.wake();
        }
    }
}

/// Run the events whose time has come; returns how many ran.
fn fire_due_events() -> usize {
    let now = VirtualClock::now_ticks();
    let mut due: Vec<Box<dyn FnMut()>> = EVENTS.with(|events| {
        let mut events = events.borrow_mut();
        let due: Vec<u64> = events.range(..=now).map(|(at, _)| *at).collect();
        due.into_iter()
            .filter_map(|at| events.remove(&at))
            .flatten()
            .collect()
    });
    for event in &mut due {
        event();
    }
    due.len()
}

/// The first tick after now at which something can wake a future.
fn next_deadline() -> Option<u64> {
    let now = VirtualClock::now_ticks();
    let timer = CLOCK.with(|clock| {
        clock
            .borrow()
            .wakeups
            .iter()
            .map(|(at, _)| *at)
            .filter(|at| *at > now)
            .min()
    });
    let event = EVENTS.with(|events| events.borrow().range(now..).next().map(|(at, _)| *at));
    timer.into_iter().chain(event).min()
}

/// Run `fut` to completion on this thread's virtual clock.
///
/// [`run`] polls `fut`, and each time it is left pending it moves the clock
/// straight to the next thing that can wake it: an `embassy-time` timer, or
/// an event from [`VirtualClock::after`]. When nothing can wake it, it
/// panics with the reason instead of hanging: a wait that may never end
/// needs a timeout around it (`embassy_time::with_timeout`).
///
/// Do not call [`run`] from inside a future that [`run`] is running.
pub fn run<F: Future>(fut: F) -> F::Output {
    struct Task {
        woke: AtomicBool,
    }
    impl Wake for Task {
        fn wake(self: Arc<Self>) {
            self.woke.store(true, Ordering::Relaxed);
        }
    }

    let task = Arc::new(Task {
        woke: AtomicBool::new(false),
    });
    let waker = Waker::from(Arc::clone(&task));
    let mut cx = Context::from_waker(&waker);
    let mut fut = pin!(fut);
    // Polls in a row that a wake-up asked for while no time passed.
    let mut woken_polls = 0u32;

    loop {
        fire_due_events();
        if let Poll::Ready(output) = fut.as_mut().poll(&mut cx) {
            return output;
        }
        if task.woke.swap(false, Ordering::Relaxed) {
            woken_polls += 1;
            assert!(
                woken_polls < 100_000,
                "sim::run: the future keeps waking itself and nothing else can progress"
            );
            continue;
        }
        woken_polls = 0;
        match next_deadline() {
            Some(at) => VirtualClock::advance_to(at),
            None => panic!(
                "sim::run: the future is pending and nothing will wake it: \
                 no timer is armed and no event is scheduled"
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::future::pending;
    use std::rc::Rc;
    use std::time::Instant;

    use embassy_time::{with_timeout, Duration, Timer};

    use super::*;

    #[test]
    fn a_timeout_costs_no_real_time() {
        let before = VirtualClock::now();
        let started = Instant::now();
        assert!(run(with_timeout(Duration::from_secs(5), pending::<()>())).is_err());
        assert_eq!(VirtualClock::now() - before, Duration::from_secs(5));
        assert!(started.elapsed().as_secs() < 5);
    }

    #[test]
    fn a_timer_fires_when_its_time_comes() {
        let before = VirtualClock::now();
        run(Timer::after(Duration::from_millis(250)));
        assert_eq!(VirtualClock::now() - before, Duration::from_millis(250));
    }

    #[test]
    fn timers_in_turn_add_up() {
        let before = VirtualClock::now();
        let got = run(async {
            Timer::after(Duration::from_millis(10)).await;
            with_timeout(Duration::from_secs(2), async {
                Timer::after(Duration::from_millis(30)).await;
                42
            })
            .await
        });
        assert_eq!(got, Ok(42));
        assert_eq!(VirtualClock::now() - before, Duration::from_millis(40));
    }

    #[test]
    fn only_the_timer_still_waiting_decides_the_clock() {
        // The 60 ms timer is abandoned unfinished; only the 30 ms one is left.
        let before = VirtualClock::now();
        let got = run(async {
            let abandoned = with_timeout(
                Duration::from_millis(10),
                Timer::after(Duration::from_millis(60)),
            );
            let value = with_timeout(Duration::from_secs(2), async {
                Timer::after(Duration::from_millis(30)).await;
                7
            })
            .await;
            drop(abandoned);
            value
        });
        assert_eq!(got, Ok(7));
        assert_eq!(VirtualClock::now() - before, Duration::from_millis(30));
    }

    #[test]
    fn an_event_runs_at_its_time() {
        let before = VirtualClock::now();
        let flag = Rc::new(Cell::new(false));
        VirtualClock::after(Duration::from_millis(60), {
            let flag = Rc::clone(&flag);
            move || flag.set(true)
        });
        assert!(!flag.get());
        assert!(run(with_timeout(Duration::from_millis(100), pending::<()>())).is_err());
        assert!(flag.get());
        assert_eq!(VirtualClock::now() - before, Duration::from_millis(100));
    }

    #[test]
    fn advance_fires_events() {
        let before = VirtualClock::now();
        let flag = Rc::new(Cell::new(false));
        VirtualClock::after(Duration::from_millis(60), {
            let flag = Rc::clone(&flag);
            move || flag.set(true)
        });
        VirtualClock::advance(Duration::from_millis(59));
        assert!(!flag.get());
        VirtualClock::advance(Duration::from_millis(2));
        assert!(flag.get());
        assert_eq!(VirtualClock::now() - before, Duration::from_millis(61));
    }

    #[test]
    #[should_panic(expected = "nothing will wake it")]
    fn a_future_nobody_will_wake_panics_instead_of_hanging() {
        run(pending::<()>());
    }
}
