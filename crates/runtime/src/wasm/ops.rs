//! The host side of `sunbird:plugin/ops`: the batch codec shared with the
//! mobile bridge, so an ops plugin can transform a batch without shipping one.

use phoenix_ui_mobile::{
   decode,
   encode,
   recolor::{
      ColorMap,
      recolor,
   },
};

use crate::wasm::{
   Guest,
   bindings::sunbird::plugin::ops,
};

impl ops::Host for Guest {
   fn require_grant(&mut self) {}

   fn recolor(&mut self, batch: Vec<u8>, from_rgb: u32, to_rgb: u32) -> Result<Vec<u8>, String> {
      let mut map = ColorMap::default();
      map.rgb.insert(from_rgb & 0x00FF_FFFF, to_rgb & 0x00FF_FFFF);
      let mut ops = decode(&batch).map_err(|err| err.to_string())?;
      if !recolor(&mut ops, &map) {
         return Ok(batch);
      }
      Ok(encode(&ops))
   }
}
