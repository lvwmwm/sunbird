//! Runtime handlers in the dispatch stubs a patcher left in an image.
//!
//! A stub at a function entry saves the caller-saved registers, loads its
//! handler from a slot, calls it with a [`Context`], and then replays the
//! stolen instruction. The handler runs in ordinary Rust and may change any
//! field of the context before the replay.

use crate::{
   Error,
   image::Image,
   relocate::{
      self,
      Context,
   },
};

/// A handler the stub calls with the entry registers and the replay address.
pub type Handler = extern "C" fn(*mut Context, usize);

/// The longest stub read to find its slot.
const MAX_STUB: usize = 48;

struct Installed {
   slot:     usize,
   previous: usize,
}

/// The handlers this process installed, so they can be put back.
#[derive(Default)]
pub struct Dispatch {
   installed: Vec<Installed>,
}

impl Dispatch {
   #[must_use]
   pub const fn new() -> Self {
      Self {
         installed: Vec::new(),
      }
   }

   /// The handler slot the stub at `site` loads, if its entry was veneered.
   #[must_use]
   pub fn slot(image: &Image<'_>, site: usize) -> Option<usize> {
      let stub_at = relocate::entry(image.read_u32(site)?, site)?;
      let stub = (0..MAX_STUB)
         .map(|index| image.read_u32(stub_at.checked_add(index * 4)?))
         .collect::<Option<Vec<u32>>>()?;
      relocate::slot(&stub, stub_at)
   }

   /// Points the stub at `site` to `handler`, returning the handler it held.
   ///
   /// # Safety
   ///
   /// The slot's handler must accept the stub's [`Context`] ABI, and code that
   /// calls the stub must accept the handler's side effects.
   pub unsafe fn install(
      &mut self,
      image: &Image<'static>,
      site: usize,
      handler: Handler,
   ) -> Result<usize, Error> {
      let slot = Self::slot(image, site).ok_or(Error::NoDispatch { addr: site })?;
      // SAFETY: forwarded from the caller, and the slot is a word the stub
      // reads as its handler.
      let previous = unsafe { image.swap_words(&[(slot, handler as usize)])? };
      let previous = previous.first().copied().unwrap_or_default();
      self.installed.push(Installed { slot, previous });
      Ok(previous)
   }

   /// Puts every installed handler back, newest first.
   ///
   /// # Safety
   ///
   /// As for [`Dispatch::install`], with the handlers that were there before.
   pub unsafe fn restore(&mut self, image: &Image<'static>) -> Result<(), Error> {
      while let Some(installed) = self.installed.pop() {
         // SAFETY: forwarded from the caller, with the value the slot held.
         unsafe { image.swap_words(&[(installed.slot, installed.previous)])? };
      }
      Ok(())
   }
}

#[cfg(test)]
mod tests {
   use std::borrow::Cow;

   use super::{
      Dispatch,
      Handler,
   };
   use crate::{
      image::{
         DataHits,
         Format,
         Image,
         Segment,
      },
      relocate::{
         self,
         Context,
      },
   };

   extern "C" fn handler(_: *mut Context, _: usize) {}

   #[test]
   fn installs_and_restores_a_handler() {
      let bytes: &'static mut [u8] = Box::leak(vec![0u8; 0x1000].into_boxed_slice());
      let base = bytes.as_ptr() as usize;
      let (site, stub_at, slot) = (base + 0x100, base + 0x200, base + 0x400);
      let entry = relocate::branch(site, stub_at).unwrap();
      bytes[0x100..0x104].copy_from_slice(&entry.to_le_bytes());
      let code = relocate::stub(&[0xD503_201F], site, stub_at, slot).unwrap();
      for (index, word) in code.iter().enumerate() {
         let at = 0x200 + index * 4;
         bytes[at..at + 4].copy_from_slice(&word.to_le_bytes());
      }
      let image = Image {
         path: String::new(),
         format: Format::MachO,
         build_id: None,
         segments: vec![Segment {
            addr: base,
            bytes: Cow::Borrowed(bytes),
            executable: true,
            writable: true,
         }],
         eh_frame_hdr: None,
         arm_exidx: None,
         pdata: None,
         pointer_width: std::mem::size_of::<usize>(),
         function_starts: None,
         data_hits: DataHits::default(),
      };
      let held = || {
         // SAFETY: the slot is a live word in the leaked buffer.
         unsafe { u64::from_le_bytes(std::ptr::read(slot as *const [u8; 8])) }
      };
      assert_eq!(Dispatch::slot(&image, site), Some(slot));
      let mut dispatch = Dispatch::new();
      // SAFETY: the stub calls the handler with its own context, and nothing
      // else calls it in this test.
      assert_eq!(unsafe { dispatch.install(&image, site, handler) }.unwrap(), 0);
      let installed: Handler = handler;
      assert_eq!(held(), installed as usize as u64);
      // SAFETY: as above, putting back the value the slot held.
      unsafe { dispatch.restore(&image) }.unwrap();
      assert_eq!(held(), 0);
      // A site that is no stub entry is refused.
      assert!(unsafe { dispatch.install(&image, stub_at, handler) }.is_err());
   }
}
