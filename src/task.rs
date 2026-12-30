//! Async on the UI thread: a few futures polled from the message pump. The web
//! engine answers through callbacks, and work that takes many of them in a row
//! (an agent's click, say) reads far better as straight code.
//!
//! Dropping a future is how work is cancelled, so clean-up belongs in `Drop`.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::future::{poll_fn, Future};
use std::pin::Pin;
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, Wake, Waker};
use std::time::{Duration, Instant};

type Job = Pin<Box<dyn Future<Output = ()>>>;
type Signal = Arc<dyn Fn() + Send + Sync>;

struct JobWaker {
    id: u64,
    woken: Arc<Mutex<Vec<u64>>>,
    signal: Signal,
}

impl Wake for JobWaker {
    fn wake(self: Arc<Self>) {
        self.woken.lock().unwrap().push(self.id);
        (self.signal)();
    }
}

pub struct Tasks {
    jobs: RefCell<HashMap<u64, Job>>,
    /// Out of `jobs` right now, because they are being polled.
    polling: RefCell<HashSet<u64>>,
    next: Cell<u64>,
    woken: Arc<Mutex<Vec<u64>>>,
    timers: RefCell<Vec<(Instant, Waker)>>,
    signal: Signal,
}

impl Tasks {
    /// `signal` must get [`Tasks::run`] called soon, from the message pump.
    pub fn new(signal: impl Fn() + Send + Sync + 'static) -> Self {
        Self {
            jobs: RefCell::default(),
            polling: RefCell::default(),
            next: Cell::new(1),
            woken: Arc::default(),
            timers: RefCell::default(),
            signal: Arc::new(signal),
        }
    }

    pub fn spawn(&self, job: impl Future<Output = ()> + 'static) -> u64 {
        let id = self.next.replace(self.next.get() + 1);
        self.jobs.borrow_mut().insert(id, Box::pin(job));
        self.woken.lock().unwrap().push(id);
        (self.signal)();
        id
    }

    pub fn cancel(&self, id: u64) {
        self.polling.borrow_mut().remove(&id);
        let job = self.jobs.borrow_mut().remove(&id);
        drop(job);
    }

    pub fn run(&self) {
        let woken = std::mem::take(&mut *self.woken.lock().unwrap());
        for id in woken {
            let job = self.jobs.borrow_mut().remove(&id);
            let Some(mut job) = job else {
                // Woken from inside its own poll: COM calls can re-enter the pump.
                if self.polling.borrow().contains(&id) {
                    self.woken.lock().unwrap().push(id);
                }
                continue;
            };
            self.polling.borrow_mut().insert(id);
            let waker = Waker::from(Arc::new(JobWaker {
                id,
                woken: self.woken.clone(),
                signal: self.signal.clone(),
            }));
            let done = job
                .as_mut()
                .poll(&mut Context::from_waker(&waker))
                .is_ready();
            // Not there any more: it was cancelled meanwhile.
            let wanted = self.polling.borrow_mut().remove(&id);
            if !done && wanted {
                self.jobs.borrow_mut().insert(id, job);
                if self.woken.lock().unwrap().contains(&id) {
                    (self.signal)();
                }
            }
        }
    }

    /// How long until something is due, if anything is.
    pub fn next_due(&self) -> Option<Duration> {
        let first = self.timers.borrow().iter().map(|(at, _)| *at).min();
        first.map(|at| at.saturating_duration_since(Instant::now()))
    }

    /// Wake what is due.
    pub fn tick(&self) {
        let now = Instant::now();
        let mut timers = self.timers.borrow_mut();
        let (due, rest): (Vec<_>, Vec<_>) = timers.drain(..).partition(|(at, _)| *at <= now);
        *timers = rest;
        drop(timers);
        due.into_iter().for_each(|(_, waker)| waker.wake());
    }

