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

/// The font names the hooks were asked for since the theme changed, by kind,
/// so the theme page can show what Discord wants.
static ASKED: Mutex<Vec<String>> = Mutex::new(Vec::new());

#[cfg(target_os = "ios")]
std::thread_local! {
   /// Set while a replacement font is made, so the hooks do not recurse.
   static REPLACING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Replaces the aliases with `aliases`.
pub fn set_aliases(aliases: Vec<(String, String)>) {
   let active = !aliases.is_empty();
   *ALIASES.lock().unwrap_or_else(PoisonError::into_inner) = aliases;
   ACTIVE.store(active, Ordering::Relaxed);
   ASKED
      .lock()
      .unwrap_or_else(PoisonError::into_inner)
      .clear();
}

/// The font names the hooks were asked for, newest last.
pub fn asked() -> Vec<String> {
   ASKED.lock().unwrap_or_else(PoisonError::into_inner).clone()
}

/// Records one requested font, keeping the list short.
#[cfg(target_os = "ios")]
fn note(kind: &str, name: &str) {
   let mut asked = ASKED.lock().unwrap_or_else(PoisonError::into_inner);
   let line = format!("{kind} {name}");
   if asked.len() < 12 && !asked.contains(&line) {
      asked.push(line);
   }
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
      fn method_setImplementation(method: *mut c_void, imp: *mut c_void) -> *mut c_void;
   }

   /// `+[UIFont fontWithName:size:]` and `+[UIFont fontWithDescriptor:size:]`
   /// as they were before the hook.
   static NAMED: AtomicPtr<c_void> = AtomicPtr::new(ptr::null_mut());
   static DESCRIBED: AtomicPtr<c_void> = AtomicPtr::new(ptr::null_mut());
   static SYSTEM: AtomicPtr<c_void> = AtomicPtr::new(ptr::null_mut());
   static WEIGHTED: AtomicPtr<c_void> = AtomicPtr::new(ptr::null_mut());

   /// `objc_msgSend` cast to one method's exact signature.
   macro_rules! send {
      ($name:ident ($($arg:ident: $ty:ty),* $(,)?) -> $ret:ty) => {
         /// # Safety
         ///
         /// `object` is nil or responds to `selector` with this signature.
         unsafe fn $name(object: Id, selector: Sel $(, $arg: $ty)*) -> $ret {
            // SAFETY: the caller matches the method's signature.
            unsafe {
               let send: unsafe extern "C" fn(Id, Sel $(, $ty)*) -> $ret =
                  mem::transmute(objc_msgSend as unsafe extern "C" fn());
               send(object, selector $(, $arg)*)
            }
         }
      };
   }
   send!(send() -> Id);
   send!(send_text(text: *const c_char) -> Id);
   send!(send_one(arg: Id) -> Id);
   send!(send_two(arg: Id, size: f64) -> Id);
   send!(send_weight(size: f64, weight: f64) -> Id);
   send!(send_bool(arg: Id) -> bool);
   send!(send_cstr() -> *const c_char);

   fn class(name: &CStr) -> Id {
      // SAFETY: a lookup by NUL-terminated name, nil when missing.
      unsafe { objc_getClass(name.as_ptr()) }
   }

   fn sel(name: &CStr) -> Sel {
      // SAFETY: registers or finds a selector by NUL-terminated name.
      unsafe { sel_registerName(name.as_ptr()) }
   }

   /// The NSString for `text`.
   fn string(text: &str) -> Option<Id> {
      let text = CString::new(text).ok()?;
      // SAFETY: NSString's `stringWithUTF8String:` copies the C string.
      Some(unsafe { send_text(class(c"NSString"), sel(c"stringWithUTF8String:"), text.as_ptr()) })
   }

   /// `object`'s name resolved through the theme, as an NSString.
   ///
   /// # Safety
   ///
   /// `object` is an NSString or nil.
   unsafe fn resolved(object: Id) -> Option<Id> {
      let requested = unsafe { text_of(object) }?;
      note("name", &requested);
      string(&resolve_requested(&requested)?)
   }

   /// `object` as text, when it is an NSString.
   ///
   /// # Safety
   ///
   /// `object` is an ObjC object or nil.
   unsafe fn text_of(object: Id) -> Option<String> {
      // SAFETY: `isKindOfClass:` on any object is safe, and the class is
      // NSString's.
      if object.is_null()
         || !unsafe { send_bool(object, sel(c"isKindOfClass:"), class(c"NSString")) }
      {
         return None;
      }
      // SAFETY: an NSString's `UTF8String` is NUL-terminated for its lifetime.
      let at = unsafe { send_cstr(object, sel(c"UTF8String")) };
      if at.is_null() {
         return None;
      }
      // SAFETY: as above.
      unsafe { CStr::from_ptr(at) }
         .to_str()
         .ok()
         .map(str::to_owned)
   }

   /// The theme's family for Discord's own font, if it has one.
   fn default_replacement() -> Option<Id> {
      let requested = {
         let aliases = ALIASES.lock().unwrap_or_else(PoisonError::into_inner);
         aliases
            .iter()
            .find(|(from, _)| normalized(from) == "ggsans")
            .or_else(|| aliases.first())
            .map(|(from, _)| from.clone())?
      };
      string(&resolve_requested(&requested)?)
   }

   /// `+[UIFont fontWithName:size:]` with the recursion guard held.
   fn make(name: Id, size: f64) -> Id {
      REPLACING.with(|flag| flag.set(true));
      // SAFETY: UIFont's `fontWithName:size:` takes an NSString and a size.
      let font = unsafe { send_two(class(c"UIFont"), sel(c"fontWithName:size:"), name, size) };
      REPLACING.with(|flag| flag.set(false));
      font
   }

   unsafe extern "C" fn font_with_name(class: Id, selector: Sel, name: Id, size: f64) -> Id {
      let original = NAMED.load(Ordering::Acquire);
      if original.is_null() {
         return ptr::null_mut();
      }
      // SAFETY: the selector's signature is `fontWithName:size:`, and the
      // stored pointer is its original implementation.
      let original: unsafe extern "C" fn(Id, Sel, Id, f64) -> Id =
         unsafe { mem::transmute(original) };
      // SAFETY: as above, with the name the theme swaps it for.
      if !REPLACING.with(std::cell::Cell::get)
         && let Some(renamed) = unsafe { resolved(name) }
      {
         let font = make(renamed, size);
         if !font.is_null() {
            return font;
         }
      }
      // SAFETY: as above, with the caller's name.
      unsafe { original(class, selector, name, size) }
   }

   unsafe extern "C" fn font_with_descriptor(
      class: Id,
      selector: Sel,
      descriptor: Id,
      size: f64,
   ) -> Id {
      let original = DESCRIBED.load(Ordering::Acquire);
      if original.is_null() {
         return ptr::null_mut();
      }
      // SAFETY: the selector's signature is `fontWithDescriptor:size:`, and
      // the stored pointer is its original implementation.
      let original: unsafe extern "C" fn(Id, Sel, Id, f64) -> Id =
         unsafe { mem::transmute(original) };
      // SAFETY: the descriptor is a UIFontDescriptor or nil.
      if let Some(renamed) = unsafe { renamed_descriptor(descriptor, size) } {
         let font = unsafe { original(class, selector, renamed, size) };
         if !font.is_null() {
            return font;
         }
      }
      // SAFETY: as above, with the caller's descriptor.
      unsafe { original(class, selector, descriptor, size) }
   }

   unsafe extern "C" fn system_font(class: Id, selector: Sel, size: f64) -> Id {
      note("system", &format!("{size}"));
      let original = SYSTEM.load(Ordering::Acquire);
      if original.is_null() {
         return ptr::null_mut();
      }
      // SAFETY: the selector's signature is `systemFontOfSize:`, and the
      // stored pointer is its original implementation.
      let original: unsafe extern "C" fn(Id, Sel, f64) -> Id = unsafe { mem::transmute(original) };
      if !REPLACING.with(std::cell::Cell::get)
         && let Some(name) = default_replacement()
      {
         let font = make(name, size);
         if !font.is_null() {
            return font;
         }
      }
      // SAFETY: as above, with the caller's size.
      unsafe { original(class, selector, size) }
   }

   unsafe extern "C" fn weighted_font(class: Id, selector: Sel, size: f64, weight: f64) -> Id {
      note("weighted", &format!("{size} {weight}"));
      let original = WEIGHTED.load(Ordering::Acquire);
      if original.is_null() {
         return ptr::null_mut();
      }
      // SAFETY: the selector's signature is `systemFontOfSize:weight:`, and
      // the stored pointer is its original implementation.
      let original: unsafe extern "C" fn(Id, Sel, f64, f64) -> Id =
         unsafe { mem::transmute(original) };
      if !REPLACING.with(std::cell::Cell::get)
         && let Some(name) = default_replacement()
      {
         let font = make(name, size);
         if !font.is_null() {
            return font;
         }
      }
      // SAFETY: as above, with the caller's size and weight.
      unsafe { original(class, selector, size, weight) }
   }

   /// `descriptor` with its font name resolved, when the theme renames it.
   ///
   /// # Safety
   ///
   /// `descriptor` is a UIFontDescriptor or nil.
   unsafe fn renamed_descriptor(descriptor: Id, size: f64) -> Option<Id> {
      // SAFETY: `isKindOfClass:` on any object is safe, and the class is
      // UIFontDescriptor's.
      if descriptor.is_null()
         || !unsafe { send_bool(descriptor, sel(c"isKindOfClass:"), class(c"UIFontDescriptor")) }
      {
         return None;
      }
      let key = string("NSFontNameAttribute")?;
      // SAFETY: `objectForKey:` reads the descriptor's attributes.
      let name = unsafe { send_one(descriptor, sel(c"objectForKey:"), key) };
      if let Some(name) = unsafe { text_of(name) } {
         note("desc", &name);
      }
      let renamed = unsafe { resolved(name) }?;
      // SAFETY: an instance method with these argument types.
      let descriptor = unsafe { send_two(descriptor, sel(c"fontDescriptorWithName:size:"), renamed, size) };
      (!descriptor.is_null()).then_some(descriptor)
   }

   /// Swaps `selector` of UIFont for `hook`, keeping the original.
   ///
   /// # Safety
   ///
   /// `hook` matches `selector`'s signature, and `original` is empty.
   unsafe fn install_method(selector: &CStr, hook: *mut c_void, original: &AtomicPtr<c_void>) {
      // SAFETY: UIFont is the class the method is on, and the caller matches
      // its signature.
      unsafe {
         let class = class(c"UIFont");
         if class.is_null() {
            return;
         }
         let method = class_getClassMethod(class, sel(selector));
         if method.is_null() {
            return;
         }
         original.store(method_setImplementation(method, hook), Ordering::Release);
      }
   }

   if NAMED.load(Ordering::Acquire).is_null() {
      // SAFETY: each hook has its selector's signature.
      unsafe {
         install_method(c"fontWithName:size:", font_with_name as *mut c_void, &NAMED);
         install_method(
            c"fontWithDescriptor:size:",
            font_with_descriptor as *mut c_void,
            &DESCRIBED,
         );
         install_method(c"systemFontOfSize:", system_font as *mut c_void, &SYSTEM);
         install_method(
            c"systemFontOfSize:weight:",
            weighted_font as *mut c_void,
            &WEIGHTED,
         );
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
