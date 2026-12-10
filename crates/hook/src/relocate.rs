//! Replaying a function's first instructions from a trampoline.
//!
//! An inline hook replaces the instruction at a function's entry with a
//! branch to a trampoline elsewhere, which runs the stolen instruction and
//! then jumps back past it. Some stolen instructions are PC-relative and mean
//! something different from another address, so [`plan`] says how far a
//! trampoline may be, [`relocate`] re-encodes one for its new address, and
//! [`trampoline`] lays out the replay. [`fate`] classifies an instruction
//! alone, which is what a sweep over a whole binary needs.

use crate::arm64::{
   self,
   Insn,
};

/// The 4 KiB page `adrp` addresses, unrelated to the runtime page size.
const ADRP_MASK: usize = 0xFFF;

/// Marks the site table at the end of a stub pool, "SUNBIRDS" little-endian.
pub const SITES_MAGIC: u64 = 0x5344_5249_424E_5553;

/// Bytes per site table entry: a name hash, the site, its slot and one word
/// the site's owner defines.
pub const SITE_SIZE: usize = 32;

/// The hash a site name is stored as, FNV-1a.
#[must_use]
pub fn site_hash(name: &str) -> u64 {
   name.bytes().fold(0xCBF2_9CE4_8422_2325, |hash, byte| {
      (hash ^ u64::from(byte)).wrapping_mul(0x0000_0100_0000_01B3)
   })
}

/// How far a re-encoded instruction can be moved.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Reach {
   /// Nothing is PC-relative.
   None,
   /// ±32 KiB, the 14-bit offset of `tbz` and `tbnz`.
   Short,
   /// ±1 MiB: `b.cond` and `cbz` (19-bit), and `adr` and literal loads
   /// (21- and 19-bit byte offsets).
   Cond,
   /// ±128 MiB, the 26-bit offset of `b` and `bl`.
   Branch,
   /// ±4 GiB, the 21-bit page offset of `adrp`.
   Adrp,
}

/// What one instruction needs to run from a different address.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fate {
   /// Runs unchanged.
   Copy,
   /// PC-relative and re-encodable in place within [`Reach`].
   Moved(Reach),
   /// PC-relative with a range too tight to count on, so it needs an
   /// expanded sequence: `adr` and literal loads, both ±1 MiB.
   Expands,
   /// Leaves the function after being re-encoded. Nothing after it runs.
   Tail,
   /// Leaves the function unchanged. Nothing after it runs.
   Ends,
}

/// The stolen prologue of a function.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Steal {
   /// Instructions to replace at the site.
   pub len:     usize,
   /// Farthest the trampoline may be for every re-encoded instruction, or
   /// [`Reach::None`] when nothing is PC-relative.
   pub reach:   Reach,
   /// Whether some instruction needs an expanded sequence at a distance.
   pub expands: bool,
}

/// What `word` at `pc` needs to run elsewhere.
#[must_use]
pub fn fate(word: u32, pc: usize) -> Fate {
   match arm64::decode(word, pc) {
      Insn::Adrp { .. } => Fate::Moved(Reach::Adrp),
      Insn::Adr { .. } => Fate::Expands,
      Insn::B { .. } => Fate::Tail,
      Insn::Bl { .. } => Fate::Moved(Reach::Branch),
      Insn::BCond { .. } | Insn::Cbz { .. } => Fate::Moved(Reach::Cond),
      Insn::Tbz { .. } => Fate::Moved(Reach::Short),
      Insn::Ret | Insn::Br { .. } => Fate::Ends,
      Insn::Other(_) if is_literal(word) => Fate::Expands,
      _ => Fate::Copy,
   }
}

/// Plans stealing the instructions `words` at `pc` for a trampoline.
#[must_use]
pub fn plan(words: &[u32], pc: usize) -> Steal {
   let mut steal = Steal {
      len:     0,
      reach:   Reach::None,
      expands: false,
   };
   for (index, &word) in words.iter().enumerate() {
      steal.len = index + 1;
      match fate(word, pc + index * 4) {
         Fate::Copy => {},
         Fate::Moved(reach) => steal.reach = steal.reach.max(reach),
         Fate::Expands => {
            steal.expands = true;
            steal.reach = steal.reach.max(Reach::Cond);
         },
         Fate::Tail => {
            steal.reach = steal.reach.max(Reach::Branch);
            break;
         },
         Fate::Ends => break,
      }
   }
   steal
}

/// The direct branch from `at` to `target`, or `None` when out of reach.
#[must_use]
pub fn branch(at: usize, target: usize) -> Option<u32> {
   let offset = target.wrapping_sub(at).cast_signed();
   let range = 1 << 27;
   if !(-range..range).contains(&offset) {
      return None;
   }
   let value = u32::try_from((offset >> 2).cast_unsigned() & 0x3FF_FFFF).ok()?;
   Some(0x1400_0000 | value)
}

/// The target of the entry branch `word` at `site`, when it is one.
#[must_use]
pub fn entry(word: u32, site: usize) -> Option<usize> {
   match arm64::decode(word, site) {
      Insn::B { target } => Some(target),
      _ => None,
   }
}

/// The handler slot that the stub `stub` at `stub_at` loads, or `None` when
/// it is no dispatch stub.
#[must_use]
pub fn slot(stub: &[u32], stub_at: usize) -> Option<usize> {
   stub.iter().enumerate().find_map(|(index, &word)| {
      let Insn::Adrp { rd: 16, page } = arm64::decode(word, stub_at + index * 4) else {
         return None;
      };
      let load = *stub.get(index + 1)?;
      if load & 0xFFC0_0000 != 0xF940_0000 || (load >> 5) & 0x1F != 16 || load & 0x1F != 16 {
         return None;
      }
      let offset = usize::try_from((load >> 10) & 0xFFF).ok()? * 8;
      Some(page + offset)
   })
}

