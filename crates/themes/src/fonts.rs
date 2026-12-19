//! Reading a font file's own name, for `@font-face` swaps.

/// A font file's PostScript name, else its family, from its `name` table.
#[must_use]
pub fn name(bytes: &[u8]) -> Option<String> {
   let count = usize::from(u16::from_be_bytes(read(bytes, 4)?));
   for at in 0..count {
      let header = bytes.get(12 + at * 16..28 + at * 16)?;
      if &header[0..4] != b"name" {
         continue;
      }
      let offset = usize::try_from(u32::from_be_bytes(header[8..12].try_into().ok()?)).ok()?;
      let table = bytes.get(offset..)?;
      let counts = table.get(2..6)?;
      let records = usize::from(u16::from_be_bytes([counts[0], counts[1]]));
      let strings = usize::from(u16::from_be_bytes([counts[2], counts[3]]));
      let (mut family, mut postscript) = (None, None);
      for record in 0..records {
         let at = 6 + record * 12;
         let rows = table.get(at..at + 12)?;
         let platform = u16::from_be_bytes([rows[0], rows[1]]);
         let id = u16::from_be_bytes([rows[6], rows[7]]);
         let length = usize::from(u16::from_be_bytes([rows[8], rows[9]]));
         let start = usize::from(u16::from_be_bytes([rows[10], rows[11]]));
         let raw = table.get(strings + start..strings + start + length)?;
         let text = if matches!(platform, 0 | 3) {
            let units = raw
               .as_chunks::<2>()
               .0
               .iter()
               .map(|pair| u16::from_be_bytes(*pair))
               .collect::<Vec<_>>();
            String::from_utf16_lossy(&units)
         } else {
            raw.iter().map(|&byte| char::from(byte)).collect()
         };
         match id {
            6 => postscript = Some(text),
            1 if family.is_none() => family = Some(text),
            _ => {},
         }
      }
      return postscript.or(family);
   }
   None
}

fn read(bytes: &[u8], at: usize) -> Option<[u8; 2]> {
   Some([*bytes.get(at)?, *bytes.get(at + 1)?])
}

#[cfg(test)]
mod tests {
   use super::name;

   #[test]
   fn the_name_table_gives_the_postscript_name() {
      let text = "Test-Bold";
      let utf16 = text
         .encode_utf16()
         .flat_map(u16::to_be_bytes)
         .collect::<Vec<_>>();
      let mut table = vec![0, 0, 0, 1, 0, 18];
      table.extend([0, 3, 0, 1, 0x04, 0x09, 0, 6]);
      #[expect(clippy::cast_possible_truncation, reason = "the test font name is short")]
      table.extend((utf16.len() as u16).to_be_bytes());
      table.extend([0, 0]);
      table.extend(&utf16);

      let at = 12 + 16;
      let mut bytes = vec![0x00, 0x01, 0x00, 0x00, 0, 1, 0, 0, 0, 0, 0, 0];
      bytes.extend(b"name");
      bytes.extend([0; 4]);
      bytes.extend(u32::try_from(at).unwrap().to_be_bytes());
      bytes.extend(u32::try_from(table.len()).unwrap().to_be_bytes());
      assert_eq!(at, bytes.len());
      bytes.extend(&table);

      assert_eq!(name(&bytes).as_deref(), Some("Test-Bold"));
   }
}
