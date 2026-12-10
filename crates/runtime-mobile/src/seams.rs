//! Named ObjC method seams in Phoenix's own image.
//!
//! The ObjC runtime keeps method tables in writable memory, so swapping an
//! implementation is a data write: it works on a jailed device, where text
//! cannot be patched. Each seam is addressed by `Class.selector`, the names
//! already in the binary.
//!
//! The patcher also leaves a table of dispatch sites, where a two-phase stub
//! runs an enter and a leave handler around a function. The manifest here
//! merges both kinds of seam under one id, and a multiplexer at every site
//! evaluates the rules declared for that id.

use std::{
   collections::HashMap,
   ffi::{
      CStr,
      c_char,
      c_void,
   },
   ptr,
   sync::{
      Mutex,
      MutexGuard,
      OnceLock,
      PoisonError,
      atomic::{
         AtomicBool,
         Ordering,
      },
   },
};

use phoenix_hook::{
   dispatch::{
      Dispatch,
      Enter,
      Leave,
      pop,
      push,
   },
   image::Image,
   relocate::{
      Context,
      Reply,
      site_hash,
   },
   rules::{
      Decision,
      Field,
      Rule,
   },
};
use rquickjs::{
   Ctx,
   Exception,
   Function,
   Object,
   Value,
};

/// An ObjC class object.
type Class = *mut c_void;
/// An ObjC method.
type Method = *mut c_void;
/// An ObjC selector.
type Sel = *mut c_void;

#[link(name = "objc")]
unsafe extern "C" {
   fn objc_getClassList(buffer: *mut Class, count: i32) -> i32;
   fn class_getImageName(class: Class) -> *const c_char;
   fn class_getName(class: Class) -> *const c_char;
   fn class_copyMethodList(class: Class, count: *mut u32) -> *mut Method;
   fn method_getName(method: Method) -> Sel;
   fn sel_getName(selector: Sel) -> *const c_char;
   fn method_getImplementation(method: Method) -> usize;
   fn method_getTypeEncoding(method: Method) -> *const c_char;
   fn method_setImplementation(method: Method, imp: usize) -> usize;
}

#[repr(C)]
struct DlInfo {
   fname: *const c_char,
   fbase: *mut c_void,
   sname: *const c_char,
   saddr: *mut c_void,
}

unsafe extern "C" {
   fn dladdr(addr: *const c_void, info: *mut DlInfo) -> i32;
   fn _dyld_get_image_slide(header: *const c_void) -> isize;
}

/// The image every seam is taken from.
const IMAGE: &str = "PhoenixFatClient";

/// A recorded method.
struct Seam {
   method:   usize,
   original: usize,
   /// The ObjC type encoding, `v24@0:8@16` style.
   types:    String,
}

/// Phoenix's methods by `Class.selector`, filled once after the image loads.
static SEAMS: OnceLock<Mutex<Vec<(String, Seam)>>> = OnceLock::new();

/// A hooked site, by name.
#[derive(Clone, Copy, Debug)]
pub struct Site {
   pub site: usize,
   pub slot: usize,
   /// What the site's owner stored with it.
   pub aux:  u64,
}

/// The site table the patcher left at the end of the stub pool.
static SITES: OnceLock<HashMap<u64, Site>> = OnceLock::new();

/// The site named `name`, if the patcher hooked it.
pub fn site(name: &str) -> Option<Site> {
   SITES
      .get_or_init(|| read_sites().unwrap_or_default())
      .get(&site_hash(name))
      .copied()
}

/// Reads `[entries][count][magic]` from the end of the executable padding,
/// the lowest executable segment, where the patcher writes it.
fn read_sites() -> Option<HashMap<u64, Site>> {
   let image = &phoenix_runtime::state()?.image;
   let padding = image
      .segments
      .iter()
      .filter(|segment| segment.executable)
      .min_by_key(|segment| segment.addr)?;
   let end = padding.addr.checked_add(padding.bytes.len())?;
   let word = |at: usize| -> Option<u64> {
      let from = at.checked_sub(padding.addr)?;
      let bytes = padding.bytes.get(from..from + 8)?;
      Some(u64::from_le_bytes(bytes.try_into().ok()?))
   };
   if word(end.checked_sub(8)?)? != phoenix_hook::relocate::SITES_MAGIC {
      return None;
   }
   let count = usize::try_from(word(end.checked_sub(16)?)?).ok()?;
   let start = end
      .checked_sub(16)?
      .checked_sub(count.checked_mul(phoenix_hook::relocate::SITE_SIZE)?)?;
   let mut sites = HashMap::new();
   for index in 0..count {
      let at = start + index * phoenix_hook::relocate::SITE_SIZE;
      let (Some(hash), Some(site), Some(slot), Some(aux)) = (
         word(at),
         word(at + 8),
         word(at + 16),
         word(at + 24),
      ) else {
         continue;
      };
      let (Ok(site), Ok(slot)) = (usize::try_from(site), usize::try_from(slot)) else {
         continue;
      };
      // Entries are offsets from the padding's end, which is `end` here.
      sites.insert(
         hash,
         Site {
            site: end.wrapping_add(site),
            slot: end.wrapping_add(slot),
            aux,
         },
      );
   }
   Some(sites)
}

