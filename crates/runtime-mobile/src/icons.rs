//! Icon packs: an icon is a packaged asset name or a size-capped `data:` URL,
//! never a network fetch. A pack names icons by Phoenix's own names or by
//! Discord's React Native asset names, which resolve through the app's alias
//! table where it ships one.

use std::{
   collections::{
      BTreeMap,
      HashMap,
   },
   path::{
      Path,
      PathBuf,
   },
   sync::{
      LazyLock,
      Mutex,
      PoisonError,
      atomic::{
         AtomicBool,
         AtomicU64,
         AtomicUsize,
         Ordering,
      },
   },
};

use phoenix_ui_mobile::{
   Op,
   Prop,
   encode,
};
use phoenix_wire::Value;

/// Longest accepted `data:` icon value.
const MAX_DATA: usize = 128 * 1024;
const CONFIG: &str = "icons.json";
const MANIFEST: &str = "manifest.json";
/// The app's table of Phoenix names to React Native asset paths.
#[cfg(target_os = "android")]
const ALIASES: &str = "assets/phoenix_fat_client_aliases.txt";

/// The icons of the pack showing, by Phoenix icon name.
static ICONS: Mutex<BTreeMap<String, String>> = Mutex::new(BTreeMap::new());
/// Whether the pack has any icon, so most batches skip the lock.
static ACTIVE: AtomicBool = AtomicBool::new(false);
/// Every pack found, as the settings page lists them.
static PACKS: Mutex<Vec<Pack>> = Mutex::new(Vec::new());
/// The folder of the pack showing.
static SHOWING: Mutex<Option<String>> = Mutex::new(None);
/// The nodes that hold a pack's icon now, by id, with the Phoenix name they
/// started as.
static SHOWN: LazyLock<Mutex<HashMap<i32, String>>> =
   LazyLock::new(|| Mutex::new(HashMap::new()));
/// How many entries SHOWN has, so batches can skip its lock.
static SHOWN_COUNT: AtomicUsize = AtomicUsize::new(0);
/// Bumped when the pack showing changes, so the next flush sends it again.
static FLUSH: AtomicU64 = AtomicU64::new(0);
/// The FLUSH value already sent.
static FLUSHED: AtomicU64 = AtomicU64::new(0);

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

/// One installed pack.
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

/// Whether an icon pack is showing.
pub fn active() -> bool {
   ACTIVE.load(Ordering::Relaxed)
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
         log::warn!("icons: {folder} has no readable {MANIFEST}");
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
         preview:     manifest.icons.values().find_map(|value| resolve(&path, value)),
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
            for name in phoenix_names(key) {
               icons.entry(name).or_insert_with(|| icon.clone());
            }
         }
      }
   }
   let any = !icons.is_empty();
   *ICONS.lock().unwrap_or_else(PoisonError::into_inner) = icons;
   *SHOWING.lock().unwrap_or_else(PoisonError::into_inner) = active;
   ACTIVE.store(any, Ordering::Relaxed);
   FLUSH.fetch_add(1, Ordering::Relaxed);
}

/// Makes pack `folder` the showing one, or Discord's own icons for `None`.
pub fn set_active(home: &Path, folder: Option<&str>) -> Result<(), String> {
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
   load(home);
   Ok(name)
}

/// Whether `url` is plain http on this machine's local network, which needs
/// no TLS.
fn local_http(url: &str) -> bool {
   let Some(rest) = url.strip_prefix("http://") else {
      return false;
   };
   let authority = rest.split(['/', '?', '#']).next().unwrap_or(rest);
   let host = authority.rsplit('@').next().unwrap_or(authority);
   let host = host.split(':').next().unwrap_or(host);
   if host.eq_ignore_ascii_case("localhost")
      || host.rsplit('.').next().is_some_and(|domain| domain.eq_ignore_ascii_case("local"))
   {
      return true;
   }
   host.parse::<std::net::IpAddr>().is_ok_and(|ip| {
      match ip {
         std::net::IpAddr::V4(v4) => v4.is_private() || v4.is_loopback() || v4.is_link_local(),
         std::net::IpAddr::V6(v6) => v6.is_loopback(),
      }
   })
}

