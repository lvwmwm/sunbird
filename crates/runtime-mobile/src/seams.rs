//! Named ObjC method seams in Phoenix's own image.
//!
//! The ObjC runtime keeps method tables in writable memory, so swapping an
//! implementation is a data write: it works on a jailed device, where text
//! cannot be patched. Each seam is addressed by `Class.selector`, the names
//! already in the binary.

use std::{
   collections::HashMap,
   ffi::{
      CStr,
      c_char,
      c_void,
   },
   ptr,
   sync::{
      Mutex,
      OnceLock,
      PoisonError,
   },
};

use phoenix_hook::{
   dispatch::{
      Dispatch,
      Enter,
      Leave,
   },
   image::Image,
};
use rquickjs::{
   Ctx,
   Exception,
   Function,
   Object,
};

/// An ObjC class object.
type Class = *mut c_void;
/// An ObjC method.
type Method = *mut c_void;
/// An ObjC selector.
type Sel = *mut c_void;

#[link(name = "objc")]
unsafe extern "C" {
   fn objc_getClassList(buffer: *mut Class, count: i32) -> i32;
   fn class_getImageName(class: Class) -> *const c_char;
   fn class_getName(class: Class) -> *const c_char;
   fn class_copyMethodList(class: Class, count: *mut u32) -> *mut Method;
   fn method_getName(method: Method) -> Sel;
   fn sel_getName(selector: Sel) -> *const c_char;
   fn method_getImplementation(method: Method) -> usize;
   fn method_getTypeEncoding(method: Method) -> *const c_char;
   fn method_setImplementation(method: Method, imp: usize) -> usize;
}

/// The image every seam is taken from.
const IMAGE: &str = "PhoenixFatClient";

/// A recorded method.
struct Seam {
   method:   usize,
   original: usize,
   /// The ObjC type encoding, `v24@0:8@16` style.
   types:    String,
}

/// Phoenix's methods by `Class.selector`, filled once after the image loads.
static SEAMS: OnceLock<Mutex<Vec<(String, Seam)>>> = OnceLock::new();

/// A hooked site, by name.
#[derive(Clone, Copy, Debug)]
pub struct Site {
   pub site: usize,
   pub slot: usize,
   /// What the site's owner stored with it.
   pub aux:  u64,
}

/// The site table the patcher left at the end of the stub pool.
static SITES: OnceLock<HashMap<u64, Site>> = OnceLock::new();

/// The site named `name`, if the patcher hooked it.
pub fn site(name: &str) -> Option<Site> {
   SITES
      .get_or_init(|| read_sites().unwrap_or_default())
      .get(&phoenix_hook::relocate::site_hash(name))
      .copied()
}

/// Reads `[entries][count][magic]` from the end of the executable padding,
/// the lowest executable segment, where the patcher writes it.
fn read_sites() -> Option<HashMap<u64, Site>> {
   let image = &phoenix_runtime::state()?.image;
   let padding = image
      .segments
      .iter()
      .filter(|segment| segment.executable)
      .min_by_key(|segment| segment.addr)?;
   let end = padding.addr.checked_add(padding.bytes.len())?;
   let word = |at: usize| -> Option<u64> {
      let from = at.checked_sub(padding.addr)?;
      let bytes = padding.bytes.get(from..from + 8)?;
      Some(u64::from_le_bytes(bytes.try_into().ok()?))
   };
   if word(end.checked_sub(8)?)? != phoenix_hook::relocate::SITES_MAGIC {
      return None;
   }
   let count = usize::try_from(word(end.checked_sub(16)?)?).ok()?;
   let start = end
      .checked_sub(16)?
      .checked_sub(count.checked_mul(phoenix_hook::relocate::SITE_SIZE)?)?;
   let mut sites = HashMap::new();
   for index in 0..count {
      let at = start + index * phoenix_hook::relocate::SITE_SIZE;
      let (Some(hash), Some(site), Some(slot), Some(aux)) = (
         word(at),
         word(at + 8),
         word(at + 16),
         word(at + 24),
      ) else {
         continue;
      };
      let (Ok(site), Ok(slot)) = (usize::try_from(site), usize::try_from(slot)) else {
         continue;
      };
      // Entries are offsets from the padding's end, which is `end` here.
      sites.insert(
         hash,
         Site {
            site: end.wrapping_add(site),
            slot: end.wrapping_add(slot),
            aux,
         },
      );
   }
   Some(sites)
}

/// The dispatch stubs this process installed handlers in.
static HANDLERS: Mutex<Dispatch> = Mutex::new(Dispatch::new());

/// Installs `handler` in the dispatch stub at `site`, returning the one it
/// held.
pub fn install_dispatch(
   image: &Image<'static>,
   site: usize,
   enter: Enter,
   leave: Leave,
) -> Result<[usize; 2], phoenix_hook::Error> {
   let mut handlers = HANDLERS.lock().unwrap_or_else(PoisonError::into_inner);
   // SAFETY: the stub calls the handlers with its context ABI, and both
   // accept it.
   unsafe { handlers.install(image, site, enter, leave) }
}

/// Records every method of Phoenix's ObjC classes, once.
pub fn install() {
   let seams = enumerate()
      .into_iter()
      .map(|(id, method)| {
         // SAFETY: the method belongs to a live class in this process, and
         // the runtime may have no type encoding for it.
         let method_ptr = method as Method;
         let (original, types) = unsafe {
            let types = method_getTypeEncoding(method_ptr);
            (
               method_getImplementation(method_ptr),
               if types.is_null() {
                  String::new()
               } else {
                  CStr::from_ptr(types).to_string_lossy().into_owned()
               },
            )
         };
         (
            id,
            Seam {
               method,
               original,
               types: types.to_string_lossy().into_owned(),
            },
         )
      })
      .collect::<Vec<_>>();
   log::info!("seams: {} named ObjC methods in Phoenix", seams.len());
   for (id, ..) in seams.iter().take(8) {
      log::info!("seams: {id}");
   }
   let _ = SEAMS.set(Mutex::new(seams));
}