/// The dispatch stubs this process installed handlers in.
static HANDLERS: Mutex<Dispatch> = Mutex::new(Dispatch::new());

/// Installs `handler` in the dispatch stub at `site`, returning the one it
/// held.
pub fn install_dispatch(
   image: &Image<'static>,
   site: usize,
   enter: Enter,
   leave: Leave,
) -> Result<[usize; 2], phoenix_hook::Error> {
   let mut handlers = HANDLERS.lock().unwrap_or_else(PoisonError::into_inner);
   // SAFETY: the stub calls the handlers with its context ABI, and both
   // accept it.
   unsafe { handlers.install(image, site, enter, leave) }
}

/// What a seam addresses.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
   /// A dispatch stub at a patched function's entry.
   Site,
   /// An ObjC method.
   Method,
}

/// One addressable seam and the rules over it.
struct Entry {
   id:          String,
   kind:        Kind,
   /// The dispatch site's runtime address, or the ObjC method.
   at:          usize,
   /// The word the site's owner stored with it.
   aux:         u64,
   /// The method's ObjC type encoding.
   types:       String,
   /// Whether the multiplexer runs at the site.
   multiplexed: bool,
   rules:       RuleList,
}

/// One rule in a seam's list.
enum RuleEntry {
   /// A rule declared from JS as data.
   Data(Rule),
   /// A rule only the runtime can evaluate.
   Builtin(Builtin),
}

/// The rules the runtime installs itself.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Builtin {
   /// Unlocks Nitro emojis in the message box, using the site's aux as the
   /// intention byte's offset.
   Emoji,
}

/// A seam's rules in registration order, with stable ids. It mirrors
/// [`phoenix_hook::rules::Rules`], and also holds the runtime's own rules,
/// which need more than the context to decide.
#[derive(Default)]
struct RuleList {
   rules: Vec<Option<RuleEntry>>,
}

impl RuleList {
   /// Adds `entry` and returns the id that removes it.
   fn push(&mut self, entry: RuleEntry) -> usize {
      self.rules.push(Some(entry));
      self.rules.len() - 1
   }

   /// Removes the rule `id`, unless it is one of the runtime's own.
   fn remove(&mut self, id: usize) -> Option<RuleEntry> {
      match self.rules.get_mut(id)?.take()? {
         RuleEntry::Builtin(builtin) => {
            self.rules[id] = Some(RuleEntry::Builtin(builtin));
            None
         },
         data @ RuleEntry::Data(_) => Some(data),
      }
   }

   /// Whether the runtime's `wanted` rule is already in the list.
   fn has_builtin(&self, wanted: Builtin) -> bool {
      self.rules.iter().flatten().any(
         |entry| matches!(entry, RuleEntry::Builtin(builtin) if *builtin == wanted),
      )
   }

   /// Applies the rules to the entry context, stopping at the first answer.
   fn enter(&self, context: &mut Context, aux: u64) -> Decision {
      for entry in self.rules.iter().flatten() {
         let decision = match entry {
            RuleEntry::Data(rule) => rule.apply(context),
            RuleEntry::Builtin(builtin) => builtin.enter(context, aux),
         };
         if let Some(Decision::Answer(answer)) = decision {
            return Decision::Answer(answer);
         }
      }
      Decision::Run
   }

   /// Applies the rules again once the original returned, with its result in
   /// `x0`, and gives the answer that replaces it.
   fn leave(&self, context: &mut Context, value: u64, aux: u64) -> Option<u64> {
      context.x[0] = value;
      let mut answer = None;
      for entry in self.rules.iter().flatten() {
         let decided = match entry {
            RuleEntry::Data(rule) => rule.apply(context).and_then(|decision| match decision {
               Decision::Answer(answer) => Some(answer),
               Decision::Run => None,
            }),
            RuleEntry::Builtin(builtin) => builtin.leave(context, answer.unwrap_or(value), aux),
         };
         if let Some(decided) = decided {
            answer = Some(decided);
            break;
         }
      }
      answer
   }
}

impl Builtin {
   /// The enter-stage decision, before the original runs.
   const fn enter(self, _context: &mut Context, _aux: u64) -> Option<Decision> {
      match self {
         Self::Emoji => None,
      }
   }

