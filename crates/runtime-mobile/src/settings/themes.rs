//! The Themes page, listing themes like plugins, each theme's own page, and
//! what theming can and cannot do on this build.

use phoenix_themes::{
   Param,
   ParamKind,
   Picked,
   mobile::Base,
};
use phoenix_ui_mobile::Prop;
use phoenix_wire::Value;
use serde_json::Value as JsonValue;

use crate::{
   settings::{
      Field,
      Slot,
      ICON_THEMES,
      Import,
      Press,
      Search,
      console::log_line,
      pages::{
         empty_results,
         search_section,
      },
      rows::{
         InputKind,
         button_row,
         danger,
         notice_section,
         section,
         select_row,
         slider_row,
         switch_row,
         switch_row_extra,
         text_field,
         value_row,
      },
      tree::{
         Filter,
         Tree,
      },
   },
   themes::{
      self,
      Health,
      looks,
   },
};

const ICON_DELETE: &str = "res://ic_mana_trash";

#[expect(clippy::too_many_lines, reason = "the theme and icon pack lists")]
pub fn sections(status: Option<&(String, i64)>) -> Vec<Tree> {
   let listed = looks::list();
   let active = looks::active_file();
   let mut sections = vec![
      section("", vec![
         button_row(
            Import::Theme.title(),
            ICON_THEMES,
            Some(Press::OpenImport(Import::Theme)),
            true,
         ),
         button_row(
            Import::Icons.title(),
            super::ICON_FILE,
            Some(Press::OpenImport(Import::Icons)),
            true,
         ),
      ]),
      search_section(Search::Themes),
   ];
   sections.extend(health_notices(&themes::health()));
   sections.push(section("Themes", Vec::new()));
   for (index, theme) in listed.iter().enumerate() {
      let subtitle = theme
         .description
         .clone()
         .or_else(|| theme.author.as_ref().map(|author| format!("By {author}")));
      let row = switch_row_extra(
         Some(ICON_THEMES),
         &theme.name,
         subtitle.as_deref(),
         active.as_deref() == Some(theme.file.as_str()),
         Press::ToggleTheme(index),
         Press::ToggleTheme(index),
         super::pages::icon_button(
            super::ICON_SETTINGS,
            &format!("{} settings", theme.name),
            Press::OpenTheme(index),
         ),
      );
      let mut item = section("", vec![row]);
      item.filter = Some(Filter::Card(
         theme.name.as_str().into(),
         subtitle.unwrap_or_default().into_boxed_str(),
      ));
      sections.push(item);
   }
   sections.push(empty_results(
      if listed.is_empty() {
         "No themes yet"
      } else {
         "No themes found"
      },
      ICON_THEMES,
   ));
   let showing = crate::icons::showing();
   let packs = crate::icons::packs();
   sections.push(section("Icon packs", Vec::new()));
   for (index, pack) in packs.iter().enumerate() {
      let count = format!("{} icons", pack.icons);
      let subtitle = [
         pack.description.as_str(),
         pack.author.as_str(),
         pack.version.as_str(),
         count.as_str(),
      ]
      .into_iter()
      .filter(|part| !part.is_empty())
      .collect::<Vec<_>>()
      .join(" \u{00B7} ");
      let row = switch_row_extra(
         pack.preview.as_deref(),
         &pack.name,
         (!subtitle.is_empty()).then_some(subtitle.as_str()),
         showing.as_deref() == Some(pack.folder.as_str()),
         Press::SelectIconPack(Some(index)),
         Press::SelectIconPack(Some(index)),
         super::pages::icon_button(
            super::ICON_SETTINGS,
            &format!("{} settings", pack.name),
            Press::OpenIconPack(index),
         ),
      );
      let mut item = section("", vec![row]);
      item.filter = Some(Filter::Card(
         pack.name.as_str().into(),
         subtitle.into_boxed_str(),
      ));
      sections.push(item);
   }
   sections.push(empty_results(
      if packs.is_empty() {
         "No icon packs yet"
      } else {
         "No icon packs found"
      },
      super::ICON_FILE,
   ));
   if let Some((message, color)) = status {
      let mut line = log_line(&[(message.clone(), *color)]);
      line.set(Prop::FONT_FAMILY, None);
      line.set(Prop::FONT_SIZE, Some(Value::F64(14.0)));
      line.set(Prop::LINE_HEIGHT, Some(Value::F64(18.0)));
      sections.push(section("", vec![line]));
   }
   sections
}

/// Theme `index`'s page: its switch, `@param` settings, delete and info.
pub fn theme_page(index: usize) -> (String, Vec<Tree>) {
   let Some(theme) = looks::list().into_iter().nth(index) else {
      return ("Theme".to_owned(), Vec::new());
   };
   let health = themes::health();
   let active = looks::active_file().as_deref() == Some(theme.file.as_str());
   let mut sections = if active {
      theme_notices(&health)
   } else {
      Vec::new()
   };
   let mut switch = vec![switch_row(
      Some(ICON_THEMES),
      "Enabled",
      None,
      active,
      Press::ToggleTheme(index),
      Press::ToggleTheme(index),
   )];
   if let Health::Ready {
      slots, dark, light, ..
   } = health
      && active
   {
      let value = if dark == light {
         format!("{dark} of {slots}")
      } else {
         format!("{dark} dark, {light} light of {slots}")
      };
      switch.push(value_row("Colors set", &value));
   }
   sections.push(section("", switch));
   let radius = looks::radius(&theme.file);
   let look_rows = vec![slider_row(
      &radius_text(radius),
      radius / super::RADIUS_STEP,
      200 / super::RADIUS_STEP,
      Slot::Radius(index),
      Press::SetRadius(index, 0),
   )];
   sections.push(section("Theme settings", look_rows));
   sections.extend(param_sections(
      index,
      &theme.params,
      &looks::picked(&theme.file),
   ));
   sections.push(section("", vec![danger(button_row(
      "Delete",
      ICON_DELETE,
      Some(Press::DeleteTheme(index)),
      false,
   ))]));
   let mut info = vec![value_row("Name", &theme.name)];
   if let Some(author) = &theme.author {
      info.push(value_row("Author", author));
   }
   info.push(value_row("File", &theme.file));
   sections.push(section("Info", info));
   (theme.name, sections)
}

