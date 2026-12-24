//! The host side of `sunbird:plugin/ops`: a lossless JSON codec over the
//! mobile batch format, so a plugin can inspect and rewrite any op or prop
//! without shipping a codec of its own.

use phoenix_ui_mobile::{
   Op,
   PROPS,
   Prop,
   ViewKind,
   decode,
   encode,
};
use phoenix_wire::{
   Key,
   Value as WireValue,
};
use serde_json::{
   Map,
   Value as Json,
   json,
};

use crate::wasm::{
   Guest,
   bindings::sunbird::plugin::ops,
};

/// Shared limit on nested collections and string lengths, so a plugin's JSON
/// cannot make the host's binary encoder overflow its length headers.
const MAX_COUNT: usize = 1 << 20;
const MAX_DEPTH: usize = 128;
const MAX_JSON: usize = 16 << 20;
const MAX_BATCH: usize = 8 << 20;

impl ops::Host for Guest {
   fn require_grant(&mut self) {}

   fn decode(&mut self, batch: Vec<u8>) -> Result<String, String> {
      let ops = decode(&batch).map_err(|err| err.to_string())?;
      let array = Json::Array(ops.iter().map(op_json).collect());
      serde_json::to_string(&array).map_err(|err| err.to_string())
   }

   fn encode(&mut self, json: String) -> Result<Vec<u8>, String> {
      let ops = parse_ops(&json)?;
      let bytes = encode(&ops);
      (bytes.len() <= MAX_BATCH)
         .then_some(bytes)
         .ok_or_else(|| "encoded batch too large".to_owned())
   }

   fn prop_key(&mut self, name: String) -> Option<u16> {
      PROPS
         .iter()
         .position(|prop| *prop == name)
         .and_then(|index| u16::try_from(index).ok())
   }
}

fn tagged(tag: &str, value: Json) -> Json {
   Json::Object(Map::from_iter([(tag.to_owned(), value)]))
}

fn props_json(props: &[(Prop, WireValue)]) -> Json {
   Json::Array(
      props
         .iter()
         .map(|(key, value)| json!([key.key().get(), value_json(value)]))
         .collect(),
   )
}

fn value_json(value: &WireValue) -> Json {
   match value {
      WireValue::Null => tagged("null", Json::Null),
      WireValue::Bool(flag) => tagged("bool", (*flag).into()),
      WireValue::I32(int) => tagged("i32", (*int).into()),
      WireValue::I64(int) => tagged("i64", (*int).into()),
      WireValue::F64(float) => tagged("f64", (*float).into()),
      WireValue::Str(text) => tagged("str", text.as_str().into()),
      WireValue::Arr(items) => {
         tagged("arr", Json::Array(items.iter().map(value_json).collect()))
      },
      WireValue::Obj(fields) => tagged(
         "obj",
         Json::Array(
            fields
               .iter()
               .map(|(key, value)| json!([key.get(), value_json(value)]))
               .collect(),
         ),
      ),
      WireValue::Rect(rect) => tagged("rect", json!(rect)),
      WireValue::Map(entries) => tagged(
         "map",
         Json::Array(
            entries
               .iter()
               .map(|(key, value)| json!([key, value_json(value)]))
               .collect(),
         ),
      ),
      WireValue::Words(words) => tagged("words", json!(words)),
      WireValue::WPatch { list, set } => tagged(
         "wPatch",
         json!([list, set.iter().map(|(key, word)| json!([key, word])).collect::<Vec<_>>()]),
      ),
   }
}

fn op_json(op: &Op) -> Json {
   match op {
      Op::Create { id, kind, props } => {
         tagged("create", json!([id, kind.as_str(), props_json(props)]))
      },
      Op::Update { id, props } => tagged("update", json!([id, props_json(props)])),
      Op::Children { id, ids } => tagged("children", json!([id, ids])),
      Op::Delete { ids } => tagged("delete", json!(ids)),
      Op::Root { id } => tagged("root", json!(id)),
      Op::Focus { id } => tagged("focus", match id {
         Some(id) => json!(id),
         None => Json::Null,
      }),
      Op::ScrollTo { id, value } => tagged("scrollTo", json!([id, value_json(value)])),
      Op::RequestFrame => tagged("requestFrame", Json::Null),
      Op::Motion { words } => tagged("motion", json!(words)),
      Op::ChildEdits { id, edits } => tagged(
         "childEdits",
         json!([
            id,
            edits
               .iter()
               .map(|edit| json!([edit.keep, edit.del, edit.ins]))
               .collect::<Vec<_>>()
         ]),
      ),
   }
}

