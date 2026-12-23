//! The plugin rewriting pass over UI-op batches.
//!
//! Discord's batches are rewritten synchronously on its own threads, while a
//! plugin runs in a wasm store of its own that is not `Sync`. So the batch is
//! handed to one worker thread and waited for, at most [`TIMEOUT`]: a slow or
//! broken plugin loses its rewrite instead of hanging the client.
//!
//! The worker gets no host APIs, so it can never wait on the UI lock its
//! caller holds.

use std::{
   sync::{
      OnceLock,
      atomic::{
         AtomicBool,
         Ordering,
      },
      mpsc::{
         RecvTimeoutError,
         Sender,
         channel,
      },
   },
   time::Duration,
};

/// How long one batch waits for its rewrite.
pub const TIMEOUT: Duration = Duration::from_millis(2);

/// Whether an ops plugin is loaded, set when one starts, so batches skip the
/// handoff otherwise.
static ENABLED: AtomicBool = AtomicBool::new(false);

/// Whether a plugin rewriting pass is loaded.
pub fn enabled() -> bool {
   ENABLED.load(Ordering::Relaxed)
}

/// One batch and where its rewrite goes back.
type Job = (Vec<u8>, Sender<Option<Vec<u8>>>);

static WORKER: OnceLock<Sender<Job>> = OnceLock::new();

/// The worker, started the first time a batch is rewritten.
fn worker() -> &'static Sender<Job> {
   WORKER.get_or_init(|| {
      let (sender, receiver) = channel::<Job>();
      std::thread::spawn(move || serve(receiver, rewrite));
      sender
   })
}

/// Answers every batch until the channel closes.
fn serve(receiver: std::sync::mpsc::Receiver<Job>, rewrite: impl Fn(&[u8]) -> Option<Vec<u8>>) {
   for (batch, reply) in receiver {
      let _ = reply.send(rewrite(&batch));
   }
}

/// The rewrite itself: the ops plugin's answer, or none to keep the batch.
fn rewrite(batch: &[u8]) -> Option<Vec<u8>> {
   let _ = batch;
   None
}

/// `batch` as the worker rewrote it, or none when it changed nothing or took
/// longer than [`TIMEOUT`].
pub fn rewrite_within(batch: &[u8]) -> Option<Vec<u8>> {
   let (reply, answer) = channel();
   worker().send((batch.to_vec(), reply)).ok()?;
   match answer.recv_timeout(TIMEOUT) {
      Ok(rewritten) => rewritten,
      Err(RecvTimeoutError::Timeout | RecvTimeoutError::Disconnected) => None,
   }
}

#[cfg(test)]
mod tests {
   use std::{
      sync::mpsc::channel,
      time::Duration,
   };

   /// What `rewrite_within` does, over a worker with `rewrite` of its own.
   fn round_trip(
      rewrite: impl Fn(&[u8]) -> Option<Vec<u8>>,
      batch: &[u8],
      timeout: Duration,
   ) -> Option<Vec<u8>> {
      let (sender, receiver) = channel::<(Vec<u8>, std::sync::mpsc::Sender<Option<Vec<u8>>>)>();
      std::thread::spawn(move || super::serve(receiver, rewrite));
      let (reply, answer) = channel();
      sender.send((batch.to_vec(), reply)).ok()?;
      answer.recv_timeout(timeout).ok()?
   }

   #[test]
   fn a_rewrite_comes_back_and_a_slow_one_does_not() {
      let upper = |batch: &[u8]| Some(batch.to_ascii_uppercase());
      assert_eq!(round_trip(upper, b"abc", Duration::from_secs(1)), Some(b"ABC".to_vec()));
      let slow = |batch: &[u8]| {
         std::thread::sleep(Duration::from_millis(50));
         Some(batch.to_vec())
      };
      assert_eq!(round_trip(slow, b"abc", Duration::from_millis(1)), None);
      assert_eq!(round_trip(|_| None, b"abc", Duration::from_secs(1)), None);
   }
}