/// Every seam's id.
pub fn names() -> Vec<String> {
   SEAMS
      .get()
      .map(|seams| {
         seams
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .map(|(id, ..)| id.clone())
            .collect()
      })
      .unwrap_or_default()
}

/// Points the seam `id` at `imp`, returning the implementation it had, or
/// `None` when there is no such seam.
pub fn replace(id: &str, imp: usize) -> Option<usize> {
   let seams = SEAMS.get()?.lock().ok()?;
   let (_, seam) = seams.iter().find(|(name, _)| name == id)?;
   // SAFETY: the method belongs to a live class in this process.
   Some(unsafe { method_setImplementation(seam.method as Method, imp) })
}

/// The implementation the seam `id` has now.
pub fn at(id: &str) -> Option<usize> {
   let seams = SEAMS.get()?.lock().ok()?;
   let (_, seam) = seams.iter().find(|(name, _)| name == id)?;
   // SAFETY: the method belongs to a live class in this process.
   Some(unsafe { method_getImplementation(seam.method as Method) })
}

/// The ObjC type encoding of the seam `id`.
pub fn types(id: &str) -> Option<String> {
   let seams = SEAMS.get()?.lock().ok()?;
   Some(seams.iter().find(|(name, _)| name == id)?.1.types.clone())
}

/// Puts the seam `id` back to the implementation it had when recorded,
/// returning the one it had.
pub fn restore(id: &str) -> Option<usize> {
   let original = {
      let seams = SEAMS.get()?.lock().ok()?;
      seams.iter().find(|(name, _)| name == id)?.1.original
   };
   replace(id, original)
}

/// Adds `phoenix.seams` to the console prompt: every named method, and a
/// replace by id that returns the implementation it had.
pub fn add_console<'js>(ctx: &Ctx<'js>, phoenix: &Object<'js>) -> rquickjs::Result<()> {
   let seams = Object::new(ctx.clone())?;
   seams.set("list", Function::new(ctx.clone(), names)?)?;
   seams.set(
      "at",
      Function::new(ctx.clone(), |id: String| at(&id).map(|imp| imp as u64))?,
   )?;
   seams.set(
      "restore",
      Function::new(ctx.clone(), |id: String| restore(&id).map(|imp| imp as u64))?,
   )?;
   seams.set(
      "type",
      Function::new(ctx.clone(), |id: String| types(&id))?,
   )?;
   let local = ctx.clone();
   seams.set(
      "replace",
      Function::new(
         ctx.clone(),
         move |id: String, imp: u64| -> rquickjs::Result<u64> {
            let at = usize::try_from(imp)
               .ok()
               .filter(|&at| at != 0)
               .ok_or_else(|| Exception::throw_type(&local, "replace: bad address"))?;
            replace(&id, at)
               .map(|previous| previous as u64)
               .ok_or_else(|| Exception::throw_type(&local, &format!("replace: no seam {id}")))
         },
      )?,
   )?;
   phoenix.set("seams", seams)?;
   Ok(())
}

fn enumerate() -> Vec<(String, usize)> {
   // SAFETY: a null buffer with no count only asks for the number.
   let count = unsafe { objc_getClassList(ptr::null_mut(), 0) };
   if count <= 0 {
      return Vec::new();
   }
   // Classes can be registered meanwhile, so keep slack and clamp the result.
   let mut classes = vec![ptr::null_mut(); usize::try_from(count).unwrap_or(0) + 64];
   // SAFETY: the buffer holds at least `count` class pointers.
   let count = unsafe {
      objc_getClassList(
         classes.as_mut_ptr(),
         i32::try_from(classes.len()).unwrap_or(i32::MAX),
      )
   };
   if count <= 0 {
      return Vec::new();
   }
   classes.truncate(usize::try_from(count).unwrap_or(0));
   let mut seams = Vec::new();
   for class in classes {
      if !in_image(class) {
         continue;
      }
      // SAFETY: a class the runtime listed.
      let name = unsafe { class_getName(class) };
      if name.is_null() {
         continue;
      }
      // SAFETY: a NUL-terminated name.
      let name = unsafe { CStr::from_ptr(name) }.to_string_lossy();
      let mut count = 0u32;
      // SAFETY: a class the runtime listed, and the array is freed below.
      let methods = unsafe { class_copyMethodList(class, &raw mut count) };
      if methods.is_null() {
         continue;
      }
      for index in 0..count {
         // SAFETY: index is below the count the runtime wrote.
         let method = unsafe { *methods.add(usize::try_from(index).unwrap_or(0)) };
         // SAFETY: a method from the list.
         let selector = unsafe { sel_getName(method_getName(method)) };
         if selector.is_null() {
            continue;
         }
         // SAFETY: a NUL-terminated selector name.
         let selector = unsafe { CStr::from_ptr(selector) }.to_string_lossy();
         seams.push((format!("{name}.{selector}"), method as usize));
      }
      // SAFETY: class_copyMethodList returns a malloc'd array.
      unsafe { libc::free(methods.cast()) };
   }
   seams
}

/// Whether the runtime says `class` comes from Phoenix's image.
fn in_image(class: Class) -> bool {
   // SAFETY: a class the runtime listed.
   let name = unsafe { class_getImageName(class) };
   if name.is_null() {
      return false;
   }
   // SAFETY: a NUL-terminated path.
   unsafe { CStr::from_ptr(name) }
      .to_string_lossy()
      .contains(IMAGE)
}
