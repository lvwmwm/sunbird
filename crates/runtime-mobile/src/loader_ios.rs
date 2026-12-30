//! Updates the loader of a rootless iOS tweak in-app. The tweak's stub copies
//! `libphoenix.dylib` and its plugin bundle into the app's writable data
//! container, so this can replace the dylib in place; the next launch, or an
//! App Store update of Discord, loads the new one. Patched IPAs load from the
//! read-only app bundle and stay on the manual update path.

use std::{
   ffi::{
      CStr,
      c_void,
   },
   fs,
   os::unix::fs::PermissionsExt,
   path::{
      Path,
      PathBuf,
   },
};

use phoenix_runtime::update::{
   self,
   Slot,
   Update,
};

/// `MH_MAGIC_64`, the header of a thin arm64 dylib.
const MAGIC: &[u8] = &[0xCF, 0xFA, 0xED, 0xFE];
/// The site's iOS loader, as named in `version.json`'s `loader_crcs`.
const LOADER_ASSET: &str = "libphoenix-ios.dylib";
/// Written beside the loader by the tweak stub, marking a writable install.
const MARKER: &str = ".sunbird-tweak";

/// The path of the running dylib, when the stub installed it in the app's
/// writable data container. A patched IPA has no marker and cannot self-update.
pub fn tweak_loader() -> Option<PathBuf> {
   let mut info = libc::Dl_info {
      dli_fname: std::ptr::null(),
      dli_fbase: std::ptr::null_mut(),
      dli_sname: std::ptr::null(),
      dli_saddr: std::ptr::null_mut(),
   };
   // SAFETY: `tweak_loader` is an address inside this dylib.
   if unsafe { libc::dladdr(tweak_loader as *const c_void, &raw mut info) } == 0
      || info.dli_fname.is_null()
   {
      return None;
   }
   // SAFETY: `dli_fname` is NUL-terminated and lives as long as this image.
   let name = unsafe { CStr::from_ptr(info.dli_fname) }.to_string_lossy();
   let path = PathBuf::from(name.into_owned());
   path.parent()
      .is_some_and(|dir| dir.join(MARKER).exists())
      .then_some(path)
}

/// Stages `update`'s plugins for the new loader and downloads its dylib over
/// the running one. Discord must be restarted for the new loader to take effect.
pub fn install(slot: Slot, version: &str, update: &Update) {
   slot.step("Downloading plugins...");
   for err in update::stage_plugins(version, update) {
      log::error!("staging plugins for {version}: {err}");
   }
   slot.step("Downloading loader...");
   match download(version, update) {
      Ok(()) => {
         let message = format!("Sunbird {version} ready, restart Discord to apply");
         slot.finish(Some(message.clone()));
         let _ = crate::picker::toast(&message);
      },
      Err(err) => {
         log::error!("loader update: {err}");
         slot.finish(Some(err.clone()));
         let _ = crate::picker::toast(&err);
      },
   }
}

fn download(version: &str, update: &Update) -> Result<(), String> {
   let path = tweak_loader().ok_or("this loader cannot update itself in-app")?;
   let bytes = update::download_loader(LOADER_ASSET, MAGIC, version, update)
      .map_err(|err| format!("Download failed: {err}"))?;
   phoenix_runtime::atomic_file::replace(&path, &bytes)
      .map_err(|err| format!("{}: {err}", path.display()))?;
   fs::set_permissions(&path, fs::Permissions::from_mode(0o755))
      .map_err(|err| format!("{}: {err}", path.display()))
}