/// Pack `index`'s page: its switch, what it holds, and uninstalling it.
pub fn icon_pack_page(index: usize) -> (String, Vec<Tree>) {
   let Some(pack) = crate::icons::packs().get(index).cloned() else {
      return ("Icon pack".to_owned(), Vec::new());
   };
   let showing = crate::icons::showing().as_deref() == Some(pack.folder.as_str());
   let switch = switch_row(
      pack.preview.as_deref(),
      "Enabled",
      None,
      showing,
      Press::SelectIconPack(Some(index)),
      Press::SelectIconPack(Some(index)),
   );
   let mut info = vec![
      value_row("Name", &pack.name),
      value_row("Icons", &pack.icons.to_string()),
      value_row("Folder", &pack.folder),
   ];
   if !pack.author.is_empty() {
      info.push(value_row("Author", &pack.author));
   }
   if !pack.version.is_empty() {
      info.push(value_row("Version", &pack.version));
   }
   if !pack.description.is_empty() {
      info.push(value_row("Description", &pack.description));
   }
   (
      pack.name,
      vec![
         section("", vec![switch]),
         section("Info", info),
         section("", vec![danger(button_row(
            "Uninstall",
            ICON_DELETE,
            Some(Press::DeleteIconPack(index)),
            false,
         ))]),
      ],
   )
}

/// The radius row's own text, for its value `percent`.
pub fn radius_text(percent: u16) -> String {
   format!("Corner radius: {percent}%")
}

/// Why theming is off, or a restart it waits on.
fn health_notices(health: &Health) -> Vec<Tree> {
   match health {
      Health::Off(off) => {
         let why = off.to_string();
         let mut chars = why.chars();
         let why = chars
            .next()
            .map_or_default(|first| first.to_uppercase().chain(chars).collect::<String>());
         vec![notice_section(
            "Theming is off",
            &format!("{why}. Discord keeps its own colors, and everything else works as before."),
            true,
         )]
      },
      Health::Ready {
         needs_restart: true,
         ..
      } => {
         vec![notice_section(
            "Restart to finish",
            "Discord did not redraw for this change, likely because its own theme is set instead \
             of following the system. New screens show it now, and all of Discord after a \
             restart, which leaving Sunbird's settings offers.",
            false,
         )]
      },
      Health::Ready { .. } => Vec::new(),
   }
}

/// What the theme showing asks for that is not drawn.
fn theme_notices(health: &Health) -> Vec<Tree> {
   let Health::Ready {
      dark, light, base, ..
   } = *health
   else {
      return Vec::new();
   };
   let mut sections = Vec::new();
   if let Some(base) = base {
      let (written, kind) = match base {
         Base::Light => (light, "light theme"),
         Base::Dark | Base::Midnight | Base::Darker => (dark, "dark themes"),
      };
      if written == 0 {
         sections.push(notice_section(
            "Discord's own colors",
            &format!("This theme has no colors for Discord's {kind}, so Discord shows its own."),
            false,
         ));
      }
   }
   sections
}

/// Theme `theme`'s `@param` settings, laid out like a plugin's: its switches
/// together, then a section for each other one.
fn param_sections(theme: usize, params: &[Param], picked: &Picked) -> Vec<Tree> {
   let mut switches = Vec::new();
   let mut rest = Vec::new();
   for (at, param) in params.iter().enumerate() {
      let title = if param.label.is_empty() {
         &param.name
      } else {
         &param.label
      };
      let value = param.value(picked);
      match &param.kind {
         ParamKind::Switch { .. } => {
            switches.push(switch_row(
               None,
               title,
               None,
               value == JsonValue::Bool(true),
               Press::ThemeParam(theme, at, 0),
               Press::ThemeParam(theme, at, 0),
            ));
         },
         ParamKind::Select { options } => {
            let rows = (0..)
               .zip(options)
               .map(|(option, name)| {
                  select_row(
                     name,
                     value.as_str() == Some(name),
                     Press::ThemeParam(theme, at, option),
                  )
               })
               .collect();
            rest.push(section(title, rows));
         },
         ParamKind::Number { min, max, .. } => {
            let range = match (min, max) {
               (Some(min), Some(max)) => format!("{min} to {max}"),
               _ => String::new(),
            };
            let field = text_field(
               Field::ThemeParam(theme, at),
               None,
               &range,
               &value.to_string(),
               InputKind::Number,
            );
            rest.push(section(title, vec![field]));
         },
         ParamKind::Color { .. } => {
            let field = text_field(
               Field::ThemeParam(theme, at),
               None,
               "#rrggbb",
               value.as_str().unwrap_or_default(),
               InputKind::Text,
            );
            rest.push(section(title, vec![field]));
         },
      }
   }
   if !switches.is_empty() {
      rest.insert(0, section("Settings", switches));
   }
   rest
}
