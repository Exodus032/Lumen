//! A channel that knows how many bytes wait in it: a network thread that
//! fills it can stop reading its socket until the tab thread catches up, so
//! that a server gets TCP back-pressure instead of our memory.

use std::collections::VecDeque;
use std::sync::mpsc::{RecvTimeoutError, TryRecvError};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

struct State<T> {
    queue: VecDeque<(usize, T)>,
    bytes: usize,
    senders: usize,
    receiver: bool,
}

struct Inner<T> {
    state: Mutex<State<T>>,
    /// Signalled when something was queued or the last sender left.
    ready: Condvar,
    /// Signalled when something was taken or the receiver left.
    room: Condvar,
    limit: usize,
}

impl<T> Inner<T> {
    fn state(&self) -> MutexGuard<'_, State<T>> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// A channel with room for `limit` bytes ([`Sender::wait_for_room`]).
pub fn channel<T>(limit: usize) -> (Sender<T>, Receiver<T>) {
    let inner = Arc::new(Inner {
        state: Mutex::new(State {
            queue: VecDeque::new(),
            bytes: 0,
            senders: 1,
            receiver: true,
        }),
        ready: Condvar::new(),
        room: Condvar::new(),
        limit,
    });
    (Sender(Arc::clone(&inner)), Receiver(inner))
}

pub struct Sender<T>(Arc<Inner<T>>);

impl<T> Sender<T> {
    /// Queue `value`, which holds about `bytes` bytes, whether there is room
    /// or not; gives it back when the receiver is gone.
    pub fn send(&self, value: T, bytes: usize) -> Result<(), T> {
        let mut st = self.0.state();
        if !st.receiver {
            return Err(value);
        }
        st.bytes += bytes;
        st.queue.push_back((bytes, value));
        drop(st);
        self.0.ready.notify_one();
        Ok(())
    }

    /// Whether less than the limit is waiting; waits up to `timeout` for it.
    /// Without a receiver there is always room.
    pub fn wait_for_room(&self, timeout: Duration) -> bool {
        let st = self.0.state();
        let full = |st: &mut State<T>| st.receiver && st.bytes >= self.0.limit;
        let (_guard, result) = self
            .0
            .room
            .wait_timeout_while(st, timeout, full)
            .unwrap_or_else(PoisonError::into_inner);
        !result.timed_out()
    }
}

impl<T> Clone for Sender<T> {
    fn clone(&self) -> Sender<T> {
        self.0.state().senders += 1;
        Sender(Arc::clone(&self.0))
    }
}

impl<T> Drop for Sender<T> {
    fn drop(&mut self) {
        self.0.state().senders -= 1;
        self.0.ready.notify_all();
    }
}

pub struct Receiver<T>(Arc<Inner<T>>);

impl<T> Receiver<T> {
    fn take(&self, st: &mut State<T>) -> Option<T> {
        let (bytes, value) = st.queue.pop_front()?;
        st.bytes -= bytes;
        self.0.room.notify_all();
        Some(value)
    }

    pub fn try_recv(&self) -> Result<T, TryRecvError> {
        let mut st = self.0.state();
        match self.take(&mut st) {
            Some(value) => Ok(value),
            None if st.senders == 0 => Err(TryRecvError::Disconnected),
            None => Err(TryRecvError::Empty),
        }
    }

    pub fn recv_timeout(&self, timeout: Duration) -> Result<T, RecvTimeoutError> {
        let deadline = Instant::now() + timeout;
        let mut st = self.0.state();
        loop {
            if let Some(value) = self.take(&mut st) {
                return Ok(value);
            }
            if st.senders == 0 {
                return Err(RecvTimeoutError::Disconnected);
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(RecvTimeoutError::Timeout);
            }
            st = self
                .0
                .ready
                .wait_timeout(st, left)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
    }
}

impl<T> Drop for Receiver<T> {
    fn drop(&mut self) {
        let queue = {
            let mut st = self.0.state();
            st.receiver = false;
            st.bytes = 0;
            std::mem::take(&mut st.queue)
        };
        self.0.room.notify_all();
        drop(queue);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn room_follows_what_is_waiting() {
        let (tx, rx) = channel(10);
        assert!(tx.wait_for_room(Duration::ZERO));
        tx.send('a', 9).unwrap();
        assert!(tx.wait_for_room(Duration::ZERO));
        tx.send('b', 9).unwrap();
        assert!(!tx.wait_for_room(Duration::ZERO));
        assert_eq!(rx.try_recv(), Ok('a'));
        assert!(tx.wait_for_room(Duration::ZERO));
        assert_eq!(rx.recv_timeout(Duration::ZERO), Ok('b'));
        assert_eq!(rx.try_recv(), Err(TryRecvError::Empty));
        drop(tx);
        assert_eq!(rx.try_recv(), Err(TryRecvError::Disconnected));
    }

    /// A sender waiting for room hears of both the room and the end.
    #[test]
    fn waiting_ends_with_the_receiver() {
        let (tx, rx) = channel(1);
        tx.send(1, 5).unwrap();
        let waiting = std::thread::spawn(move || {
            assert!(tx.wait_for_room(Duration::from_secs(600)));
            tx.send(2, 5).unwrap();
            assert!(tx.wait_for_room(Duration::from_secs(600)));
            tx.send(3, 5)
        });
        assert_eq!(rx.recv_timeout(Duration::from_secs(600)), Ok(1));
        assert_eq!(rx.recv_timeout(Duration::from_secs(600)), Ok(2));
        drop(rx);
        // (The last send may have come before the drop.)
        let _ = waiting.join().unwrap();
    }
}
