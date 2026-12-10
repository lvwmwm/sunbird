//! Patches a decrypted iOS IPA so Phoenix opens without the client-access
//! gate or a build expiry and loads the plugin runtime, the build the site
//! hands the user to sideload.

use std::{
   borrow::Cow,
   collections::BTreeMap,
   ops::Range,
};

use phoenix_hook::relocate;
use phoenix_sigs::{
   Found,
   PLUGIN_BUNDLE,
   file::MachOFile,
   index::{
      Index,
      Isa,
   },
   ios,
   locate,
};

use crate::{
   Bundled,
   Error,
   icon_aliases,
   zip::{
      self,
      Attributes,
      Entry,
      Source,
      Writer,
   },
};

/// `mov w0, #1; ret`, which makes an evaluator report access.
const RETURN_TRUE: [u8; 8] = [0x20, 0x00, 0x80, 0x52, 0xC0, 0x03, 0x5F, 0xD6];
/// `str wzr, [x8]; ret`, which makes the expiry check report a valid build.
const RETURN_VALID: [u8; 8] = [0x1F, 0x01, 0x00, 0xB9, 0xC0, 0x03, 0x5F, 0xD6];

/// The Mach-O inside the framework, by the suffix of its archive path.
const FRAMEWORK: &str = "PhoenixFatClient.framework/PhoenixFatClient";
/// The Hermes bundle holding the Phoenix switch experiment.
const JS_BUNDLE: &str = "Payload/Discord.app/main.jsbundle";
/// The app's executable, which gets the load command for [`LOADER`].
const EXECUTABLE: &str = "Payload/Discord.app/Discord";
/// The app's `Info.plist`, where thinned IPAs list `UISupportedDevices`.
const INFO_PLIST: &str = "Payload/Discord.app/Info.plist";
/// Where the loader and, beside it, [`PLUGIN_BUNDLE`] go.
const FRAMEWORKS: &str = "Payload/Discord.app/Frameworks/";
const LOADER: &str = "libphoenix.dylib";
/// The path [`EXECUTABLE`] loads [`LOADER`] from.
const LOADER_PATH: &str = "@executable_path/Frameworks/libphoenix.dylib";

/// A piece of the patched IPA, in file order.
pub enum Part<'a> {
   /// This range of the input, unchanged.
   Copy(Range<usize>),
   Bytes(Cow<'a, [u8]>),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Target {
   Framework,
   Bundle,
   Executable,
   InfoPlist,
   /// Absent from builds that predate it, so not required.
   Aliases,
}

impl Target {
   const REQUIRED: [Self; 3] = [Self::Framework, Self::Bundle, Self::Executable];

   fn of(name: &str) -> Option<Self> {
      match name {
         JS_BUNDLE => Some(Self::Bundle),
         EXECUTABLE => Some(Self::Executable),
         INFO_PLIST => Some(Self::InfoPlist),
         _ if name.contains("/Frameworks/") && name.ends_with(FRAMEWORK) => Some(Self::Framework),
         _ if name.contains("/Frameworks/") && name.ends_with(icon_aliases::IOS_PATH) => {
            Some(Self::Aliases)
         },
         _ => None,
      }
   }

   const fn path(self) -> &'static str {
      match self {
         Self::Framework => FRAMEWORK,
         Self::Bundle => JS_BUNDLE,
         Self::Executable => EXECUTABLE,
         Self::InfoPlist => INFO_PLIST,
         Self::Aliases => icon_aliases::IOS_PATH,
      }
   }
}

/// Opens the access gate, offers the Phoenix switch and adds `loader` with
/// `plugins` to a decrypted IPA, handing the result to `emit` in order.
///
/// The patched and added files are stored uncompressed, and every other entry
/// is a [`Part::Copy`] of its bytes in `ipa`. Only one patched file is in
/// memory at a time, so a phone's browser can patch a 230 MB IPA.
pub fn build_patched_ipa<'a, S: Source + ?Sized>(
   ipa: &S,
   loader: &'a [u8],
   plugins: &BTreeMap<String, Bundled>,
   mut emit: impl FnMut(Part<'a>) -> Result<(), Error>,
) -> Result<(), Error> {
   let records = zip::read_from(ipa)?;
   let added = [LOADER, PLUGIN_BUNDLE].map(|name| format!("{FRAMEWORKS}{name}"));
   for target in Target::REQUIRED {
      if !records
         .iter()
         .any(|record| Target::of(&record.name) == Some(target))
      {
         return Err(Error::Host(format!(
            "{} not found in the IPA",
            target.path()
         )));
      }
   }

   let shared = records
      .iter()
      .find(|record| {
         record.name.contains("/Frameworks/") && record.name.ends_with(icon_aliases::IOS_SHARED)
      })
      .map(|record| record.contents(ipa))
      .transpose()?
      .unwrap_or_default();
   let shared = String::from_utf8_lossy(&shared);

   let mut writer = Writer::unaligned();
   for record in records
      .iter()
      .filter(|record| !added.contains(&record.name))
   {
      let Some(target) = Target::of(&record.name) else {
         let local = writer.local_with_attrs(
            &record.name,
            record.method,
            record.crc,
            record.size,
            record.data.len(),
            record.attrs,
         )?;
         emit(Part::Bytes(Cow::Owned(local)))?;
         emit(Part::Copy(record.data.clone()))?;
         continue;
      };
      let mut data = record.contents(ipa)?;
      match target {
         Target::Framework => patch_framework(&record.name, &mut data)?,
         Target::Bundle => offer_switch(&mut data),
         Target::Executable => load_weak(&record.name, &mut data, LOADER_PATH)?,
         Target::InfoPlist => prepare_info_plist(&mut data),
         Target::Aliases => {
            if let Some(restored) =
               icon_aliases::restore(&data, icon_aliases::Format::Ios { shared: &shared })
            {
               data = restored;
            }
         },
      }
      stored(
         &mut writer,
         Entry::stored(record.name.clone(), data)?.with_attrs(record.attrs),
         &mut emit,
      )?;
   }

   let bundle = crate::bundle(plugins)?;
   let [loader_name, bundle_name] = added;
   stored(
      &mut writer,
      Entry::stored(loader_name, loader)?.with_attrs(Attributes::unix(0o100_755)),
      &mut emit,
   )?;
   stored(
      &mut writer,
      Entry::stored(bundle_name, bundle)?.with_attrs(Attributes::unix(0o100_644)),
      &mut emit,
   )?;

   for part in writer.finish()? {
      emit(Part::Bytes(Cow::Owned(part)))?;
   }
   Ok(())
}