/// Why a prologue cannot be hooked.
#[derive(Debug, flub::Error)]
pub enum Error {
   #[error("{at:#x}: {what} cannot be replayed")]
   Replay { at: usize, what: &'static str },
   #[error("{at:#x}: the branch to {target:#x} is out of reach")]
   Branch { at: usize, target: usize },
   #[error("{at:#x}: the trampoline is not instruction-aligned")]
   Aligned { at: usize },
   #[error("{at:#x}: the stub cannot load slot {slot:#x}")]
   Slot { at: usize, slot: usize },
}

/// The instructions a trampoline at `to` runs for `words` stolen from `pc`:
/// replay the stolen instructions, then branch back past them.
pub fn trampoline(words: &[u32], pc: usize, to: usize) -> Result<Vec<u32>, Error> {
   if to & 3 != 0 {
      return Err(Error::Aligned { at: to });
   }
   let steal = plan(words, pc);
   if steal.len < words.len() {
      return Err(Error::Replay {
         at:   pc + steal.len * 4,
         what: "the window ends before it is fully stolen",
      });
   }
   let mut code = Vec::new();
   let mut ended = false;
   for (index, &word) in words.iter().enumerate() {
      let from = pc + index * 4;
      let at = to + code.len() * 4;
      ended = matches!(fate(word, from), Fate::Tail | Fate::Ends);
      replay(&mut code, word, from, at)?;
   }
   if !ended {
      let at = to + code.len() * 4;
      let target = pc + words.len() * 4;
      jump(&mut code, target, at).map_err(|()| Error::Branch { at, target })?;
   }
   Ok(code)
}

/// The registers a dispatch stub hands its handler, in stack order.
///
/// The handler may change any field, and the replayed prologue sees the
/// change.
#[repr(C)]
#[derive(Debug, Default)]
pub struct Context {
   /// The condition flags.
   pub nzcv: u64,
   /// The site's link-time address.
   pub site: u64,
   /// The link register.
   pub lr:   u64,
   /// Set by a handler that ran the replay, so the stub returns instead of
   /// replaying.
   pub done: u64,
   /// x0 through x17.
   pub x:    [u64; 18],
}

/// `stp xN, xM, [sp, #-16]!`.
fn stp_pre(n: u8, m: u8) -> u32 {
   0xA980_0000 | (0x7E << 15) | (u32::from(m) << 10) | (31 << 5) | u32::from(n)
}

/// `mrs x17, nzcv`.
const MRS_NZCV: u32 = 0xD53B_4200 | 0x11;
/// `msr nzcv, x17`.
const MSR_NZCV: u32 = 0xD51B_4200 | 0x11;
/// `mov x0, sp`.
const MOV_X0_SP: u32 = 0x9100_03E0;
/// `mov x16, sp`, which ORR cannot express since x31 there is xzr.
const MOV_X16_SP: u32 = 0x9100_03F0;

/// The instructions a dispatch stub at `to` runs for `words` stolen from
/// `pc`, taking the handler address from `slot`.
///
/// The stub saves the caller-saved registers and calls the handler with a
/// [`Context`] of them and, in `x1`, the address of the replay. The replay
/// restores the registers from the context and continues the function,
/// returning to the handler as the function returns. A handler that ran it
/// sets [`Context::done`], and the stub then returns the handler's `x0` to
/// the caller. A handler that did not run it leaves `done` clear, and the
/// stub restores the registers and replays the stolen instructions itself.
pub fn stub(words: &[u32], pc: usize, to: usize, slot: usize) -> Result<Vec<u32>, Error> {
   let fail = || Error::Slot { at: to, slot };
   if to & 3 != 0 {
      return Err(Error::Aligned { at: to });
   }
   if words.is_empty() {
      return Err(Error::Replay {
         at:   pc,
         what: "no instructions to steal",
      });
   }
   let steal = plan(words, pc);
   if steal.len < words.len() {
      return Err(Error::Replay {
         at:   pc + steal.len * 4,
         what: "the window ends before it is fully stolen",
      });
   }
   let mut code = Vec::new();
   // Pushed high to low so that `Context::x` reads x0 first.
   for pair in (0..9).rev() {
      code.push(stp_pre(pair * 2, pair * 2 + 1));
   }
   code.push(0xF81F_0FFE); // str x30, [sp, #-16]!
   code.push(0xF900_07FF); // str xzr, [sp, #8]: done starts zero
   code.push(MRS_NZCV);
   address(&mut code, 16, pc); // the site
   code.push(stp_pre(17, 16)); // nzcv and the site
   code.push(MOV_X0_SP);
   let adr_at = code.len();
   code.push(0); // adr x1, replay
   let at = to + code.len() * 4;
   code.push(adrp(16, slot, at).ok_or_else(fail)?);
   code.push(ldr(16, 16, slot & ADRP_MASK).ok_or_else(fail)?);
   code.push(0xB400_0050); // cbz x16, +8: no handler installed
   code.push(0xD63F_0200); // blr x16
   code.push(ldr(17, 31, 24).ok_or_else(fail)?); // done
   let check = code.len();
   code.push(0); // cbnz x17, done
   // The handler left done clear: restore here, free the context frame and
   // continue the function with its own stack.
   code.push(ldr(30, 31, 16).ok_or_else(fail)?); // the entry's lr
   code.push(MOV_X16_SP);
   restore(&mut code, 16);
   code.push(ADD_SP_CONTEXT);
   let branch_at = code.len();
   code.push(0); // b replay
   let replay_at = to + code.len() * 4;
   // The handler's replay: restore from the context in x0, keeping x30 as
   // the handler's return address so the function returns to it. The
   // context frame stays, since the handler's own frame is below it.
   code.push(mov_reg(16, 0)); // mov x16, x0
   restore(&mut code, 16);
   let common = to + code.len() * 4;
   let mut ended = false;
   for (index, &word) in words.iter().enumerate() {
      let from = pc + index * 4;
      let at = to + code.len() * 4;
      ended = matches!(fate(word, from), Fate::Tail | Fate::Ends);
      replay(&mut code, word, from, at)?;
   }
   if !ended {
      let at = to + code.len() * 4;
      let target = pc + words.len() * 4;
      jump(&mut code, target, at).map_err(|()| Error::Branch { at, target })?;
   }
   // The handler ran the replay: return what it left in the context.
   let done_at = to + code.len() * 4;
   code.push(ldp_offset(0, 1, 31, 32).ok_or_else(fail)?);
   code.push(ldr(30, 31, 16).ok_or_else(fail)?);
   code.push(ADD_SP_CONTEXT);
   code.push(RET);

   code[adr_at] = adr(1, replay_at, to + adr_at * 4).ok_or(Error::Branch {
      at:     to + adr_at * 4,
      target: replay_at,
   })?;
   code[branch_at] = branch(to + branch_at * 4, common).ok_or(Error::Branch {
      at:     to + branch_at * 4,
      target: common,
   })?;
   let offset = u32::try_from((done_at - (to + check * 4)) / 4).map_err(|_| Error::Branch {
      at:     to + check * 4,
      target: done_at,
   })?;
   if offset >= 1 << 19 {
      return Err(Error::Branch {
         at:     to + check * 4,
         target: done_at,
      });
   }
   code[check] = 0xB500_0000 | (offset << 5) | 0x11; // cbnz x17
   Ok(code)
}

/// The instructions a two-phase stub at `to` runs for `words` stolen from
/// `pc`, taking an enter and a leave handler from `slot`.
///
/// The enter handler decides with its return value: nonzero runs the
/// original, zero skips it and returns `Context::x[0]` to the caller. The
/// original runs with the entry's stack pointer, and as it returns the leave
/// handler gets its return value in `x0` and hands back the final `x0` and
/// return address in `x0` and `x1`. The slot holds the enter handler followed
/// by the leave handler, and is 16-byte aligned.
pub fn detour(words: &[u32], pc: usize, to: usize, slot: usize) -> Result<Vec<u32>, Error> {
   let fail = || Error::Slot { at: to, slot };
   if to & 3 != 0 {
      return Err(Error::Aligned { at: to });
   }
   if slot & 15 != 0 {
      return Err(fail());
   }
   if words.is_empty() {
      return Err(Error::Replay {
         at:   pc,
         what: "no instructions to steal",
      });
   }
   let steal = plan(words, pc);
   if steal.len < words.len() {
      return Err(Error::Replay {
         at:   pc + steal.len * 4,
         what: "the window ends before it is fully stolen",
      });
   }
   let mut code = Vec::new();
   for pair in (0..9).rev() {
      code.push(stp_pre(pair * 2, pair * 2 + 1));
   }
   code.push(0x9102_43F1); // add x17, sp, #144: the entry's sp
   code.push(stp_pre(30, 17)); // lr and the entry's sp
   code.push(MRS_NZCV);
   address(&mut code, 16, pc); // the site
   code.push(stp_pre(17, 16)); // nzcv and the site
   code.push(MOV_X0_SP);
   let at = to + code.len() * 4;
   code.push(adrp(16, slot, at).ok_or_else(fail)?);
   code.push(ldr(16, 16, slot & ADRP_MASK).ok_or_else(fail)?);
   code.push(0xD63F_0200); // blr enter
   let skip_check = code.len();
   code.push(0); // cbz x0, skip
   // Run the original with the entry's own stack pointer.
   code.push(MOV_X16_SP);
   restore(&mut code, 16);
   code.push(ADD_SP_CONTEXT);
   let cont_adr = code.len();
   code.push(0); // adr x30, cont
   let mut ended = false;
   for (index, &word) in words.iter().enumerate() {
      let from = pc + index * 4;
      let at = to + code.len() * 4;
      ended = matches!(fate(word, from), Fate::Tail | Fate::Ends);
      replay(&mut code, word, from, at)?;
   }
   if !ended {
      let at = to + code.len() * 4;
      let target = pc + words.len() * 4;
      jump(&mut code, target, at).map_err(|()| Error::Branch { at, target })?;
   }
   let skip_at = to + code.len() * 4;
   // Skipped: return the enter handler's value.
   code.push(ldp_offset(0, 1, 31, 32).unwrap_or_default());
   code.push(ldr(8, 31, 96).unwrap_or_default());
   code.push(ldr(30, 31, 16).unwrap_or_default());
   code.push(ADD_SP_CONTEXT);
   code.push(RET);
   let cont_at = to + code.len() * 4;
   // The original returned: let the leave handler rewrite it.
   let at = to + code.len() * 4;
   code.push(adrp(16, slot, at).ok_or_else(fail)?);
   code.push(ldr(16, 16, (slot & ADRP_MASK) + 8).ok_or_else(fail)?);
   code.push(0xD63F_0200); // blr leave
   code.push(mov_reg(30, 1)); // mov x30, x1
   code.push(RET);

   code[cont_adr] = adr(30, cont_at, to + cont_adr * 4).ok_or(Error::Branch {
      at:     to + cont_adr * 4,
      target: cont_at,
   })?;
   let offset = u32::try_from((skip_at - (to + skip_check * 4)) / 4).map_err(|_| Error::Branch {
      at:     to + skip_check * 4,
      target: skip_at,
   })?;
   if offset >= 1 << 19 {
      return Err(Error::Branch {
         at:     to + skip_check * 4,
         target: skip_at,
      });
   }
   code[skip_check] = 0xB400_0000 | (offset << 5); // cbz x0
   Ok(code)
}

/// Restores x0 through x17 and nzcv from the context at `base`, which it
/// leaves holding x16's saved value.
fn restore(code: &mut Vec<u32>, base: u8) {
   code.push(ldr(17, base, 0).unwrap_or_default());
   code.push(MSR_NZCV);
   for pair in 0..8u8 {
      let offset = 32 + usize::from(pair) * 16;
      code.extend(ldp_offset(pair * 2, pair * 2 + 1, base, offset));
   }
   code.push(ldr(17, base, 168).unwrap_or_default());
   code.push(ldr(16, base, 160).unwrap_or_default());
}

/// `add sp, sp, #176`, the size of a [`Context`].
const ADD_SP_CONTEXT: u32 = 0x9100_03FF | (176 << 10);
/// `ret`.
const RET: u32 = 0xD65F_03C0;

/// `mov xD, xM`.
fn mov_reg(rd: u8, rm: u8) -> u32 {
   0xAA00_03E0 | (u32::from(rm) << 16) | u32::from(rd)
}

/// `ldp xN, xM, [xB, #offset]`.
fn ldp_offset(n: u8, m: u8, base: u8, offset: usize) -> Option<u32> {
   if offset & 7 != 0 {
      return None;
   }
   let scaled = u32::try_from(offset / 8).ok()?;
   (scaled < 64).then(|| {
      0xA940_0000 | (scaled << 15) | (u32::from(m) << 10) | (u32::from(base) << 5) | u32::from(n)
   })
}

/// `adrp xN` reaching `target`'s page from `at`.
fn adrp(rd: u8, target: usize, at: usize) -> Option<u32> {
   let offset = (target & !ADRP_MASK)
      .wrapping_sub(at & !ADRP_MASK)
      .cast_signed()
      >> 12;
   let range = 1 << 20;
   if !(-range..range).contains(&offset) {
      return None;
   }
   let immediate = i32::try_from(offset).ok()?.cast_unsigned() & 0x1F_FFFF;
   let (low, high) = (immediate & 3, immediate >> 2);
   Some(0x9000_0000 | u32::from(rd) | (low << 29) | (high << 5))
}

/// `adr xN, target` from `at`.
fn adr(rd: u8, target: usize, at: usize) -> Option<u32> {
   let offset = target.wrapping_sub(at).cast_signed();
   let range = 1 << 20;
   if !(-range..range).contains(&offset) {
      return None;
   }
   let immediate = i32::try_from(offset).ok()?.cast_unsigned() & 0x1F_FFFF;
   let (low, high) = (immediate & 3, immediate >> 2);
   Some(0x1000_0000 | u32::from(rd) | (low << 29) | (high << 5))
}

/// `ldr xT, [xN, #offset]` with an unsigned scaled offset.
fn ldr(rt: u8, rn: u8, offset: usize) -> Option<u32> {
   if offset & 7 != 0 {
      return None;
   }
   let scaled = u32::try_from(offset / 8).ok()?;
   (scaled < 1 << 12).then(|| 0xF940_0000 | (scaled << 10) | (u32::from(rn) << 5) | u32::from(rt))
}

/// Appends the replay of `word`, which ran at `from`, for `at`.
fn replay(code: &mut Vec<u32>, word: u32, from: usize, at: usize) -> Result<(), Error> {
   let blocked = |what| Error::Replay { at: from, what };
   match fate(word, from) {
      Fate::Copy | Fate::Ends => code.push(word),
      Fate::Tail => {
         let Insn::B { target } = arm64::decode(word, from) else {
            return Err(blocked("tail branch"));
         };
         jump(code, target, at).map_err(|()| blocked("tail branch"))?;
      },
      Fate::Moved(_) | Fate::Expands => {
         if let Some(moved) = relocate(word, from, at) {
            code.push(moved);
         } else {
            expand(code, word, from, at)?;
         }
      },
   }
   Ok(())
}

/// Appends an expanded sequence for `word`, which ran at `from`, at `at`.
fn expand(code: &mut Vec<u32>, word: u32, from: usize, at: usize) -> Result<(), Error> {
   let blocked = |what| Error::Replay { at: from, what };
   match arm64::decode(word, from) {
      Insn::BCond { target, .. } => {
         conditional(code, word, target, at, |word, skip| {
            ((word ^ 1) & 0xFF00_000F) | (skip << 5)
         })?;
      },
      Insn::Cbz { target, .. } => {
         conditional(code, word, target, at, |word, skip| {
            ((word ^ (1 << 24)) & 0xFF00_001F) | (skip << 5)
         })?;
      },
      Insn::Tbz { target, .. } => {
         conditional(code, word, target, at, |word, skip| {
            ((word ^ (1 << 24)) & 0xFFF8_001F) | (skip << 5)
         })?;
      },
      Insn::Adr { rd, target } => address(code, rd, target),
      Insn::Other(_) if is_literal(word) => {
         let target = from.wrapping_add_signed(signed((word >> 5) & 0x7FFFF, 19) << 2);
         let rt = u8::try_from(word & 0x1F).map_err(|_| blocked("literal load"))?;
         let load = match word & 0xFF00_0000 {
            0x1800_0000 => 0xB860_0800, // ldr wT, [xT]
            0x5800_0000 => 0xF860_0800, // ldr xT, [xT]
            _ => return Err(blocked("literal load")),
         };
         address(code, rt, target);
         code.push(load | (u32::from(rt) << 16) | (u32::from(rt) << 5) | u32::from(rt));
      },
      _ => return Err(blocked("PC-relative instruction")),
   }
   Ok(())
}

/// Appends an inverted conditional branch over a branch to `target`, which
/// sits at `at + 4`.
fn conditional(
   code: &mut Vec<u32>,
   word: u32,
   target: usize,
   at: usize,
   invert: impl Fn(u32, u32) -> u32,
) -> Result<(), Error> {
   let mut inner = Vec::new();
   jump(&mut inner, target, at + 4).map_err(|()| Error::Branch { at, target })?;
   let skip = u32::try_from(inner.len()).map_err(|_| Error::Branch { at, target })? + 1;
   code.push(invert(word, skip));
   code.extend(inner);
   Ok(())
}

/// Appends a single direct branch to `target` from `at`, if it reaches.
fn jump(code: &mut Vec<u32>, target: usize, at: usize) -> Result<(), ()> {
   code.push(branch(at, target).ok_or(())?);
   Ok(())
}

/// Appends the `movz`/`movk` sequence that puts `value` in `rd`.
fn address(code: &mut Vec<u32>, rd: u8, value: usize) {
   if rd == 31 {
      return;
   }
   let value = value as u64;
   let shifts = [0u32, 16, 32, 48];
   let used = shifts
      .iter()
      .rposition(|&shift| (value >> shift) & 0xFFFF != 0)
      .unwrap_or(0);
   for &shift in &shifts[..=used] {
      let immediate = u16::try_from((value >> shift) & 0xFFFF).unwrap_or(0);
      let opcode = if shift == 0 { 0xD280_0000 } else { 0xF280_0000 };
      code.push(opcode | ((shift / 16) << 21) | (u32::from(immediate) << 5) | u32::from(rd));
   }
}

/// Re-encodes `word`, which runs at `from`, to run at `to` and mean the same,
/// or `None` when its PC-relative field cannot reach.
#[must_use]
pub fn relocate(word: u32, from: usize, to: usize) -> Option<u32> {
   match arm64::decode(word, from) {
      Insn::Adrp { page, .. } => move_adr(word, page, to & !ADRP_MASK, 12),
      Insn::Adr { target, .. } => move_adr(word, target, to, 0),
      Insn::B { target } | Insn::Bl { target } => move_branch(word, target, to, 26, 0),
      Insn::BCond { target, .. } | Insn::Cbz { target, .. } => move_branch(word, target, to, 19, 5),
      Insn::Tbz { target, .. } => move_branch(word, target, to, 14, 5),
      Insn::Other(_) if is_literal(word) => {
         let target = from.wrapping_add_signed(signed((word >> 5) & 0x7FFFF, 19) << 2);
         move_branch(word, target, to, 19, 5)
      },
      _ => Some(word),
   }
}

/// Whether `word` is a literal load or prefetch, whose address is PC-relative.
const fn is_literal(word: u32) -> bool {
   word & 0x3B00_0000 == 0x1800_0000 || word & 0xFF00_0000 == 0xD800_0000
}

/// `word` as an `adr`/`adrp`, its 21-bit immediate set so it reaches `target`
/// from `to`, with the immediate scaled by `scale`.
fn move_adr(word: u32, target: usize, to: usize, scale: u32) -> Option<u32> {
   let offset = target.wrapping_sub(to).cast_signed();
   let value = offset >> scale;
   let range = 1 << 20;
   if !(-range..range).contains(&value) {
      return None;
   }
   let immediate = i32::try_from(value).ok()?.cast_unsigned() & 0x1F_FFFF;
   let (low, high) = (immediate & 3, immediate >> 2);
   Some((word & !0x60FF_FFE0) | (low << 29) | (high << 5))
}

/// `word` as a branch or literal load, its `bits`-wide word offset at `shift`
/// set so it reaches `target` from `to`.
fn move_branch(word: u32, target: usize, to: usize, bits: u32, shift: u32) -> Option<u32> {
   let offset = target.wrapping_sub(to).cast_signed();
   if offset & 3 != 0 {
      return None;
   }
   let value = offset >> 2;
   let range = 1 << (bits - 1);
   if !(-range..range).contains(&value) {
      return None;
   }
   let mask = ((1u32 << bits) - 1) << shift;
   let value = i32::try_from(value).ok()?.cast_unsigned() & ((1u32 << bits) - 1);
   Some((word & !mask) | (value << shift))
}

/// `value`'s low `bits` as a signed number.
const fn signed(value: u32, bits: u32) -> isize {
   let shift = 32 - bits;
   ((value << shift).cast_signed() >> shift) as isize
}

#[cfg(test)]
mod tests {
   use super::{
      Context,
      Fate,
      detour,
      MRS_NZCV,
      MSR_NZCV,
      Reach,
      branch,
      entry,
      fate,
      ldp_offset,
      ldr,
      mov_reg,
      plan,
      relocate,
      signed,
      slot,
      stp_pre,
      stub,
      trampoline,
   };
   use crate::arm64::{
      Insn,
      decode,
   };

