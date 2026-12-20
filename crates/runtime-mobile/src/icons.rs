//! Icon packs, following Valenced's icon rules: an icon is a packaged asset
//! name or a size-capped `data:` URL, never a network fetch.

use std::{
   collections::BTreeMap,
   path::{
      Path,
      PathBuf,
   },
   sync::{
      Mutex,
      PoisonError,
      atomic::{
         AtomicBool,
         Ordering,
      },
   },
};

use phoenix_ui_mobile::{
   Op,
   Prop,
};
use phoenix_wire::Value;

/// Longest accepted `data:` icon value, Valenced's limit.
const MAX_DATA: usize = 128 * 1024;

/// The icons of the pack showing, by Phoenix icon name.
static ICONS: Mutex<BTreeMap<String, String>> = Mutex::new(BTreeMap::new());
/// Whether the pack has any icon, so most batches skip the lock.
static ACTIVE: AtomicBool = AtomicBool::new(false);

#[derive(serde::Deserialize)]
struct Manifest {
   #[serde(default)]
   icons: BTreeMap<String, String>,
}

#[derive(Default, serde::Deserialize)]
struct Config {
   active: Option<String>,
}

/// Whether an icon pack is showing.
pub fn active() -> bool {
   ACTIVE.load(Ordering::Relaxed)
}

/// Loads the pack `icons.json` names, or the first one.
pub fn load(home: &Path) {
   let root = home.join("icon-packs");
   let chosen = active_name(home)
      .map(|name| root.join(name))
      .filter(|path| path.is_dir())
      .or_else(|| first_pack(&root));
   let mut icons = BTreeMap::new();
   if let Some(pack) = chosen
      && let Ok(bytes) = std::fs::read(pack.join("manifest.json"))
      && let Ok(manifest) = serde_json::from_slice::<Manifest>(&bytes)
   {
      for (name, value) in manifest.icons {
         if let Some(icon) = resolve(&pack, &value) {
            icons.insert(name, icon);
         }
      }
   }
   ACTIVE.store(!icons.is_empty(), Ordering::Relaxed);
   *ICONS.lock().unwrap_or_else(PoisonError::into_inner) = icons;
}

fn active_name(home: &Path) -> Option<String> {
   let bytes = std::fs::read(home.join("icons.json")).ok()?;
   serde_json::from_slice::<Config>(&bytes).ok()?.active
}

fn first_pack(root: &Path) -> Option<PathBuf> {
   std::fs::read_dir(root)
      .ok()?
      .flatten()
      .map(|entry| entry.path())
      .filter(|path| path.is_dir())
      .min()
}

/// A manifest value as the host can draw it, or `None` when it breaks
/// Valenced's rules.
fn resolve(pack: &Path, value: &str) -> Option<String> {
   if value.starts_with("data:") {
      return (value.len() <= MAX_DATA).then(|| value.to_owned());
   }
   if value.is_empty() || value.starts_with('/') || has_scheme(value) {
      return None;
   }
   let path = pack.join(value);
   #[cfg(target_os = "ios")]
   let bytes = std::fs::read(&path).ok()?;
   #[cfg(target_os = "ios")]
   {
      if bytes.len() > MAX_DATA {
         return None;
      }
      use base64::{
         Engine,
         engine::general_purpose::STANDARD,
      };
      let mime = match path.extension().and_then(std::ffi::OsStr::to_str) {
         Some("svg") => "image/svg+xml",
         Some("jpg" | "jpeg") => "image/jpeg",
         Some("gif") => "image/gif",
         Some("webp") => "image/webp",
         _ => "image/png",
      };
      Some(format!("data:{mime};base64,{}", STANDARD.encode(bytes)))
   }
   #[cfg(target_os = "android")]
   {
      if !path.is_file() {
         return None;
      }
      Some(file_uri(&path))
   }
}

/// Whether `value` starts with a URI scheme.
fn has_scheme(value: &str) -> bool {
   value.find(':').is_some_and(|at| {
      at > 0
         && value[..at]
            .chars()
            .all(|letter| letter.is_ascii_alphanumeric() || matches!(letter, '+' | '-' | '.'))
   })
}

/// `path` as a file URI, percent-encoding what a URL cannot hold.
#[cfg(target_os = "android")]
fn file_uri(path: &Path) -> String {
   use std::fmt::Write as _;

   let mut uri = String::from("file://");
   for byte in path.as_os_str().as_encoded_bytes() {
      match byte {
         b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'/' | b'-' | b'_' | b'.' | b'~' => {
            uri.push(char::from(*byte));
         },
         _ => {
            let _ = write!(uri, "%{byte:02X}");
         },
      }
   }
   uri
}

/// Swaps every `res://` icon the pack has in `ops`.
pub fn swap_icons(ops: &mut [Op]) -> bool {
   if !active() {
      return false;
   }
   let icons = ICONS.lock().unwrap_or_else(PoisonError::into_inner);
   let mut changed = false;
   for op in ops {
      let (Op::Create { props, .. } | Op::Update { props, .. }) = op else {
         continue;
      };
      for (key, value) in props.iter_mut() {
         if *key != Prop::URI {
            continue;
         }
         let Value::Str(uri) = value else {
            continue;
         };
         let Some(name) = uri.strip_prefix("res://") else {
            continue;
         };
         if let Some(icon) = icons.get(name) {
            *uri = icon.clone();
            changed = true;
         }
      }
   }
   changed
}
