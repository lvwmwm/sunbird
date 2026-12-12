//! The taskbar badge apply, which keeps the unread count even with "Enable
//! Unread Message Badge" off.
//!
//! `discord-desktop-platform`'s badge apply builds the badge state from the
//! unread count and then folds the setting in as
//!
//! ```text
//! state = None;
//! if setting { state = badge; }
//! if badge != Dot { state = badge; }
//! ```
//!
//! so the setting only drops the unread dot, and a count still lands on the
//! app icon. The second test overrides the first for every state but the dot:
//! x86-64 has `cmp badge, 1; cmovne state, badge` after the `cmovne` the
//! setting chose. Turning that `cmovne` into one that never moves restores the
//! setting for counts too, both when the apply draws the badge and when it
//! clears it. arm64 folds both tests into one flag that a `csel` zeroes the
//! state by, and the flag is made the setting's alone (see [`arm64`]).
//!
//! On x86-64 the apply is the function that logs `app badge` for the trace
//! target, or a helper it calls.

use iced_x86::{
   Decoder,
   DecoderOptions,
   Mnemonic,
   OpKind,
};

use phoenix_hook::pattern::Pattern;

use crate::{
   Found,
   index::{
      Func,
      Index,
      Isa,
      Native,
      Step,
   },
   locate::CodePatch,
};

/// The instruction that re-applies the count after the setting dropped it.
pub fn unread_badge(ix: &Index<'_>) -> Found<CodePatch> {
   match ix.isa {
      Isa::X86_64 { .. } => x86(ix),
      Isa::Aarch64 => arm64(ix),
      Isa::Thumb2 => Err("no badge apply on arm32".to_owned()),
   }
}

/// The instruction after `cmp badge, #1` that keeps every badge but the dot,
/// made to leave the setting alone in charge. 100825 has `csinc t, setting,
/// wzr, eq; cmp t, #0` (`t` is 1 for any other badge), made `mov t, setting`.
/// 101321 has `cset t, ne; orr u, t, setting; tst u, #1`, made `mov t, wzr`.
/// Both end in `csel _, badge, wzr, ne`, and some builds put unrelated
/// instructions between the steps.
fn arm64(ix: &Index<'_>) -> Found<CodePatch> {
   let word = |at: usize| {
      let bytes = ix.image.read(at, 4)?;
      Some(u32::from_le_bytes(bytes.try_into().ok()?))
   };
   let reg = |word: u32, shift: u32| (word >> shift) & 31;
   // The first of the next `within` instructions after `from` that `matches`.
   let next = |from: usize, within: usize, matches: &dyn Fn(u32) -> bool| {
      (1..=within)
         .map(|step| from + 4 * step)
         .find(|&at| word(at).is_some_and(matches))
   };
   let found = ix
      .image
      .scan(Pattern::new("?? ?? 00 71"))
      .into_iter()
      .filter(|at| at % 4 == 0)
      .filter_map(|at| {
         let compare = word(at)?;
         if compare & 0xFFFF_FC1F != 0x7100_041F {
            return None;
         }
         let fold = next(at, 2, &|word| word & 0xFFFF_FC00 == 0x1A9F_0400)?;
         let folds = word(fold)?;
         let state = reg(compare, 5);
         let kept = reg(folds, 0);
         let (tested, mov) = if folds & 0xFFFF_FFE0 == 0x1A9F_07E0 {
            let or = next(fold, 4, &|word| {
               word & 0xFFE0_FC00 == 0x2A00_0000
                  && (reg(word, 5) == kept || reg(word, 16) == kept)
            })?;
            let folded = reg(word(or)?, 0);
            let test = next(or, 3, &|word| word == 0x7200_001F | folded << 5)?;
            (test, 0x2A1F_03E0 | kept)
         } else if folds & 0xFFFF_FC00 == 0x1A9F_0400 && reg(folds, 5) != 31 {
            let test = next(fold, 4, &|word| word == 0x7100_001F | kept << 5)?;
            (test, 0x2A00_03E0 | reg(folds, 5) << 16 | kept)
         } else {
            return None;
         };
         next(tested, 3, &|word| word & 0xFFFF_FFE0 == 0x1A9F_1000 | state << 5)?;
         Some((fold, mov))
      })
      .collect::<Vec<_>>();
   let (at, mov) = crate::one("the badge apply's count override", &found)?;
   CodePatch::at(ix, at, &mov.to_le_bytes())
}

/// The condition byte of the `cmovne` that re-applies the count after the
/// setting dropped it.
fn x86(ix: &Index<'_>) -> Found<CodePatch> {
   // Linux keeps `app badge` unterminated and beside a longer message that
   // starts the same, and from 101321 it folds the setting in a helper the
   // apply calls, so every user of the literal and their callees are searched.
   let users = ix.literal(b"app badge");
   let mut starts = users.iter().map(|apply| apply.start).collect::<Vec<_>>();
   starts.extend(users.iter().flat_map(Func::calls));
   starts.sort_unstable();
   starts.dedup();
   let found = starts
      .into_iter()
      .filter_map(|start| ix.func(start).ok())
      .flat_map(|func| {
         func
            .steps()
            .windows(3)
            .filter_map(|window| override_cmov(ix, window))
            .collect::<Vec<_>>()
      })
      .collect::<Vec<_>>();
   let at = crate::one("the badge apply's count override", &found)?;
   // The override becomes a `cmovo`, which after `cmp state, 1` needs the most
   // negative state and no badge state is that, so the state stays as the
   // setting's own `cmovne` left it. An x86 [`CodePatch`] is one byte, and the
   // condition is one.
   CodePatch::at(ix, at, &[0x40])
}

/// Where `window` holds `cmovne A, B; cmp B, 1; cmovne A, B`, the condition
/// byte of the second `cmovne`, which overrides the state the setting chose.
fn override_cmov(ix: &Index<'_>, window: &[Step]) -> Option<usize> {
   let [first, compare, second] = window else {
      return None;
   };
   // Between registers the `cmovne` is `0F 45` and a ModRM byte, after a REX
   // prefix for the high registers, so the condition byte is the second last.
   if !matches!(first.native, Native::X86(Mnemonic::Cmovne))
      || !matches!(second.native, Native::X86(Mnemonic::Cmovne))
      || !(3..=4).contains(&second.len)
   {
      return None;
   }
   let decode = |step: &Step| {
      let code = ix.image.read(step.at, usize::from(step.len))?;
      Some(Decoder::new(64, code, DecoderOptions::NONE).decode())
   };
   let (first, compare, second) = (decode(first)?, decode(compare)?, decode(second)?);
   (first.op0_kind() == OpKind::Register
      && first.op1_kind() == OpKind::Register
      && second.op0_register() == first.op0_register()
      && second.op1_register() == first.op1_register()
      && compare.mnemonic() == Mnemonic::Cmp
      && compare.op0_kind() == OpKind::Register
      && compare.op0_register() == second.op1_register()
      && compare.op1_kind() == OpKind::Immediate8to32
      && compare.immediate(1) == 1)
      .then_some(window[2].at + usize::from(window[2].len) - 2)
      .filter(|&at| ix.image.read(at, 1).is_some_and(|byte| byte == [0x45]))
}
