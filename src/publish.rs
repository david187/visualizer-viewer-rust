//! Shared start/stop/status handle for outbound publishers
//! (YouTube RTMP, WebRTC WHIP). UI toggles `enabled`; the publisher
//! thread reconnects with backoff while enabled and reports status.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

#[derive(Clone, Default)]
pub struct Publisher {
    pub enabled: Arc<AtomicBool>,
    pub status: Arc<Mutex<String>>,
    /// Bumped on every start so a previous publisher thread with
    /// stale URL/key exits instead of duplicating the stream.
    pub generation: Arc<AtomicU64>,
}

impl Publisher {
    pub fn new() -> Self {
        Self {
            enabled: Arc::new(AtomicBool::new(false)),
            status: Arc::new(Mutex::new("stopped".into())),
            generation: Arc::new(AtomicU64::new(0)),
        }
    }
    pub fn set_status(&self, s: impl Into<String>) {
        if let Ok(mut g) = self.status.lock() {
            *g = s.into();
        }
    }
    pub fn status(&self) -> String {
        self.status.lock().map(|g| g.clone()).unwrap_or_default()
    }
    pub fn is_enabled(&self) -> bool {
        self.enabled.load(Ordering::Relaxed)
    }
    /// Start a new generation; returns its id for the thread.
    pub fn begin(&self) -> u64 {
        self.enabled.store(true, Ordering::Relaxed);
        self.generation.fetch_add(1, Ordering::Relaxed) + 1
    }
    pub fn is_current(&self, generation: u64) -> bool {
        self.is_enabled() && self.generation.load(Ordering::Relaxed) == generation
    }
    pub fn set_enabled(&self, on: bool) {
        self.enabled.store(on, Ordering::Relaxed);
        if !on {
            self.set_status("stopped");
        }
    }
}

/// Next chunk to send from the ring: start at the latest keyframe,
/// then follow ids; if we fell behind the ring, rejoin at keyframe.
/// Returns (chunk, next_id_to_wait_for).
pub fn next_chunk(
    ring: &crate::h264::Ring,
    next_id: Option<u64>,
) -> Option<(crate::h264::Chunk, u64)> {
    let q = ring.lock().ok()?;
    if q.is_empty() {
        return None;
    }
    match next_id {
        None => {
            // Join at most recent keyframe.
            let c = q.iter().rev().find(|c| c.keyframe)?;
            Some((c.clone(), c.id + 1))
        }
        Some(want) => {
            if let Some(c) = q.iter().find(|c| c.id == want) {
                Some((c.clone(), want + 1))
            } else if want < q.front().map(|c| c.id).unwrap_or(0) {
                // Fell behind: rejoin at latest keyframe.
                let c = q.iter().rev().find(|c| c.keyframe)?;
                Some((c.clone(), c.id + 1))
            } else {
                None // not produced yet
            }
        }
    }
}
