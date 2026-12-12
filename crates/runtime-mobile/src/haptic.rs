//! Haptic feedback for Sunbird's own controls, which do not go through a
//! native Discord row that would play it for them.

/// Plays one light impact, the feedback Discord gives a button, on the main
/// thread where UIKit expects it.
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
      ptr::without_provenance_mut,
   };

   type Id = *mut c_void;
   type Sel = *const c_void;

   /// `UIImpactFeedbackStyleLight`.
   const LIGHT: usize = 0;

   #[link(name = "objc")]
   unsafe extern "C" {
      fn objc_getClass(name: *const c_char) -> Id;
      fn sel_registerName(name: *const c_char) -> Sel;
      fn objc_msgSend();
      fn objc_autoreleasePoolPush() -> *mut c_void;
      fn objc_autoreleasePoolPop(pool: *mut c_void);
   }

   // The main queue's symbol, as `bridge::ios` declares it: the SDK inlines
   // `dispatch_get_main_queue` down to this global, which is what links.
   unsafe extern "C" {
      static _dispatch_main_q: c_void;
      fn dispatch_async_f(
         queue: *const c_void,
         context: *mut c_void,
         work: unsafe extern "C" fn(*mut c_void),
      );
   }

   #[link(name = "UIKit", kind = "framework")]
   unsafe extern "C" {}

   pub fn impact() {
      // SAFETY: the main queue lives as long as the process, and `play` reads
      // its context as the style number passed here, never as a pointer.
      unsafe {
         dispatch_async_f(
            &raw const _dispatch_main_q,
            without_provenance_mut(LIGHT),
            play,
         );
      }
   }

   /// Runs on the main queue, where UIKit feedback generators are made and
   /// played. The context is the impact style.
   unsafe extern "C" fn play(context: *mut c_void) {
      let style = context.addr();
      // SAFETY: UIKit is linked by the app, the class and selectors exist, and
      // the pool is popped on this thread.
      unsafe {
         let pool = objc_autoreleasePoolPush();
         let class = objc_getClass(c"UIImpactFeedbackGenerator".as_ptr());
         let alloc: unsafe extern "C" fn(Id, Sel) -> Id =
            transmute::<unsafe extern "C" fn(), _>(objc_msgSend);
         let init: unsafe extern "C" fn(Id, Sel, usize) -> Id =
            transmute::<unsafe extern "C" fn(), _>(objc_msgSend);
         let call: unsafe extern "C" fn(Id, Sel) =
            transmute::<unsafe extern "C" fn(), _>(objc_msgSend);
         let generator = init(
            alloc(class, sel_registerName(c"alloc".as_ptr())),
            sel_registerName(c"initWithStyle:".as_ptr()),
            style,
         );
         call(generator, sel_registerName(c"prepare".as_ptr()));
         call(generator, sel_registerName(c"impactOccurred".as_ptr()));
         objc_autoreleasePoolPop(pool);
      }
   }
}
