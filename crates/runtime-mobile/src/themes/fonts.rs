//! The fonts a theme's `@font-face` rules name, loaded and swapped in for the
//! families Discord asks for.

use std::{
   path::Path,
   sync::{
      Mutex,
      PoisonError,
      atomic::{
         AtomicBool,
         Ordering,
      },
   },
};

use phoenix_themes::{
   ThemeConfig,
   ThemeSpec,
   elements::{
      Src,
   },
};
use phoenix_ui_mobile::{
   Op,
   Prop,
};
use phoenix_wire::Value;

/// The family swaps the theme showing asks for: the family it names, then the
/// one the platform resolves it as.
static ALIASES: Mutex<Vec<(String, String)>> = Mutex::new(Vec::new());
/// Whether any alias is set, so most batches skip the lock.
static ACTIVE: AtomicBool = AtomicBool::new(false);

/// Replaces the aliases with `aliases`.
pub fn set_aliases(aliases: Vec<(String, String)>) {
   let active = !aliases.is_empty();
   *ALIASES.lock().unwrap_or_else(PoisonError::into_inner) = aliases;
   ACTIVE.store(active, Ordering::Relaxed);
}

/// Whether a font family swap is set.
pub fn active() -> bool {
   ACTIVE.load(Ordering::Relaxed)
}

/// A family with only its letters and digits, lowercased, so `gg sans` and
/// `ggsans-medium` compare.
#[cfg(target_os = "ios")]
fn normalized(name: &str) -> String {
   name
      .chars()
      .filter(char::is_ascii_alphanumeric)
      .map(|letter| letter.to_ascii_lowercase())
      .collect()
}

/// The family Discord's `requested` resolves to, if the theme renames it.
#[cfg(target_os = "ios")]
fn resolve_requested(requested: &str) -> Option<String> {
   let aliases = ALIASES.lock().unwrap_or_else(PoisonError::into_inner);
   let wanted = normalized(requested);
   // The longest family first, so `gg sans mono` wins over `gg sans`.
   let (_, to) = aliases
      .iter()
      .filter(|(from, _)| wanted.starts_with(&normalized(from)))
      .max_by_key(|(from, _)| normalized(from).len())?;
   let mut resolved = to.clone();
   for _ in 0..8 {
      let Some((_, next)) = aliases.iter().find(|(from, _)| *from == resolved) else {
         break;
      };
      resolved = next.clone();
   }
   drop(aliases);
   Some(resolved)
}

/// Swaps every font family the theme renamed in `ops`.
pub fn swap(ops: &mut [Op]) -> bool {
   if !active() {
      return false;
   }
   let aliases = ALIASES.lock().unwrap_or_else(PoisonError::into_inner);
   let mut changed = false;
   for op in ops {
      let (Op::Create { props, .. } | Op::Update { props, .. }) = op else {
         continue;
      };
      for (key, value) in props.iter_mut() {
         if *key != Prop::FONT_FAMILY {
            continue;
         }
         if let Value::Str(family) = value {
            let mut name = family.clone();
            for _ in 0..8 {
               let Some((_, to)) = aliases.iter().find(|(from, _)| *from == name) else {
                  break;
               };
               name.clone_from(to);
            }
            if name != *family {
               *family = name;
               changed = true;
            }
         }
      }
   }
   drop(aliases);
   changed
}

/// The fonts the theme showing asks for, registered where it can, as family
/// swaps.
pub fn load(themes: &Path, config: &ThemeConfig, layers: &[ThemeSpec]) -> Vec<(String, String)> {
   let Some(file) = config.active.as_deref() else {
      return Vec::new();
   };
   if !config.fonts(file) {
      return Vec::new();
   }
   let mut aliases = Vec::new();
   for face in layers.iter().flat_map(|spec| spec.elements().faces) {
      match face.src {
         Src::Local(family) => aliases.push((face.family, family)),
         Src::Url(url) => {
            let path = themes.join(url);
            let Ok(bytes) = std::fs::read(&path) else {
               log::warn!("themes: reading the font {}", path.display());
               continue;
            };
            let Some(name) = phoenix_themes::fonts::name(&bytes) else {
               log::warn!("themes: no font name in {}", path.display());
               continue;
            };
            if register(&path) {
               aliases.push((face.family, name));
            }
         },
      }
   }
   aliases
}

