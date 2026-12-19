//! Sunbird stylesheets and JSON manifests painted into Phoenix mobile color
//! tables.
//!
//! Theming is [`Off`] on a build whose tables are not found or do not fit the
//! slot list Sunbird ships, and every other part of Sunbird runs as before.
//! Painting always starts from Phoenix's stock colors, so applying the same
//! theme twice changes nothing and no theme is exactly stock.

mod fonts;
mod live;
pub mod looks;
mod tables;

use std::{
   path::{
      Path,
      PathBuf,
   },
   sync::{
      Mutex,
      OnceLock,
      PoisonError,
      atomic::{
         AtomicBool,
         AtomicU16,
         Ordering,
      },
   },
   time::Instant,
};

use phoenix_hook::image::Image;
use phoenix_ui_mobile::{
   Op,
   Prop,
   decode,
   encode,
};
use phoenix_sigs::locate::mobile_theme::BASES;
use phoenix_themes::{
   ThemeConfig,
   ThemeSpec,
   load_active_spec,
   load_config,
   mobile::{
      Base,
      Painted,
      Rgba,
      from_rgba,
   },
};
use phoenix_wire::{
   HostCall,
   Value,
   decode_dispatch,
};
pub use tables::Off;
use tables::Tables;

use crate::{
   bridge::Action,
   host::{
      self,
      Event,
      Field,
   },
};

static TABLES: OnceLock<Result<Tables, Off>> = OnceLock::new();

/// What the theme showing painted.
static PAINTED: Mutex<Option<Painted>> = Mutex::new(None);

/// The radius scale of the theme showing, in percent.
static RADIUS: AtomicU16 = AtomicU16::new(100);

/// The font family swaps the theme showing asks for, old family and new.
static FONT_ALIASES: Mutex<Vec<(String, String)>> = Mutex::new(Vec::new());
/// Whether [`FONT_ALIASES`] has any, so most batches skip the lock.
static FONTS: AtomicBool = AtomicBool::new(false);

/// The radius scale showing, 100 for Discord's own.
pub fn radius() -> u16 {
   RADIUS.load(Ordering::Relaxed)
}

/// Loads the fonts the active theme's settings ask for.
pub fn apply_fonts(config: &ThemeConfig, layers: &[ThemeSpec]) {
   let aliases = phoenix_runtime::state().map_or_else(Vec::new, |state| {
      fonts::load(&themes_dir(&state.home), config, layers)
   });
   FONTS.store(!aliases.is_empty(), Ordering::Relaxed);
   *FONT_ALIASES.lock().unwrap_or_else(PoisonError::into_inner) = aliases;
}

/// Takes the radius scale the active theme's settings ask for.
pub fn apply_looks(config: &ThemeConfig, layers: &[ThemeSpec]) {
   let radius = config.active.as_deref().map_or(100, |file| {
      config.look(file).radius.unwrap_or_else(|| {
         layers
            .iter()
            .rev()
            .find_map(looks::spec_radius)
            .unwrap_or(100)
      })
   });
   RADIUS.store(radius, Ordering::Relaxed);
}

/// Radius props, which a theme's scale multiplies.
fn is_radius(key: Prop) -> bool {
   [
      Prop::RADIUS,
      Prop::RADIUS_TOP_LEFT,
      Prop::RADIUS_TOP_RIGHT,
      Prop::RADIUS_BOTTOM_LEFT,
      Prop::RADIUS_BOTTOM_RIGHT,
   ]
   .contains(&key)
}

/// Multiplies every radius in `ops` by the theme's scale.
#[expect(
   clippy::cast_possible_truncation,
   reason = "radii are small positive pixels"
)]
fn scale_radii(ops: &mut [Op]) -> bool {
   let percent = radius();
   if percent == 100 {
      return false;
   }
   let scale = f64::from(percent) / 100.0;
   let mut changed = false;
   for op in ops {
      let (Op::Create { props, .. } | Op::Update { props, .. }) = op else {
         continue;
      };
      for (key, value) in props.iter_mut() {
         if !is_radius(*key) {
            continue;
         }
         match value {
            Value::F64(radius) => {
               *radius *= scale;
               changed = true;
            },
            Value::I32(radius) => {
               *radius = (f64::from(*radius) * scale).round() as i32;
               changed = true;
            },
            _ => {},
         }
      }
   }
   changed
}

/// `action` with the theme's radius scale and font swaps applied to its
/// batch.
pub fn apply_batch(action: Action, batch: &[u8]) -> Action {
   if radius() == 100 && !FONTS.load(Ordering::Relaxed) {
      return action;
   }
   match action {
      Action::Drop => Action::Drop,
      Action::Pass => rewritten(batch).map_or(Action::Pass, Action::Replace),
      Action::Replace(bytes) => Action::Replace(
         rewritten(&bytes).unwrap_or(bytes),
      ),
   }
}

fn rewritten(batch: &[u8]) -> Option<Vec<u8>> {
   let mut ops = decode(batch).ok()?;
   (scale_radii(&mut ops) | swap_fonts(&mut ops)).then(|| encode(&ops))
}

