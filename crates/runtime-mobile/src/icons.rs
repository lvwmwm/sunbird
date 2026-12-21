//! Icon packs: an icon is a packaged asset name or a size-capped `data:` URL,
//! never a network fetch. A pack names icons by Phoenix's own names or by
//! Discord's React Native asset names, which the shared naming rule turns
//! into Phoenix names.

use std::{
   collections::{
      BTreeMap,
      HashMap,
   },
   path::Path,
   sync::{
      LazyLock,
      Mutex,
      PoisonError,
      atomic::{
         AtomicBool,
         AtomicU64,
         Ordering,
      },
   },
};

use phoenix_themes::icon_packs::{
   self,
   MAX_DATA,
   Pack,
};
use phoenix_ui_mobile::{
   Op,
   Prop,
   encode,
};
use phoenix_wire::Value;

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
/// Whether any pack is installed, so batches are tracked before one is shown.
static ANY_PACK: AtomicBool = AtomicBool::new(false);
/// Bumped when the pack showing changes, so the next flush sends it again.
static FLUSH: AtomicU64 = AtomicU64::new(0);
/// The FLUSH value already sent.
static FLUSHED: AtomicU64 = AtomicU64::new(0);

/// Whether an icon pack is showing.
pub fn active() -> bool {
   ACTIVE.load(Ordering::Relaxed)
}

/// Whether a batch may hold icons worth tracking: a pack is showing, or one
/// is installed and could be turned on.
pub fn tracking() -> bool {
   ACTIVE.load(Ordering::Relaxed) || ANY_PACK.load(Ordering::Relaxed)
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
   let found = icon_packs::find(home, |path, value| resolve(path, value));
   ANY_PACK.store(!found.packs.is_empty(), Ordering::Relaxed);
   *PACKS.lock().unwrap_or_else(PoisonError::into_inner) = found.packs;
   let active = icon_packs::active(home).filter(|name| found.manifests.contains_key(name));
   let mut icons = BTreeMap::new();
   if let Some((path, manifest)) = active.as_ref().and_then(|name| found.manifests.get(name)) {
      for (key, value) in &manifest.icons {
         if let Some(icon) = resolve(path, value) {
            icons
               .entry(phoenix_themes::icon_name(key))
               .or_insert_with(|| icon.clone());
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
   icon_packs::set_active(home, folder)?;
   load(home);
   Ok(())
}

/// Saves `manifest` as a pack named after it or `hint`, replacing that pack,
/// and returns its name.
pub fn install(home: &Path, hint: &str, manifest: &[u8]) -> Result<String, String> {
   let name = icon_packs::install(home, hint, manifest)?;
   load(home);
   Ok(name)
}

/// Downloads the icon pack at `url` and installs it.
pub fn download(home: &Path, url: &str) -> Result<String, String> {
   if !url.starts_with("https://") && !phoenix_runtime::fetch::local_http(url) {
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
      phoenix_runtime::fetch::send_within(request, |next| {
         next.starts_with("https://") || phoenix_runtime::fetch::local_http(next)
      })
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
   icon_packs::uninstall(home, folder)?;
   let saved = if icon_packs::active(home).as_deref() == Some(folder) {
      icon_packs::set_active(home, None)
   } else {
      Ok(())
   };
   // The pack is gone from disk either way, so the loaded state follows.
   load(home);
   saved
}

/// Sends every node holding a pack icon again, so the pack showing applies.
pub fn flush() {
   let wanted = FLUSH.load(Ordering::Relaxed);
   if wanted == FLUSHED.load(Ordering::Relaxed) {
      return;
   }
   // The ids first, then each chunk's URIs read under the same UI lock as its
   // send, so a guest update cannot slip between the snapshot and the send.
   let ids = {
      let shown = SHOWN.lock().unwrap_or_else(PoisonError::into_inner);
      shown.keys().copied().collect::<Vec<_>>()
   };
   let mut sent = true;
   for chunk in ids.chunks(64) {
      sent &= crate::bridge::apply_ops_with(|| {
         let shown = SHOWN.lock().unwrap_or_else(PoisonError::into_inner);
         let updates = chunk
            .iter()
            .filter_map(|id| {
               shown.get(id).map(|name| Op::Update {
                  id:    *id,
                  props: vec![(
                     Prop::URI,
                     Value::Str(format!("res://{name}")),
                  )],
               })
            })
            .collect::<Vec<_>>();
         encode(&updates)
      });
   }
   if sent {
      FLUSHED.store(wanted, Ordering::Relaxed);
      if !active() {
         SHOWN
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clear();
      }
   }
}

/// A manifest value as the host can draw it, or `None` when it breaks the
/// pack rules.
fn resolve(pack: &Path, value: &str) -> Option<String> {
   if value.starts_with("data:") {
      return (value.len() <= MAX_DATA).then(|| value.to_owned());
   }
   if value.is_empty() || value.starts_with('/') || icon_packs::has_scheme(value) {
      return None;
   }
   let path = icon_packs::inside(pack, value)?;
   #[cfg(target_os = "ios")]
   {
      use base64::{
         Engine,
         engine::general_purpose::STANDARD,
      };
      let bytes = icon_packs::read_capped(&path)?;
      let mime = match path.extension().and_then(std::ffi::OsStr::to_str) {
         Some("svg") => "image/svg+xml",
         Some("jpg" | "jpeg") => "image/jpeg",
         Some("gif") => "image/gif",
         Some("webp") => "image/webp",
         _ => "image/png",
      };
      let url = format!("data:{mime};base64,{}", STANDARD.encode(bytes));
      // The limit holds for the finished URL, as it does for a manifest's.
      return (url.len() <= MAX_DATA).then_some(url);
   }
   #[cfg(target_os = "android")]
   {
      if !path.is_file() {
         return None;
      }
      Some(file_uri(&path))
   }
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
   let icons = ICONS.lock().unwrap_or_else(PoisonError::into_inner);
   let mut shown = SHOWN.lock().unwrap_or_else(PoisonError::into_inner);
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
                  shown.insert(*id, name.to_owned());
                  if showing
                     && let Some(icon) = icons.get(&phoenix_themes::icon_name(name))
                  {
                     *uri = icon.clone();
                     changed = true;
                  }
               } else {
                  shown.remove(id);
               }
            }
         },
         Op::Delete { ids } => {
            for id in ids {
               shown.remove(id);
            }
         },
         _ => {},
      }
   }
   changed
}
