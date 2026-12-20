//! Icon packs for Desktop Phoenix: a folder of images and a manifest, in the
//! same format phones use. A pack names Phoenix icons, and the asset loader
//! answers with the pack's picture instead of Discord's own.

use std::{
   collections::BTreeMap,
   path::Path,
   sync::{
      LazyLock,
      PoisonError,
      RwLock,
   },
};

use base64::{
   Engine,
   engine::general_purpose::STANDARD,
};

/// Longest accepted icon, as on phones.
const MAX_DATA: usize = 128 * 1024;
const CONFIG: &str = "icons.json";
const MANIFEST: &str = "manifest.json";
/// The size an embedded picture is drawn at, in points.
const SIZE: f64 = 24.0;

#[derive(serde::Deserialize)]
struct Manifest {
   #[serde(default)]
   icons: BTreeMap<String, String>,
}

#[derive(Default, serde::Deserialize)]
struct Config {
   active: Option<String>,
}

/// Prefix of the asset paths that draw pack icons.
pub const PACK: &str = "sunbird/icons/pack/";

/// The pack showing, by Phoenix icon name, as SVG source ready to draw.
static ICONS: LazyLock<RwLock<BTreeMap<String, Vec<u8>>>> =
   LazyLock::new(|| RwLock::new(BTreeMap::new()));

/// Asset path per pack icon, leaked so `Svg::path` keeps a `&'static str`.
static PATHS: LazyLock<RwLock<BTreeMap<String, &'static str>>> =
   LazyLock::new(|| RwLock::new(BTreeMap::new()));

/// Loads the pack `icons.json` names, if it is there.
pub fn load(home: &Path) {
   let root = home.join("icon-packs");
   let active = std::fs::read(home.join(CONFIG))
      .ok()
      .and_then(|bytes| serde_json::from_slice::<Config>(&bytes).ok())
      .and_then(|config| config.active)
      .map(|name| root.join(name))
      .filter(|path| path.is_dir());
   let mut icons = BTreeMap::new();
   if let Some(pack) = active
      && let Ok(bytes) = std::fs::read(pack.join(MANIFEST))
      && let Ok(manifest) = serde_json::from_slice::<Manifest>(&bytes)
   {
      for (name, value) in manifest.icons {
         if let Some(bytes) = resolve(&pack, &value) {
            icons.insert(name, drawable(bytes));
         }
      }
   }
   *ICONS.write().unwrap_or_else(PoisonError::into_inner) = icons;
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
   let mut paths = PATHS.write().unwrap_or_else(PoisonError::into_inner);
   Some(*paths.entry(name.to_owned()).or_insert_with(|| Box::leak(format!("{PACK}{name}").into_boxed_str())))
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
   std::fs::read(pack.join(value)).ok()
}

fn has_scheme(value: &str) -> bool {
   value.find(':').is_some_and(|at| {
      at > 0
         && value[..at]
            .chars()
            .all(|letter| letter.is_ascii_alphanumeric() || matches!(letter, '+' | '-' | '.'))
   })
}

#[cfg(test)]
mod tests {
   use super::{
      drawable,
      has_scheme,
   };

   #[test]
   fn a_picture_is_embedded_and_svg_is_kept() {
      let svg = b"<svg xmlns=\"http://www.w3.org/2000/svg\"/>".to_vec();
      assert_eq!(drawable(svg.clone()), svg);
      let png = vec![0x89, b'P', b'N', b'G', 1, 2, 3];
      let wrapped = String::from_utf8(drawable(png)).unwrap();
      assert!(wrapped.contains("image/png;base64,"));
      assert!(wrapped.starts_with("<svg"));
      assert!(has_scheme("https://x"));
      assert!(!has_scheme("icons/x.png"));
   }
}