   const NOP: u32 = 0xD503_201F;
   const RET: u32 = 0xD65F_03C0;
   const SP: u32 = 0xD100_43FF; // sub sp, sp, #0x10
   const STP: u32 = 0xA9BF_7BFD; // stp x29, x30, [sp, #-0x10]!
   const BRANCH: u32 = 0x1400_0004; // b pc+0x10
   const CALL: u32 = 0x9400_0004; // bl pc+0x10
   const COND: u32 = 0x5400_0080; // b.eq pc+0x10
   const TBZ: u32 = 0x3600_0080; // tbz w0, #0, pc+0x10
   const ADRP: u32 = 0x9000_0000; // adrp x0, pc page
   const ADR: u32 = 0x1000_0000; // adr x0, pc
   const LDR: u32 = 0x5800_0080; // ldr x0, pc+0x10

   /// Where `word` at `pc` points: a branch or `adr` target, an `adrp` page,
   /// or a literal's address.
   fn target_of(word: u32, pc: usize) -> usize {
      match decode(word, pc) {
         Insn::B { target }
         | Insn::Bl { target }
         | Insn::BCond { target, .. }
         | Insn::Cbz { target, .. }
         | Insn::Tbz { target, .. }
         | Insn::Adr { target, .. } => target,
         Insn::Adrp { page, .. } => page,
         _ => pc.wrapping_add_signed(signed((word >> 5) & 0x7FFFF, 19) << 2),
      }
   }