   /// The leave-stage answer, once the original returned.
   fn leave(self, context: &Context, value: u64, aux: u64) -> Option<u64> {
      match self {
         Self::Emoji => emoji_answer(context, value, aux),
      }
   }
}

/// `EmojiContext.intention`'s value for the message box.
const CHAT: u8 = 3;
const PREMIUM_LOCKED: u64 = 2;
const USABLE: u64 = 0xFF;

/// Whether the emoji check's premium answer is unlocked.
static EMOJI_UNLOCKED: AtomicBool = AtomicBool::new(false);

/// While `on`, the emoji check's premium answer in the message box becomes
/// usable.
pub fn unlock_emoji(on: bool) {
   EMOJI_UNLOCKED.store(on, Ordering::Release);
}

/// Rewrites a premium-locked answer for the message box, the reasoning the
/// inline hook used to do.
fn emoji_answer(context: &Context, value: u64, aux: u64) -> Option<u64> {
   if value & 0xFF != PREMIUM_LOCKED || !EMOJI_UNLOCKED.load(Ordering::Acquire) {
      return None;
   }
   let at = usize::try_from(aux).ok()?;
   let check = usize::try_from(context.x[1]).ok()?;
   // SAFETY: Phoenix passes a live EmojiContext in x1, and the patcher
   // stored the intention byte's offset in the site's aux word.
   let intention = unsafe { *((check as *const u8).add(at)) };
   (intention == CHAT).then_some(USABLE)
}

/// Every seam, its aliases and its rules.
#[derive(Default)]
struct Manifest {
   entries: Vec<Entry>,
   /// By canonical id.
   by_id:   HashMap<String, usize>,
   /// Site entries by the name hash the patcher stored.
   by_hash: HashMap<u64, usize>,
   /// Site entries by the link-time address a context carries.
   by_link: HashMap<u64, usize>,
}

/// The manifest, once the image's seams are read.
static MANIFEST: OnceLock<Mutex<Manifest>> = OnceLock::new();

/// Locks the manifest, or `None` before [`install`].
fn manifest() -> Option<MutexGuard<'static, Manifest>> {
   Some(
      MANIFEST
         .get()?
         .lock()
         .unwrap_or_else(PoisonError::into_inner),
   )
}

/// Runs a seam's enter rules. A nonzero return runs the original; zero skips
/// it, with `x0` as the answer.
extern "C" fn seam_enter(context: *mut Context) -> u64 {
   // SAFETY: the stub passes a live context for this call.
   let context = unsafe { &mut *context };
   let decision = manifest().map_or(Decision::Run, |manifest| {
      manifest
         .by_link
         .get(&context.site)
         .map_or(Decision::Run, |&index| {
            let entry = &manifest.entries[index];
            entry.rules.enter(context, entry.aux)
         })
   });
   match decision {
      Decision::Answer(answer) => {
         context.x[0] = answer;
         0
      },
      Decision::Run => {
         push(*context);
         1
      },
   }
}

/// Evaluates the rules that want the original's result, and hands the
/// caller's return address back.
extern "C" fn seam_leave(value: u64) -> Reply {
   let Some(mut context) = pop() else {
      return Reply { x0: value, lr: 0 };
   };
   let x0 = manifest().map_or(value, |manifest| {
      manifest
         .by_link
         .get(&context.site)
         .map_or(value, |&index| {
            let entry = &manifest.entries[index];
            entry
               .rules
               .leave(&mut context, value, entry.aux)
               .unwrap_or(value)
         })
   });
   Reply {
      x0,
      lr: context.lr,
   }
}

/// Records every method and site, and installs the multiplexer in each site's
/// stub. Runs once, after the image loads.
pub fn install() {
   if MANIFEST.get().is_some() {
      return;
   }
   let seams = enumerate()
      .into_iter()
      .map(|(id, method)| {
         // SAFETY: the method belongs to a live class in this process, and
         // the runtime may have no type encoding for it.
         let method_ptr = method as Method;
         let (original, types) = unsafe {
            let types = method_getTypeEncoding(method_ptr);
            (
               method_getImplementation(method_ptr),
               if types.is_null() {
                  String::new()
               } else {
                  CStr::from_ptr(types).to_string_lossy().into_owned()
               },
            )
         };
         (
            id,
            Seam {
               method,
               original,
               types,
            },
         )
      })
      .collect::<Vec<_>>();
   log::info!("seams: {} named ObjC methods in Phoenix", seams.len());
   for (id, ..) in seams.iter().take(8) {
      log::info!("seams: {id}");
   }
   let sites = SITES.get_or_init(|| read_sites().unwrap_or_default());
   let mut manifest = build_manifest(&seams, sites);
   let _ = SEAMS.set(Mutex::new(seams));
   if let Some(state) = phoenix_runtime::state() {
      multiplex(&state.image, &mut manifest);
   }
   log::info!("seams: {} manifest entries", manifest.entries.len());
   let _ = MANIFEST.set(Mutex::new(manifest));
}

