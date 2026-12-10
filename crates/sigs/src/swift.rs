//! Swift type metadata of a Mach-O image, for naming what a mirror can swap.
//!
//! `__swift5_types` holds 32-bit relative pointers to type context
//! descriptors, each naming a nominal type. The metadata a descriptor
//! describes is not stored in it: value metadata starts with a kind word and
//! its descriptor pointer, while class metadata keeps the descriptor after
//! the class object header. So the mapping is recovered by scanning data for
//! descriptor pointers and reading the header word before each one.

use std::collections::HashMap;

use phoenix_hook::{
   image::Image,
   seams,
};

use crate::{
   Found,
   file::{
      MachOFile,
      Section,
   },
};

/// The kind mask of a context descriptor's flags.
const KIND: u32 = 0x1F;
/// A module context, the top of a name's parent chain.
const MODULE: u32 = 0;
/// The context kinds of nominal types: class, struct and enum.
const CLASS: u32 = 0x10;
const STRUCT: u32 = 0x11;
const ENUM: u32 = 0x12;

/// Metadata kinds of nominal value types, the first word of their metadata.
const STRUCT_METADATA: usize = 0x200;
const ENUM_METADATA: usize = 0x201;
const OPTIONAL_METADATA: usize = 0x202;
const FOREIGN_CLASS_METADATA: usize = 0x203;
const FOREIGN_REFERENCE_METADATA: usize = 0x204;

/// Where class metadata keeps its descriptor: after Superclass,
/// `CacheData[2]`, Data, Flags, the instance sizes and the class bounds.
const CLASS_DESCRIPTOR: usize = 0x40;

/// The largest class object size believed when matching class bounds.
const MAX_CLASS_SIZE: usize = 0x10000;

/// The longest name read from a descriptor.
const NAME_LIMIT: usize = 512;

/// The deepest parent chain followed.
const MAX_DEPTH: usize = 8;

/// One nominal Swift type named by the image's `__swift5_types`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SwiftType {
   /// The demangled name, qualified by its parent contexts.
   pub name:       String,
   /// Address of the type context descriptor.
   pub descriptor: usize,
   /// Every metadata object whose descriptor field references the descriptor.
   pub metadata:   Vec<usize>,
   /// Entries in method-list tables that follow the descriptor or one of its
   /// metadata objects.
   pub methods:    usize,
}

impl SwiftType {
   /// How much of the runtime surface this names: metadata objects plus
   /// method-list entries.
   #[must_use]
   pub const fn entries(&self) -> usize {
      self.metadata.len() + self.methods
   }
}

/// Every nominal type in `file`'s `__swift5_types`, with the metadata objects
/// and method-list entries that reference it.
pub fn types(file: &MachOFile<'_>) -> Found<Vec<SwiftType>> {
   let image = &file.image;
   let types = section(file, "__swift5_types").ok_or("no __swift5_types")?;

   // Descriptors in section order, and the flags kind of each.
   let mut order = Vec::new();
   let mut kinds = HashMap::<usize, u32>::new();
   for index in 0..types.size / 4 {
      let Some(field) = types.addr.checked_add(index * 4) else {
         break;
      };
      let Some(descriptor) = relative(image, field)
         .filter(|&descriptor| descriptor != field && descriptor % 4 == 0)
      else {
         continue;
      };
      let Some(flags) = image.read_u32(descriptor) else {
         continue;
      };
      if kinds.insert(descriptor, flags & KIND).is_none() {
         order.push(descriptor);
      }
   }
   if order.is_empty() {
      return Err("no type descriptors in __swift5_types".into());
   }

   // The name of each descriptor, and its position in the result.
   let mut found = Vec::with_capacity(order.len());
   let mut positions = HashMap::<usize, usize>::new();
   for descriptor in &order {
      let Some(name) = name(image, *descriptor) else {
         continue;
      };
      positions.insert(*descriptor, found.len());
      found.push(SwiftType {
         name,
         descriptor: *descriptor,
         metadata: Vec::new(),
         methods: 0,
      });
   }

   for (metadata, descriptor) in metadata(file, &kinds) {
      if let Some(&position) = positions.get(&descriptor) {
         found[position].metadata.push(metadata);
      }
   }
   for type_ in &mut found {
      type_.metadata.sort_unstable();
      type_.metadata.dedup();
   }

   // A table of code pointers belongs to the type whose descriptor or metadata
   // the word before it names.
   let mut owners = kinds
      .keys()
      .map(|descriptor| (*descriptor, *descriptor))
      .collect::<HashMap<usize, usize>>();
   for type_ in &found {
      for metadata in &type_.metadata {
         owners.insert(*metadata, type_.descriptor);
      }
   }
   for table in seams::tables(image) {
      let Some(pointer) = table
         .at
         .checked_sub(8)
         .and_then(|before| image.read_usize(before))
      else {
         continue;
      };
      let Some(&descriptor) = owners.get(&pointer) else {
         continue;
      };
      if let Some(&position) = positions.get(&descriptor) {
         found[position].methods += table.targets.len();
      }
   }

   Ok(found)
}