   #[test]
   fn simple_prologue_needs_no_reach() {
      let steal = plan(&[STP, SP, NOP], 0x1000);
      assert_eq!(steal.len, 3);
      assert_eq!(steal.reach, Reach::None);
      assert!(!steal.expands);
   }

   #[test]
   fn a_branch_ends_the_window() {
      assert_eq!(fate(BRANCH, 0x1000), Fate::Tail);
      assert_eq!(fate(RET, 0x1000), Fate::Ends);
      let steal = plan(&[BRANCH, NOP, NOP], 0x1000);
      assert_eq!(steal.len, 1);
      assert_eq!(steal.reach, Reach::Branch);
   }

   #[test]
   fn reach_is_the_widest_instruction() {
      assert_eq!(plan(&[ADRP, COND, TBZ], 0x1000).reach, Reach::Adrp);
      assert_eq!(plan(&[COND, CALL, NOP], 0x1000).reach, Reach::Branch);
      assert_eq!(plan(&[TBZ, NOP, NOP], 0x1000).reach, Reach::Short);
   }

   #[test]
   fn literals_and_adr_need_expansion() {
      assert!(plan(&[LDR, NOP, NOP], 0x1000).expands);
      assert!(plan(&[ADR, NOP, NOP], 0x1000).expands);
      assert_eq!(plan(&[LDR, NOP, NOP], 0x1000).reach, Reach::Cond);
   }