fn stored<'a>(
   writer: &mut Writer,
   entry: Entry<'a>,
   emit: &mut impl FnMut(Part<'a>) -> Result<(), Error>,
) -> Result<(), Error> {
   let local = writer.local_with_attrs(
      &entry.name,
      entry.method,
      entry.crc,
      entry.size,
      entry.raw.len(),
      entry.attrs,
   )?;
   emit(Part::Bytes(Cow::Owned(local)))?;
   emit(Part::Bytes(entry.raw))
}

const MH_MAGIC_64: u32 = 0xFEED_FACF;
const LC_SEGMENT_64: u32 = 0x19;
const LC_LOAD_DYLIB: u32 = 0xC;
const LC_LOAD_WEAK_DYLIB: u32 = 0x8000_0018;
const HEADER: usize = 32;
/// `cmd`, `cmdsize`, the name's offset, timestamp and both versions.
const DYLIB_COMMAND: u32 = 24;

/// End of the load commands in the file, from the header's `sizeofcmds`.
fn commands_end(data: &[u8]) -> Result<usize, Error> {
   let size = data
      .get(20..24)
      .and_then(|word| <[u8; 4]>::try_from(word).ok())
      .map(u32::from_le_bytes)
      .ok_or_else(|| Error::Host("the Mach-O header is truncated".to_owned()))?;
   let size = usize::try_from(size)
      .map_err(|_| Error::Host("the load commands are too large".to_owned()))?;
   HEADER
      .checked_add(size)
      .ok_or_else(|| Error::Host("the load commands are too large".to_owned()))
}