/// Hooks the font lookup so Discord's own font requests get the theme's.
#[cfg(target_os = "ios")]
pub fn install() {
   use std::{
      ffi::{
         CStr,
         CString,
         c_char,
         c_void,
      },
      mem,
      ptr,
      sync::atomic::{
         AtomicPtr,
         Ordering,
      },
   };

   type Id = *mut c_void;
   type Sel = *mut c_void;

   #[link(name = "objc")]
   unsafe extern "C" {
      fn objc_getClass(name: *const c_char) -> Id;
      fn sel_registerName(name: *const c_char) -> Sel;
      fn objc_msgSend();
      fn class_getClassMethod(class: Id, name: Sel) -> *mut c_void;
      fn method_getImplementation(method: *mut c_void) -> *mut c_void;
      fn method_setImplementation(method: *mut c_void, imp: *mut c_void) -> *mut c_void;
   }

   /// `+[UIFont fontWithName:size:]` as it was before the hook.
   static ORIGINAL: AtomicPtr<c_void> = AtomicPtr::new(ptr::null_mut());

   type FontWithName = unsafe extern "C" fn(Id, Sel, Id, f64) -> Id;

   /// `name` as an NSString, when the theme renames it.
   ///
   /// # Safety
   ///
   /// `name` is an NSString or nil.
   unsafe fn renamed(name: Id) -> Option<Id> {
      if name.is_null() {
         return None;
      }
      let utf8: unsafe extern "C" fn(Id, Sel) -> *const c_char = unsafe { mem::transmute(objc_msgSend as *const ()) };
      // SAFETY: `name` is an NSString, whose `UTF8String` returns a
      // NUL-terminated string for the object's lifetime.
      let at = unsafe { utf8(name, sel_registerName(c"UTF8String".as_ptr())) };
      if at.is_null() {
         return None;
      }
      // SAFETY: as above, and a null string is refused.
      let requested = unsafe { CStr::from_ptr(at) };
      let resolved = resolve_requested(requested.to_str().ok()?)?;
      let resolved = CString::new(resolved).ok()?;
      let string: unsafe extern "C" fn(Id, Sel, *const c_char) -> Id =
         unsafe { mem::transmute(objc_msgSend as *const ()) };
      // SAFETY: NSString's `stringWithUTF8String:` copies the C string.
      Some(unsafe {
         string(
            objc_getClass(c"NSString".as_ptr()),
            sel_registerName(c"stringWithUTF8String:".as_ptr()),
            resolved.as_ptr(),
         )
      })
   }

   unsafe extern "C" fn font_with_name(class: Id, selector: Sel, name: Id, size: f64) -> Id {
      let original = ORIGINAL.load(Ordering::Acquire);
      if original.is_null() {
         return ptr::null_mut();
      }
      // SAFETY: the selector's signature is `fontWithName:size:`, and the
      // stored pointer is its original implementation.
      let original: FontWithName = unsafe { mem::transmute(original) };
      // SAFETY: as above, with the name the theme swaps it for.
      if let Some(renamed) = unsafe { renamed(name) } {
         let font = unsafe { original(class, selector, renamed, size) };
         if !font.is_null() {
            return font;
         }
      }
      // SAFETY: as above, with the caller's name.
      unsafe { original(class, selector, name, size) }
   }

   if ORIGINAL.load(Ordering::Acquire).is_null() {
      // SAFETY: UIFont is the class the method is on, and the replacement
      // matches `fontWithName:size:`'s signature.
      unsafe {
         let class = objc_getClass(c"UIFont".as_ptr());
         let method = class_getClassMethod(class, sel_registerName(c"fontWithName:size:".as_ptr()));
         if method.is_null() {
            return;
         }
         let original = method_setImplementation(method, font_with_name as *mut c_void);
         ORIGINAL.store(original, Ordering::Release);
      }
   }
}

/// Android resolves fonts through Discord's own font cache, which a theme
/// cannot reach yet, so a theme's font files do nothing here.
#[cfg(target_os = "android")]
pub const fn install() {}

/// Loads `path` into this process's font system.
#[cfg(target_os = "ios")]
fn register(path: &Path) -> bool {
   use std::{
      ffi::c_void,
      ptr,
   };

   type Id = *mut c_void;

   #[link(name = "CoreFoundation", kind = "framework")]
   unsafe extern "C" {
      fn CFURLCreateFromFileSystemRepresentation(
         allocator: Id,
         bytes: *const u8,
         len: isize,
         is_dir: u8,
      ) -> Id;
      fn CFRelease(object: Id);
   }

   #[link(name = "CoreText", kind = "framework")]
   unsafe extern "C" {
      fn CTFontManagerRegisterFontsForURL(url: Id, scope: i32, error: *mut Id) -> bool;
   }

   /// Registers for this process only, not the whole system.
   const PROCESS: i32 = 1;

   let bytes = path.as_os_str().as_encoded_bytes();
   let Ok(len) = isize::try_from(bytes.len()) else {
      return false;
   };
   // SAFETY: CFURL copies the path bytes during the call, and the URL is
   // released after CoreText has registered it.
   unsafe {
      let url = CFURLCreateFromFileSystemRepresentation(ptr::null_mut(), bytes.as_ptr(), len, 0);
      if url.is_null() {
         return false;
      }
      let registered = CTFontManagerRegisterFontsForURL(url, PROCESS, ptr::null_mut());
      CFRelease(url);
      registered
   }
}

/// Android resolves fonts through Discord's own font cache, which a theme
/// cannot reach yet, so a theme's font files do nothing here.
#[cfg(target_os = "android")]
const fn register(_path: &Path) -> bool {
   false
}
