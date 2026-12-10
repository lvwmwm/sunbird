//! Pointer slots in an image's data that name code.
//!
//! These are the raw surface a runtime mirror has to work with: every word in
//! data that holds an address inside executable memory, whether it sits in a
//! vtable, a Swift witness table, a method list or a plain function pointer
//! table. Swapping one is a data write, which a jailed iOS app may do, so this
//! needs no patched text.

use crate::image::Image;

/// A pointer-sized word in data that points into executable memory.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Slot {
   /// Address of the word.
   pub at:     usize,
   /// The code address it holds.
   pub target: usize,
}

/// A run of consecutive pointer slots into code, like a vtable or a Swift
/// witness table.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Table {
   /// Address of the first word.
   pub at:      usize,
   /// The code addresses it holds.
   pub targets: Vec<usize>,
}

/// Every run of two or more consecutive pointer slots into code, in address
/// order.
#[must_use]
pub fn tables(image: &Image<'_>) -> Vec<Table> {
   let ranges = code_ranges(image);
   let mut tables = Vec::new();
   for segment in image
      .segments
      .iter()
      .filter(|segment| !segment.executable)
   {
      let words = segment.bytes.as_chunks::<8>().0;
      let mut run = Vec::new();
      for (index, word) in words.iter().enumerate() {
         let target = usize::try_from(u64::from_le_bytes(*word))
            .ok()
            .filter(|&target| contains(&ranges, target));
         if let Some(target) = target {
            run.push(target);
         } else if run.len() >= 2 {
            tables.push(Table {
               at:      segment.addr + (index - run.len()) * 8,
               targets: std::mem::take(&mut run),
            });
         } else {
            run.clear();
         }
      }
      if run.len() >= 2 {
         tables.push(Table {
            at:      segment.addr + (words.len() - run.len()) * 8,
            targets: run,
         });
      }
   }
   tables.sort_unstable_by_key(|table| table.at);
   tables
}

/// Every pointer slot in `image`'s non-executable memory that holds a code
/// address, in address order.
#[must_use]
pub fn slots(image: &Image<'_>) -> Vec<Slot> {
   let ranges = code_ranges(image);
   let mut slots = image
      .segments
      .iter()
      .filter(|segment| !segment.executable)
      .flat_map(|segment| {
         segment
            .bytes
            .as_chunks::<8>()
            .0
            .iter()
            .enumerate()
            .filter_map(|(index, word)| {
               let target = usize::try_from(u64::from_le_bytes(*word)).ok()?;
               contains(&ranges, target).then_some(Slot {
                  at:     segment.addr + index * 8,
                  target,
               })
            })
            .collect::<Vec<_>>()
      })
      .collect::<Vec<_>>();
   slots.sort_unstable_by_key(|slot| slot.at);
   slots
}

/// The address ranges of executable segments, sorted and merged, since
/// ELF loads can overlap at page boundaries.
fn code_ranges(image: &Image<'_>) -> Vec<(usize, usize)> {
   let mut ranges = image
      .segments
      .iter()
      .filter(|segment| segment.executable)
      .map(|segment| (segment.addr, segment.addr + segment.bytes.len()))
      .collect::<Vec<_>>();
   ranges.sort_unstable();
   let mut merged: Vec<(usize, usize)> = Vec::with_capacity(ranges.len());
   for (start, end) in ranges {
      match merged.last_mut() {
         Some(last) if start <= last.1 => last.1 = last.1.max(end),
         _ => merged.push((start, end)),
      }
   }
   merged
}

/// Whether `addr` falls in one of the sorted `ranges`.
fn contains(ranges: &[(usize, usize)], addr: usize) -> bool {
   let index = ranges.partition_point(|&(start, _)| start <= addr);
   index > 0 && addr < ranges[index - 1].1
}

/// The slots this process swapped, so they can be put back.
#[derive(Default)]
pub struct Seams {
   installed: Vec<Installed>,
}

struct Installed {
   at:       usize,
   previous: usize,
}

impl Seams {
   #[must_use]
   pub const fn new() -> Self {
      Self {
         installed: Vec::new(),
      }
   }

