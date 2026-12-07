//! `ElleKit` on jailbroken iOS, resolved at runtime so a device without it
//! fails the hook instead of the launch.

use std::{
   ffi::c_void,
   mem,
   ptr::{
      self,
      NonNull,
   },
   sync::OnceLock,
};

use crate::{
   Error,
   Hook,
};

/// `MSHookFunction(target, replacement, &original)` from `ElleKit`'s Substrate
/// API. Its trampoline replays the patched instruction, so the original keeps
/// the target's arguments.
type MsHookFunction = unsafe extern "C" fn(*mut c_void, *mut c_void, *mut *mut c_void);

pub struct ElleKit {
   target:   usize,
   original: NonNull<c_void>,
}

// SAFETY: the fields are plain addresses, and ElleKit serializes its patching.
unsafe impl Send for ElleKit {}
// SAFETY: see the Send impl.
unsafe impl Sync for ElleKit {}

/// [`MsHookFunction`] from the process, or from `ElleKit` at its rootless and
/// rootful paths.
fn api() -> Option<MsHookFunction> {
   static API: OnceLock<Option<MsHookFunction>> = OnceLock::new();
   *API.get_or_init(|| {
      let name = c"MSHookFunction";
      // The jailbreak injects ElleKit into apps, so it is usually loaded
      // already; opening it by path covers setups that only ship the library.
      // SAFETY: a NUL-terminated name, and RTLD_DEFAULT searches loaded images.
      let mut symbol = unsafe { libc::dlsym(libc::RTLD_DEFAULT, name.as_ptr()) };
      for path in [
         c"/var/jb/usr/lib/libellekit.dylib",
         c"/usr/lib/libellekit.dylib",
      ] {
         if !symbol.is_null() {
            break;
         }
         // SAFETY: a NUL-terminated path; the handle stays open on purpose.
         let library = unsafe { libc::dlopen(path.as_ptr(), libc::RTLD_NOW) };
         if !library.is_null() {
            // SAFETY: a live handle and a NUL-terminated name.
            symbol = unsafe { libc::dlsym(library, name.as_ptr()) };
         }
      }
      if symbol.is_null() {
         return None;
      }
      // SAFETY: ElleKit exports the symbol as this function.
      Some(unsafe { mem::transmute::<*mut c_void, MsHookFunction>(symbol) })
   })
}

impl Hook for ElleKit {
   unsafe fn attach(target: NonNull<c_void>, detour: NonNull<c_void>) -> Result<Self, Error> {
      let hook = api().ok_or_else(|| Error::Init {
         backend: "ellekit",
         message: "MSHookFunction is not loaded, so this device is not jailbroken with ElleKit"
            .to_owned(),
      })?;
      let mut original = ptr::null_mut();
      // SAFETY: forwarded from the caller, and the Substrate API has the same
      // contract.
      unsafe { hook(target.as_ptr(), detour.as_ptr(), &raw mut original) };
      let original = NonNull::new(original).ok_or_else(|| Error::Attach {
         backend: "ellekit",
         target:  target.addr().get(),
         message: "the hook was refused".to_owned(),
      })?;
      Ok(Self {
         target: target.addr().get(),
         original,
      })
   }

   fn original(&self) -> NonNull<c_void> {
      self.original
   }

   unsafe fn detach(self) -> Result<(), Error> {
      // ElleKit's API has no unhook. Only plugin native hooks detach, and
      // they stay off on iOS until the prologue can be restored.
      Err(Error::Detach {
         backend: "ellekit",
         target:  self.target,
         message: "ElleKit cannot unhook".to_owned(),
      })
   }
}