/// Downloads the icon pack at `url` and installs it.
pub fn download(home: &Path, url: &str) -> Result<String, String> {
   if !url.starts_with("https://") && !local_http(url) {
      return Err("Icon pack links must use https, or http on the local network".to_owned());
   }
   let request = phoenix_runtime::fetch::Request {
      url:              url.to_owned(),
      method:           "GET".to_owned(),
      headers:          Vec::new(),
      body:             None,
      follow_redirects: false,
   };
   let response =
      phoenix_runtime::fetch::send_within(request, |next| next.starts_with("https://") || local_http(next))
      .map_err(|err| format!("Downloading the icon pack: {err}"))?;
   if !(200..300).contains(&response.status) {
      return Err(format!("Downloading the icon pack: HTTP {}", response.status));
   }
   let hint = url
      .rsplit('/')
      .next()
      .unwrap_or("pack")
      .trim_end_matches(".json");
   install(home, hint, &response.body)
}

/// Deletes pack `folder` and turns it off.
pub fn remove(home: &Path, folder: &str) -> Result<(), String> {
   let dir = home.join("icon-packs").join(folder);
   std::fs::remove_dir_all(&dir).map_err(|err| format!("Removing {}: {err}", dir.display()))?;
   if active_name(home).as_deref() == Some(folder) {
      set_active(home, None)?;
   } else {
      load(home);
   }
   Ok(())
}

/// Sends every node holding a pack icon again, so the pack showing applies.
pub fn flush() {
   let wanted = FLUSH.load(Ordering::Relaxed);
   if wanted == FLUSHED.load(Ordering::Relaxed) {
      return;
   }
   let updates = {
      let shown = SHOWN.lock().unwrap_or_else(PoisonError::into_inner);
      shown
         .iter()
         .map(|(id, name)| Op::Update {
            id:    *id,
            props: vec![(
               Prop::URI,
               Value::Str(format!("res://{name}")),
            )],
         })
         .collect::<Vec<_>>()
   };
   let mut sent = true;
   for chunk in updates.chunks(64) {
      sent &= crate::bridge::apply_ops_with(|| encode(chunk));
   }
   if sent {
      FLUSHED.store(wanted, Ordering::Relaxed);
      if !active() {
         SHOWN
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clear();
         SHOWN_COUNT.store(0, Ordering::Relaxed);
      }
   }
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

/// The Phoenix names a pack key stands for: its own name, or every alias
/// entry ending in a React Native name, then the naming rule.
fn phoenix_names(key: &str) -> Vec<String> {
   if key.starts_with("ic_mana_") {
      return vec![key.to_owned()];
   }
   let wanted = normalized(key);
   let mut names = aliases()
      .iter()
      .filter(|(token, _)| token.ends_with(wanted.as_str()))
      .map(|(_, name)| name.clone())
      .collect::<Vec<_>>();
   names.push(heuristic(key));
   names.sort();
   names.dedup();
   names
}

/// `AccessibilityIcon` to `ic_mana_accessibility`, the naming both clients
/// mostly share.
fn heuristic(key: &str) -> String {
   let mut words = Vec::new();
   let mut word = String::new();
   let mut upper = false;
   for letter in key.chars() {
      if !letter.is_ascii_alphanumeric() {
         if !word.is_empty() {
            words.push(std::mem::take(&mut word));
         }
         upper = false;
      } else if letter.is_ascii_uppercase() && !upper && !word.is_empty() {
         words.push(std::mem::take(&mut word));
         word.push(letter.to_ascii_lowercase());
         upper = true;
      } else {
         word.push(letter.to_ascii_lowercase());
         upper = letter.is_ascii_uppercase();
      }
   }
   if !word.is_empty() {
      words.push(word);
   }
   words.retain(|word| word != "icon");
   format!("ic_mana_{}", words.join("_"))
}

fn normalized(name: &str) -> String {
   name
      .chars()
      .filter(char::is_ascii_alphanumeric)
      .map(|letter| letter.to_ascii_lowercase())
      .collect()
}

/// The app's alias table, normalized React Native path to Phoenix name.
#[cfg(target_os = "android")]
fn aliases() -> &'static BTreeMap<String, String> {
   use std::sync::OnceLock;

   static TABLE: OnceLock<BTreeMap<String, String>> = OnceLock::new();
   TABLE.get_or_init(|| {
      read_aliases().unwrap_or_else(|err| {
         log::warn!("icons: {err}, React Native names fall back to the naming rule");
         BTreeMap::new()
      })
   })
}