/// Adds an `LC_LOAD_WEAK_DYLIB` for `dylib` to a thin arm64 Mach-O, in the
/// padding between its load commands and its first section. Weak, so a
/// missing loader leaves Discord running without plugins. Does nothing when
/// the binary already loads `dylib`.
fn load_weak(path: &str, data: &mut [u8], dylib: &str) -> Result<(), Error> {
   let fail = |what: &str| Error::Host(format!("{path}: {what}"));
   let word = |data: &[u8], at: usize| {
      data
         .get(at..at + 4)
         .map(|bytes| u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
         .ok_or_else(|| fail("load commands run past the file"))
   };
   if word(data, 0)? != MH_MAGIC_64 {
      return Err(fail("not a thin 64-bit Mach-O"));
   }
   let count = word(data, 16)?;
   let size = word(data, 20)?;
   // The command area must fit the file, so a bogus size cannot wrap.
   let commands_end = HEADER
      .checked_add(usize::try_from(size).map_err(|_| fail("load commands run past the file"))?)
      .filter(|&end| end <= data.len())
      .ok_or_else(|| fail("load commands run past the file"))?;

   let mut at = HEADER;
   let mut first_section = usize::MAX;
   for _ in 0..count {
      if at.checked_add(8).is_none_or(|end| end > commands_end) {
         return Err(fail("load commands run past the file"));
      }
      let (cmd, cmdsize) = (word(data, at)?, word(data, at + 4)? as usize);
      // Commands are 8-byte aligned and at least 8 bytes, so a zero size
      // cannot spin and a wrapping one cannot escape.
      if cmdsize < 8 || cmdsize % 8 != 0 {
         return Err(fail("a load command has a bad size"));
      }
      let after = at
         .checked_add(cmdsize)
         .filter(|&end| end <= commands_end)
         .ok_or_else(|| fail("a load command runs past the load commands"))?;
      match cmd {
         LC_SEGMENT_64 => {
            if cmdsize < 72 {
               return Err(fail("a segment command is too short"));
            }
            let sections = word(data, at + 64)? as usize;
            sections
               .checked_mul(80)
               .and_then(|table| table.checked_add(72))
               .filter(|&table| table <= cmdsize)
               .ok_or_else(|| fail("a segment command is too short"))?;
            for section in 0..sections {
               let offset = word(data, at + 72 + section * 80 + 48)? as usize;
               if offset != 0 {
                  first_section = first_section.min(offset);
               }
            }
         },
         LC_LOAD_DYLIB | LC_LOAD_WEAK_DYLIB => {
            if cmdsize < DYLIB_COMMAND as usize {
               return Err(fail("a dylib command is too short"));
            }
            let name_at = at
               .checked_add(word(data, at + 8)? as usize)
               .filter(|&name_at| name_at <= after)
               .ok_or_else(|| fail("a dylib name runs past its command"))?;
            let name = data
               .get(name_at..after)
               .ok_or_else(|| fail("a dylib name runs past its command"))?;
            if name.split(|&byte| byte == 0).next() == Some(dylib.as_bytes()) {
               return Ok(());
            }
         },
         _ => {},
      }
      at = after;
   }

   let name = DYLIB_COMMAND as usize;
   let cmdsize = (name + dylib.len() + 1).next_multiple_of(8);
   let cmdsize_word = u32::try_from(cmdsize).map_err(|_| fail("the dylib path is too long"))?;
   let end = commands_end;
   let free_end = end
      .checked_add(cmdsize)
      .filter(|&free_end| free_end <= first_section)
      .ok_or_else(|| fail("no room for another load command"))?;
   let free = data
      .get_mut(end..free_end)
      .filter(|free| free.iter().all(|&byte| byte == 0))
      .ok_or_else(|| fail("no room for another load command"))?;
   let fields = [
      LC_LOAD_WEAK_DYLIB,
      cmdsize_word,
      DYLIB_COMMAND,
      2,
      0x1_0000,
      0x1_0000,
   ];
   for (slot, field) in free.as_chunks_mut::<4>().0.iter_mut().zip(fields) {
      *slot = field.to_le_bytes();
   }
   free[name..name + dylib.len()].copy_from_slice(dylib.as_bytes());

   let count = count
      .checked_add(1)
      .ok_or_else(|| fail("too many load commands"))?;
   let size = size
      .checked_add(cmdsize_word)
      .ok_or_else(|| fail("the load commands are too large"))?;
   data[16..20].copy_from_slice(&count.to_le_bytes());
   data[20..24].copy_from_slice(&size.to_le_bytes());
   Ok(())
}

/// Makes the Phoenix switch experiment's default config its enabled variation,
/// so Settings offers the switch without the staff flag.
///
/// The switch is a convenience, so a bundle it does not decode in is left as
/// is rather than failing the whole patch.
fn offer_switch(data: &mut [u8]) {
   let Ok(switch) = ios::switch_entrypoint(data) else {
      return;
   };
   let enabled = switch.enabled_config;
   data.copy_within(
      enabled..enabled + ios::OBJECT_BUFFERS,
      switch.default_config,
   );
}

/// Makes both `ClientAccessGate` evaluators return true and the build expiry
/// check report a valid build in a thin arm64 `PhoenixFatClient`. Both
/// evaluators are patched because they share a lock and patching one crashes
/// the client. A canary build otherwise disconnects and shows "Build expired"
/// 14 days after it was built. The media viewer's favorite star patches go in
/// too, since signed iOS code cannot be patched at runtime, and a build they
/// miss on is left without them.
fn patch_framework(path: &str, data: &mut [u8]) -> Result<(), Error> {
   let writes = {
      let file = MachOFile::parse(path, data).map_err(Error::Elf)?;
      let ix = Index::new(&file.image, Isa::Aarch64);
      let gates = locate::mobile::access_gate(&ix).map_err(Error::Host)?;
      let expiry = locate::mobile::build_expiry(&ix).map_err(Error::Host)?;
      let star = locate::mobile::viewer_star(&ix).map_or_else(|_| Vec::new(), Vec::from);
      [
         ("access gate", gates[0], &RETURN_TRUE[..]),
         ("access gate", gates[1], &RETURN_TRUE[..]),
         ("build expiry", expiry, &RETURN_VALID[..]),
      ]
      .into_iter()
      .chain(
         star
            .iter()
            .map(|patch| ("viewer star", patch.site, &patch.patched[..patch.len])),
      )
      .map(|(what, vaddr, code)| {
         file
            .file_offset(vaddr)
            .map(|at| (what, at, code.to_vec()))
            .ok_or_else(|| Error::Host(format!("{path}: {what} {vaddr:#x} has no file backing")))
      })
      .collect::<Vec<_>>()
   };

   for write in writes {
      let (what, at, code) = write?;
      data
         .get_mut(at..at + code.len())
         .ok_or_else(|| Error::Host(format!("{path}: {what} at {at:#x} runs past the file")))?
         .copy_from_slice(&code);
   }
   // The loader initializes before its dependents, and the veneers branch
   // through slots its constructor fills, so the framework must depend on it
   // even though the executable already loads it.
   load_weak(path, data, LOADER_PATH)?;
   // One index serves every seam, and the pool every stub and the table.
   let located = {
      let file = MachOFile::parse(path, data).map_err(Error::Elf)?;
      let ix = Index::new(&file.image, Isa::Aarch64);
      SEAMS
         .iter()
         .map(|seam| {
            (seam.locate)(&ix)
               .map(|located| (seam.name, located))
               .map_err(|err| Error::Host(format!("{path}: {err}")))
         })
         .collect::<Result<Vec<_>, Error>>()?
   };
   let mut pool = Pool::new(data, SEAMS.len())?;
   for (name, located) in located {
      pool.hook(data, located.site, name, located.aux)?;
   }
   pool.finish(data)
}

/// One seam the framework patch hooks: its name in the site table and how to
/// find it.
struct Seam {
   /// The name the runtime looks the site up by.
   name:   &'static str,
   /// The function to hook and the word its entry stores beside it.
   locate: fn(&Index<'_>) -> Found<Located>,
}

/// A located seam: the function to hook and the word its table entry keeps.
struct Located {
   site: usize,
   aux:  u64,
}

/// The seams, in the order the site table lists them.
const SEAMS: [Seam; 2] = [
   Seam {
      name:   "bridge_dispatch",
      locate: bridge_dispatch,
   },
   Seam {
      name:   "emoji_check",
      locate: emoji_check,
   },
];

/// The bridge's dispatch slot, where the loader installs its handler.
fn bridge_dispatch(ix: &Index<'_>) -> Found<Located> {
   let found = ios::bridge(ix.image)?;
   let site = ix
      .image
      .read_usize(found.vtable + found.dispatch)
      .ok_or("the dispatch slot is unmapped")?;
   Ok(Located { site, aux: 0 })
}

/// The emoji check's entry, which the loader's handler decides from.
fn emoji_check(ix: &Index<'_>) -> Found<Located> {
   let found = locate::emoji_check(ix)?;
   Ok(Located {
      site: found.func,
      aux:  u64::try_from(found.intention).unwrap_or(0),
   })
}

/// Where a hook put its trampoline and the slot that holds its handler.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Hook {
   pub trampoline: usize,
   pub slot:       usize,
}

/// Trampolines in the executable padding between an image's load commands
/// and its first section, and their handler slots in its free writable space.
///
/// The padding is the pool's only stub region: `PhoenixFatClient` has about
/// 100 KB of it and a stub is a few hundred bytes, so a second executable
/// region buys nothing yet. Slots need writable space, which `free` supplies.
pub struct Pool {
   at:       usize,
   end:      usize,
   /// Bytes at the end of the padding kept for the site table.
   reserved: usize,
   /// The free writable ranges still holding slots, the one in use first.
   slots:    Vec<Range<usize>>,
   sites:    Vec<SiteEntry>,
}

/// One hook's entry in the site table at the end of the pool.
struct SiteEntry {
   hash: u64,
   site: usize,
   slot: usize,
   aux:  u64,
}

/// Bytes the site table takes for `sites` entries: the entries, then the
/// count and [`relocate::SITES_MAGIC`].
fn table_size(sites: usize) -> Option<usize> {
   sites
      .checked_mul(relocate::SITE_SIZE)?
      .checked_add(16)
}

impl Pool {
   /// The padding and free writable space of `data`, which must still be zero,
   /// keeping room at the end of the padding for a `sites`-entry site table.
   ///
   /// Create it after every load-command edit, since those grow into the
   /// padding from its start.
   pub fn new(data: &[u8], sites: usize) -> Result<Self, Error> {
      let file = MachOFile::parse("PhoenixFatClient", data).map_err(Error::Elf)?;
      let header_end = commands_end(data)?.next_multiple_of(4);
      let payload = file.payload_start();
      let padding = data
         .get(header_end..payload)
         .ok_or_else(|| {
            Error::Host(format!("no padding between {header_end:#x} and {payload:#x}"))
         })?;
      if padding.iter().any(|&byte| byte != 0) {
         return Err(Error::Host(
            "the load-command padding is not empty".to_owned(),
         ));
      }
      // The pool works in link addresses, which differ from file offsets
      // when __TEXT is not mapped at its file offset.
      let at = file
         .address(header_end)
         .ok_or_else(|| Error::Host(format!("{header_end:#x} is outside __TEXT")))?;
      let end = file
         .address(payload)
         .ok_or_else(|| Error::Host(format!("{payload:#x} is outside __TEXT")))?;
      let reserved = table_size(sites)
         .ok_or_else(|| Error::Host("the site table overflows".to_owned()))?;
      if end.checked_sub(reserved).is_none_or(|limit| limit < at) {
         return Err(Error::Host(format!(
            "the padding cannot hold a {sites}-entry site table"
         )));
      }
      let slots: Vec<_> = file
         .free()
         .iter()
         .filter_map(|&(addr, len)| {
            let slot = addr.next_multiple_of(16);
            (slot - addr + 16 <= len).then_some(slot..addr + len)
         })
         .collect();
      if slots.is_empty() {
         return Err(Error::Host("no free writable space for a slot".to_owned()));
      }
      Ok(Self {
         at,
         end,
         reserved,
         slots,
         sites: Vec::new(),
      })
   }

   /// Hooks the function starting at `site`: its entry branches to a stub here,
   /// which hands the handler in the slot a context of the entry registers and
   /// replays the stolen instruction.
   ///
   /// Fails unless `site` starts a function, so a locator miss never patches
   /// blindly.
   pub fn hook(
      &mut self,
      data: &mut [u8],
      site: usize,
      name: &str,
      aux: u64,
   ) -> Result<Hook, Error> {
      if self.sites.iter().any(|entry| entry.site == site) {
         return Err(Error::Host(format!("{site:#x} is already hooked")));
      }
      let hash = relocate::site_hash(name);
      if self.sites.iter().any(|entry| entry.hash == hash) {
         return Err(Error::Host(format!("{name:?} is already hooked")));
      }
      let (range, slot) = self
         .next_slot()
         .ok_or_else(|| Error::Host("no room for another slot".to_owned()))?;
      let (site_at, pool_at, stub, branch) = {
         let file = MachOFile::parse("PhoenixFatClient", data).map_err(Error::Elf)?;
         // A load command added after the pool was made would be overwritten
         // by its first stub, so refuse rather than patch.
         let commands = commands_end(data)?;
         let commands_at = file
            .address(commands)
            .ok_or_else(|| Error::Host(format!("{commands:#x} is outside __TEXT")))?;
         if commands_at > self.at {
            return Err(Error::Host(format!(
               "the load commands end at {commands_at:#x}, inside the pool at {:#x}",
               self.at
            )));
         }
         file
            .image
            .functions()
            .into_iter()
            .find(|&(start, _)| start == site)
            .ok_or_else(|| Error::Host(format!("{site:#x} starts no function")))?;
         let word = file
            .image
            .read_u32(site)
            .ok_or_else(|| Error::Host(format!("{site:#x} is unmapped")))?;
         let stub = relocate::detour(&[word], site, self.at, slot)
            .map_err(|err| Error::Host(err.to_string()))?;
         let branch = relocate::branch(site, self.at)
            .ok_or_else(|| Error::Host(format!("{site:#x} cannot reach {:#x}", self.at)))?;
         let site_at = file
            .file_offset(site)
            .ok_or_else(|| Error::Host(format!("{site:#x} has no file backing")))?;
         let pool_at = file
            .file_offset(self.at)
            .ok_or_else(|| Error::Host(format!("{:#x} has no file backing", self.at)))?;
         (site_at, pool_at, stub, branch)
      };
      let length = stub.len() * 4;
      let end = self
         .at
         .checked_add(length)
         .ok_or_else(|| Error::Host("the stub overflows".to_owned()))?;
      // The table grows with every hook, so the stub must leave it room too.
      let table = table_size(self.sites.len() + 1)
         .ok_or_else(|| Error::Host("the site table overflows".to_owned()))?
         .max(self.reserved);
      let limit = self
         .end
         .checked_sub(table)
         .ok_or_else(|| Error::Host("the site table does not fit".to_owned()))?;
      if end > limit {
         return Err(Error::Host(format!(
            "no room for a {length}-byte stub beside the site table"
         )));
      }
      data
         .get_mut(site_at..site_at + 4)
         .ok_or_else(|| Error::Host(format!("{site:#x} runs past the file")))?
         .copy_from_slice(&branch.to_le_bytes());
      for (word, chunk) in stub
         .iter()
         .zip(data[pool_at..pool_at + length].as_chunks_mut::<4>().0)
      {
         chunk.copy_from_slice(&word.to_le_bytes());
      }
      let hook = Hook {
         trampoline: self.at,
         slot,
      };
      self.sites.push(SiteEntry {
         hash,
         site,
         slot,
         aux,
      });
      self.at = end;
      self.slots[range].start = slot + 16;
      Ok(hook)
   }

   /// The next free slot and the range it comes from, without taking it.
   fn next_slot(&self) -> Option<(usize, usize)> {
      self.slots.iter().enumerate().find_map(|(range, slots)| {
         let end = slots.start.checked_add(16)?;
         (end <= slots.end).then_some((range, slots.start))
      })
   }

   /// Writes the site table at the end of the padding: entries, then the
   /// count and [`relocate::SITES_MAGIC`], so a runtime can read it back
   /// without locating patched code.
   pub fn finish(self, data: &mut [u8]) -> Result<(), Error> {
      let size = table_size(self.sites.len())
         .ok_or_else(|| Error::Host("the site table does not fit".to_owned()))?;
      let start = self
         .end
         .checked_sub(size)
         .ok_or_else(|| Error::Host("the site table does not fit".to_owned()))?;
      if start < self.at {
         return Err(Error::Host("the site table overlaps the stubs".to_owned()));
      }
      let file = MachOFile::parse("PhoenixFatClient", data).map_err(Error::Elf)?;
      let at = file
         .file_offset(start)
         .ok_or_else(|| Error::Host(format!("{start:#x} has no file backing")))?;
      let mut words = Vec::with_capacity(size / 8);
      // Addresses are stored from the padding's end, which the runtime knows,
      // so the image's slide cancels.
      for site in &self.sites {
         words.extend([
            site.hash,
            u64::try_from(site.site.wrapping_sub(self.end)).unwrap_or(0),
            u64::try_from(site.slot.wrapping_sub(self.end)).unwrap_or(0),
            site.aux,
         ]);
      }
      words.push(u64::try_from(self.sites.len()).unwrap_or(0));
      words.push(relocate::SITES_MAGIC);
      for (word, chunk) in words.iter().zip(data[at..at + size].as_chunks_mut::<8>().0) {
         chunk.copy_from_slice(&word.to_le_bytes());
      }
      Ok(())
   }
}

/// The iOS version the loader is built for, which the bundle now claims.
const IOS_MINIMUM: &str = "16.0";
/// Its major, so an older claim is never raised.
const IOS_MINIMUM_MAJOR: u32 = 16;

/// Makes an XML `Info.plist` installable on iOS 16: drops
/// `UISupportedDevices` so thinned iPad IPAs sideload onto iPhones (which
/// `UIDeviceFamily` already allows), and lowers `MinimumOSVersion`, which
/// Discord sets to its own floor and the installer enforces.
fn prepare_info_plist(data: &mut Vec<u8>) {
   strip_supported_devices(data);
   lower_minimum_os(data);
}

/// Removes `UISupportedDevices` from an XML `Info.plist`.
fn strip_supported_devices(data: &mut Vec<u8>) {
   const KEY: &str = "<key>UISupportedDevices</key>";
   let Ok(text) = std::str::from_utf8(data) else {
      return;
   };
   let Some(key_at) = text.find(KEY) else {
      return;
   };
   // Only the key and its array go: a minified plist has no whole line to
   // spare, and an empty array is `<array/>`.
   let after_key = key_at + KEY.len();
   let rest = text[after_key..].trim_start();
   let value_at = text.len() - rest.len();
   let Some(tail) = rest.strip_prefix("<array") else {
      return;
   };
   let tail = tail.trim_start();
   let length = if tail.starts_with("/>") {
      rest.len() - tail.len() + 2
   } else if tail.starts_with('>') {
      let Some(close) = rest.find("</array>") else {
         return;
      };
      close + "</array>".len()
   } else {
      return;
   };
   data.drain(key_at..value_at + length);
}

/// Replaces `MinimumOSVersion` with [`IOS_MINIMUM`] when it claims a newer
/// major, leaving an equal or older claim alone.
fn lower_minimum_os(data: &mut Vec<u8>) {
   let Some((at, len)) = std::str::from_utf8(data).ok().and_then(|text| {
      let key = text.find("<key>MinimumOSVersion</key>")?;
      let rest = &text[key..];
      let at = key + rest.find("<string>")? + "<string>".len();
      let len = text[at..].find("</string>")?;
      let major = text[at..at + len].split('.').next()?.parse::<u32>().ok()?;
      (major > IOS_MINIMUM_MAJOR).then_some((at, len))
   }) else {
      return;
   };
   data.splice(at..at + len, IOS_MINIMUM.bytes());
}

#[cfg(test)]
mod tests {
   use super::*;

   #[test]
   fn strips_ui_supported_devices_from_xml_plist() {
      let mut plist = br#"<?xml version="1.0" encoding="UTF-8"?>
<dict>
	<key>CFBundleName</key>
	<string>Discord</string>
	<key>UISupportedDevices</key>
	<array>
		<string>iPad14,1</string>
	</array>
	<key>UIDeviceFamily</key>
	<array>
		<integer>1</integer>
	</array>
</dict>
"#
      .to_vec();
      strip_supported_devices(&mut plist);
      let out = String::from_utf8(plist).unwrap();
      assert!(!out.contains("UISupportedDevices"));
      assert!(!out.contains("iPad14,1"));
      assert!(out.contains("UIDeviceFamily"));
   }

   #[test]
   fn strips_supported_devices_from_a_minified_plist() {
      let mut plist = br#"<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0"><dict><key>UISupportedDevices</key><array><string>iPad14,1</string></array><key>UIDeviceFamily</key><array><integer>1</integer></array></dict></plist>"#
         .to_vec();
      strip_supported_devices(&mut plist);
      let out = String::from_utf8(plist).unwrap();
      assert!(!out.contains("UISupportedDevices"), "{out}");
      assert!(!out.contains("iPad14,1"), "{out}");
      assert!(out.contains("<plist version=\"1.0\"><dict>"), "{out}");
      assert!(
         out.contains("<key>UIDeviceFamily</key><array><integer>1</integer></array>"),
         "{out}"
      );
   }

   #[test]
   fn strips_an_empty_supported_devices_array() {
      let mut plist =
         b"<dict><key>UISupportedDevices</key><array/><key>UIDeviceFamily</key><array><integer>1</integer></array></dict>"
            .to_vec();
      strip_supported_devices(&mut plist);
      let out = String::from_utf8(plist).unwrap();
      assert!(!out.contains("UISupportedDevices"), "{out}");
      assert!(
         out.contains("<key>UIDeviceFamily</key><array><integer>1</integer></array>"),
         "{out}"
      );
   }

   #[test]
   fn lowers_minimum_os_without_supported_devices() {
      let mut plist = br#"<?xml version="1.0" encoding="UTF-8"?>
<dict>
	<key>MinimumOSVersion</key>
	<string>18.0</string>
</dict>
"#
      .to_vec();
      prepare_info_plist(&mut plist);
      let out = String::from_utf8(plist).unwrap();
      assert!(out.contains("<string>16.0</string>"), "{out}");
   }

   #[test]
   fn keeps_an_older_minimum_os() {
      let mut plist = b"<dict><key>MinimumOSVersion</key><string>15.0</string></dict>".to_vec();
      prepare_info_plist(&mut plist);
      let out = String::from_utf8(plist).unwrap();
      assert!(out.contains("<string>15.0</string>"), "{out}");
   }

   /// `PHOENIX_FAT_CLIENT=<path to PhoenixFatClient> cargo test -p patcher -- --ignored`
   #[test]
   #[ignore = "needs a PhoenixFatClient binary"]
   fn hooks_the_bridge_dispatch() {
      let path = std::env::var("PHOENIX_FAT_CLIENT").unwrap();
      let mut data = std::fs::read(path).unwrap();
      let (site, stolen, host_call) = {
         let file = MachOFile::parse("PhoenixFatClient", &data).unwrap();
         let found = ios::bridge(&file.image).unwrap();
         let site = file.image.read_usize(found.vtable + found.dispatch).unwrap();
         let host_call = file
            .image
            .read_usize(found.host_vtable + ios::HOST_CALL)
            .unwrap();
         (site, file.image.read_u32(site).unwrap(), host_call)
      };
      let mut pool = Pool::new(&data, 2).unwrap();
      let hook = pool.hook(&mut data, site, "test", 0).unwrap();
      let patched = MachOFile::parse("PhoenixFatClient", &data).unwrap();
      assert_eq!(
         patched.image.read_u32(site).unwrap(),
         relocate::branch(site, hook.trampoline).unwrap()
      );
      let expected = relocate::detour(&[stolen], site, hook.trampoline, hook.slot).unwrap();
      let pool_at = patched.file_offset(hook.trampoline).unwrap();
      let wrote = (0..expected.len())
         .map(|index| {
            let from = pool_at + index * 4;
            u32::from_le_bytes(data[from..from + 4].try_into().unwrap())
         })
         .collect::<Vec<_>>();
      assert_eq!(wrote, expected);
      assert!(
         patched
            .image
            .segments
            .iter()
            .any(|segment| segment.writable && segment.contains(hook.slot))
      );
      let second = pool.hook(&mut data, host_call, "second", 0).unwrap();
      assert!(second.trampoline >= hook.trampoline + expected.len() * 4);
      assert_eq!(second.slot, hook.slot + 16);
      // A site that starts no function is refused, not patched.
      assert!(pool.hook(&mut data, site + 2, "miss", 0).is_err());
   }

   /// `PHOENIX_FAT_CLIENT=<path to PhoenixFatClient> cargo test -p patcher -- --ignored`
   #[test]
   #[ignore = "needs a PhoenixFatClient binary"]
   fn patches_the_bridge_dispatch() {
      let path = std::env::var("PHOENIX_FAT_CLIENT").unwrap();
      let mut data = std::fs::read(path).unwrap();
      patch_framework("PhoenixFatClient", &mut data).unwrap();
      let file = MachOFile::parse("PhoenixFatClient", &data).unwrap();
      let found = ios::bridge(&file.image).unwrap();
      let site = file.image.read_usize(found.vtable + found.dispatch).unwrap();
      // `__TEXT` starts at file offset 0 in this binary, so the stub's
      // address is its file offset.
      let stub_at = relocate::entry(file.image.read_u32(site).unwrap(), site).unwrap();
      let stub = (0..48usize)
         .map(|index| {
            let at = stub_at + index * 4;
            u32::from_le_bytes(data[at..at + 4].try_into().unwrap())
         })
         .collect::<Vec<_>>();
      let slot = relocate::slot(&stub, stub_at).unwrap();
      assert!(
         file.image
            .segments
            .iter()
            .any(|segment| segment.writable && segment.contains(slot))
      );
      // The site table at the end of the padding names both hooks.
      let end = file.payload_start();
      let word = |at: usize| u64::from_le_bytes(data[at..at + 8].try_into().unwrap());
      assert_eq!(word(end - 8), relocate::SITES_MAGIC);
      let count = usize::try_from(word(end - 16)).unwrap();
      assert_eq!(count, 2);
      let start = end - 16 - count * relocate::SITE_SIZE;
      let hashes = (0..count)
         .map(|index| word(start + index * relocate::SITE_SIZE))
         .collect::<Vec<_>>();
      assert!(hashes.contains(&relocate::site_hash("bridge_dispatch")));
      assert!(hashes.contains(&relocate::site_hash("emoji_check")));
   }

   /// `PHOENIX_FAT_CLIENT=<path to PhoenixFatClient> cargo test -p patcher -- --ignored`
   #[test]
   #[ignore = "needs a PhoenixFatClient binary"]
   fn loads_the_loader_from_the_framework() {
      let path = std::env::var("PHOENIX_FAT_CLIENT").unwrap();
      let mut data = std::fs::read(path).unwrap();
      let count = |data: &[u8]| u32::from_le_bytes(data[16..20].try_into().unwrap());
      let size = |data: &[u8]| u32::from_le_bytes(data[20..24].try_into().unwrap());
      let (before_count, before_size) = (count(&data), size(&data));
      load_weak("PhoenixFatClient", &mut data, LOADER_PATH).unwrap();
      assert_eq!(count(&data), before_count + 1);
      assert!(size(&data) > before_size);
      let commands = &data[..32 + size(&data) as usize];
      assert!(
         commands
            .windows(LOADER_PATH.len())
            .any(|window| window == LOADER_PATH.as_bytes())
      );
      // Already loaded: a second pass changes nothing.
      load_weak("PhoenixFatClient", &mut data, LOADER_PATH).unwrap();
      assert_eq!(count(&data), before_count + 1);
   }

   /// `__TEXT`'s link address, far from its file offset 0.
   const TEXT: usize = 0x1_0000_0000;
   /// Zero bytes between the load commands and the first section.
   const PADDING: usize = 0x1000;
   /// Size of `__text`.
   const TEXT_SIZE: usize = 0x100;
   /// `__AUTH_CONST`'s file bytes and its zero-fill tail.
   const AUTH_FILE: usize = 0x20;
   const AUTH_VM: usize = 0x60;
   /// `__DATA`'s section bytes and its zero-fill tail.
   const DATA_FILE: usize = 0x20;
   const DATA_VM: usize = 0x100;
   /// Function starts inside `__text`, from its first byte.
   const SITES: [usize; 3] = [0x10, 0x30, 0x50];
   /// `nop`, which a trampoline can replay anywhere.
   const NOP: u32 = 0xD503_201F;

   fn word(out: &mut Vec<u8>, value: u32) {
      out.extend_from_slice(&value.to_le_bytes());
   }

   fn long(out: &mut Vec<u8>, value: usize) {
      out.extend_from_slice(&u64::try_from(value).unwrap().to_le_bytes());
   }

   fn fixed(out: &mut Vec<u8>, name: &str) {
      let mut field = [0; 16];
      field[..name.len()].copy_from_slice(name.as_bytes());
      out.extend_from_slice(&field);
   }

   struct Section {
      name:   &'static str,
      addr:   usize,
      size:   usize,
      offset: usize,
      flags:  u32,
   }

   struct Segment {
      name:     &'static str,
      vmaddr:   usize,
      vmsize:   usize,
      fileoff:  usize,
      filesize: usize,
      prot:     u32,
      sections: Vec<Section>,
   }

   fn segment(out: &mut Vec<u8>, segment: &Segment) {
      word(out, LC_SEGMENT_64);
      word(out, u32::try_from(72 + segment.sections.len() * 80).unwrap());
      fixed(out, segment.name);
      long(out, segment.vmaddr);
      long(out, segment.vmsize);
      long(out, segment.fileoff);
      long(out, segment.filesize);
      word(out, segment.prot);
      word(out, segment.prot);
      word(out, u32::try_from(segment.sections.len()).unwrap());
      word(out, 0);
      for section in &segment.sections {
         fixed(out, section.name);
         fixed(out, segment.name);
         long(out, section.addr);
         long(out, section.size);
         word(out, u32::try_from(section.offset).unwrap());
         word(out, 0);
         word(out, 0);
         word(out, 0);
         word(out, section.flags);
         word(out, 0);
         word(out, 0);
         word(out, 0);
      }
   }

   /// ULEB128 deltas of [`SITES`] from `__TEXT`'s vmaddr, then the zero that
   /// ends the list.
   fn function_starts(payload: usize) -> Vec<u8> {
      let mut out = Vec::new();
      let mut last = 0;
      for site in SITES {
         let at = payload + site;
         let mut delta = at - last;
         last = at;
         loop {
            let byte = u8::try_from(delta & 0x7F).unwrap();
            delta >>= 7;
            if delta == 0 {
               out.push(byte);
               break;
            }
            out.push(byte | 0x80);
         }
      }
      out.push(0);
      out
   }

   /// A thin arm64 Mach-O built in memory, hostile to what the pool assumes:
   /// `__TEXT` is not mapped at its file offset, `__AUTH_CONST` is the first
   /// writable segment and has a zero-fill tail, and three functions are named
   /// by `LC_FUNCTION_STARTS`.
   struct Fixture {
      data:       Vec<u8>,
      /// End of the load commands, where the header padding starts.
      header_end: usize,
      /// First section offset, where the header padding ends.
      payload:    usize,
      /// `__AUTH_CONST`'s link-address range.
      auth:       Range<usize>,
      /// `__DATA`'s link-address range.
      writable:   Range<usize>,
      /// End of `__DATA`'s section, where its zero-fill tail starts.
      used:       usize,
      sites:      [usize; 3],
   }

   impl Fixture {
      fn new() -> Self {
         const COMMANDS: usize = (72 + 80) + 72 + (72 + 80) + 72 + 16;
         let header_end = HEADER + COMMANDS;
         let payload = header_end + PADDING;
         let text_end = payload + TEXT_SIZE;
         let auth_off = text_end;
         let data_off = auth_off + AUTH_FILE;
         let link_off = data_off + DATA_FILE;
         let total = link_off + 8;
         let auth = TEXT + 0x2000;
         let writable = TEXT + 0x4000;
         let starts = function_starts(payload);

         let mut out = Vec::with_capacity(total);
         word(&mut out, MH_MAGIC_64);
         word(&mut out, 0x0100_000C); // CPU_TYPE_ARM64
         word(&mut out, 0);
         word(&mut out, 6); // MH_DYLIB
         word(&mut out, 5); // load commands
         word(&mut out, u32::try_from(COMMANDS).unwrap());
         word(&mut out, 0);
         word(&mut out, 0);
         segment(&mut out, &Segment {
            name:     "__TEXT",
            vmaddr:   TEXT,
            vmsize:   0x2000,
            fileoff:  0,
            filesize: text_end,
            prot:     5,
            sections: vec![Section {
               name:   "__text",
               addr:   TEXT + payload,
               size:   TEXT_SIZE,
               offset: payload,
               flags:  0x8000_0400,
            }],
         });
         segment(&mut out, &Segment {
            name:     "__AUTH_CONST",
            vmaddr:   auth,
            vmsize:   AUTH_VM,
            fileoff:  auth_off,
            filesize: AUTH_FILE,
            prot:     3,
            sections: Vec::new(),
         });
         segment(&mut out, &Segment {
            name:     "__DATA",
            vmaddr:   writable,
            vmsize:   DATA_VM,
            fileoff:  data_off,
            filesize: DATA_FILE,
            prot:     3,
            sections: vec![Section {
               name:   "__data",
               addr:   writable,
               size:   DATA_FILE,
               offset: data_off,
               flags:  0,
            }],
         });
         segment(&mut out, &Segment {
            name:     "__LINKEDIT",
            vmaddr:   TEXT + 0x5000,
            vmsize:   8,
            fileoff:  link_off,
            filesize: 8,
            prot:     1,
            sections: Vec::new(),
         });
         word(&mut out, 0x26); // LC_FUNCTION_STARTS
         word(&mut out, 16);
         word(&mut out, u32::try_from(link_off).unwrap());
         word(&mut out, u32::try_from(starts.len()).unwrap());

         assert_eq!(out.len(), header_end);
         out.resize(payload + TEXT_SIZE, 0);
         for site in SITES {
            let at = payload + site;
            out[at..at + 4].copy_from_slice(&NOP.to_le_bytes());
         }
         out.resize(auth_off + AUTH_FILE, 0xA5);
         out.resize(total, 0);
         out[link_off..link_off + starts.len()].copy_from_slice(&starts);

         Self {
            data: out,
            header_end,
            payload,
            auth: auth..auth + AUTH_VM,
            writable: writable..writable + DATA_VM,
            used: writable + DATA_FILE,
            sites: SITES.map(|site| TEXT + payload + site),
         }
      }
   }

   #[test]
   fn pool_addresses_are_link_addresses() {
      let mut fixture = Fixture::new();
      let mut pool = Pool::new(&fixture.data, 1).unwrap();
      let site = fixture.sites[0];
      let stolen = MachOFile::parse("test", &fixture.data)
         .unwrap()
         .image
         .read_u32(site)
         .unwrap();
      let hook = pool.hook(&mut fixture.data, site, "first", 0).unwrap();
      // The stub is in the padding, addressed above __TEXT's vmaddr.
      assert!(hook.trampoline >= TEXT + fixture.header_end);
      assert!(hook.trampoline < TEXT + fixture.payload);

      let file = MachOFile::parse("test", &fixture.data).unwrap();
      let pool_at = file.file_offset(hook.trampoline).unwrap();
      assert_eq!(pool_at, hook.trampoline - TEXT);
      assert_ne!(pool_at, hook.trampoline);
      // The veneer at the site decodes to the stub.
      let site_at = file.file_offset(site).unwrap();
      let veneer = u32::from_le_bytes(fixture.data[site_at..site_at + 4].try_into().unwrap());
      assert_eq!(relocate::entry(veneer, site), Some(hook.trampoline));
      // The stub's words sit at the file offset, not the link address.
      let expected = relocate::detour(&[stolen], site, hook.trampoline, hook.slot).unwrap();
      let wrote = (0..expected.len())
         .map(|index| {
            let at = pool_at + index * 4;
            u32::from_le_bytes(fixture.data[at..at + 4].try_into().unwrap())
         })
         .collect::<Vec<_>>();
      assert_eq!(wrote, expected);
   }

   #[test]
   fn handler_slot_lands_in_data_not_auth_const() {
      let mut fixture = Fixture::new();
      let mut pool = Pool::new(&fixture.data, 1).unwrap();
      let hook = pool.hook(&mut fixture.data, fixture.sites[0], "first", 0).unwrap();
      assert!(
         !fixture.auth.contains(&hook.slot),
         "slot {:#x} landed in __AUTH_CONST",
         hook.slot
      );
      assert!(
         fixture.writable.contains(&hook.slot),
         "slot {:#x} is not in __DATA",
         hook.slot
      );
      assert!(
         hook.slot >= fixture.used,
         "slot {:#x} is not in the zero-fill tail",
         hook.slot
      );
      assert_eq!(hook.slot % 16, 0);
   }

   #[test]
   fn two_hooks_get_distinct_stubs_and_slots() {
      let mut fixture = Fixture::new();
      let mut pool = Pool::new(&fixture.data, 2).unwrap();
      let first = pool.hook(&mut fixture.data, fixture.sites[0], "first", 0).unwrap();
      let second = pool.hook(&mut fixture.data, fixture.sites[1], "second", 0).unwrap();
      assert!(second.trampoline > first.trampoline);
      assert_eq!(second.slot, first.slot + 16);
      // Refusals leave the image untouched.
      let before = fixture.data.clone();
      assert!(pool.hook(&mut fixture.data, fixture.sites[0], "third", 0).is_err());
      assert!(pool.hook(&mut fixture.data, fixture.sites[2], "first", 0).is_err());
      assert!(pool.hook(&mut fixture.data, fixture.sites[2] + 2, "miss", 0).is_err());
      assert_eq!(fixture.data, before);
   }

   #[test]
   fn a_full_slot_range_moves_to_the_next() {
      let mut pool = Pool {
         at: 0x1000,
         end: 0x2000,
         reserved: 0,
         slots: vec![0x4000..0x4010, 0x5000..0x5010],
         sites: Vec::new(),
      };
      assert_eq!(pool.next_slot(), Some((0, 0x4000)));
      pool.slots[0].start = 0x4010;
      assert_eq!(pool.next_slot(), Some((1, 0x5000)));
   }

   #[test]
   fn new_refuses_a_site_table_larger_than_the_padding() {
      let fixture = Fixture::new();
      assert!(Pool::new(&fixture.data, 1).is_ok());
      // One entry per padding byte cannot fit its own table.
      assert!(Pool::new(&fixture.data, PADDING).is_err());
   }

   #[test]
   fn a_stub_leaves_room_for_its_site_table() {
      let mut fixture = Fixture::new();
      let site = fixture.sites[0];
      let slot = fixture.writable.start;
      let stolen = MachOFile::parse("test", &fixture.data)
         .unwrap()
         .image
         .read_u32(site)
         .unwrap();
      let end = TEXT + fixture.payload;
      let stub = relocate::detour(&[stolen], site, end - 0x200, slot)
         .unwrap()
         .len()
         * 4;
      let table = 16 + relocate::SITE_SIZE;
      let mut pool = Pool {
         at: end - (stub + table - 4),
         end,
         reserved: 0,
         slots: std::iter::once(slot..fixture.writable.end).collect(),
         sites: Vec::new(),
      };
      // Room for the stub, but four bytes short of its table entry.
      let before = fixture.data.clone();
      assert!(pool.hook(&mut fixture.data, site, "first", 0).is_err());
      assert_eq!(fixture.data, before);
      // With those four bytes it hooks, and the table fits after it.
      pool.at -= 4;
      assert!(pool.hook(&mut fixture.data, site, "first", 0).is_ok());
      pool.finish(&mut fixture.data).unwrap();
   }

   #[test]
   fn finish_writes_the_site_table() {
      let mut fixture = Fixture::new();
      let mut pool = Pool::new(&fixture.data, 2).unwrap();
      let first = pool.hook(&mut fixture.data, fixture.sites[0], "first", 7).unwrap();
      let second = pool.hook(&mut fixture.data, fixture.sites[1], "second", 9).unwrap();
      pool.finish(&mut fixture.data).unwrap();

      let end = fixture.payload;
      let base = TEXT + end;
      let word = |at: usize| u64::from_le_bytes(fixture.data[at..at + 8].try_into().unwrap());
      assert_eq!(word(end - 8), relocate::SITES_MAGIC);
      let count = usize::try_from(word(end - 16)).unwrap();
      assert_eq!(count, 2);
      let start = end - 16 - count * relocate::SITE_SIZE;
      let entry = |index: usize| {
         let at = start + index * relocate::SITE_SIZE;
         [word(at), word(at + 8), word(at + 16), word(at + 24)]
      };
      let offset = |value: u64| usize::try_from(value).unwrap();
      let first_entry = entry(0);
      assert_eq!(first_entry[0], relocate::site_hash("first"));
      assert_eq!(base.wrapping_add(offset(first_entry[1])), fixture.sites[0]);
      assert_eq!(base.wrapping_add(offset(first_entry[2])), first.slot);
      assert_eq!(first_entry[3], 7);
      let second_entry = entry(1);
      assert_eq!(second_entry[0], relocate::site_hash("second"));
      assert_eq!(base.wrapping_add(offset(second_entry[1])), fixture.sites[1]);
      assert_eq!(base.wrapping_add(offset(second_entry[2])), second.slot);
      assert_eq!(second_entry[3], 9);
   }

   #[test]
   fn load_weak_after_pool_new_is_refused() {
      let mut fixture = Fixture::new();
      let mut pool = Pool::new(&fixture.data, 1).unwrap();
      load_weak("test", &mut fixture.data, LOADER_PATH).unwrap();
      let before = fixture.data.clone();
      assert!(pool.hook(&mut fixture.data, fixture.sites[0], "first", 0).is_err());
      assert_eq!(fixture.data, before);
   }

   #[test]
   fn load_weak_refuses_malformed_headers() {
      let header = |count: u32, size: u32| {
         let mut data = Vec::new();
         word(&mut data, MH_MAGIC_64);
         word(&mut data, 0x0100_000C); // CPU_TYPE_ARM64
         word(&mut data, 0);
         word(&mut data, 6); // MH_DYLIB
         word(&mut data, count);
         word(&mut data, size);
         word(&mut data, 0);
         word(&mut data, 0);
         data
      };
      // A command whose cmdsize is zero would spin the walk.
      let mut zero = header(1, 8);
      word(&mut zero, LC_SEGMENT_64);
      word(&mut zero, 0);
      assert!(load_weak("test", &mut zero, LOADER_PATH).is_err());
      // sizeofcmds that wraps `32 + size` on a 32-bit usize.
      let mut wrap = header(1, u32::MAX);
      wrap.resize(HEADER + 8, 0);
      assert!(load_weak("test", &mut wrap, LOADER_PATH).is_err());
   }
}
