//! Bounded capture block queue (`pcm_stream.BlockQueue` parity, D10/A6 s2.2).
//!
//! `offer` runs on the audio capture thread: non-blocking drop-newest on full
//! queue (counting `dropped_blocks` so loss is never silent). `take` drains the
//! queued tail before reporting `BlockTake::EndOfStream`.

use std::collections::VecDeque;
use std::sync::{Condvar, Mutex};
use std::time::{Duration, Instant};

use wl_domain::BLOCK_QUEUE_MAX;

/// Item returned by [`BlockQueue::take`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BlockTake {
    Block(Vec<u8>),
    Timeout,
    EndOfStream,
}

struct QueueInner {
    items: VecDeque<Vec<u8>>,
    closed: bool,
    dropped_blocks: usize,
}

/// Thread-safe bounded capture queue shared between capture callback and segmenter.
pub struct BlockQueue {
    max_size: usize,
    inner: Mutex<QueueInner>,
    cond: Condvar,
}

impl Default for BlockQueue {
    fn default() -> Self {
        Self::new(BLOCK_QUEUE_MAX)
    }
}

impl BlockQueue {
    pub fn new(max_size: usize) -> Self {
        Self {
            max_size: max_size.max(1),
            inner: Mutex::new(QueueInner {
                items: VecDeque::new(),
                closed: false,
                dropped_blocks: 0,
            }),
            cond: Condvar::new(),
        }
    }

    /// Producer side: non-blocking offer. Returns `false` if dropped under backpressure or closed.
    pub fn offer(&self, block: Vec<u8>) -> bool {
        if block.is_empty() {
            return true;
        }
        let mut guard = match self.inner.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        if guard.closed || guard.items.len() >= self.max_size {
            guard.dropped_blocks = guard.dropped_blocks.saturating_add(1);
            return false;
        }
        guard.items.push_back(block);
        self.cond.notify_one();
        true
    }

    /// Consumer side: waits up to `timeout`; drains tail before returning `EndOfStream`.
    pub fn take(&self, timeout: Duration) -> BlockTake {
        let deadline = Instant::now() + timeout;
        let mut guard = match self.inner.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        loop {
            if let Some(block) = guard.items.pop_front() {
                return BlockTake::Block(block);
            }
            if guard.closed {
                return BlockTake::EndOfStream;
            }
            let now = Instant::now();
            if now >= deadline {
                return BlockTake::Timeout;
            }
            let wait = deadline.saturating_duration_since(now);
            let (next_guard, _) = match self.cond.wait_timeout(guard, wait) {
                Ok(pair) => pair,
                Err(poisoned) => poisoned.into_inner(),
            };
            guard = next_guard;
        }
    }

    /// Mark end-of-stream; previously queued blocks still drain first.
    pub fn close(&self) {
        let mut guard = match self.inner.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        guard.closed = true;
        self.cond.notify_all();
    }

    pub fn dropped_blocks(&self) -> usize {
        let guard = match self.inner.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        guard.dropped_blocks
    }

    pub fn is_closed(&self) -> bool {
        let guard = match self.inner.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        guard.closed
    }
}