fn capped(count: usize) -> Result<(), String> {
   (count <= MAX_COUNT)
      .then_some(())
      .ok_or_else(|| "op value too large".to_owned())
}

fn as_i32(value: &Json) -> Result<i32, String> {
   value
      .as_i64()
      .and_then(|int| i32::try_from(int).ok())
      .ok_or_else(|| "expected i32".to_owned())
}

fn as_u16(value: &Json) -> Result<u16, String> {
   value
      .as_u64()
      .and_then(|int| u16::try_from(int).ok())
      .ok_or_else(|| "expected u16".to_owned())
}

#[expect(clippy::cast_possible_truncation, reason = "wire rects are f32")]
fn as_f32(value: &Json) -> Result<f32, String> {
   value
      .as_f64()
      .map(|float| float as f32)
      .ok_or_else(|| "expected rect number".to_owned())
}

fn as_ints(value: &Json) -> Result<Vec<i32>, String> {
   let items = value.as_array().ok_or("expected int list")?;
   capped(items.len())?;
   items.iter().map(as_i32).collect()
}

fn parse_props(value: &Json) -> Result<Vec<(Prop, WireValue)>, String> {
   let items = value.as_array().ok_or("expected props list")?;
   capped(items.len())?;
   items
      .iter()
      .map(|item| {
         let pair = item.as_array().ok_or("expected prop pair")?;
         if pair.len() != 2 {
            return Err("expected prop pair".to_owned());
         }
         Ok((
            Prop::from(Key::new(as_u16(&pair[0])?)),
            parse_value(&pair[1], 0)?,
         ))
      })
      .collect()
}

fn parse_value(value: &Json, depth: usize) -> Result<WireValue, String> {
   if depth > MAX_DEPTH {
      return Err("op value too deep".to_owned());
   }
   let object = value.as_object().ok_or("a value must be an object")?;
   if object.len() != 1 {
      return Err("a value must have one tag".to_owned());
   }
   let (tag, inner) = object.iter().next().ok_or("a value must have one tag")?;
   let next = depth + 1;
   match tag.as_str() {
      "null" => Ok(WireValue::Null),
      "bool" => Ok(WireValue::Bool(
         inner.as_bool().ok_or("expected bool")?,
      )),
      "i32" => Ok(WireValue::I32(as_i32(inner)?)),
      "i64" => Ok(WireValue::I64(inner.as_i64().ok_or("expected i64")?)),
      "f64" => Ok(WireValue::F64(inner.as_f64().ok_or("expected f64")?)),
      "str" => {
         let text = inner.as_str().ok_or("expected string")?;
         capped(text.len())?;
         Ok(WireValue::Str(text.to_owned()))
      },
      "arr" => {
         let items = inner.as_array().ok_or("expected array")?;
         capped(items.len())?;
         Ok(WireValue::Arr(
            items.iter().map(|item| parse_value(item, next)).collect::<Result<_, _>>()?,
         ))
      },
      "obj" => {
         let items = inner.as_array().ok_or("expected object entries")?;
         capped(items.len())?;
         Ok(WireValue::Obj(
            items
               .iter()
               .map(|item| {
                  let pair = item.as_array().ok_or("expected object entry")?;
                  if pair.len() != 2 {
                     return Err("expected object entry".to_owned());
                  }
                  Ok((Key::new(as_u16(&pair[0])?), parse_value(&pair[1], next)?))
               })
               .collect::<Result<_, _>>()?,
         ))
      },
      "rect" => {
         let items = inner.as_array().ok_or("expected rect")?;
         if items.len() != 4 {
            return Err("expected rect".to_owned());
         }
         let mut rect = [0.0; 4];
         for (slot, item) in rect.iter_mut().zip(items) {
            *slot = as_f32(item)?;
         }
         Ok(WireValue::Rect(rect))
      },
      "map" => {
         let items = inner.as_array().ok_or("expected map entries")?;
         capped(items.len())?;
         Ok(WireValue::Map(
            items
               .iter()
               .map(|item| {
                  let pair = item.as_array().ok_or("expected map entry")?;
                  if pair.len() != 2 {
                     return Err("expected map entry".to_owned());
                  }
                  let key = pair[0].as_str().ok_or("expected map key")?;
                  capped(key.len())?;
                  Ok((key.to_owned(), parse_value(&pair[1], next)?))
               })
               .collect::<Result<_, _>>()?,
         ))
      },
      "words" => Ok(WireValue::Words(as_ints(inner)?)),
      "wPatch" => {
         let pair = inner.as_array().ok_or("expected word patch")?;
         if pair.len() != 2 {
            return Err("expected word patch".to_owned());
         }
         let set = pair[1].as_array().ok_or("expected word patch entries")?;
         capped(set.len())?;
         Ok(WireValue::WPatch {
            list: as_i32(&pair[0])?,
            set:   set
               .iter()
               .map(|item| {
                  let entry = item.as_array().ok_or("expected word patch entry")?;
                  if entry.len() != 2 {
                     return Err("expected word patch entry".to_owned());
                  }
                  Ok((as_u16(&entry[0])?, as_i32(&entry[1])?))
               })
               .collect::<Result<_, _>>()?,
         })
      },
      _ => Err(format!("unknown value tag {tag}")),
   }
}