   #[test]
   fn relocate_keeps_the_target() {
      let (from, to) = (0x1000, 0x6000);
      for word in [BRANCH, CALL, COND, TBZ, ADR, LDR] {
         let moved = relocate(word, from, to).unwrap();
         assert_eq!(target_of(moved, to), target_of(word, from));
      }
   }

   #[test]
   fn relocate_refuses_out_of_reach() {
      let far = 0x20_0000;
      assert!(relocate(COND, 0x1000, far).is_none());
      assert!(relocate(TBZ, 0x1000, far).is_none());
      assert!(relocate(ADR, 0x1000, far).is_none());
      assert!(relocate(BRANCH, 0x1000, far).is_some());
      assert!(relocate(ADRP, 0x1000, 0x20_0000_0000).is_none());
   }

   #[test]
   fn adrp_keeps_its_page() {
      let (from, to) = (0x1_0000_0000, 0x1_0000_8000);
      let word = ADRP | (3 << 29) | (7 << 5); // adrp x0, from page + 0x7000
      let moved = relocate(word, from, to).unwrap();
      assert_eq!(target_of(moved, to), target_of(word, from));
   }

   #[test]
   fn branch_reaches_within_128_mib() {
      assert_eq!(target_of(branch(0x1000, 0x2000).unwrap(), 0x1000), 0x2000);
      assert!(branch(0x1000, 0x2000_0000).is_none());
   }

