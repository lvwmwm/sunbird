//! The host side of `sunbird:plugin/ops`: the batch codec shared with the
//! mobile bridge, handing plugins flat ops whose prop values stay in the
//! client's tagged wire format.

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
   Reader,
   Value as WireValue,
   put_value,
};

use crate::wasm::{
   Guest,
   bindings::sunbird::plugin::ops,
};

const MAX_VALUE: usize = 1 << 20;
const MAX_BATCH: usize = 8 << 20;

impl ops::Host for Guest {
   fn require_grant(&mut self) {}

   fn decode(&mut self, batch: Vec<u8>) -> Result<Vec<ops::Op>, String> {
      Ok(decode(&batch)
         .map_err(|err| err.to_string())?
         .iter()
         .map(op_wit)
         .collect())
   }

   fn encode(&mut self, ops: Vec<ops::Op>) -> Result<Vec<u8>, String> {
      let ops = ops
         .into_iter()
         .map(op_wire)
         .collect::<Result<Vec<_>, _>>()?;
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

fn value_wit(value: &WireValue) -> Vec<u8> {
   let mut out = Vec::new();
   put_value(&mut out, value);
   out
}

fn value_wire(bytes: &[u8]) -> Result<WireValue, String> {
   if bytes.len() > MAX_VALUE {
      return Err("op value too large".to_owned());
   }
   let mut reader = Reader::new(bytes);
   let value = reader.value().map_err(|err| err.to_string())?;
   if !reader.at_end() {
      return Err("trailing bytes in an op value".to_owned());
   }
   Ok(value)
}

fn props_wit(props: &[(Prop, WireValue)]) -> Vec<ops::Prop> {
   props
      .iter()
      .map(|(key, value)| ops::Prop {
         key:   key.key().get(),
         value: value_wit(value),
      })
      .collect()
}

fn props_wire(props: Vec<ops::Prop>) -> Result<Vec<(Prop, WireValue)>, String> {
   props
      .into_iter()
      .map(|prop| Ok((Prop::from(Key::new(prop.key)), value_wire(&prop.value)?)))
      .collect()
}

fn op_wit(op: &Op) -> ops::Op {
   match op {
      Op::Create { id, kind, props } => {
         ops::Op::Create((*id, kind.as_str().to_owned(), props_wit(props)))
      },
      Op::Update { id, props } => ops::Op::Update((*id, props_wit(props))),
      Op::Children { id, ids } => ops::Op::Children((*id, ids.clone())),
      Op::Delete { ids } => ops::Op::Delete(ids.clone()),
      Op::Root { id } => ops::Op::Root(*id),
      Op::Focus { id } => ops::Op::Focus(*id),
      Op::ScrollTo { id, value } => ops::Op::ScrollTo((*id, value_wit(value))),
      Op::RequestFrame => ops::Op::RequestFrame,
      Op::Motion { words } => ops::Op::Motion(words.clone()),
      Op::ChildEdits { id, edits } => ops::Op::ChildEdits((
         *id,
         edits
            .iter()
            .map(|edit| ops::ChildEdit {
               keep: edit.keep,
               del:  edit.del,
               ins:  edit.ins.clone(),
            })
            .collect(),
      )),
   }
}

fn op_wire(op: ops::Op) -> Result<Op, String> {
   match op {
      ops::Op::Create((id, kind, props)) => Ok(Op::Create {
         id,
         kind:  ViewKind::from(kind),
         props: props_wire(props)?,
      }),
      ops::Op::Update((id, props)) => Ok(Op::Update {
         id,
         props: props_wire(props)?,
      }),
      ops::Op::Children((id, ids)) => Ok(Op::Children { id, ids }),
      ops::Op::Delete(ids) => Ok(Op::Delete { ids }),
      ops::Op::Root(id) => Ok(Op::Root { id }),
      ops::Op::Focus(id) => Ok(Op::Focus { id }),
      ops::Op::ScrollTo((id, value)) => Ok(Op::ScrollTo {
         id,
         value: value_wire(&value)?,
      }),
      ops::Op::RequestFrame => Ok(Op::RequestFrame),
      ops::Op::Motion(words) => Ok(Op::Motion { words }),
      ops::Op::ChildEdits((id, edits)) => Ok(Op::ChildEdits {
         id,
         edits: edits
            .into_iter()
            .map(|edit| phoenix_ui_mobile::ChildEdit {
               keep: edit.keep,
               del:  edit.del,
               ins:  edit.ins,
            })
            .collect(),
      }),
   }
}
