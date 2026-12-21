//! Icon packs for Desktop Phoenix: a folder of images and a manifest, in the
//! same format phones use. A pack names Phoenix icons, and the asset loader
//! answers with the pack's picture instead of Discord's own.

use std::{
   collections::BTreeMap,
   path::{
      Path,
      PathBuf,
   },
   sync::{
      LazyLock,
      Mutex,
      OnceLock,
      PoisonError,
      RwLock,
      atomic::{
         AtomicU64,
         Ordering,
      },
   },
};

use base64::{
   Engine,
   engine::general_purpose::STANDARD,
};
use phoenix_themes::icon_packs::{
   self as shared,
   MAX_DATA,
   Pack,
   has_scheme,
};

/// Prefix of the asset paths that draw pack icons.
pub const PACK: &str = "sunbird/icons/pack/";
/// The size an embedded picture is drawn at, in points.
const SIZE: f64 = 24.0;

/// The pack showing, by Phoenix icon name, as SVG source ready to draw.
static ICONS: LazyLock<RwLock<BTreeMap<String, Vec<u8>>>> =
   LazyLock::new(|| RwLock::new(BTreeMap::new()));

/// Asset path per pack icon, leaked so `Svg::path` keeps a `&'static str`.
static PATHS: LazyLock<RwLock<BTreeMap<String, &'static str>>> =
   LazyLock::new(|| RwLock::new(BTreeMap::new()));

/// Every pack found, in folder order.
static PACKS: Mutex<Vec<Pack>> = Mutex::new(Vec::new());

/// The folder of the pack showing.
static SHOWING: Mutex<Option<String>> = Mutex::new(None);

/// The Sunbird home the packs live in, from the loader's start.
static HOME: OnceLock<PathBuf> = OnceLock::new();

/// One pack mutation at a time: the settings page runs each in its own worker,
/// and overlapping reloads could publish another's selection.
static MUTATIONS: Mutex<()> = Mutex::new(());

fn mutate<T>(change: impl FnOnce() -> T) -> T {
   let _guard = MUTATIONS.lock().unwrap_or_else(PoisonError::into_inner);
   change()
}

/// Bumped for each load. GPUI caches an asset by path, so a switched pack's
/// icons get new paths instead of the old pack's cached bytes.
static GENERATION: AtomicU64 = AtomicU64::new(0);

/// The Sunbird home, once the loader started in it.
fn home() -> Result<&'static Path, String> {
   HOME
      .get()
      .map(PathBuf::as_path)
      .ok_or_else(|| "Sunbird has no home yet".to_owned())
}

/// Every pack found, in folder order.
pub fn packs() -> Vec<Pack> {
   PACKS
      .lock()
      .unwrap_or_else(PoisonError::into_inner)
      .clone()
}

/// The folder of the pack showing, if one is.
pub fn showing() -> Option<String> {
   SHOWING
      .lock()
      .unwrap_or_else(PoisonError::into_inner)
      .clone()
}

/// Loads every pack, then the one `icons.json` names.
pub fn load(home: &Path) {
   let _ = HOME.set(home.to_path_buf());
   let found = shared::find(home, |path, value| {
      resolve(path, value).and_then(|bytes| String::from_utf8(drawable(bytes)).ok())
   });
   *PACKS.lock().unwrap_or_else(PoisonError::into_inner) = found.packs;

   let active = shared::active(home).filter(|name| found.manifests.contains_key(name));
   let mut icons = BTreeMap::new();
   if let Some((path, manifest)) = active.as_ref().and_then(|name| found.manifests.get(name)) {
      for (key, value) in &manifest.icons {
         if let Some(icon) = resolve(path, value) {
            icons
               .entry(phoenix_themes::icon_name(key))
               .or_insert_with(|| drawable(icon));
         }
      }
   }
   *ICONS.write().unwrap_or_else(PoisonError::into_inner) = icons;
   *SHOWING.lock().unwrap_or_else(PoisonError::into_inner) = active;
   PATHS
      .write()
      .unwrap_or_else(PoisonError::into_inner)
      .clear();
   GENERATION.fetch_add(1, Ordering::Relaxed);
}