    /// Resolves at the first [`Tasks::tick`] after `at`.
    pub fn until(&self, at: Instant) -> impl Future<Output = ()> + '_ {
        // Once is enough: a waker names its job, and the job stays the same.
        let mut set = false;
        poll_fn(move |cx| {
            if Instant::now() >= at {
                return Poll::Ready(());
            }
            if !std::mem::replace(&mut set, true) {
                self.timers.borrow_mut().push((at, cx.waker().clone()));
            }
            Poll::Pending
        })
    }

    /// `None` when `work` takes longer than `limit`; it is then dropped.
    pub async fn within<T>(&self, limit: Duration, work: impl Future<Output = T>) -> Option<T> {
        let mut work = std::pin::pin!(work);
        let mut late = std::pin::pin!(self.until(Instant::now() + limit));
        poll_fn(|cx| {
            if let Poll::Ready(value) = work.as_mut().poll(cx) {
                return Poll::Ready(Some(value));
            }
            late.as_mut().poll(cx).map(|()| None)
        })
        .await
    }
}

struct Slot<T> {
    value: Option<T>,
    waker: Option<Waker>,
    closed: bool,
}

pub struct Sender<T>(Rc<RefCell<Slot<T>>>);
pub struct Receiver<T>(Rc<RefCell<Slot<T>>>);

/// One value from a callback to the future waiting for it.
pub fn oneshot<T>() -> (Sender<T>, Receiver<T>) {
    let slot = Rc::new(RefCell::new(Slot {
        value: None,
        waker: None,
        closed: false,
    }));
    (Sender(slot.clone()), Receiver(slot))
}

impl<T> Sender<T> {
    pub fn send(self, value: T) {
        self.0.borrow_mut().value = Some(value);
    }
}

impl<T> Drop for Sender<T> {
    fn drop(&mut self) {
        let waker = {
            let mut slot = self.0.borrow_mut();
            slot.closed = true;
            slot.waker.take()
        };
        if let Some(waker) = waker {
            waker.wake();
        }
    }
}

/// `None` when the sender went away without an answer.
impl<T> Future for Receiver<T> {
    type Output = Option<T>;
    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<T>> {
        let mut slot = self.0.borrow_mut();
        if slot.closed || slot.value.is_some() {
            return Poll::Ready(slot.value.take());
        }
        slot.waker = Some(cx.waker().clone());
        Poll::Pending
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn waits_answers_and_cancels() {
        let tasks = Rc::new(Tasks::new(|| {}));
        let log = Rc::new(RefCell::new(vec![]));
        let (tx, rx) = oneshot();
        let (l, t) = (log.clone(), tasks.clone());
        tasks.spawn(async move {
            let answer = rx.await.unwrap_or(0);
            l.borrow_mut().push(answer);
            let slow = t.within(Duration::from_millis(5), std::future::pending::<()>());
            assert!(slow.await.is_none());
            l.borrow_mut().push(2);
        });
        tasks.run();
        assert!(log.borrow().is_empty());
        tx.send(1);
        tasks.run();
        assert_eq!(*log.borrow(), [1]);
        std::thread::sleep(Duration::from_millis(10));
        assert_eq!(tasks.next_due(), Some(Duration::ZERO));
        tasks.tick();
        assert_eq!(tasks.next_due(), None);
        tasks.run();
        assert_eq!(*log.borrow(), [1, 2]);

        struct Tidy(Rc<Cell<bool>>);
        impl Drop for Tidy {
            fn drop(&mut self) {
                self.0.set(true);
            }
        }
        let tidied = Rc::new(Cell::new(false));
        let tidy = Tidy(tidied.clone());
        let id = tasks.spawn(async move {
            let _tidy = tidy;
            std::future::pending::<()>().await;
        });
        tasks.run();
        assert!(!tidied.get());
        tasks.cancel(id);
        assert!(tidied.get());

        let (tx, rx) = oneshot::<u8>();
        drop(tx);
        let l = log.clone();
        tasks.spawn(async move {
            let got = rx.await.unwrap_or(9);
            l.borrow_mut().push(got);
        });
        tasks.run();
        assert_eq!(log.borrow().last(), Some(&9));
    }
}
