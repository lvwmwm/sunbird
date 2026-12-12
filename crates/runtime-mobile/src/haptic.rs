//! Haptic feedback for Sunbird's own controls, which do not go through a
//! native Discord row that would play it for them.

/// Plays one light impact, the feedback Discord gives a switch.
pub fn impact() {
   #[cfg(target_os = "ios")]
   ios::impact();
}

#[cfg(target_os = "ios")]
mod ios {
   use std::{
      ffi::{
         c_char,
         c_void,
      },
      mem::transmute,
   };

   type Id = *mut c_void;
   type Sel = *const c_void;

   /// `UIImpactFeedbackStyleLight`.
   const LIGHT: isize = 0;

   #[link(name = "objc")]
   unsafe extern "C" {
      fn objc_getClass(name: *const c_char) -> Id;
      fn sel_registerName(name: *const c_char) -> Sel;
      fn objc_msgSend();
      fn objc_autoreleasePoolPush() -> *mut c_void;
      fn objc_autoreleasePoolPop(pool: *mut c_void);
   }

   #[link(name = "UIKit", kind = "framework")]
   unsafe extern "C" {}

   /// The selector for a NUL-terminated name.
   ///
   /// # Safety
   /// `name` must be NUL-terminated.
   unsafe fn selector(name: *const c_char) -> Sel {
      // SAFETY: the caller passes a NUL-terminated name.
      unsafe { sel_registerName(name) }
   }

   pub fn impact() {
      // SAFETY: UIKit is linked by the app, the class and selectors exist, and
      // the pool is popped on this thread. The generator is autoreleased and
      // the main thread plays the impact, since UIKit expects it there.
      unsafe {
         let pool = objc_autoreleasePoolPush();
         let class = objc_getClass(c"UIImpactFeedbackGenerator".as_ptr());
         let alloc: unsafe extern "C" fn(Id, Sel) -> Id =
            transmute::<unsafe extern "C" fn(), _>(objc_msgSend);
         let init: unsafe extern "C" fn(Id, Sel, isize) -> Id =
            transmute::<unsafe extern "C" fn(), _>(objc_msgSend);
         let play: unsafe extern "C" fn(Id, Sel, Sel, Id, bool) =
            transmute::<unsafe extern "C" fn(), _>(objc_msgSend);
         let generator = init(
            alloc(class, selector(c"alloc".as_ptr())),
            selector(c"initWithStyle:".as_ptr()),
            LIGHT,
         );
         play(
            generator,
            selector(c"performSelectorOnMainThread:withObject:waitUntilDone:".as_ptr()),
            selector(c"impactOccurred".as_ptr()),
            std::ptr::null_mut(),
            false,
         );
         objc_autoreleasePoolPop(pool);
      }
   }
}