/// The manifest entries for every site and named method.
fn build_manifest(seams: &[(String, Seam)], sites: &HashMap<u64, Site>) -> Manifest {
   let slide = slide(sites);
   let mut manifest = Manifest::default();
   let mut by_address: HashMap<usize, usize> = HashMap::new();
   for (&hash, found) in sites {
      if let Some(&index) = by_address.get(&found.site) {
         manifest.by_hash.insert(hash, index);
         continue;
      }
      let id = format!("site:{hash:016x}");
      let link = u64::try_from(found.site.wrapping_sub_signed(slide)).unwrap_or_default();
      let index = manifest.entries.len();
      manifest.entries.push(Entry {
         id: id.clone(),
         kind: Kind::Site,
         at: found.site,
         aux: found.aux,
         types: String::new(),
         multiplexed: false,
         rules: RuleList::default(),
      });
      manifest.by_id.insert(id, index);
      manifest.by_hash.insert(hash, index);
      manifest.by_link.insert(link, index);
      by_address.insert(found.site, index);
   }
   for (id, seam) in seams {
      if manifest.by_id.contains_key(id) {
         continue;
      }
      let index = manifest.entries.len();
      manifest.entries.push(Entry {
         id: id.clone(),
         kind: Kind::Method,
         at: seam.method,
         aux: 0,
         types: seam.types.clone(),
         multiplexed: false,
         rules: RuleList::default(),
      });
      manifest.by_id.insert(id.clone(), index);
   }
   manifest
}

/// Installs the multiplexer in every site stub nothing else hooked yet.
fn multiplex(image: &Image<'static>, manifest: &mut Manifest) {
   for index in 0..manifest.entries.len() {
      if manifest.entries[index].kind != Kind::Site {
         continue;
      }
      let at = manifest.entries[index].at;
      let Some(slot) = Dispatch::slot(image, at) else {
         log::warn!("seams: no dispatch stub at {at:#x}");
         continue;
      };
      if image.read_usize(slot).is_some_and(|handler| handler != 0) {
         log::info!("seams: {at:#x} already has a handler, leaving it");
         continue;
      }
      match install_dispatch(image, at, seam_enter, seam_leave) {
         Ok(previous) => {
            manifest.entries[index].multiplexed = true;
            log::info!("seams: multiplexer at {at:#x} over {:#x}", previous[0]);
         },
         Err(err) => log::warn!("seams: {at:#x}: {err}"),
      }
   }
}

/// The difference between runtime addresses and the link-time addresses a
/// dispatch context carries, read from dyld.
fn slide(sites: &HashMap<u64, Site>) -> isize {
   let Some(found) = sites.values().next() else {
      return 0;
   };
   let mut info = DlInfo {
      fname: ptr::null(),
      fbase: ptr::null_mut(),
      sname: ptr::null(),
      saddr: ptr::null_mut(),
   };
   // SAFETY: dladdr only reads the loaded image around `found.site`.
   let named = unsafe { dladdr(found.site as *const c_void, &raw mut info) };
   if named == 0 || info.fbase.is_null() {
      log::warn!("seams: no image for the site table, rules key on runtime sites");
      return 0;
   }
   // SAFETY: dladdr named the loaded image holding the site, and dyld owns
   // its header for the process's lifetime.
   unsafe { _dyld_get_image_slide(info.fbase) }
}

/// Every seam id.
#[must_use]
pub fn ids() -> Vec<String> {
   let Some(manifest) = manifest() else {
      return Vec::new();
   };
   let mut ids = manifest
      .entries
      .iter()
      .map(|entry| entry.id.clone())
      .collect::<Vec<_>>();
   ids.sort();
   ids
}

/// The kind `id` addresses, or `None` when there is no such seam.
fn kind(id: &str) -> Option<Kind> {
   let manifest = manifest()?;
   Some(manifest.entries[find(&manifest, id)?].kind)
}

/// What `id` addresses: `"site"` for a dispatch stub, the ObjC type encoding
/// for a method, or `None` when there is no such seam.
#[must_use]
pub fn seam_type(id: &str) -> Option<String> {
   let manifest = manifest()?;
   let entry = &manifest.entries[find(&manifest, id)?];
   let answer = match entry.kind {
      Kind::Site => "site".to_owned(),
      Kind::Method => entry.types.clone(),
   };
   drop(manifest);
   Some(answer)
}

