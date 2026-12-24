//! Recolours Discord's blurple accent through the `ops` grant, as a visible
//! end-to-end test of the plugin batch rewriter.

use sunbird::plugin::{
   log::{
      Level,
      write,
   },
   ops::recolor,
};

struct OpsTest;

#[sunbird_sdk::plugin(
   grants: [ops],
   description: "Recolours the client's blurple accent to test batch rewrites",
   version: "0.1.0",
   author: "lvwmwm",
)]
impl Plugin for OpsTest {
   fn ops(batch: Vec<u8>) -> Option<Vec<u8>> {
      match recolor(&batch, 0x5865_F2, 0x00FF_88) {
         Ok(rewritten) => {
            if rewritten != batch {
               write(Level::Info, &format!("ops-test: recoloured a batch of {} bytes", batch.len()));
               return Some(rewritten);
            }
            None
         },
         Err(err) => {
            write(Level::Warn, &format!("ops-test: {err}"));
            None
         },
      }
   }
}