/// Swaps every font family the theme renamed.
fn swap_fonts(ops: &mut [Op]) -> bool {
   if !FONTS.load(Ordering::Relaxed) {
      return false;
   }
   let aliases = FONT_ALIASES.lock().unwrap_or_else(PoisonError::into_inner);
   let mut changed = false;
   for op in ops {
      let (Op::Create { props, .. } | Op::Update { props, .. }) = op else {
         continue;
      };
      for (key, value) in props.iter_mut() {
         if *key != Prop::FONT_FAMILY {
            continue;
         }
         if let Value::Str(family) = value {
            // Follow a chain, as one face can rename another's family.
            let mut name = family.clone();
            for _ in 0..8 {
               let Some((_, to)) = aliases.iter().find(|(from, _)| *from == name) else {
                  break;
               };
               name.clone_from(to);
            }
            if name != *family {
               *family = name;
               changed = true;
            }
         }
      }
   }
   drop(aliases);
   changed
}

pub fn themes_dir(home: &Path) -> PathBuf {
   home.join("themes")
}

fn config_path(home: &Path) -> PathBuf {
   home.join("themes.json")
}

/// Finds the tables, paints the saved theme into the copies and repoints
/// Phoenix at them. Runs once, before the guest's first render where it can:
/// from the loader's constructor on Android, and ahead of the bridge on iOS.
pub fn start(image: &'static Image<'static>, home: &Path) {
   let began = Instant::now();
   let found = Tables::find(image);
   let located = began.elapsed();
   let result = found.and_then(|tables| {
      let config = load_config(&config_path(home));
      let spec = load_active_spec(&themes_dir(home), &config);
      apply_looks(&config, spec.as_slice());
      let painted = tables.map.paint(spec.as_slice());
      // SAFETY: the pointer words still hold the const tables, so nothing
      // reads the buffers yet.
      unsafe { tables.write(&painted.tables) };
      tables.swap(image)?;
      *PAINTED.lock().unwrap_or_else(PoisonError::into_inner) = Some(painted);
      Ok(tables)
   });
   match &result {
      Ok(_) => {
         log::info!(
            "themes: swapped the color tables (locate {:.1} ms, paint and swap {:.1} ms)",
            located.as_secs_f64() * 1000.0,
            began.elapsed().saturating_sub(located).as_secs_f64() * 1000.0
         );
      },
      Err(off) => log::warn!("themes: off, {off}"),
   }
   let _ = TABLES.set(result);
}

fn ready() -> Result<&'static Tables, Off> {
   match TABLES.get() {
      Some(Ok(tables)) => Ok(tables),
      Some(Err(off)) => Err(off.clone()),
      None => Err(Off::NotFound("Sunbird has not started".to_owned())),
   }
}

/// Paints `layers` over stock and shows them, live where Phoenix redraws.
pub fn show(layers: &[ThemeSpec]) -> Result<(), Off> {
   let tables = ready()?;
   let painted = tables.map.paint(layers);
   let shown = painted.tables.clone();
   *PAINTED.lock().unwrap_or_else(PoisonError::into_inner) = Some(painted);
   live::show(shown);
   Ok(())
}

/// Advances a theme change. Runs on the guest thread as each dispatch starts.
pub fn tick() {
   if let Some(Ok(tables)) = TABLES.get() {
      live::tick(tables);
   }
}

/// Watches a dispatch frame for the host's `@appearance` events, before the
/// guest handles them.
pub fn observe(payload: &[u8]) {
   let (Some(Ok(tables)), Some(event)) = (
      TABLES.get(),
      host::table().and_then(|table| table.event(Event::Appearance)),
   ) else {
      return;
   };
   let [low, high] = event.to_le_bytes();
   // A host event frame starts with kind 3, a zero byte, module 0 and the
   // event, which skips decoding every other frame.
   if memchr::memmem::find(payload, &[3, 0, 0, 0, low, high]).is_none() {
      return;
   }
   let Ok(items) = decode_dispatch(payload) else {
      return;
   };
   for item in items {
      if let phoenix_wire::DispatchEvent::Host {
         event: got, args, ..
      } = item.event
         && got == event
         && let Some(&Value::Bool(dark)) = host::field(&args, Field::Dark)
      {
         live::appeared(tables, dark);
      }
   }
}