/// The named section `name`. `__const` appears in both `__DATA_CONST` and
/// `__RODATA`, and the load order puts the metadata one first.
fn section<'a>(file: &'a MachOFile<'_>, name: &str) -> Option<&'a Section> {
   file.sections().iter().find(|section| section.name == name)
}

/// The address a 32-bit relative pointer at `field` names.
fn relative(image: &Image<'_>, field: usize) -> Option<usize> {
   let offset = image.read_u32(field)?.cast_signed();
   field.checked_add_signed(isize::try_from(offset).ok()?)
}

/// The parent context of the descriptor at `at`, or `None` at the top.
fn parent(image: &Image<'_>, at: usize) -> Option<usize> {
   let field = at.checked_add(4)?;
   let offset = image.read_u32(field)?.cast_signed();
   if offset == 0 {
      return None;
   }
   field.checked_add_signed(isize::try_from(offset).ok()?)
}

/// The printable, NUL-terminated ASCII string at `at`.
fn string(image: &Image<'_>, at: usize) -> Option<String> {
   let mut bytes = Vec::new();
   for index in 0..NAME_LIMIT {
      let byte = *image.read(at.checked_add(index)?, 1)?.first()?;
      if byte == 0 {
         return (!bytes.is_empty()).then(|| String::from_utf8_lossy(&bytes).into_owned());
      }
      if !byte.is_ascii_graphic() && byte != b' ' {
         return None;
      }
      bytes.push(byte);
   }
   None
}

/// The display name of the descriptor at `descriptor`: its own name and its
/// parents up to the module.
fn name(image: &Image<'_>, descriptor: usize) -> Option<String> {
   let mut parts = vec![context_name(image, descriptor)?];
   let mut at = descriptor;
   for _ in 0..MAX_DEPTH {
      if image.read_u32(at)? & KIND == MODULE {
         break;
      }
      let Some(next) = parent(image, at) else {
         break;
      };
      if next == at || image.read_u32(next).is_none_or(|flags| !known_kind(flags & KIND)) {
         break;
      }
      if let Some(part) = context_name(image, next) {
         parts.push(part);
      }
      at = next;
   }

   let mut name = String::new();
   for part in parts.iter().rev() {
      if part.is_empty() || name == *part {
         continue;
      }
      if name.is_empty() {
         name.push_str(part);
      } else if part.starts_with(&format!("{name}.")) {
         // A demangled child already carries its ancestors.
         name.clone_from(part);
      } else {
         name.push('.');
         name.push_str(part);
      }
   }
   (!name.is_empty()).then_some(name)
}

/// The demangled own name of the context descriptor at `at`.
fn context_name(image: &Image<'_>, at: usize) -> Option<String> {
   let raw = string(image, relative(image, at.checked_add(8)?)?)?;
   Some(demangle(&raw))
}

/// Whether `kind` is a context descriptor kind this knows.
const fn known_kind(kind: u32) -> bool {
   matches!(kind, 0..=4 | 0x10..=0x1F)
}

/// Demangles enough of a Swift name for display: legacy `_TtC`/`_TtV`/`_T0`
/// prefixes and bare length-prefixed names into dotted components, and
/// anything it does not recognize stays as written.
fn demangle(raw: &str) -> String {
   let body = raw
      .strip_prefix("_Tt")
      .map(strip_entity)
      .or_else(|| {
         raw.strip_prefix("_T0")
            .or_else(|| raw.starts_with(|c: char| c.is_ascii_digit()).then_some(raw))
      });
   body.and_then(components)
      .map_or_else(|| raw.to_owned(), |parts| parts.join("."))
}

/// Drops the entity-kind letter of a legacy `_Tt` name, `C` for a class, `V`
/// for a struct, and so on.
fn strip_entity(rest: &str) -> &str {
   let mut chars = rest.chars();
   match chars.next() {
      Some(letter) if letter.is_ascii_uppercase() => chars.as_str(),
      _ => rest,
   }
}

