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

/// Longest accepted icon, as on phones.
const MAX_DATA: usize = 128 * 1024;
const CONFIG: &str = "icons.json";
const MANIFEST: &str = "manifest.json";
/// Prefix of the asset paths that draw pack icons.
pub const PACK: &str = "sunbird/icons/pack/";
/// The size an embedded picture is drawn at, in points.
const SIZE: f64 = 24.0;

#[derive(serde::Deserialize)]
struct Manifest {
   #[serde(default)]
   name:        String,
   #[serde(default)]
   description: String,
   #[serde(default)]
   author:      String,
   #[serde(default)]
   version:     String,
   #[serde(default)]
   icons:       BTreeMap<String, String>,
}

#[derive(Default, serde::Deserialize, serde::Serialize)]
struct Config {
   active: Option<String>,
}

/// One installed pack, as the settings page lists it.
#[derive(Clone)]
pub struct Pack {
   pub folder:      String,
   pub name:        String,
   pub description: String,
   pub author:      String,
   pub version:     String,
   pub icons:       usize,
   /// One icon of the pack, as the card's picture.
   pub preview:     Option<String>,
}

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
   let root = home.join("icon-packs");
   let found = std::fs::read_dir(&root)
      .into_iter()
      .flatten()
      .flatten()
      .filter_map(|entry| {
         let path = entry.path();
         path.is_dir().then_some(path)
      })
      .collect::<Vec<PathBuf>>();
   let mut packs = Vec::new();
   let mut manifests = BTreeMap::new();
   for path in found {
      let Some(folder) = path.file_name().and_then(std::ffi::OsStr::to_str) else {
         continue;
      };
      let Ok(bytes) = std::fs::read(path.join(MANIFEST)) else {
         continue;
      };
      let Ok(manifest) = serde_json::from_slice::<Manifest>(&bytes) else {
         log::warn!("icon packs: {folder} has no readable {MANIFEST}");
         continue;
      };
      packs.push(Pack {
         folder:      folder.to_owned(),
         name:        if manifest.name.is_empty() {
            folder.to_owned()
         } else {
            manifest.name.clone()
         },
         description: manifest.description.clone(),
         author:      manifest.author.clone(),
         version:     manifest.version.clone(),
         icons:       manifest.icons.len(),
         preview:     manifest
            .icons
            .values()
            .find_map(|value| resolve(&path, value))
            .and_then(|bytes| String::from_utf8(drawable(bytes)).ok()),
      });
      manifests.insert(folder.to_owned(), (path, manifest));
   }
   packs.sort_by(|a, b| a.folder.cmp(&b.folder));
   *PACKS.lock().unwrap_or_else(PoisonError::into_inner) = packs;

   let active = active_name(home).filter(|name| manifests.contains_key(name));
   let mut icons = BTreeMap::new();
   if let Some((path, manifest)) = active.as_ref().and_then(|name| manifests.get(name)) {
      for (key, value) in &manifest.icons {
         if let Some(icon) = resolve(path, value) {
            icons
               .entry(phoenix_name(key))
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
   let config = Config {
      active: folder.map(str::to_owned),
   };
   let path = home.join(CONFIG);
   let bytes = serde_json::to_vec(&config).map_err(|err| err.to_string())?;
   std::fs::write(&path, bytes).map_err(|err| format!("Saving {}: {err}", path.display()))?;
   load(home);
   Ok(())
}

/// Saves `manifest` as a pack named after it or `hint`, replacing that pack,
/// and returns its name.
pub fn install(hint: &str, manifest: &[u8]) -> Result<String, String> {
   let home = home()?;
   let parsed: Manifest =
      serde_json::from_slice(manifest).map_err(|err| format!("Not an icon pack: {err}"))?;
   if parsed.icons.is_empty() {
      return Err("The icon pack has no icons".to_owned());
   }
   let name = if parsed.name.is_empty() {
      hint.to_owned()
   } else {
      parsed.name
   };
   let folder = slug(&name);
   if folder.is_empty() {
      return Err("The icon pack needs a name".to_owned());
   }
   let dir = home.join("icon-packs").join(&folder);
   std::fs::create_dir_all(&dir).map_err(|err| format!("Creating {}: {err}", dir.display()))?;
   let path = dir.join(MANIFEST);
   std::fs::write(&path, manifest).map_err(|err| format!("Saving {}: {err}", path.display()))?;
   load(home);
   Ok(name)
}

/// Deletes pack `folder` and turns it off.
pub fn remove(folder: &str) -> Result<(), String> {
   let home = home()?;
   let dir = home.join("icon-packs").join(folder);
   std::fs::remove_dir_all(&dir).map_err(|err| format!("Removing {}: {err}", dir.display()))?;
   if active_name(home).as_deref() == Some(folder) {
      set_active(None)?;
   } else {
      load(home);
   }
   Ok(())
}

/// A folder name from `name`: letters, digits and dashes.
fn slug(name: &str) -> String {
   let mut slug = String::new();
   let mut dash = false;
   for letter in name.chars() {
      if letter.is_ascii_alphanumeric() {
         slug.push(letter.to_ascii_lowercase());
         dash = false;
      } else if !dash && !slug.is_empty() {
         slug.push('-');
         dash = true;
      }
   }
   slug.trim_end_matches('-').to_owned()
}

fn active_name(home: &Path) -> Option<String> {
   let bytes = std::fs::read(home.join(CONFIG)).ok()?;
   serde_json::from_slice::<Config>(&bytes).ok()?.active
}

/// The Phoenix name a pack key stands for: keys already named `ic_mana_*`,
/// or a React Native name resolved the way `Svg::path` resolves it.
fn phoenix_name(key: &str) -> String {
   if key.starts_with("ic_mana_") {
      key.to_owned()
   } else {
      crate::icons::phoenix_name(key)
   }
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
      phoenix_name,
      slug,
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

   #[test]
   fn a_pack_folder_is_slugged_from_its_name() {
      assert_eq!(slug("Solar Duotone"), "solar-duotone");
      assert_eq!(slug("  Mud's Pack!  "), "mud-s-pack");
      assert_eq!(slug("!!!"), "");
   }

   #[test]
   fn react_native_names_resolve_like_svg_paths() {
      assert_eq!(phoenix_name("AccessibilityIcon"), "ic_mana_accessibility_icon");
      assert_eq!(phoenix_name("AngleBrackets"), "ic_mana_angle_brackets");
      assert_eq!(phoenix_name("ChatPlus"), "ic_mana_chat_plus");
      assert_eq!(phoenix_name("ic_mana_chat"), "ic_mana_chat");
   }
}