/// What the host gets of an `AppState.setTheme` call. The interim call an
/// appearance pulse causes is dropped, so the system bars never flip. While a
/// theme repaints the background, the fields no table feeds follow it: the
/// window background, and the dark and bar-icon flags.
pub fn set_theme(frame: &[u8]) -> Action {
   let (Ok(tables), Some(host)) = (ready(), host::table()) else {
      return Action::Pass;
   };
   let (Some(dark_key), Some(background_key)) =
      (host.key(Field::Dark), host.key(Field::Background))
   else {
      return Action::Pass;
   };
   // The Themes page's notice follows the base the guest moves to.
   live::look_again();
   let Ok(mut call) = HostCall::decode(frame) else {
      return Action::Pass;
   };
   let Some(&Value::Bool(dark)) = call.args.field(dark_key) else {
      return Action::Pass;
   };
   if live::interim(dark) {
      return Action::Drop;
   }
   live::follows(dark);
   let Some(background) = call.args.field(background_key).cloned() else {
      return Action::Pass;
   };
   let Some(color) = argb(&background) else {
      return Action::Pass;
   };
   // A background the theme left alone keeps Discord's own call.
   if stock_backgrounds(tables).any(|stock| near(stock, color)) {
      return Action::Pass;
   }
   // The host lights the bars' icons when either flag is set, and keeps
   // `dark` for the next start's splash screen.
   let want_dark = luminance(color) < 0.5;
   let window = host.key(Field::WindowBackground);
   let bar_icons = [Field::LightBarIcons, Field::StatusBarLight].map(|field| host.key(field));
   let Value::Obj(fields) = &mut call.args else {
      return Action::Pass;
   };
   for (key, value) in fields {
      if Some(*key) == window {
         *value = background.clone();
      } else if (*key == dark_key || bar_icons.contains(&Some(*key)))
         && let Value::Bool(flag) = value
      {
         *flag = want_dark;
      }
   }
   Action::Replace(call.encode())
}

/// Phoenix's own `background_base_lowest`, which `setTheme` sends as its
/// background, in each base.
fn stock_backgrounds(tables: &Tables) -> impl Iterator<Item = u32> + '_ {
   let slot = tables.map.slot_of("background_base_lowest");
   tables
      .map
      .stock()
      .iter()
      .filter_map(move |table| table.get(slot?).copied())
      .map(|rgba: Rgba| from_rgba(rgba).to_argb_u32())
}

/// ARGB colors are 32-bit patterns, even when the wire carries them signed.
#[expect(
   clippy::cast_possible_truncation,
   clippy::cast_sign_loss,
   reason = "ARGB colors are 32-bit bit patterns"
)]
const fn argb(value: &Value) -> Option<u32> {
   match *value {
      Value::I32(color) => Some(color.cast_unsigned()),
      Value::I64(color) => Some(color as u32),
      _ => None,
   }
}

/// Whether two ARGB colors differ by at most one step per channel, which the
/// guest's float to byte rounding can add.
fn near(a: u32, b: u32) -> bool {
   a.to_be_bytes()
      .iter()
      .zip(b.to_be_bytes())
      .all(|(&x, y)| x.abs_diff(y) <= 1)
}

fn luminance(argb: u32) -> f64 {
   let [_, red, green, blue] = argb.to_be_bytes().map(f64::from);
   0.0722f64.mul_add(blue, 0.7152f64.mul_add(green, 0.2126 * red)) / 255.0
}

/// The ARGB color the theme showing painted into slot `name`, if any.
pub fn painted(name: &str) -> Option<u32> {
   let tables = ready().ok()?;
   let base = live::base()?;
   let slot = tables.map.slot_of(name)?;
   let rgba = {
      let painted = PAINTED.lock().unwrap_or_else(PoisonError::into_inner);
      *painted.as_ref()?.tables[base.index()].get(slot)?
   };
   Some(from_rgba(rgba).to_argb_u32())
}

/// A UI batch went to the host.
pub fn rendered() {
   live::rendered();
}

/// The host's names loaded, which sending `@appearance` waits on.
pub fn names_loaded() {
   live::names_loaded();
}

/// Whether this build can be themed.
pub fn supported() -> bool {
   ready().is_ok()
}

/// What the Themes page shows about theming as a whole.
pub enum Health {
   Off(Off),
   Ready {
      slots:         usize,
      /// Slots the theme showing wrote, in the dark bases and the light one.
      dark:          usize,
      light:         usize,
      /// The base Discord shows, once the guest has read a table.
      base:          Option<Base>,
      /// A change timed out redrawing, so the screen shows it fully after a
      /// restart.
      needs_restart: bool,
   },
}

pub fn health() -> Health {
   let tables = match ready() {
      Ok(tables) => tables,
      Err(off) => return Health::Off(off),
   };
   let written = PAINTED
      .lock()
      .unwrap_or_else(PoisonError::into_inner)
      .as_ref()
      .map_or([0; BASES], |painted| {
         Base::ALL.map(|base| painted.coverage[base.index()].written)
      });
   let dark = Base::ALL
      .iter()
      .filter(|base| **base != Base::Light)
      .map(|base| written[base.index()])
      .max()
      .unwrap_or_default();
   Health::Ready {
      slots: tables.slots(),
      dark,
      light: written[Base::Light.index()],
      base: live::base(),
      needs_restart: live::needs_restart(),
   }
}

/// Restarts Discord so a change the screen could not redraw shows fully.
/// Android starts a new process; iOS restarts the guest in place, where
/// `AppState.restart` does nothing.
pub fn restart() -> Result<(), String> {
   #[cfg(target_os = "android")]
   return crate::install::restart();
   #[cfg(target_os = "ios")]
   {
      host::send(host::Method::UpdatesRestart, &[], Vec::new()).map_err(|err| err.to_string())?;
      // The new guest renders everything from the tables as they are.
      live::restarted();
      Ok(())
   }
}