   #[test]
   fn trampoline_replays_and_returns() {
      let (pc, to) = (0x1000, 0x8000);
      let code = trampoline(&[STP, SP, NOP, NOP], pc, to).unwrap();
      assert_eq!(&code[..4], &[STP, SP, NOP, NOP]);
      assert_eq!(target_of(code[4], to + 16), pc + 16);
   }

   #[test]
   fn trampoline_expands_a_conditional() {
      let (pc, to) = (0x1000, 0x20_0000); // past b.cond's reach
      let code = trampoline(&[COND, NOP, NOP, NOP], pc, to).unwrap();
      match decode(code[0], to) {
         Insn::BCond { cond, target } => {
            assert_eq!(cond, 1); // inverted
            assert_eq!(target, to + 8);
         },
         other => panic!("{other:?}"),
      }
      assert_eq!(target_of(code[1], to + 4), 0x1010);
   }

   #[test]
   fn trampoline_expands_adr() {
      let (pc, to) = (0x1000, 0x20_0000);
      let code = trampoline(&[ADR, NOP, NOP, NOP], pc, to).unwrap();
      assert_eq!(code[0] & 0xFFE0_001F, 0xD280_0000); // movz x0, #0x1000
      assert_eq!(code[0] & 0x1F, 0);
      assert_eq!((code[0] >> 5) & 0xFFFF, 0x1000);
   }

   #[test]
   fn trampoline_expands_a_literal() {
      let (pc, to) = (0x1000, 0x20_0000);
      let code = trampoline(&[LDR, NOP, NOP, NOP], pc, to).unwrap();
      assert_eq!(code[0] & 0xFFE0_001F, 0xD280_0000); // movz x0, #0x1010
      assert_eq!((code[0] >> 5) & 0xFFFF, 0x1010);
      assert_eq!(code[1], 0xF860_0800); // ldr x0, [x0]
   }

   #[test]
   fn trampoline_refuses_a_window_that_ends_early() {
      assert!(trampoline(&[RET, NOP, NOP, NOP], 0x1000, 0x8000).is_err());
   }

   #[test]
   fn stub_hands_the_handler_a_context() {
      let (pc, to, slot) = (0x047d_8aac, 0x30f0, 0x59e_2258);
      let code = stub(&[STP], pc, to, slot).unwrap();
      for pair in 0..9u8 {
         let saved = 8 - pair;
         assert_eq!(code[usize::from(pair)], stp_pre(saved * 2, saved * 2 + 1));
      }
      assert_eq!(code[9], 0xF81F_0FFE); // str x30, [sp, #-16]!
      assert_eq!(code[10], 0xF900_07FF); // str xzr, [sp, #8]
      assert_eq!(code[11], MRS_NZCV);
      let store = code.iter().position(|&word| word == stp_pre(17, 16)).unwrap();
      let replay_at = match decode(code[store + 2], to + (store + 2) * 4) {
         Insn::Adr { rd: 1, target } => target,
         other => panic!("{other:?}"),
      };
      assert_eq!(target_of(code[store + 3], to + (store + 3) * 4), slot & !0xFFF);
      assert_eq!(
         usize::try_from((code[store + 4] >> 10) & 0xFFF).unwrap() * 8,
         slot & 0xFFF
      );
      // The replay restores from the context in x0, keeping x30.
      let replay = (replay_at - to) / 4;
      assert_eq!(code[replay], mov_reg(16, 0));
      assert_eq!(code[replay + 1], ldr(17, 16, 0).unwrap());
      assert_eq!(code[replay + 2], MSR_NZCV);
      for pair in 0..8u8 {
         let offset = 32 + usize::from(pair) * 16;
         assert_eq!(
            code[replay + 3 + usize::from(pair)],
            ldp_offset(pair * 2, pair * 2 + 1, 16, offset).unwrap()
         );
      }
      assert_eq!(code[replay + 11], ldr(17, 16, 168).unwrap());
      assert_eq!(code[replay + 12], ldr(16, 16, 160).unwrap());
      assert_eq!(code[replay + 13], STP);
      assert_eq!(target_of(code[replay + 14], to + (replay + 14) * 4), pc + 4);
      // The done path returns the context's x0 to the caller.
      assert_eq!(&code[code.len() - 4..], &[
         ldp_offset(0, 1, 31, 32).unwrap(),
         0xF940_0BFE, // ldr x30, [sp, #16]
         0x9102_C3FF, // add sp, sp, #176
         RET,
      ]);
   }

   #[test]
   fn slot_reads_back_from_the_stub() {
      let (pc, to, at) = (0x047d_8aac, 0x30f0, 0x59e_2258);
      let code = stub(&[STP], pc, to, at).unwrap();
      assert_eq!(slot(&code, to), Some(at));
      assert_eq!(entry(branch(pc, to).unwrap(), pc), Some(to));
      assert_eq!(entry(STP, pc), None);
   }

   #[test]
   fn context_matches_the_stub_layout() {
      use std::mem::{
         offset_of,
         size_of,
      };
      assert_eq!(offset_of!(Context, nzcv), 0);
      assert_eq!(offset_of!(Context, site), 8);
      assert_eq!(offset_of!(Context, lr), 16);
      assert_eq!(offset_of!(Context, done), 24);
      assert_eq!(offset_of!(Context, x), 32);
      assert_eq!(size_of::<Context>(), 176);
   }

