use std::{
    collections::VecDeque,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
};

use tokio::sync::oneshot;

const MAX_CONSECUTIVE_WRITES: u8 = 4;

#[derive(Clone)]
pub(super) enum Priority {
    Write,
    Normal,
    Poll(Arc<AtomicBool>),
}

impl Priority {
    pub(super) fn poll() -> Self {
        Self::Poll(Arc::default())
    }

    pub(super) fn promote(&self) {
        // An explicit Get can join an existing read without a second UDP request.
        if let Self::Poll(explicit) = self {
            explicit.store(true, Ordering::Relaxed);
        }
    }

    pub(super) fn is_poll_only(&self) -> bool {
        matches!(self, Self::Poll(explicit) if !explicit.load(Ordering::Relaxed))
    }
}

#[derive(Default)]
pub(super) struct TransactionQueue(Mutex<Waiting>);

#[derive(Default)]
struct Waiting {
    active: bool,
    consecutive_writes: u8,
    writes: VecDeque<oneshot::Sender<()>>,
    reads: VecDeque<(Priority, oneshot::Sender<()>)>,
}

impl Waiting {
    fn next(&mut self) -> Option<(Priority, oneshot::Sender<()>)> {
        if self.consecutive_writes >= MAX_CONSECUTIVE_WRITES
            && let Some(next) = self.next_explicit_read()
        {
            return Some(next);
        }
        self.writes
            .pop_front()
            .map(|next| (Priority::Write, next))
            .or_else(|| self.next_explicit_read())
            .or_else(|| self.reads.pop_front())
    }

    fn next_explicit_read(&mut self) -> Option<(Priority, oneshot::Sender<()>)> {
        let index = self
            .reads
            .iter()
            .position(|(priority, _)| !priority.is_poll_only())?;
        self.reads.remove(index)
    }

    fn start(&mut self, priority: &Priority) {
        self.active = true;
        self.consecutive_writes = match priority {
            Priority::Write => (self.consecutive_writes + 1).min(MAX_CONSECUTIVE_WRITES),
            Priority::Normal | Priority::Poll(_) => 0,
        };
    }
}

impl TransactionQueue {
    // Reserve synchronously so Controller dispatch order survives the handoff to Tokio.
    pub(super) fn reserve(self: &Arc<Self>, priority: Priority) -> Transaction {
        let mut waiting = self.0.lock().unwrap();
        let ready = if waiting.active {
            let (send, receive) = oneshot::channel();
            match priority {
                Priority::Write => waiting.writes.push_back(send),
                Priority::Normal | Priority::Poll(_) => waiting.reads.push_back((priority, send)),
            }
            Some(receive)
        } else {
            waiting.start(&priority);
            None
        };
        Transaction {
            queue: Arc::clone(self),
            ready,
        }
    }

    fn release(&self) {
        let mut waiting = self.0.lock().unwrap();
        while let Some((priority, next)) = waiting.next() {
            if next.send(()).is_ok() {
                waiting.start(&priority);
                return;
            }
        }
        waiting.active = false;
        waiting.consecutive_writes = 0;
    }
}

pub(super) struct Transaction {
    queue: Arc<TransactionQueue>,
    ready: Option<oneshot::Receiver<()>>,
}

impl Transaction {
    pub(super) fn is_waiting(&self) -> bool {
        self.ready.is_some()
    }

    pub(super) async fn acquire(mut self) -> Self {
        if let Some(ready) = &mut self.ready {
            ready
                .await
                .expect("a queued transaction is granted when the active one releases");
            self.ready = None;
        }
        self
    }
}

impl Drop for Transaction {
    fn drop(&mut self) {
        if let Some(ready) = &mut self.ready {
            // Cancel an ungranted reservation. If the grant won the race, pass it on.
            ready.close();
            if ready.try_recv().is_err() {
                return;
            }
        }
        self.queue.release();
    }
}
