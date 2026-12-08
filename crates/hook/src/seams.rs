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

/// The address ranges of executable segments, sorted.
fn code_ranges(image: &Image<'_>) -> Vec<(usize, usize)> {
   let mut ranges = image
      .segments
      .iter()
      .filter(|segment| segment.executable)
      .map(|segment| (segment.addr, segment.addr + segment.bytes.len()))
      .collect::<Vec<_>>();
   ranges.sort_unstable();
   ranges
}

/// Whether `addr` falls in one of the sorted `ranges`.
fn contains(ranges: &[(usize, usize)], addr: usize) -> bool {
   let index = ranges.partition_point(|&(start, _)| start <= addr);
   index > 0 && addr < ranges[index - 1].1
}

#[cfg(test)]
mod tests {
   use std::borrow::Cow;

   use super::{
      Slot,
      slots,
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
      data[8..16].copy_from_slice(&0x9999u64.to_le_bytes()); // nowhere
      data[16..24].copy_from_slice(&0x1008u64.to_le_bytes()); // into code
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
            at:     0x2010,
            target: 0x1008,
         },
      ]);
   }
}