   /// The stub ABI, executed rather than inspected: every path runs on a
   /// small `AArch64` interpreter over mock memory, and every register, SP, LR
   /// and NZCV is compared with what the ABI promises.
   #[test]
   fn the_stub_round_trips_through_a_context() {
      for mode in [Mode::Empty, Mode::Clobber, Mode::Done] {
         let mut machine = Machine::new();
         let (site, stub_at, slot, handler, caller) =
            (0x1000, 0x2000, 0x3000, 0x4000, 0x5000);
         let stolen = 0xD100_83FF; // sub sp, sp, #0x20
         let code = stub(
            &[stolen],
            usize::try_from(site).unwrap(),
            usize::try_from(stub_at).unwrap(),
            usize::try_from(slot).unwrap(),
         )
         .unwrap();
         machine.load(stub_at, &code);
         machine.write(slot, 8, if mode == Mode::Empty { 0 } else { handler });
         machine.sp = 0x8000;
         machine.x[30] = caller;
         for (reg, value) in machine.x.iter_mut().enumerate().take(18) {
            *value = 0x1111_0000 + reg as u64;
         }
         machine.nzcv = 0xA000_0000;
         machine.pc = stub_at;
         machine.mode = mode;
         machine.enter = handler;
         machine.run(if mode == Mode::Done { caller } else { site + 4 });
         match mode {
            Mode::Done => {
               assert_eq!(machine.pc, caller, "returned to the caller");
               assert_eq!(machine.sp, 0x8000, "context frame freed");
               assert_eq!(machine.x[0], 0x1234, "the handler's value");
            },
            Mode::Empty | Mode::Clobber => {
               assert_eq!(machine.pc, site + 4, "continued past the site");
               assert_eq!(machine.sp, 0x8000 - 0x20, "only the stolen effect");
               for (reg, value) in machine.x.iter().enumerate().take(18) {
                  assert_eq!(*value, 0x1111_0000 + reg as u64, "x{reg}");
               }
               assert_eq!(machine.x[30], caller);
               assert_eq!(machine.nzcv, 0xA000_0000);
            },
            Mode::DetourRun | Mode::DetourSkip => unreachable!(),
         }
      }
   }

   /// The two-phase stub: the original runs on the entry stack, and the leave
   /// handler rewrites what it returned.
   #[test]
   fn the_detour_round_trips_through_a_context() {
      for mode in [Mode::DetourRun, Mode::DetourSkip] {
         let mut machine = Machine::new();
         let (site, stub_at, slot, enter, leave, caller) =
            (0x1000, 0x2000, 0x3000, 0x4000, 0x4100, 0x5000);
         let code = detour(
            &[NOP],
            usize::try_from(site).unwrap(),
            usize::try_from(stub_at).unwrap(),
            usize::try_from(slot).unwrap(),
         )
         .unwrap();
         machine.load(stub_at, &code);
         machine.write(slot, 8, enter);
         machine.write(slot + 8, 8, leave);
         machine.sp = 0x8000;
         machine.x[30] = caller;
         for (reg, value) in machine.x.iter_mut().enumerate().take(18) {
            *value = 0x1111_0000 + reg as u64;
         }
         machine.nzcv = 0xA000_0000;
         machine.pc = stub_at;
         machine.mode = mode;
         machine.enter = enter;
         machine.leave = leave;
         machine.returns_at = site + 4;
         machine.caller = caller;
         machine.run(caller);
         assert_eq!(machine.pc, caller, "returned to the caller");
         assert_eq!(machine.sp, 0x8000, "stack balanced");
         let expected = match mode {
            Mode::DetourRun => 0x1111_0001, // leave added one to the original's x0
            _ => 0x99,                      // enter skipped it with a result
         };
         assert_eq!(machine.x[0], expected);
      }
   }

   #[derive(Clone, Copy, PartialEq, Eq)]
   enum Mode {
      /// The slot holds no handler.
      Empty,
      /// The handler clobbers every caller-saved register and returns.
      Clobber,
      /// The handler leaves a result and sets done.
      Done,
      /// The enter handler asks for the original to run.
      DetourRun,
      /// The enter handler skips the original with a result.
      DetourSkip,
   }

   /// Just enough `AArch64` to run a dispatch stub.
   struct Machine {
      x:          [u64; 31],
      sp:         u64,
      pc:         u64,
      nzcv:       u64,
      memory:     Vec<u8>,
      mode:       Mode,
      enter:      u64,
      leave:      u64,
      returns_at: u64,
      caller:     u64,
   }

   impl Machine {
      fn new() -> Self {
         Self {
            x:          [0; 31],
            sp:         0,
            pc:         0,
            nzcv:       0,
            memory:     vec![0; 0x10000],
            mode:       Mode::Empty,
            enter:      0,
            leave:      0,
            returns_at: 0,
            caller:     0,
         }
      }

      fn load(&mut self, at: u64, code: &[u32]) {
         for (index, word) in code.iter().enumerate() {
            self.write(at + index as u64 * 4, 4, u64::from(*word));
         }
      }

      fn read(&self, at: u64, size: usize) -> u64 {
         let at = usize::try_from(at).unwrap();
         let mut bytes = [0u8; 8];
         bytes[..size].copy_from_slice(&self.memory[at..at + size]);
         u64::from_le_bytes(bytes)
      }

      fn write(&mut self, at: u64, size: usize, value: u64) {
         let at = usize::try_from(at).unwrap();
         self.memory[at..at + size].copy_from_slice(&value.to_le_bytes()[..size]);
      }

      fn reg(&self, reg: u32) -> u64 {
         if reg == 31 { 0 } else { self.x[reg as usize] }
      }

      fn sp_or_reg(&self, reg: u32) -> u64 {
         if reg == 31 { self.sp } else { self.x[reg as usize] }
      }

      fn set_reg(&mut self, reg: u32, value: u64) {
         if reg != 31 {
            self.x[reg as usize] = value;
         }
      }

      fn set_sp_or_reg(&mut self, reg: u32, value: u64) {
         if reg == 31 {
            self.sp = value;
         } else {
            self.x[reg as usize] = value;
         }
      }

      /// Runs until it reaches `until`, modelling the handler calls and a
      /// return from the original at `returns_at`.
      fn run(&mut self, until: u64) {
         for _ in 0..1000 {
            if self.pc == until {
               return;
            }
            if self.returns_at != 0 && self.pc == self.returns_at {
               self.pc = self.x[30];
               continue;
            }
            if self.enter != 0 && self.pc == self.enter {
               match self.mode {
                  Mode::Done => {
                     let context = self.x[0];
                     self.write(context + 24, 8, 1); // done
                     self.write(context + 32, 8, 0x1234); // x0
                     self.clobber();
                  },
                  Mode::Clobber => self.clobber(),
                  Mode::DetourRun => self.x[0] = 1,
                  Mode::DetourSkip => {
                     let context = self.x[0];
                     self.write(context + 32, 8, 0x99); // x0
                     self.x[0] = 0;
                  },
                  Mode::Empty => {},
               }
               self.pc = self.x[30];
               continue;
            }
            if self.leave != 0 && self.pc == self.leave {
               self.x[0] += 1;
               self.x[1] = self.caller;
               self.pc = self.x[30];
               continue;
            }
            self.step();
         }
         panic!("the stub did not finish: pc {:#x}", self.pc);
      }

