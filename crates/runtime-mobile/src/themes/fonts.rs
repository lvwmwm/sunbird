//! The fonts a theme's `@font-face` rules name, loaded and swapped in by
//! family.

use std::path::Path;

use phoenix_themes::{
   ThemeConfig,
   ThemeSpec,
   elements::{
      Src,
   },
};

/// The family swaps the theme showing asks for: the family it names, then the
/// one the platform resolves it as.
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