/// Adds `rule` to `id`'s list and returns its id.
#[must_use]
pub fn when(id: &str, rule: Rule) -> Option<usize> {
   let mut manifest = manifest()?;
   let index = find(&manifest, id)?;
   if manifest.entries[index].kind != Kind::Site {
      return None;
   }
   Some(manifest.entries[index].rules.push(RuleEntry::Data(rule)))
}

/// Removes the rule `rule` from `id`'s list.
#[must_use]
pub fn remove(id: &str, rule: usize) -> bool {
   let Some(mut manifest) = manifest() else {
      return false;
   };
   let Some(index) = find(&manifest, id) else {
      return false;
   };
   manifest.entries[index].rules.remove(rule).is_some()
}

/// Adds the runtime's emoji rule to the `emoji_check` seam. True when the
/// multiplexer runs there, so the inline hook can stay off.
#[must_use]
pub fn install_emoji_rule() -> bool {
   let Some(mut manifest) = manifest() else {
      return false;
   };
   let Some(&index) = manifest.by_hash.get(&site_hash("emoji_check")) else {
      return false;
   };
   if !manifest.entries[index].multiplexed {
      return false;
   }
   let rules = &mut manifest.entries[index].rules;
   if !rules.has_builtin(Builtin::Emoji) {
      rules.push(RuleEntry::Builtin(Builtin::Emoji));
   }
   true
}

/// The entry `id` names, by exact id, `site:<hex hash>` or `site:<name>`.
fn find(manifest: &Manifest, id: &str) -> Option<usize> {
   if let Some(&index) = manifest.by_id.get(id) {
      return Some(index);
   }
   let name = id.strip_prefix("site:")?;
   let hash = u64::from_str_radix(name, 16)
      .ok()
      .filter(|hash| manifest.by_hash.contains_key(hash))
      .unwrap_or_else(|| site_hash(name));
   manifest.by_hash.get(&hash).copied()
}

/// `phoenix.seams` for plugins: the manifest and the rules over it.
pub fn seams_object<'js>(ctx: &Ctx<'js>) -> rquickjs::Result<Object<'js>> {
   let seams = Object::new(ctx.clone())?;
   seams.set("list", Function::new(ctx.clone(), ids)?)?;
   seams.set(
      "type",
      Function::new(ctx.clone(), |id: String| seam_type(&id))?,
   )?;
   seams.set(
      "when",
      Function::new(
         ctx.clone(),
         |ctx: Ctx<'js>, id: String, rule: Object<'js>| {
            match kind(&id) {
               Some(Kind::Site) => {},
               Some(Kind::Method) => {
                  return Err(Exception::throw_type(
                     &ctx,
                     &format!("when: {id} is not a dispatch site"),
                  ));
               },
               None => {
                  return Err(Exception::throw_type(&ctx, &format!("when: no seam {id}")));
               },
            }
            let rule = rule_from_js(&ctx, &rule)?;
            when(&id, rule)
               .ok_or_else(|| Exception::throw_type(&ctx, &format!("when: no seam {id}")))
         },
      )?,
   )?;
   seams.set(
      "unwhen",
      Function::new(ctx.clone(), |id: String, rule: usize| {
         let _ = remove(&id, rule);
      })?,
   )?;
   Ok(seams)
}

/// Maps a JS rule object to [`Rule`], rejecting fields it does not know.
fn rule_from_js<'js>(ctx: &Ctx<'js>, object: &Object<'js>) -> rquickjs::Result<Rule> {
   let mut rule = Rule::default();
   for property in object.props::<String, Value<'js>>() {
      let (name, value) = property?;
      if value.is_undefined() {
         continue;
      }
      match name.as_str() {
         "when" => rule.when = fields_from_js(ctx, &value)?,
         "write" => rule.write = fields_from_js(ctx, &value)?,
         "skip" => {
            rule.skip = value
               .as_bool()
               .ok_or_else(|| Exception::throw_type(ctx, "rule.skip must be a boolean"))?;
         },
         "answer" => rule.answer = rule_value(ctx, &value)?,
         other => {
            return Err(Exception::throw_type(
               ctx,
               &format!("unknown rule field {other:?} (when, write, skip, answer)"),
            ));
         },
      }
   }
   Ok(rule)
}