/// Makes pack `folder` the showing one, or Discord's own icons for `None`.
pub fn set_active(folder: Option<&str>) -> Result<(), String> {
   let home = home()?;
   mutate(|| {
      shared::set_active(home, folder)?;
      load(home);
      Ok(())
   })
}

/// Saves `manifest` as a pack named after it or `hint`, replacing that pack,
/// and returns its name.
pub fn install(hint: &str, manifest: &[u8]) -> Result<String, String> {
   let home = home()?;
   mutate(|| {
      let name = shared::install(home, hint, manifest)?;
      load(home);
      Ok(name)
   })
}

/// Deletes pack `folder` and turns it off.
pub fn remove(folder: &str) -> Result<(), String> {
   let home = home()?;
   mutate(|| {
      shared::uninstall(home, folder)?;
      let saved = if shared::active(home).as_deref() == Some(folder) {
         shared::set_active(home, None)
      } else {
         Ok(())
      };
      // The pack is gone from disk either way, so the loaded state follows.
      load(home);
      saved
   })
}

/// The active pack's picture for Phoenix icon `name`, as SVG source.
pub fn icon(name: &str) -> Option<Vec<u8>> {
   ICONS
      .read()
      .unwrap_or_else(PoisonError::into_inner)
      .get(name)
      .cloned()
}

/// The asset path that draws pack icon `name`, if the pack has it.
pub fn path(name: &str) -> Option<&'static str> {
   if !ICONS
      .read()
      .unwrap_or_else(PoisonError::into_inner)
      .contains_key(name)
   {
      return None;
   }
   let generation = GENERATION.load(Ordering::Relaxed);
   let mut paths = PATHS.write().unwrap_or_else(PoisonError::into_inner);
   Some(*paths.entry(name.to_owned()).or_insert_with(|| {
      Box::leak(format!("{PACK}{generation}/{name}").into_boxed_str())
   }))
}

/// `bytes` as SVG source: as they are if already SVG, else a picture embedded
/// in an SVG, which is what GPUI's `Svg` draws.
fn drawable(bytes: Vec<u8>) -> Vec<u8> {
   let text = bytes.starts_with(b"<svg") || bytes.starts_with(b"<?xml");
   if text {
      return bytes;
   }
   let mime = if bytes.starts_with(&[0x89, b'P', b'N', b'G']) {
      "image/png"
   } else if bytes.starts_with(&[0xFF, 0xD8]) {
      "image/jpeg"
   } else if bytes.starts_with(b"RIFF") {
      "image/webp"
   } else {
      return bytes;
   };
   format!(
      "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{SIZE}\" height=\"{SIZE}\" \
       viewBox=\"0 0 {SIZE} {SIZE}\"><image width=\"{SIZE}\" height=\"{SIZE}\" \
       href=\"data:{mime};base64,{}\"/></svg>",
      STANDARD.encode(bytes)
   )
   .into_bytes()
}

/// A manifest value as bytes, or `None` when it breaks the pack rules.
fn resolve(pack: &Path, value: &str) -> Option<Vec<u8>> {
   if value.len() > MAX_DATA {
      return None;
   }
   if let Some(data) = value.strip_prefix("data:") {
      let (_, encoded) = data.split_once(',')?;
      return STANDARD.decode(encoded).ok();
   }
   if value.is_empty() || value.starts_with('/') || has_scheme(value) {
      return None;
   }
   shared::read_capped(&shared::inside(pack, value)?)
}

#[cfg(test)]
mod tests {
   use super::drawable;

   #[test]
   fn a_picture_is_embedded_and_svg_is_kept() {
      let svg = b"<svg xmlns=\"http://www.w3.org/2000/svg\"/>".to_vec();
      assert_eq!(drawable(svg.clone()), svg);
      let png = vec![0x89, b'P', b'N', b'G', 1, 2, 3];
      let wrapped = String::from_utf8(drawable(png)).unwrap();
      assert!(wrapped.contains("image/png;base64,"));
      assert!(wrapped.starts_with("<svg"));
   }
}