      fn clobber(&mut self) {
         for (reg, value) in self.x.iter_mut().enumerate().take(18) {
            *value = 0xDEAD_0000 + reg as u64;
         }
      }

      #[expect(clippy::too_many_lines, reason = "one arm per instruction the stub uses")]
      fn step(&mut self) {
         let word = u32::try_from(self.read(self.pc, 4)).unwrap();
         let next = self.pc + 4;
         let rd = word & 0x1F;
         let rn = (word >> 5) & 0x1F;
         let rm = (word >> 16) & 0x1F;
         let wide = word >> 31 == 1;
         let signed = |value: u64, bits: u32| -> i64 {
            let shift = 64 - bits;
            (value << shift).cast_signed() >> shift
         };
         self.pc = next;
         match word {
            0xD503_201F => {}, // nop
            0xD65F_03C0 => self.pc = self.x[30], // ret
            _ if word & 0xFFC0_0000 == 0xA980_0000 => { // stp pre-index
               let offset = signed(u64::from((word >> 15) & 0x7F), 7) * 8;
               let at = self.sp.wrapping_add_signed(offset);
               self.write(at, 8, self.reg(rd));
               self.write(at + 8, 8, self.reg((word >> 10) & 0x1F));
               self.sp = at;
            },
            _ if word & 0xFFC0_0000 == 0xA940_0000 => { // ldp offset
               let offset = signed(u64::from((word >> 15) & 0x7F), 7) * 8;
               let at = self.sp_or_reg(rn).wrapping_add_signed(offset);
               let (first, second) = (self.read(at, 8), self.read(at + 8, 8));
               self.set_reg(rd, first);
               self.set_reg((word >> 10) & 0x1F, second);
            },
            _ if word & 0xFFE0_0C00 == 0xF800_0C00 => { // str pre-index
               let offset = signed(u64::from((word >> 12) & 0x1FF), 9);
               let at = self.sp.wrapping_add_signed(offset);
               self.write(at, 8, self.reg(rd));
               self.sp = at;
            },
            _ if word & 0xFFC0_0000 == 0xF900_0000 => { // str offset
               let at = self.sp_or_reg(rn) + u64::from((word >> 10) & 0xFFF) * 8;
               self.write(at, 8, self.reg(rd));
            },
            _ if word & 0xFFC0_0000 == 0xF940_0000 => { // ldr offset
               let at = self.sp_or_reg(rn) + u64::from((word >> 10) & 0xFFF) * 8;
               let value = self.read(at, 8);
               self.set_reg(rd, value);
            },
            _ if word & 0xFFFF_FFE0 == 0xD53B_4200 => { // mrs nzcv
               self.set_reg(rd, self.nzcv);
            },
            _ if word & 0xFFFF_FFE0 == 0xD51B_4200 => { // msr nzcv
               self.nzcv = self.reg(rd) & 0xF000_0000;
            },
            _ if word & 0x7F80_0000 == 0x5280_0000 => { // movz
               let shift = (word >> 21) & 3;
               let value = u64::from((word >> 5) & 0xFFFF) << (shift * 16);
               self.set_reg(rd, if wide { value } else { value & 0xFFFF_FFFF });
            },
            _ if word & 0x7F80_0000 == 0x7280_0000 => { // movk
               let shift = (word >> 21) & 3;
               let mask = 0xFFFF_u64 << (shift * 16);
               let value = (self.reg(rd) & !mask)
                  | (u64::from((word >> 5) & 0xFFFF) << (shift * 16));
               self.set_reg(rd, if wide { value } else { value & 0xFFFF_FFFF });
            },
            _ if word & 0x7FE0_FFE0 == 0x2A00_03E0 => { // orr rd, zr, rm: mov
               let value = self.reg(rm);
               self.set_reg(rd, if wide { value } else { value & 0xFFFF_FFFF });
            },
            _ if word & 0x1F00_0000 == 0x1100_0000 => { // add/sub immediate
               let shift = (word >> 22) & 1;
               let immediate = u64::from((word >> 10) & 0xFFF) << (shift * 12);
               let value = if word & 0x4000_0000 == 0 {
                  self.sp_or_reg(rn).wrapping_add(immediate)
               } else {
                  self.sp_or_reg(rn).wrapping_sub(immediate)
               };
               self.set_sp_or_reg(rd, value);
            },
            _ if word & 0x9F00_0000 == 0x9000_0000 => { // adrp
               let immediate = (u64::from((word >> 5) & 0x7_FFFF) << 2) | u64::from((word >> 29) & 3);
               let page = self.pc.wrapping_sub(4) & !0xFFF;
               let at = page.wrapping_add_signed(signed(immediate, 21) << 12);
               self.set_reg(rd, at);
            },
            _ if word & 0x9F00_0000 == 0x1000_0000 => { // adr
               let immediate = (u64::from((word >> 5) & 0x7_FFFF) << 2) | u64::from((word >> 29) & 3);
               let at = (self.pc - 4).wrapping_add_signed(signed(immediate, 21));
               self.set_reg(rd, at);
            },
            _ if word & 0x7E00_0000 == 0x3400_0000 => { // cbz/cbnz
               let value = if wide { self.reg(rd) } else { self.reg(rd) & 0xFFFF_FFFF };
               let nonzero = (word >> 24) & 1 == 1;
               if (value != 0) == nonzero {
                  self.pc = (self.pc - 4)
                     .wrapping_add_signed(signed(u64::from((word >> 5) & 0x7FFFF), 19) * 4);
               }
            },
            _ if word & 0xFFFF_FC1F == 0xD63F_0000 => { // blr
               self.x[30] = next;
               self.pc = self.reg(rn);
            },
            _ if word & 0xFC00_0000 == 0x1400_0000 => { // b
               self.pc = (self.pc - 4)
                  .wrapping_add_signed(signed(u64::from(word & 0x3FF_FFFF), 26) * 4);
            },
            other => panic!("unhandled {other:#010x} at {:#x}", next - 4),
         }
      }
   }
}
