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

/// Whether a plugin rewriting pass is loaded.
pub fn enabled() -> bool {
   phoenix_runtime::wasm::has_ops()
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

/// The rewrite itself: the plugins' answer, or none to keep the batch.
fn rewrite(batch: &[u8]) -> Option<Vec<u8>> {
   let rewritten = phoenix_runtime::wasm::rewrite_ops(batch)?;
   validate(batch, &rewritten)
}

/// The largest rewrite the host will apply, and the most it may grow a batch.
const MAX_BYTES: usize = 8 << 20;
const MAX_GROWTH: usize = 4096;

/// Refuses rewrites that are empty, too large or not valid UI-op batches.
fn validate(batch: &[u8], rewritten: &[u8]) -> Option<Vec<u8>> {
   if rewritten.len() > MAX_BYTES
      || rewritten.len() > batch.len().saturating_mul(2).saturating_add(MAX_GROWTH)
   {
      return None;
   }
   let ops = phoenix_ui_mobile::decode(rewritten).ok()?;
   if ops.is_empty()
      || ops.iter().any(|op| {
         matches!(
            op,
            phoenix_ui_mobile::Op::Create {
               kind: phoenix_ui_mobile::ViewKind::Other(_),
               ..
            }
         )
      })
   {
      return None;
   }
   Some(rewritten.to_vec())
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

   #[test]
   fn a_rewrite_must_be_a_valid_batch() {
      use phoenix_ui_mobile::{
         Op,
         ViewKind,
         encode,
      };

      let batch = encode(&[Op::Root { id: 1 }]);
      assert_eq!(super::validate(&batch, &batch), Some(batch.clone()));
      assert_eq!(super::validate(&batch, &[]), None);
      assert_eq!(super::validate(&batch, &[9, 1]), None);
      assert_eq!(super::validate(&batch, &encode(&[])), None);
      let bogus = encode(&[Op::Create {
         id:    1,
         kind:  ViewKind::Other("bogus".into()),
         props: vec![],
      }]);
      assert_eq!(super::validate(&batch, &bogus), None);
      assert_eq!(super::validate(&batch, &vec![1; super::MAX_BYTES + 1]), None);
   }
}