/// A `when` or `write` object (`{x0: 1, lr: 2}`), or an array of
/// `[field, value]` pairs, which keeps a repeated field in order.
fn fields_from_js<'js>(ctx: &Ctx<'js>, value: &Value<'js>) -> rquickjs::Result<Vec<(Field, u64)>> {
   if let Some(array) = value.as_array() {
      let mut fields = Vec::with_capacity(array.len());
      for item in array.iter::<Value<'js>>() {
         let item = item?;
         let pair = item
            .as_array()
            .filter(|pair| pair.len() == 2)
            .ok_or_else(|| Exception::throw_type(ctx, "each field is [name, value]"))?;
         let name = pair.get::<String>(0)?;
         let value = pair.get::<Value<'js>>(1)?;
         fields.push((field_from_name(ctx, &name)?, rule_value(ctx, &value)?));
      }
      return Ok(fields);
   }
   let object = value
      .as_object()
      .ok_or_else(|| Exception::throw_type(ctx, "rule.when and rule.write take an object"))?;
   let mut fields = Vec::new();
   for property in object.props::<String, Value<'js>>() {
      let (name, value) = property?;
      if value.is_undefined() {
         continue;
      }
      fields.push((field_from_name(ctx, &name)?, rule_value(ctx, &value)?));
   }
   Ok(fields)
}

/// The [`Field`] `name` spells.
fn field_from_name(ctx: &Ctx<'_>, name: &str) -> rquickjs::Result<Field> {
   Ok(match name {
      "nzcv" => Field::Nzcv,
      "site" => Field::Site,
      "lr" => Field::Lr,
      "sp" => Field::Sp,
      _ => {
         let index = name
            .strip_prefix('x')
            .and_then(|index| index.parse::<u8>().ok())
            .filter(|index| usize::from(*index) < 18)
            .ok_or_else(|| {
               Exception::throw_type(
                  ctx,
                  &format!("unknown context field {name:?} (x0 to x17, nzcv, site, lr, sp)"),
               )
            })?;
         Field::X(index)
      },
   })
}

/// A rule value: a non-negative integer number, or a decimal or `0x` string
/// when it does not fit a JS number exactly.
fn rule_value(ctx: &Ctx<'_>, value: &Value<'_>) -> rquickjs::Result<u64> {
   if let Some(number) = value.as_number() {
      if !(number >= 0.0 && number.fract() == 0.0 && number < 2f64.powi(64)) {
         return Err(Exception::throw_type(
            ctx,
            "rule values must be unsigned 64-bit integers",
         ));
      }
      #[expect(
         clippy::cast_possible_truncation,
         clippy::cast_sign_loss,
         reason = "checked for range and integrality above"
      )]
      let converted = number as u64;
      return Ok(converted);
   }
   if let Some(text) = value.as_string() {
      let text = text.to_string()?;
      let parsed = text
         .strip_prefix("0x")
         .or_else(|| text.strip_prefix("0X"))
         .map_or_else(|| text.parse::<u64>(), |hex| u64::from_str_radix(hex, 16));
      if let Ok(parsed) = parsed {
         return Ok(parsed);
      }
   }
   Err(Exception::throw_type(
      ctx,
      "rule values must be numbers or numeric strings",
   ))
}

/// Every seam's id.
pub fn names() -> Vec<String> {
   SEAMS
      .get()
      .map(|seams| {
         seams
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .map(|(id, ..)| id.clone())
            .collect()
      })
      .unwrap_or_default()
}

/// Points the seam `id` at `imp`, returning the implementation it had, or
/// `None` when there is no such seam.
pub fn replace(id: &str, imp: usize) -> Option<usize> {
   let seams = SEAMS.get()?.lock().ok()?;
   let (_, seam) = seams.iter().find(|(name, _)| name == id)?;
   // SAFETY: the method belongs to a live class in this process.
   Some(unsafe { method_setImplementation(seam.method as Method, imp) })
}

/// The implementation the seam `id` has now.
pub fn at(id: &str) -> Option<usize> {
   let seams = SEAMS.get()?.lock().ok()?;
   let (_, seam) = seams.iter().find(|(name, _)| name == id)?;
   // SAFETY: the method belongs to a live class in this process.
   Some(unsafe { method_getImplementation(seam.method as Method) })
}

/// The ObjC type encoding of the seam `id`.
pub fn types(id: &str) -> Option<String> {
   let seams = SEAMS.get()?.lock().ok()?;
   Some(seams.iter().find(|(name, _)| name == id)?.1.types.clone())
}

/// Puts the seam `id` back to the implementation it had when recorded,
/// returning the one it had.
pub fn restore(id: &str) -> Option<usize> {
   let original = {
      let seams = SEAMS.get()?.lock().ok()?;
      seams.iter().find(|(name, _)| name == id)?.1.original
   };
   replace(id, original)
}