#[cfg(target_os = "android")]
fn read_aliases() -> Result<BTreeMap<String, String>, String> {
   use crate::host::{
      Map,
      base_apk,
   };

   let apk = base_apk().map_err(|err| err.to_string())?;
   let map = Map::open(&apk).map_err(|err| err.to_string())?;
   let records = patcher::zip::read_from(map.bytes()).map_err(|err| err.to_string())?;
   let record = records
      .iter()
      .find(|record| record.name == ALIASES)
      .ok_or_else(|| format!("{ALIASES} is not in the APK"))?;
   let contents = record.contents(map.bytes()).map_err(|err| err.to_string())?;
   let text = String::from_utf8_lossy(&contents);
   let mut table = BTreeMap::new();
   for line in text.lines() {
      let mut words = line.split_whitespace();
      let (Some(_kind), Some(name), Some(token)) = (words.next(), words.next(), words.next())
      else {
         continue;
      };
      if name.starts_with("ic_mana_") {
         table.insert(token.to_owned(), name.to_owned());
      }
   }
   Ok(table)
}

/// No alias table ships outside the Android app, so only the naming rule
/// applies there.
#[cfg(target_os = "ios")]
fn aliases() -> &'static BTreeMap<String, String> {
   static TABLE: BTreeMap<String, String> = BTreeMap::new();
   &TABLE
}

/// A manifest value as the host can draw it, or `None` when it breaks the
/// pack rules.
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

/// Swaps every `res://` icon the pack has in `ops`, and remembers the nodes
/// holding one so a pack change can update them.
pub fn swap_icons(ops: &mut [Op]) -> bool {
   let showing = active();
   let tracking = showing || SHOWN_COUNT.load(Ordering::Relaxed) > 0;
   if !tracking {
      return false;
   }
   let icons = ICONS.lock().unwrap_or_else(PoisonError::into_inner);
   let mut shown = tracking.then(|| SHOWN.lock().unwrap_or_else(PoisonError::into_inner));
   let mut changed = false;
   for op in ops {
      match op {
         Op::Create { id, props, .. } | Op::Update { id, props } => {
            for (key, value) in props.iter_mut() {
               if *key != Prop::URI {
                  continue;
               }
               let Value::Str(uri) = value else {
                  continue;
               };
               if let Some(name) = uri.strip_prefix("res://") {
                  if let Some(shown) = &mut shown
                     && shown.insert(*id, name.to_owned()).is_none()
                  {
                     SHOWN_COUNT.fetch_add(1, Ordering::Relaxed);
                  }
                  if showing
                     && let Some(icon) = icons.get(name)
                  {
                     *uri = icon.clone();
                     changed = true;
                  }
               } else if let Some(shown) = &mut shown
                  && shown.remove(id).is_some()
               {
                  SHOWN_COUNT.fetch_sub(1, Ordering::Relaxed);
               }
            }
         },
         Op::Delete { ids } => {
            if let Some(shown) = &mut shown {
               for id in ids {
                  if shown.remove(id).is_some() {
                     SHOWN_COUNT.fetch_sub(1, Ordering::Relaxed);
                  }
               }
            }
         },
         _ => {},
      }
   }
   changed
}
