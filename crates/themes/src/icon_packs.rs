//! Icon pack manifests and folders, shared by the mobile and desktop
//! runtimes: a pack is a folder of pictures with a `manifest.json`, and
//! `icons.json` names the one showing.

use std::{
   collections::BTreeMap,
   path::{
      Path,
      PathBuf,
   },
};

/// Longest accepted icon value.
pub const MAX_DATA: usize = 128 * 1024;
const CONFIG: &str = "icons.json";
const MANIFEST: &str = "manifest.json";

/// A pack's manifest, as its author wrote it.
#[derive(serde::Deserialize)]
pub struct Manifest {
   #[serde(default)]
   pub name:        String,
   #[serde(default)]
   pub description: String,
   #[serde(default)]
   pub author:      String,
   #[serde(default)]
   pub version:     String,
   #[serde(default)]
   pub icons:       BTreeMap<String, String>,
}

#[derive(Default, serde::Deserialize, serde::Serialize)]
struct Config {
   active: Option<String>,
}

/// One installed pack, as the settings pages list it.
#[derive(Clone)]
pub struct Pack {
   pub folder:      String,
   pub name:        String,
   pub description: String,
   pub author:      String,
   pub version:     String,
   pub icons:       usize,
   /// One icon of the pack, as the card's picture, drawn by the caller's
   /// resolver.
   pub preview:     Option<String>,
}

/// Every pack found, with each one's folder and manifest.
pub struct Found {
   pub packs:     Vec<Pack>,
   pub manifests: BTreeMap<String, (PathBuf, Manifest)>,
}

/// Reads every pack in `home`'s icon-packs folder, `preview` turning a
/// manifest value into the card's picture.
pub fn find(home: &Path, preview: impl Fn(&Path, &str) -> Option<String>) -> Found {
   let found = std::fs::read_dir(home.join("icon-packs"))
      .into_iter()
      .flatten()
      .flatten()
      .map(|entry| entry.path())
      .filter(|path| path.is_dir())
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
            .find_map(|value| preview(&path, value)),
      });
      manifests.insert(folder.to_owned(), (path, manifest));
   }
   packs.sort_by(|a, b| a.folder.cmp(&b.folder));
   Found { packs, manifests }
}

/// The folder `icons.json` names, if any.
pub fn active(home: &Path) -> Option<String> {
   let bytes = std::fs::read(home.join(CONFIG)).ok()?;
   serde_json::from_slice::<Config>(&bytes).ok()?.active
}

/// Makes `folder` the showing pack, or none, in `icons.json`.
pub fn set_active(home: &Path, folder: Option<&str>) -> Result<(), String> {
   let config = Config {
      active: folder.map(str::to_owned),
   };
   let path = home.join(CONFIG);
   let bytes = serde_json::to_vec(&config).map_err(|err| err.to_string())?;
   std::fs::write(&path, bytes).map_err(|err| format!("Saving {}: {err}", path.display()))
}

/// Saves `manifest` as a pack named after it or `hint`, replacing that pack,
/// and returns its name.
pub fn install(home: &Path, hint: &str, manifest: &[u8]) -> Result<String, String> {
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
   Ok(name)
}

/// Deletes pack `folder` from `home`'s icon-packs folder.
pub fn uninstall(home: &Path, folder: &str) -> Result<(), String> {
   let dir = home.join("icon-packs").join(folder);
   std::fs::remove_dir_all(&dir).map_err(|err| format!("Removing {}: {err}", dir.display()))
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

/// Whether `value` names a scheme, like `https:` or `file:`, so a pack value
/// cannot reach a host or the network.
pub fn has_scheme(value: &str) -> bool {
   value.find(':').is_some_and(|at| {
      at > 0
         && value[..at]
            .chars()
            .all(|letter| letter.is_ascii_alphanumeric() || matches!(letter, '+' | '-' | '.'))
   })
}

/// `value` under `pack`, canonical, or `None` when it leaves it, through `..`
/// or a symlink.
pub fn inside(pack: &Path, value: &str) -> Option<PathBuf> {
   let root = pack.canonicalize().ok()?;
   let path = pack.join(value).canonicalize().ok()?;
   path.starts_with(&root).then_some(path)
}

/// At most [`MAX_DATA`] bytes of `path`, read no further.
pub fn read_capped(path: &Path) -> Option<Vec<u8>> {
   use std::io::Read as _;

   let mut bytes = Vec::new();
   std::fs::File::open(path)
      .ok()?
      .take(MAX_DATA as u64 + 1)
      .read_to_end(&mut bytes)
      .ok()?;
   (bytes.len() <= MAX_DATA).then_some(bytes)
}

#[cfg(test)]
mod tests {
   use super::{
      has_scheme,
      slug,
   };

   #[test]
   fn a_pack_folder_is_slugged_from_its_name() {
      assert_eq!(slug("Solar Duotone"), "solar-duotone");
      assert_eq!(slug("  Mud's Pack!  "), "mud-s-pack");
      assert_eq!(slug("!!!"), "");
   }

   #[test]
   fn a_scheme_is_not_a_file_name() {
      assert!(has_scheme("https://x"));
      assert!(has_scheme("file:/x"));
      assert!(!has_scheme("icons/x.png"));
   }
}