/// The `Module.Identifier` components of a length-prefixed Swift name, or
/// `None` when the counts do not line up.
fn components(raw: &str) -> Option<Vec<&str>> {
   let mut parts = Vec::new();
   let mut rest = raw;
   while !rest.is_empty() {
      let digits = rest.find(|c: char| !c.is_ascii_digit())?;
      if digits == 0 {
         return None;
      }
      let len: usize = rest.get(..digits)?.parse().ok()?;
      let (part, tail) = rest.get(digits..)?.split_at_checked(len)?;
      if !part
         .chars()
         .all(|c| c.is_ascii_alphanumeric() || c == '_')
      {
         return None;
      }
      parts.push(part);
      rest = tail;
   }
   Some(parts)
}

/// Every metadata object whose type descriptor is in `descriptors`, as
/// `(metadata, descriptor)`.
fn metadata(file: &MachOFile<'_>, descriptors: &HashMap<usize, u32>) -> Vec<(usize, usize)> {
   let image = &file.image;
   let mut found = Vec::new();
   for section in data_sections(file) {
      let Some(bytes) = image.read(section.addr, section.size) else {
         continue;
      };
      for (index, word) in bytes.as_chunks::<8>().0.iter().enumerate() {
         let Some(value) = usize::try_from(u64::from_le_bytes(*word)).ok() else {
            continue;
         };
         let Some(&kind) = descriptors.get(&value) else {
            continue;
         };
         let Some(slot) = section.addr.checked_add(index * 8) else {
            break;
         };
         let Some(before) = slot.checked_sub(8) else {
            continue;
         };
         let Some(header) = image.read_usize(before) else {
            continue;
         };
         if let Some(expected) = value_kind(header) {
            if expected == kind {
               found.push((before, value));
            }
         } else if class_bounds(header)
            && kind == CLASS
            && let Some(metadata) = slot.checked_sub(CLASS_DESCRIPTOR)
         {
            found.push((metadata, value));
         }
      }
   }
   found
}

/// The data sections holding type metadata: `__DATA_CONST,__const`, and
/// `__DATA,__data`/`__objc_data`, where writable class metadata lives.
fn data_sections<'a>(file: &'a MachOFile<'_>) -> Vec<&'a Section> {
   ["__const", "__data", "__objc_data"]
      .iter()
      .filter_map(|name| section(file, name))
      .collect()
}

/// The descriptor kind a value metadata kind word expects, or `None` when
/// `word` is not a value metadata kind.
const fn value_kind(word: usize) -> Option<u32> {
   match word {
      STRUCT_METADATA => Some(STRUCT),
      ENUM_METADATA | OPTIONAL_METADATA => Some(ENUM),
      FOREIGN_CLASS_METADATA | FOREIGN_REFERENCE_METADATA => Some(CLASS),
      _ => None,
   }
}

/// Whether `word` is the `{ClassSize, ClassAddressPoint}` pair that class
/// metadata keeps right before its descriptor.
const fn class_bounds(word: usize) -> bool {
   let size = word & 0xFFFF_FFFF;
   let point = word >> 32;
   point < size && point < MAX_CLASS_SIZE && size <= MAX_CLASS_SIZE && size.is_multiple_of(8)
}

#[cfg(test)]
mod tests {
   use super::{
      MachOFile,
      demangle,
      types,
   };

   #[test]
   fn demangles_legacy_names() {
      assert_eq!(
         demangle("_TtC14LibdiscordHost11AppDelegate"),
         "LibdiscordHost.AppDelegate"
      );
      assert_eq!(demangle("_TtV7Discord4View"), "Discord.View");
      assert_eq!(demangle("_T07Discord4View"), "Discord.View");
      assert_eq!(demangle("10DiscordKit"), "DiscordKit");
   }

   #[test]
   fn keeps_names_it_cannot_decode() {
      assert_eq!(demangle("SubscriptionWrapper"), "SubscriptionWrapper");
      assert_eq!(demangle("_TtC14Libdiscord"), "_TtC14Libdiscord");
      assert_eq!(demangle("14Short"), "14Short");
      assert_eq!(demangle("$s7Discord4ViewV"), "$s7Discord4ViewV");
   }

   /// `PHOENIX_FAT_CLIENT=<PhoenixFatClient> cargo test -p phoenix-sigs \
   /// --features file -- --ignored`
   #[test]
   #[ignore = "needs a PhoenixFatClient binary"]
   fn names_types() {
      let path = std::env::var("PHOENIX_FAT_CLIENT").unwrap();
      let data = std::fs::read(path).unwrap();
      let file = MachOFile::parse("PhoenixFatClient", &data).unwrap();
      let types = types(&file).unwrap();
      assert!(types.len() > 1000);
      assert!(
         types
            .iter()
            .any(|type_| type_.name == "LibdiscordHost.AppDelegate")
      );
      assert!(types.iter().all(|type_| !type_.name.is_empty()));
   }
}