/// Adds `phoenix.seams` to the console prompt: every named method, and a
/// replace by id that returns the implementation it had.
pub fn add_console<'js>(ctx: &Ctx<'js>, phoenix: &Object<'js>) -> rquickjs::Result<()> {
   let seams = Object::new(ctx.clone())?;
   seams.set("list", Function::new(ctx.clone(), names)?)?;
   seams.set(
      "at",
      Function::new(ctx.clone(), |id: String| at(&id).map(|imp| imp as u64))?,
   )?;
   seams.set(
      "restore",
      Function::new(ctx.clone(), |id: String| restore(&id).map(|imp| imp as u64))?,
   )?;
   seams.set(
      "type",
      Function::new(ctx.clone(), |id: String| types(&id))?,
   )?;
   let local = ctx.clone();
   seams.set(
      "replace",
      Function::new(
         ctx.clone(),
         move |id: String, imp: u64| -> rquickjs::Result<u64> {
            let at = usize::try_from(imp)
               .ok()
               .filter(|&at| at != 0)
               .ok_or_else(|| Exception::throw_type(&local, "replace: bad address"))?;
            replace(&id, at)
               .map(|previous| previous as u64)
               .ok_or_else(|| Exception::throw_type(&local, &format!("replace: no seam {id}")))
         },
      )?,
   )?;
   phoenix.set("seams", seams)?;
   Ok(())
}

fn enumerate() -> Vec<(String, usize)> {
   // SAFETY: a null buffer with no count only asks for the number.
   let count = unsafe { objc_getClassList(ptr::null_mut(), 0) };
   if count <= 0 {
      return Vec::new();
   }
   // Classes can be registered meanwhile, so keep slack and clamp the result.
   let mut classes = vec![ptr::null_mut(); usize::try_from(count).unwrap_or(0) + 64];
   // SAFETY: the buffer holds at least `count` class pointers.
   let count = unsafe {
      objc_getClassList(
         classes.as_mut_ptr(),
         i32::try_from(classes.len()).unwrap_or(i32::MAX),
      )
   };
   if count <= 0 {
      return Vec::new();
   }
   classes.truncate(usize::try_from(count).unwrap_or(0));
   let mut seams = Vec::new();
   for class in classes {
      if !in_image(class) {
         continue;
      }
      // SAFETY: a class the runtime listed.
      let name = unsafe { class_getName(class) };
      if name.is_null() {
         continue;
      }
      // SAFETY: a NUL-terminated name.
      let name = unsafe { CStr::from_ptr(name) }.to_string_lossy();
      let mut count = 0u32;
      // SAFETY: a class the runtime listed, and the array is freed below.
      let methods = unsafe { class_copyMethodList(class, &raw mut count) };
      if methods.is_null() {
         continue;
      }
      for index in 0..count {
         // SAFETY: index is below the count the runtime wrote.
         let method = unsafe { *methods.add(usize::try_from(index).unwrap_or(0)) };
         // SAFETY: a method from the list.
         let selector = unsafe { sel_getName(method_getName(method)) };
         if selector.is_null() {
            continue;
         }
         // SAFETY: a NUL-terminated selector name.
         let selector = unsafe { CStr::from_ptr(selector) }.to_string_lossy();
         seams.push((format!("{name}.{selector}"), method as usize));
      }
      // SAFETY: class_copyMethodList returns a malloc'd array.
      unsafe { libc::free(methods.cast()) };
   }
   seams
}

/// Whether the runtime says `class` comes from Phoenix's image.
fn in_image(class: Class) -> bool {
   // SAFETY: a class the runtime listed.
   let name = unsafe { class_getImageName(class) };
   if name.is_null() {
      return false;
   }
   // SAFETY: a NUL-terminated path.
   unsafe { CStr::from_ptr(name) }
      .to_string_lossy()
      .contains(IMAGE)
}

#[cfg(test)]
mod tests {
   use std::{
      collections::HashMap,
      sync::Mutex,
   };

   use phoenix_hook::{
      relocate::{
         Context,
         Reply,
      },
      rules::{
         Decision,
         Field,
         Rule,
      },
   };
   use rquickjs::{
      Context as JsContext,
      Object,
      Runtime,
   };

   use super::{
      Builtin,
      Entry,
      Kind,
      MANIFEST,
      Manifest,
      RuleEntry,
      RuleList,
      emoji_answer,
      find,
      rule_from_js,
      seam_enter,
      seam_leave,
      unlock_emoji,
   };

   fn context() -> Context {
      Context {
         nzcv: 0,
         site: 0x1000,
         lr:   0x2000,
         sp:   0x3000,
         x:    [7; 18],
      }
   }

