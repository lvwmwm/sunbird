//! Runtime handlers in the dispatch stubs a patcher left in an image.
//!
//! A stub at a function entry saves the caller-saved registers and calls an
//! enter handler. If it asks for it, the original runs on the entry's own
//! stack, and as it returns a leave handler gets its value and hands back the
//! caller's. Everything a handler does is ordinary Rust.

use std::cell::{
   Cell,
   RefCell,
};

use crate::{
   Error,
   image::Image,
   relocate::{
      self,
      Context,
      Reply,
   },
};

/// A handler the stub calls on entry. A nonzero return runs the original.
pub type Enter = extern "C" fn(*mut Context) -> u64;

/// A handler the stub reaches as the original returns, with its value in
/// `x0`. It returns the caller's `x0` and return address.
pub type Leave = extern "C" fn(u64) -> Reply;

/// The longest stub read to find its slot.
const MAX_STUB: usize = 48;

/// Nesting levels a leave handler can find a context in.
const DEPTH: usize = 32;

const EMPTY: Context = Context {
   nzcv: 0,
   site: 0,
   lr:   0,
   sp:   0,
   x:    [0; 18],
};

thread_local! {
   /// The contexts of calls whose original is running, by nesting level.
   static SAVED: RefCell<[Context; DEPTH]> = const { RefCell::new([EMPTY; DEPTH]) };
   static LEVEL: Cell<usize> = const { Cell::new(0) };
}

/// Saves `context` for the leave handler of this call.
///
/// An enter handler that returns zero must not call it, since the stub runs
/// no leave handler then.
pub fn push(context: Context) {
   let at = LEVEL.with(Cell::get);
   if at >= DEPTH {
      return;
   }
   SAVED.with(|saved| {
      if let Ok(mut saved) = saved.try_borrow_mut() {
         saved[at] = context;
      }
   });
   LEVEL.with(|level| level.set(at + 1));
}

/// The context the matching enter handler saved, if any.
pub fn pop() -> Option<Context> {
   let at = LEVEL.with(Cell::get).checked_sub(1)?;
   LEVEL.with(|level| level.set(at));
   SAVED.with(|saved| saved.try_borrow().ok().map(|saved| saved[at]))
}

struct Installed {
   slot:     usize,
   previous: [usize; 2],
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

   /// The enter handler's slot in the stub at `site`, if its entry was
   /// veneered. The leave handler sits in the next word.
   #[must_use]
   pub fn slot(image: &Image<'_>, site: usize) -> Option<usize> {
      let stub_at = relocate::entry(image.read_u32(site)?, site)?;
      let stub = (0..MAX_STUB)
         .map(|index| image.read_u32(stub_at.checked_add(index * 4)?))
         .collect::<Option<Vec<u32>>>()?;
      relocate::slot(&stub, stub_at)
   }

   /// Points the stub at `site` to `enter` and `leave`, returning the handlers
   /// it held.
   ///
   /// # Safety
   ///
   /// The handlers must accept the stub's [`Context`] ABI, and code that
   /// calls the stub must accept their side effects.
   pub unsafe fn install(
      &mut self,
      image: &Image<'static>,
      site: usize,
      enter: Enter,
      leave: Leave,
   ) -> Result<[usize; 2], Error> {
      let slot = Self::slot(image, site).ok_or(Error::NoDispatch { addr: site })?;
      // SAFETY: forwarded from the caller, and the pair is what the stub
      // reads as its handlers.
      let previous =
         unsafe { image.swap_words(&[(slot, enter as usize), (slot + 8, leave as usize)])? };
      let previous = [
         previous.first().copied().unwrap_or_default(),
         previous.get(1).copied().unwrap_or_default(),
      ];
      self.installed.push(Installed { slot, previous });
      Ok(previous)
   }

   /// Puts every installed handler pair back, newest first.
   ///
   /// # Safety
   ///
   /// As for [`Dispatch::install`], with the handlers that were there before.
   pub unsafe fn restore(&mut self, image: &Image<'static>) -> Result<(), Error> {
      while let Some(installed) = self.installed.last() {
         // SAFETY: forwarded from the caller, with the values the slots held.
         unsafe {
            image.swap_words(&[
               (installed.slot, installed.previous[0]),
               (installed.slot + 8, installed.previous[1]),
            ])?;
         }
         self.installed.pop();
      }
      Ok(())
   }
}

#[cfg(test)]
mod tests {
   use std::borrow::Cow;

   use super::{
      Dispatch,
      Enter,
      Leave,
      pop,
      push,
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
         Reply,
      },
   };

   const NOP: u32 = 0xD503_201F;

   extern "C" fn enter(_: *mut Context) -> u64 {
      1
   }

   extern "C" fn leave(value: u64) -> Reply {
      Reply { x0: value, lr: 0 }
   }

   #[test]
   fn installs_and_restores_a_handler() {
      let bytes: &'static mut [u8] = Box::leak(vec![0u8; 0x1000].into_boxed_slice());
      let base = bytes.as_ptr() as usize;
      let site = (base + 0x100).next_multiple_of(4);
      let stub_at = (base + 0x200).next_multiple_of(4);
      let slot = (base + 0x400).next_multiple_of(16);
      let entry = relocate::branch(site, stub_at).unwrap();
      bytes[site - base..][..4].copy_from_slice(&entry.to_le_bytes());
      let code = relocate::detour(&[NOP], site, stub_at, slot).unwrap();
      for (index, word) in code.iter().enumerate() {
         bytes[stub_at - base + index * 4..][..4].copy_from_slice(&word.to_le_bytes());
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
      assert_eq!(Dispatch::slot(&image, site), Some(slot));
      let mut dispatch = Dispatch::new();
      // SAFETY: the stub calls the handlers with its own context, and nothing
      // else calls it in this test.
      let previous = unsafe { dispatch.install(&image, site, enter, leave) }.unwrap();
      assert_eq!(previous, [0, 0]);
      let installed: Enter = enter;
      let installed_leave: Leave = leave;
      assert_eq!(image.read_usize(slot), Some(installed as usize));
      assert_eq!(image.read_usize(slot + 8), Some(installed_leave as usize));
      // SAFETY: as above, putting back what the slots held.
      unsafe { dispatch.restore(&image) }.unwrap();
      assert_eq!(image.read_usize(slot), Some(0));
      assert_eq!(image.read_usize(slot + 8), Some(0));
      // A site that is no stub entry is refused.
      assert!(unsafe { dispatch.install(&image, stub_at, enter, leave) }.is_err());
   }

   #[test]
   fn saves_and_finds_a_context() {
      let context = Context {
         nzcv: 0xA000_0000,
         site: 0x1234,
         lr:   0x5678,
         sp:   0x9ABC,
         x:    [7; 18],
      };
      push(context);
      assert_eq!(pop(), Some(context));
      assert_eq!(pop(), None);
   }
}