fn parse_op(value: &Json) -> Result<Op, String> {
   let object = value.as_object().ok_or("an op must be an object")?;
   if object.len() != 1 {
      return Err("an op must have one case".to_owned());
   }
   let (case, args) = object.iter().next().ok_or("an op must have one case")?;
   match case.as_str() {
      "create" => {
         let args = args.as_array().ok_or("create needs 3 fields")?;
         if args.len() != 3 {
            return Err("create needs 3 fields".to_owned());
         }
         let kind = args[1].as_str().ok_or("expected view kind")?;
         capped(kind.len())?;
         Ok(Op::Create {
            id:    as_i32(&args[0])?,
            kind:  ViewKind::from(kind.to_owned()),
            props: parse_props(&args[2])?,
         })
      },
      "update" => {
         let args = args.as_array().ok_or("update needs 2 fields")?;
         if args.len() != 2 {
            return Err("update needs 2 fields".to_owned());
         }
         Ok(Op::Update {
            id:    as_i32(&args[0])?,
            props: parse_props(&args[1])?,
         })
      },
      "children" => {
         let args = args.as_array().ok_or("children needs 2 fields")?;
         if args.len() != 2 {
            return Err("children needs 2 fields".to_owned());
         }
         Ok(Op::Children {
            id: as_i32(&args[0])?,
            ids: as_ints(&args[1])?,
         })
      },
      "delete" => Ok(Op::Delete { ids: as_ints(args)? }),
      "root" => Ok(Op::Root { id: as_i32(args)? }),
      "focus" => {
         let id = if args.is_null() {
            None
         } else {
            Some(as_i32(args)?)
         };
         Ok(Op::Focus { id })
      },
      "scrollTo" => {
         let args = args.as_array().ok_or("scrollTo needs 2 fields")?;
         if args.len() != 2 {
            return Err("scrollTo needs 2 fields".to_owned());
         }
         Ok(Op::ScrollTo {
            id:    as_i32(&args[0])?,
            value: parse_value(&args[1], 0)?,
         })
      },
      "requestFrame" => {
         if !args.is_null() {
            return Err("requestFrame takes no fields".to_owned());
         }
         Ok(Op::RequestFrame)
      },
      "motion" => Ok(Op::Motion { words: as_ints(args)? }),
      "childEdits" => {
         let args = args.as_array().ok_or("childEdits needs 2 fields")?;
         if args.len() != 2 {
            return Err("childEdits needs 2 fields".to_owned());
         }
         let edits = args[1].as_array().ok_or("expected child edits")?;
         capped(edits.len())?;
         Ok(Op::ChildEdits {
            id:    as_i32(&args[0])?,
            edits: edits
               .iter()
               .map(|item| {
                  let edit = item.as_array().ok_or("expected child edit")?;
                  if edit.len() != 3 {
                     return Err("expected child edit".to_owned());
                  }
                  Ok(phoenix_ui_mobile::ChildEdit {
                     keep: as_i32(&edit[0])?,
                     del:  as_i32(&edit[1])?,
                     ins:  as_ints(&edit[2])?,
                  })
               })
               .collect::<Result<_, _>>()?,
         })
      },
      _ => Err(format!("unknown op case {case}")),
   }
}

fn parse_ops(json: &str) -> Result<Vec<Op>, String> {
   if json.len() > MAX_JSON {
      return Err("op JSON too large".to_owned());
   }
   let value: Json = serde_json::from_str(json).map_err(|err| err.to_string())?;
   let items = value.as_array().ok_or("ops must be an array")?;
   capped(items.len())?;
   items.iter().map(parse_op).collect()
}