   #[test]
   fn enter_answers_and_leave_rewrites_the_result() {
      let mut rules = RuleList::default();
      rules.push(RuleEntry::Data(Rule {
         when:  vec![(Field::X(0), 7)],
         write: Vec::new(),
         skip:  true,
         answer: 9,
      }));
      assert_eq!(rules.enter(&mut context(), 0), Decision::Answer(9));

      let mut rules = RuleList::default();
      rules.push(RuleEntry::Data(Rule {
         when:  vec![(Field::X(0), 4)],
         write: Vec::new(),
         skip:  true,
         answer: 5,
      }));
      let mut context = context();
      assert_eq!(rules.leave(&mut context, 4, 0), Some(5));
      assert_eq!(context.x[0], 4, "the rule saw the result in x0");
   }

   #[test]
   fn a_builtin_rule_is_not_removed() {
      let mut rules = RuleList::default();
      let id = rules.push(RuleEntry::Builtin(Builtin::Emoji));
      assert!(rules.remove(id).is_none());
      assert!(rules.has_builtin(Builtin::Emoji));
   }

   #[test]
   fn emoji_answer_needs_the_message_box_and_the_unlock() {
      let mut check = [0u8; 2];
      check[1] = 3;
      let mut context = context();
      context.x[1] = check.as_ptr() as u64;
      unlock_emoji(false);
      assert_eq!(emoji_answer(&context, 2, 1), None);
      unlock_emoji(true);
      assert_eq!(emoji_answer(&context, 3, 1), None, "not premium locked");
      assert_eq!(emoji_answer(&context, 2, 1), Some(0xFF));
      let reaction = [0u8, 2];
      context.x[1] = reaction.as_ptr() as u64;
      assert_eq!(emoji_answer(&context, 2, 1), None, "not the message box");
      unlock_emoji(false);
   }

   #[test]
   fn finds_an_id_by_hash_and_by_name() {
      let manifest = Manifest {
         entries: vec![Entry {
            id: "site:00000000000000ff".to_owned(),
            kind: Kind::Site,
            at: 0,
            aux: 0,
            types: String::new(),
            multiplexed: false,
            rules: RuleList::default(),
         }],
         by_id: HashMap::from([("site:00000000000000ff".to_owned(), 0)]),
         by_hash: HashMap::from([(0xFF, 0)]),
         by_link: HashMap::new(),
      };
      assert_eq!(find(&manifest, "site:00000000000000ff"), Some(0));
      assert_eq!(find(&manifest, "site:ff"), Some(0));
      assert_eq!(find(&manifest, "site:nope"), None);
   }

   #[test]
   fn the_multiplexer_answers_then_runs_and_returns() {
      let mut rules = RuleList::default();
      rules.push(RuleEntry::Data(Rule {
         when:  vec![(Field::X(0), 1)],
         write: Vec::new(),
         skip:  true,
         answer: 7,
      }));
      let manifest = Manifest {
         entries: vec![Entry {
            id: "site:00000000000000ff".to_owned(),
            kind: Kind::Site,
            at: 0,
            aux: 0,
            types: String::new(),
            multiplexed: true,
            rules,
         }],
         by_id: HashMap::from([("site:00000000000000ff".to_owned(), 0)]),
         by_hash: HashMap::from([(0xFF, 0)]),
         by_link: HashMap::from([(0x1000, 0)]),
      };
      let _ = MANIFEST.set(Mutex::new(manifest));

      let mut state = context();
      state.x[0] = 1;
      assert_eq!(seam_enter(&raw mut state), 0, "the rule answered");
      assert_eq!(state.x[0], 7, "the answer replaced x0");

      let mut state = context();
      state.x[0] = 2;
      assert_eq!(seam_enter(&raw mut state), 1, "no rule matched");
      assert_eq!(
         seam_leave(9),
         Reply {
            x0: 9,
            lr: 0x2000
         },
         "the caller's return address came back"
      );
   }

   #[test]
   fn maps_js_rules() {
      let runtime = Runtime::new().unwrap();
      let context = JsContext::full(&runtime).unwrap();
      context.with(|ctx| {
         let object: Object =
            ctx.eval("({when: {x0: 2}, write: [['lr', 3]], skip: true, answer: '0xff'})")
               .unwrap();
         let rule = rule_from_js(&ctx, &object).unwrap();
         assert_eq!(rule.when, vec![(Field::X(0), 2)]);
         assert_eq!(rule.write, vec![(Field::Lr, 3)]);
         assert!(rule.skip);
         assert_eq!(rule.answer, 0xFF);

         let unknown: Object = ctx.eval("({nope: 1})").unwrap();
         assert!(rule_from_js(&ctx, &unknown).is_err());
         let register: Object = ctx.eval("({when: {x18: 1}})").unwrap();
         assert!(rule_from_js(&ctx, &register).is_err());
      });
   }
}
