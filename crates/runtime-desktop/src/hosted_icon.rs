//! Diagnostic for the hosted Mana `Icon` element: logs each painted icon's key
//! pair and the child element it resolves to, so the pair can be mapped to
//! Phoenix icon names before a real replacement is written.
//!
//! Temporary. The address below is Discord 2.0.101321 Linux x86-64 and a
//! locator replaces it before anything ships.

use std::{
   collections::BTreeMap,
   sync::{
      Mutex,
      OnceLock,
      PoisonError,
   },
};

use phoenix_hook::image::Image;

/// `Icon`'s paint thunk, `(self, window, cx)`.
const PAINT: usize = 0x13c2_f660;
/// Distinct icons logged, so a hot thunk cannot flood the log.
const MOST: usize = 64;

type PaintFn = unsafe extern "C" fn(*mut u8, *mut u8, *mut u8);

static ORIG: OnceLock<PaintFn> = OnceLock::new();
static SEEN: Mutex<BTreeMap<(u32, u32), ()>> = Mutex::new(BTreeMap::new());

/// Hooks the paint thunk.
pub fn install(image: &Image<'static>) {
   // SAFETY: runs from `prepare` before Discord threads reach the thunk, and
   // `paint_detour` has the thunk's `(self, window, cx)` ABI.
   if let Some(orig) = unsafe {
      crate::hook::<PaintFn>(
         image,
         PAINT,
         paint_detour as *const () as usize,
         "hosted icon: paint hook failed",
      )
   } {
      let _ = ORIG.set(orig);
      log::info!("hosted icon: hooked paint @ {PAINT:#x}");
   }
}

/// Reads `at` as a qword of the element, or zero.
///
/// # Safety
/// `element` points to the live Icon of this paint, and `at` is one of its fields.
unsafe fn word(element: *mut u8, at: usize) -> u64 {
   unsafe { std::ptr::read_unaligned(element.add(at).cast::<u64>()) }
}

unsafe extern "C" fn paint_detour(element: *mut u8, window: *mut u8, cx: *mut u8) {
   let Some(orig) = ORIG.get().copied() else {
      return;
   };
   // SAFETY: the element is live for this call; every read stays in its fields.
   unsafe {
      if !element.is_null() {
         let pair = word(element, 0x380);
         let (id1, id2) = (pair as u32, (pair >> 32) as u32);
         let fresh = {
            let mut seen = SEEN.lock().unwrap_or_else(PoisonError::into_inner);
            if seen.len() < MOST && seen.insert((id1, id2), ()).is_none() {
               Some(seen.len())
            } else {
               None
            }
         };
         if let Some(seen) = fresh {
            let child = word(element, 0x3F8);
            let vtable = word(element, 0x408);
            log::info!(
               "hosted icon #{seen}: pair {id1:#x}/{id2:#x} phase {} color {} geom {:#x} \
                child {child:#x} vtable {vtable:#x} block [{}]",
               std::ptr::read_unaligned::<u8>(element.add(0x3A0)),
               std::ptr::read_unaligned::<u8>(element.add(0x398)),
               word(element, 0x3B0),
               (0..0x40)
                  .step_by(8)
                  .map(|at| format!("{:016x}", word(element, 0x330 + at)))
                  .collect::<Vec<_>>()
                  .join(" "),
            );
         }
      }
      orig(element, window, cx);
   }
}
