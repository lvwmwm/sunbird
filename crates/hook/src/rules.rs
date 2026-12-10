//! The rules a runtime applies to a dispatch context.
//!
//! A plugin declares rules as data, and a handler evaluates them in Rust:
//! matching reads and writes named fields of the [`Context`], and can skip the
//! original call entirely.

use crate::relocate::Context;

/// A field of a [`Context`] that a rule names.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Field {
   /// The condition flags.
   Nzcv,
   /// The site's link-time address.
   Site,
   /// The link register.
   Lr,
   /// The stack pointer at the entry.
   Sp,
   /// The integer register `index`, `x0` to `x17`.
   X(u8),
}

/// What a matching rule asks the stub to do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Decision {
   /// Run the original.
   Run,
   /// Skip the original and return this in `x0`.
   Answer(u64),
}

/// One declarative override.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Rule {
   /// Field and value pairs that must all hold for the rule to match.
   pub when:   Vec<(Field, u64)>,
   /// Fields to write when it matches, before the original runs.
   pub write:  Vec<(Field, u64)>,
   /// Whether to skip the original.
   pub skip:   bool,
   /// The `x0` returned when skipping.
   pub answer: u64,
}

impl Field {
   fn get(self, context: &Context) -> Option<u64> {
      Some(match self {
         Self::Nzcv => context.nzcv,
         Self::Site => context.site,
         Self::Lr => context.lr,
         Self::Sp => context.sp,
         Self::X(index) => *context.x.get(usize::from(index))?,
      })
   }

   fn set(self, context: &mut Context, value: u64) {
      match self {
         Self::Nzcv => context.nzcv = value,
         Self::Site => context.site = value,
         Self::Lr => context.lr = value,
         Self::Sp => context.sp = value,
         Self::X(index) => {
            if let Some(register) = context.x.get_mut(usize::from(index)) {
               *register = value;
            }
         },
      }
   }
}

impl Rule {
   /// Applies the rule to `context`: every `when` pair must hold, then
   /// `write` is stored. `None` when it does not match.
   pub fn apply(&self, context: &mut Context) -> Option<Decision> {
      if !self
         .when
         .iter()
         .all(|&(field, value)| field.get(context) == Some(value))
      {
         return None;
      }
      for &(field, value) in &self.write {
         field.set(context, value);
      }
      Some(if self.skip {
         Decision::Answer(self.answer)
      } else {
         Decision::Run
      })
   }
}

/// The rules of one seam, in registration order.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Rules {
   rules: Vec<Option<Rule>>,
}

impl Rules {
   #[must_use]
   pub const fn new() -> Self {
      Self { rules: Vec::new() }
   }

   /// Adds `rule` and returns the id that removes it.
   pub fn push(&mut self, rule: Rule) -> usize {
      self.rules.push(Some(rule));
      self.rules.len() - 1
   }

   /// Removes the rule `id`, if it is still there.
   pub fn remove(&mut self, id: usize) -> Option<Rule> {
      self.rules.get_mut(id)?.take()
   }

   /// Applies every matching rule in order, stopping at the first answer.
   pub fn apply(&self, context: &mut Context) -> Decision {
      for rule in self.rules.iter().flatten() {
         if let Some(Decision::Answer(answer)) = rule.apply(context) {
            return Decision::Answer(answer);
         }
      }
      Decision::Run
   }
}

#[cfg(test)]
mod tests {
   use super::{
      Decision,
      Field,
      Rule,
      Rules,
   };
   use crate::relocate::Context;

   fn context() -> Context {
      Context {
         nzcv: 0xA000_0000,
         site: 0x1000,
         lr:   0x2000,
         sp:   0x3000,
         x:    [7; 18],
      }
   }

   #[test]
   fn writes_when_every_pair_holds() {
      let rule = Rule {
         when:   vec![(Field::X(1), 7), (Field::Site, 0x1000)],
         write:  vec![(Field::X(2), 9), (Field::Sp, 0x4000)],
         skip:   false,
         answer: 0,
      };
      let mut context = context();
      assert_eq!(rule.apply(&mut context), Some(Decision::Run));
      assert_eq!(context.x[2], 9);
      assert_eq!(context.sp, 0x4000);
   }

   #[test]
   fn misses_without_writing() {
      let rule = Rule {
         when:  vec![(Field::X(1), 8)],
         write: vec![(Field::X(2), 9)],
         ..Rule::default()
      };
      let mut context = context();
      assert_eq!(rule.apply(&mut context), None);
      assert_eq!(context.x[2], 7);
   }

   #[test]
   fn can_answer_instead_of_the_original() {
      let rule = Rule {
         when:   Vec::new(),
         write:  Vec::new(),
         skip:   true,
         answer: 0xFF,
      };
      assert_eq!(
         rule.apply(&mut context()),
         Some(Decision::Answer(0xFF))
      );
   }

   #[test]
   fn rules_apply_in_order_and_the_first_answer_wins() {
      let mut rules = Rules::new();
      let first = rules.push(Rule {
         when:  vec![(Field::X(0), 1)],
         write: vec![(Field::X(1), 2)],
         ..Rule::default()
      });
      rules.push(Rule {
         when:   vec![(Field::X(0), 1)],
         write:  Vec::new(),
         skip:   true,
         answer: 9,
      });
      let mut context = context();
      context.x[0] = 1;
      assert_eq!(rules.apply(&mut context), Decision::Answer(9));
      assert_eq!(context.x[1], 2, "the earlier write still applied");
      assert!(rules.remove(first).is_some());
      assert!(rules.remove(first).is_none());
   }

   #[test]
   fn an_out_of_range_register_never_matches() {
      let rule = Rule {
         when: vec![(Field::X(31), 0)],
         ..Rule::default()
      };
      assert_eq!(rule.apply(&mut context()), None);
   }
}
