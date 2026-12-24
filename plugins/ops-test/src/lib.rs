//! Recolours Discord's blurple accent through the generic `ops` batch codec,
//! as a visible end-to-end test of the plugin batch rewriter.

use serde_json::Value as Json;
use sunbird::plugin::{
   log::{
      Level,
      write,
   },
   ops::{
      decode,
      encode,
      prop_key,
   },
};

const FROM: u32 = 0x5865_F2;
const TO: u32 = 0x00FF_88;

/// Scalar colour props, looked up in the client's prop table at runtime.
const SCALAR: [&str; 19] = [
   "color",
   "background",
   "tint",
   "borderColor",
   "activeBackground",
   "activeBorderColor",
   "placeholderColor",
   "scrimColor",
   "handleColor",
   "navScrimColor",
   "selectionColor",
   "elevationColor",
   "focusBorderColor",
   "thumbTint",
   "minTrackTint",
   "maxTrackTint",
   "track",
   "bg",
   "bgBorder",
];

struct Keys {
   scalar:     Vec<u16>,
   spans:      u16,
   value_spans: u16,
   color:      u16,
   bg:         u16,
}

impl Keys {
   fn find() -> Option<Self> {
      Some(Self {
         scalar: SCALAR
            .iter()
            .map(|name| prop_key((*name).to_owned()))
            .collect::<Option<Vec<_>>>()?,
         spans: prop_key("spans".to_owned())?,
         value_spans: prop_key("valueSpans".to_owned())?,
         color: prop_key("color".to_owned())?,
         bg: prop_key("bg".to_owned())?,
      })
   }
}

struct OpsTest;

#[sunbird_sdk::plugin(
   grants: [ops],
   description: "Recolours the client's blurple accent to test batch rewrites",
   version: "0.1.0",
   author: "lvwmwm",
)]
impl Plugin for OpsTest {
   fn ops(batch: Vec<u8>) -> Option<Vec<u8>> {
      let keys = Keys::find()?;
      let json = match decode(&batch) {
         Ok(text) => text,
         Err(err) => {
            write(Level::Warn, &format!("ops-test: {err}"));
            return None;
         },
      };
      let Ok(mut ops) = serde_json::from_str::<Json>(&json) else {
         return None;
      };
      let mut changed = false;
      if let Some(list) = ops.as_array_mut() {
         for op in list {
            let Some(entry) = op.as_object_mut() else {
               continue;
            };
            let props = if let Some(create) = entry.get_mut("create").and_then(Json::as_array_mut) {
               create.get_mut(2)
            } else if let Some(update) = entry.get_mut("update").and_then(Json::as_array_mut) {
               update.get_mut(1)
            } else {
               None
            };
            if let Some(props) = props.and_then(Json::as_array_mut) {
               for prop in props {
                  let Some(pair) = prop.as_array_mut() else {
                     continue;
                  };
                  if pair.len() == 2
                     && let Some(key) = pair[0].as_u64().and_then(|key| u16::try_from(key).ok())
                  {
                     changed |= swap_prop(&mut pair[1], key, &keys);
                  }
               }
            }
         }
      }
      if !changed {
         return None;
      }
      let Ok(json) = serde_json::to_string(&ops) else {
         return None;
      };
      match encode(json) {
         Ok(rewritten) => {
            write(Level::Info, &format!("ops-test: recoloured a batch of {} bytes", batch.len()));
            Some(rewritten)
         },
         Err(err) => {
            write(Level::Warn, &format!("ops-test: {err}"));
            None
         },
      }
   }
}

fn swap_prop(value: &mut Json, key: u16, keys: &Keys) -> bool {
   if keys.scalar.contains(&key) {
      return swap_color(value);
   }
   if key != keys.spans && key != keys.value_spans {
      return false;
   }
   let Some(items) = value.get_mut("arr").and_then(Json::as_array_mut) else {
      return false;
   };
   let mut changed = false;
   for item in items {
      let Some(fields) = item.get_mut("obj").and_then(Json::as_array_mut) else {
         continue;
      };
      for field in fields {
         let Some(pair) = field.as_array_mut() else {
            continue;
         };
         if pair.len() == 2
            && pair[0].as_u64().is_some_and(|key| key == u64::from(keys.color) || key == u64::from(keys.bg))
         {
            changed |= swap_color(&mut pair[1]);
         }
      }
   }
   changed
}

/// Swaps low 24 bits, preserving the colour's own alpha and its wire type.
fn swap_color(value: &mut Json) -> bool {
   let Some(object) = value.as_object_mut() else {
      return false;
   };
   let (tag, replacement) = if let Some(bits) = object.get("i32").and_then(Json::as_i64) {
      let swapped = i32::try_from(bits)
         .ok()
         .and_then(|bits| replace(bits.cast_unsigned()));
      ("i32", swapped.map(|new| Json::from(new.cast_signed())))
   } else if let Some(bits) = object.get("i64").and_then(Json::as_i64) {
      let swapped = u32::try_from(bits).ok().and_then(replace);
      ("i64", swapped.map(|new| Json::from(i64::from(new))))
   } else {
      return false;
   };
   let Some(replacement) = replacement else {
      return false;
   };
   object.insert(tag.to_owned(), replacement);
   true
}

fn replace(bits: u32) -> Option<u32> {
   ((bits & 0x00FF_FFFF) == FROM).then_some((bits & 0xFF00_0000) | (TO & 0x00FF_FFFF))
}