   /// Points the slot at `at`, which must hold a code address, to `value`.
   /// Returns the address it held.
   ///
   /// # Safety
   ///
   /// Code that reads the slot must accept the new value, and `value` must
   /// stay valid while it is installed.
   pub unsafe fn swap(
      &mut self,
      image: &Image<'static>,
      at: usize,
      value: usize,
   ) -> Result<usize, crate::Error> {
      let previous = image.read_usize(at).ok_or(crate::Error::Unmapped { addr: at })?;
      if !contains(&code_ranges(image), previous) {
         return Err(crate::Error::NoSeam { addr: at });
      }
      // SAFETY: forwarded from the caller, and the slot is an aligned word.
      let held = unsafe { image.swap_words(&[(at, value)])? };
      let previous = held.first().copied().unwrap_or(previous);
      self.installed.push(Installed { at, previous });
      Ok(previous)
   }

   /// Puts every swapped slot back, newest first.
   ///
   /// # Safety
   ///
   /// As for [`Seams::swap`], with the values that were there before.
   pub unsafe fn restore(&mut self, image: &Image<'static>) -> Result<(), crate::Error> {
      while let Some(installed) = self.installed.last() {
         // SAFETY: forwarded from the caller, with the value the slot held.
         unsafe { image.swap_words(&[(installed.at, installed.previous)])? };
         self.installed.pop();
      }
      Ok(())
   }
}

#[cfg(test)]
mod tests {
   use std::borrow::Cow;

   use super::{
      Seams,
      Slot,
      Table,
      slots,
      tables,
   };
   use crate::image::{
      DataHits,
      Format,
      Image,
      Segment,
   };

   #[test]
   fn finds_only_slots_into_code() {
      let code = [0u8; 32];
      let mut data = [0u8; 32];
      data[0..8].copy_from_slice(&0x1004u64.to_le_bytes()); // into code
      data[8..16].copy_from_slice(&0x1008u64.to_le_bytes()); // into code
      data[16..24].copy_from_slice(&0x9999u64.to_le_bytes()); // nowhere
      data[24..32].copy_from_slice(&0x100cu64.to_le_bytes()); // into code
      let image = Image {
         path: String::new(),
         format: Format::MachO,
         build_id: None,
         segments: vec![
            Segment {
               addr: 0x1000,
               bytes: Cow::Borrowed(&code),
               executable: true,
               writable: false,
            },
            Segment {
               addr: 0x2000,
               bytes: Cow::Borrowed(&data),
               executable: false,
               writable: true,
            },
         ],
         eh_frame_hdr: None,
         arm_exidx: None,
         pdata: None,
         pointer_width: 8,
         function_starts: None,
         data_hits: DataHits::default(),
      };
      assert_eq!(slots(&image), [
         Slot {
            at:     0x2000,
            target: 0x1004,
         },
         Slot {
            at:     0x2008,
            target: 0x1008,
         },
         Slot {
            at:     0x2018,
            target: 0x100c,
         },
      ]);
      assert_eq!(tables(&image), [Table {
         at:      0x2000,
         targets: vec![0x1004, 0x1008],
      }]);
   }

   #[test]
   fn swaps_and_restores_a_slot() {
      let bytes: &'static mut [u8] = Box::leak(vec![0u8; 0x1000].into_boxed_slice());
      let base = bytes.as_ptr() as usize;
      let slot = base + 0x800;
      bytes[0x800..0x808].copy_from_slice(&(base + 4).to_le_bytes());
      let image = Image {
         path: String::new(),
         format: Format::MachO,
         build_id: None,
         segments: vec![
            Segment {
               addr: base,
               bytes: Cow::Borrowed(&bytes[..0x100]),
               executable: true,
               writable: false,
            },
            Segment {
               addr: base + 0x800,
               bytes: Cow::Borrowed(&bytes[0x800..0x808]),
               executable: false,
               writable: true,
            },
         ],
         eh_frame_hdr: None,
         arm_exidx: None,
         pdata: None,
         pointer_width: 8,
         function_starts: None,
         data_hits: DataHits::default(),
      };
      let mut seams = Seams::new();
      // SAFETY: the slot holds a code address and nothing else reads it.
      let previous = unsafe { seams.swap(&image, slot, base + 8) }.unwrap();
      assert_eq!(previous, base + 4);
      assert_eq!(image.read_usize(slot), Some(base + 8));
      // SAFETY: putting back what the slot held.
      unsafe { seams.restore(&image) }.unwrap();
      assert_eq!(image.read_usize(slot), Some(base + 4));
      // A slot that holds no code address is refused.
      assert!(unsafe { seams.swap(&image, slot + 8, base) }.is_err());
   }
}
