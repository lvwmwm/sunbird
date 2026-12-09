//! The `ObjC` method table of a Mach-O image, for naming what a mirror can
//! swap.
//!
//! Class names and selectors are the one large seam surface that is already
//! named in the binary, so a runtime can address a method as
//! `Class.selector:` instead of an address.

use phoenix_hook::image::Image;

use crate::{
   Found,
   file::{
      MachOFile,
      Section,
   },
};

/// One instance method of a class.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Method {
   pub class:    String,
   pub selector: String,
   pub imp:      usize,
}

/// Every instance method reachable from `file`'s `ObjC` class list.
pub fn methods(file: &MachOFile<'_>) -> Found<Vec<Method>> {
   let image = &file.image;
   let classlist = section(file, "__objc_classlist").ok_or("no __objc_classlist")?;
   let mut methods = Vec::new();
   for index in 0..classlist.size / 8 {
      let Some(class) = image.read_usize(classlist.addr + index * 8) else {
         continue;
      };
      if class == 0 {
         continue;
      }
      // class_t's fifth word is class_ro_t with low flag bits.
      let Some(ro) = image.read_usize(class + 32).map(|data| data & !7) else {
         continue;
      };
      let Some(class) = image.read_usize(ro + 24).and_then(|name| string(image, name)) else {
         continue;
      };
      let Some(list) = image.read_usize(ro + 32) else {
         continue;
      };
      if list == 0 {
         continue;
      }
      let (Some(flags), Some(count)) = (image.read_u32(list), image.read_u32(list + 4)) else {
         continue;
      };
      let entsize = usize::try_from(flags & 0xFFFC).unwrap_or(0);
      let relative = flags & 0x8000_0000 != 0;
      if !matches!(entsize, 12 | 24) {
         continue;
      }
      for entry in 0..count {
         let entry = list + 8 + entry as usize * entsize;
         let (selector, imp) = if relative {
            let (Some(name), Some(imp)) = (image.read_u32(entry), image.read_u32(entry + 8)) else {
               continue;
            };
            let (Ok(name), Ok(imp)) = (isize::try_from(name.cast_signed()), isize::try_from(imp.cast_signed())) else {
               continue;
            };
            let Some(selector) = image
               .read_usize(entry.wrapping_add_signed(name))
               .and_then(|selector| string(image, selector))
            else {
               continue;
            };
            (selector, (entry + 8).wrapping_add_signed(imp))
         } else {
            let (Some(selector), Some(imp)) = (image.read_usize(entry), image.read_usize(entry + 16)) else {
               continue;
            };
            let Some(selector) = string(image, selector) else {
               continue;
            };
            (selector, imp)
         };
         methods.push(Method {
            class: class.clone(),
            selector,
            imp,
         });
      }
   }
   Ok(methods)
}

/// The section named `name`.
fn section<'a>(file: &'a MachOFile<'_>, name: &str) -> Option<&'a Section> {
   file.sections()
      .iter()
      .find(|section| section.name == name)
}

/// The NUL-terminated string at `at`.
fn string(image: &Image<'_>, at: usize) -> Option<String> {
   let mut bytes = Vec::new();
   for index in 0..512 {
      let byte = *image.read(at.checked_add(index)?, 1)?.first()?;
      if byte == 0 {
         return Some(String::from_utf8_lossy(&bytes).into_owned());
      }
      bytes.push(byte);
   }
   None
}

#[cfg(test)]
mod tests {
   use super::{
      MachOFile,
      methods,
   };

   /// `PHOENIX_FAT_CLIENT=<PhoenixFatClient> cargo test -p phoenix-sigs --features file -- --ignored`
   #[test]
   #[ignore = "needs a PhoenixFatClient binary"]
   fn names_every_method() {
      let path = std::env::var("PHOENIX_FAT_CLIENT").unwrap();
      let data = std::fs::read(path).unwrap();
      let file = MachOFile::parse("PhoenixFatClient", &data).unwrap();
      let methods = methods(&file).unwrap();
      assert_ne!(methods.len(), 0);
      assert!(
         methods
            .iter()
            .all(|method| !method.class.is_empty() && !method.selector.is_empty())
      );
   }
}
