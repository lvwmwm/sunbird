//! Logs the size of every UI-op batch the client applies, through the `ops`
//! grant, as the smallest end-to-end test of the plugin batch rewriter.

use sunbird::plugin::log::{
   Level,
   write,
};
use sunbird_sdk::Plugin;

struct OpsTest;

#[sunbird_sdk::plugin(
   grants: [ops],
   description: "Logs every UI-op batch the client applies",
   version: "0.1.0",
)]
impl Plugin for OpsTest {
   fn ops(batch: Vec<u8>) -> Option<Vec<u8>> {
      write(Level::Info, &format!("ops-test: a batch of {} bytes", batch.len()));
      None
   }
}
