//! Recolours Discord's blurple accent through the generic `ops` batch codec,
//! as a visible end-to-end test of the plugin batch rewriter.

use phoenix_wire::{
   Reader,
   Value,
   put_value,
};
use sunbird::plugin::{
   log::{
      Level,
      write,
   },
   ops::{
      Op,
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
   scalar:      Vec<u16>,
   spans:       u16,
   value_spans: u16,
   color:       u16,
   bg:          u16,
}

impl Keys {
   fn find() -> Option<Self> {
      Some(Self {
         scalar: SCALAR
            .iter()
            .map(|name| prop_key(name))
            .collect::<Option<Vec<_>>>()?,
         spans:       prop_key("spans")?,
         value_spans: prop_key("valueSpans")?,
         color:       prop_key("color")?,
         bg:          prop_key("bg")?,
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
      let mut ops = match decode(&batch) {
         Ok(ops) => ops,
         Err(err) => {
            write(Level::Warn, &format!("ops-test: {err}"));
            return None;
         },
      };
      let mut changed = false;
      for op in &mut ops {
         let props = match op {
            Op::Create((_, _, props)) | Op::Update((_, props)) => props,
            _ => continue,
         };
         for prop in props.iter_mut() {
            changed |= swap_prop(&mut prop.value, prop.key, &keys);
         }
      }
      if !changed {
         return None;
      }
      match encode(&ops) {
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

fn swap_prop(bytes: &mut Vec<u8>, key: u16, keys: &Keys) -> bool {
   if keys.scalar.contains(&key) {
      return swap_scalar(bytes);
   }
   if key != keys.spans && key != keys.value_spans {
      return false;
   }
   let Ok(mut value) = Reader::new(bytes).value() else {
      return false;
   };
   if !swap_spans(&mut value, keys) {
      return false;
   }
   bytes.clear();
   put_value(bytes, &value);
   true
}

fn swap_spans(value: &mut Value, keys: &Keys) -> bool {
   let Value::Arr(items) = value else {
      return false;
   };
   let mut changed = false;
   for item in items {
      let Value::Obj(fields) = item else {
         continue;
      };
      for (key, value) in fields {
         if key.get() == keys.color || key.get() == keys.bg {
            changed |= swap_wire(value);
         }
      }
   }
   changed
}

/// Swaps low 24 bits, preserving the colour's own alpha and its wire type.
fn swap_scalar(bytes: &mut [u8]) -> bool {
   if bytes.len() == 5 && bytes[0] == 3 {
      let Ok(array) = bytes[1..5].try_into() else {
         return false;
      };
      let bits = i32::from_le_bytes(array).cast_unsigned();
      let Some(new) = replace(bits) else {
         return false;
      };
      bytes[1..5].copy_from_slice(&new.cast_signed().to_le_bytes());
      return true;
   }
   if bytes.len() == 9 && bytes[0] == 4 {
      let Ok(array) = bytes[1..9].try_into() else {
         return false;
      };
      let Ok(bits) = u32::try_from(i64::from_le_bytes(array)) else {
         return false;
      };
      let Some(new) = replace(bits) else {
         return false;
      };
      bytes[1..9].copy_from_slice(&i64::from(new).to_le_bytes());
      return true;
   }
   false
}

fn swap_wire(value: &mut Value) -> bool {
   match value {
      Value::I32(bits) => {
         let Some(new) = replace(bits.cast_unsigned()) else {
            return false;
         };
         *value = Value::I32(new.cast_signed());
         true
      },
      Value::I64(wide) => {
         let Some(new) = u32::try_from(*wide).ok().and_then(replace) else {
            return false;
         };
         *value = Value::I64(i64::from(new));
         true
      },
      _ => false,
   }
}

fn replace(bits: u32) -> Option<u32> {
   ((bits & 0x00FF_FFFF) == FROM).then_some((bits & 0xFF00_0000) | (TO & 0x00FF_FFFF))
}
