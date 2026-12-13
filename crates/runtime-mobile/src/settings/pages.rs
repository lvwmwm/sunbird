//! The main page, with its update and debug sections, and the install page.

use phoenix_runtime::{
   PluginInfo,
   update::Catalog,
};
use phoenix_ui_mobile::{
   Prop,
   ViewKind,
   prop,
   templates,
};
use phoenix_wire::Value;

use crate::settings::{
   CatalogFilter,
   Field,
   ICON_CHECK,
   ICON_CONSOLE,
   ICON_FILE,
   ICON_PLUGIN,
   ICON_RELOAD,
   ICON_SEARCH,
   ICON_SETTINGS,
   PluginFilter,
   Press,
   cards::{
      BLURPLE,
      GREEN,
      RED,
      SURFACE,
      WHITE,
      badge,
      bar,
      card,
      column,
      divider,
      grow,
      heading,
      label,
      line,
      node,
      pill,
      row,
   },
   console::log_line,
   rows::{
      InputKind,
      button_row,
      section,
      switch_row,
      switch_widget,
      text_field,
      value_row,
   },
   theme::Color,
   tree::{
      Tree,
      text,
   },
};

/// The Sunbird page: developer switches and what this build runs.
pub fn main_sections(plugins: &[PluginInfo]) -> Vec<Tree> {
   let enabled = plugins.iter().filter(|plugin| plugin.state.is_on()).count();
   vec![
      debug_section(),
      section("About", vec![
         value_row("Version", phoenix_runtime::update::VERSION),
         value_row("Runtime", "rquickjs"),
         value_row("Gateway hooks", "registry pointer swap"),
         // iOS hooks nothing inline: it swaps the bridge's vtable slots.
         value_row(
            "Hook library",
            if cfg!(target_os = "ios") {
               "vtable slot swap"
            } else {
               "ShadowHook"
            },
         ),
         value_row("Enabled", &format!("{enabled} of {}", plugins.len())),
      ]),
   ]
}

/// The Plugins page: search, the All/Enabled/Disabled chips, then a card per
/// plugin.
pub fn plugins_sections(plugins: &[PluginInfo], query: &str, filter: PluginFilter) -> Vec<Tree> {
   let mut sections = vec![search_and_filter(
      Field::PluginSearch,
      query,
      "Search plugins",
      filter_chips(&PluginFilter::ALL.map(|option| {
         (
            option.label(),
            option == filter,
            Press::SetPluginFilter(option),
         )
      })),
      None,
   )];
   if plugins.is_empty() {
      sections.push(section("Plugins", vec![button_row(
         "No plugins found",
         ICON_PLUGIN,
         None,
         false,
      )]));
   } else {
      sections.extend(
         plugins
            .iter()
            .enumerate()
            .map(|(index, plugin)| plugin_card(index, plugin, query, filter)),
      );
   }
   sections
}

/// A search box over a row of filter chips, and `extra` when a page has more
/// controls.
fn search_and_filter(
   field: Field,
   query: &str,
   placeholder: &str,
   chips: Tree,
   extra: Option<Tree>,
) -> Tree {
   let mut rows = vec![
      text_field(field, Some(ICON_SEARCH), placeholder, query, InputKind::Text),
      chips,
   ];
   rows.extend(extra);
   section("", rows)
}

/// A segmented filter: one track with a segment per option, the picked one
/// filled in Discord's blurple.
fn filter_chips(chips: &[(&str, bool, Press)]) -> Tree {
   let segments = chips
      .iter()
      .map(|&(title, selected, press)| {
         let mut props = vec![
            (prop!("direction"), Value::Str("row".to_owned())),
            (prop!("align"), Value::Str("center".to_owned())),
            (prop!("justify"), Value::Str("center".to_owned())),
            (prop!("flex"), Value::F64(1.0)),
            (Prop::HEIGHT, Value::F64(28.0)),
            (Prop::RADIUS, Value::F64(14.0)),
            (Prop::ON, Value::Arr(vec![text("press")])),
            (Prop::ROLE, text("button")),
            (prop!("accessibilityLabel"), text(title)),
            (prop!("accessibilitySelected"), Value::Bool(selected)),
         ];
         if selected {
            props.push((prop!("background"), Value::I64(BLURPLE)));
         }
         let color = if selected {
            WHITE
         } else {
            Color::Muted.argb()
         };
         let mut segment = node(ViewKind::View, props, vec![
            label(title, 14.0, 600, color),
         ]);
         segment.press = Some(press);
         segment
      })
      .collect();
   node(
      ViewKind::View,
      vec![
         (prop!("direction"), Value::Str("row".to_owned())),
         (prop!("align"), Value::Str("center".to_owned())),
         (prop!("width"), Value::Str("fill".to_owned())),
         (Prop::PADDING, Value::Rect([4.0; 4])),
         (Prop::HEIGHT, Value::F64(36.0)),
         (Prop::RADIUS, Value::F64(18.0)),
         (prop!("background"), Value::I64(SURFACE)),
      ],
      segments,
   )
}

/// Whether `query` appears in `name` or `description`, ignoring case.
fn matches(query: &str, name: &str, description: Option<&str>) -> bool {
   let query = query.trim().to_lowercase();
   query.is_empty()
      || name.to_lowercase().contains(&query)
      || description.unwrap_or("").to_lowercase().contains(&query)
}

/// A plugin's card: its icon and name over the state line, its native switch,
/// and the description. Pressing the card opens the plugin's page.
fn plugin_card(index: usize, plugin: &PluginInfo, query: &str, filter: PluginFilter) -> Tree {
   // Cards stay in the tree, hidden when filtered out, so typing in the
   // search box patches props instead of rebuilding the page and losing the
   // box's focus.
   let shown = filter.keeps(plugin)
      && matches(query, &plugin.name, plugin.header.description.as_deref());
   let supported = plugin.state.supported();
   let subtitle = plugin
      .state
      .error()
      .map(|error| format!("Failed: {error}"))
      .unwrap_or_else(|| status_line(plugin));
   let mut trailing = supported.then(|| {
      let mut switch = switch_widget(plugin.state.is_on(), Press::Toggle(index));
      switch.set(prop!("accessibilityHidden"), Some(Value::Bool(false)));
      switch.set(
         prop!("accessibilityLabel"),
         Some(text(&format!("Toggle {}", plugin.name))),
      );
      let mut controls = row(6.0, vec![
         icon_button(
            ICON_SETTINGS,
            &format!("{} settings", plugin.name),
            Press::OpenPlugin(index),
         ),
         switch,
      ]);
      // Sizes to its controls inside the heading instead of filling it.
      controls.set(prop!("width"), None);
      controls
   });
   let mut kids = vec![heading(
      badge(
         if supported {
            BLURPLE
         } else {
            Color::Muted.argb()
         },
         40.0,
         ICON_PLUGIN,
      ),
      &plugin.name,
      &subtitle,
      trailing,
   )];
   if let Some(description) = &plugin.header.description {
      kids.push(line(description, Color::Muted.argb()));
   }
   let mut card = card(kids);
   card.press = Some(Press::OpenPlugin(index));
   card.set(Prop::ON, Some(Value::Arr(vec![text("press")])));
   card.set(Prop::ROLE, Some(text("button")));
   card.set(Prop::ACCESSIBILITY_LABEL, Some(text(&plugin.name)));
   card.set(prop!("hidden"), Some(Value::Bool(!shown)));
   card
}

/// A round icon button, for a card's settings shortcut.
fn icon_button(icon: &str, label: &str, press: Press) -> Tree {
   let mut button = badge(SURFACE, 34.0, icon);
   button.press = Some(press);
   button.set(Prop::ON, Some(Value::Arr(vec![text("press")])));
   button.set(Prop::ROLE, Some(text("button")));
   button.set(Prop::ACCESSIBILITY_LABEL, Some(text(label)));
   button
}

/// A plugin row's line: whether it runs, then its version and author.
fn status_line(plugin: &PluginInfo) -> String {
   let state = if plugin.state.is_on() { "On" } else { "Off" };
   let version = plugin
      .header
      .version
      .as_ref()
      .map(|version| format!("v{version}"));
   let author = plugin
      .header
      .author
      .as_ref()
      .map(|author| format!("by {author}"));
   let mut parts = vec![state.to_owned()];
   parts.extend(version);
   parts.extend(author);
   parts.join(" \u{00B7} ")
}

/// The Updater page: Sunbird's and Discord's updates, and the channel switch.
pub fn updater_sections() -> Vec<Tree> {
   let mut sections = updates_section().into_iter().collect::<Vec<_>>();
   sections.push(section("", vec![button_row(
      "Check for updates",
      ICON_RELOAD,
      Some(Press::CheckUpdates),
      true,
   )]));
   sections.extend(channel_section());
   sections
}

/// One card for what can update: Sunbird and its plugins, and on Android
/// Discord itself.
fn updates_section() -> Option<Tree> {
   let mut items = sunbird_item().into_iter().collect::<Vec<_>>();
   if let Some(discord) = discord_item() {
      if !items.is_empty() {
         items.push(divider());
      }
      items.push(discord);
   }
   if items.is_empty() {
      return None;
   }
   let mut header = Tree::from_template(&templates().header);
   header.set(Prop::TEXT, Some(text("Updates")));
   Some(column(0.0, vec![header, card(items)]))
}

fn sunbird_item() -> Option<Tree> {
   let found = phoenix_runtime::update::found();
   let status = phoenix_runtime::update::status();
   let busy = phoenix_runtime::update::busy();
   let Some(update) = found else {
      // The line can be a success or a failure, so it gets the old warning
      // color under a neutral heading.
      let status = status?;
      return Some(column(12.0, vec![
         heading(
            badge(Color::Muted.argb(), 44.0, ICON_RELOAD),
            "Sunbird",
            phoenix_runtime::update::VERSION,
            None,
         ),
         line(&status, Color::Warn.argb()),
      ]));
   };
   let title = update.loader.as_ref().map_or_else(
      || "Plugin updates".to_owned(),
      |version| format!("Sunbird {version}"),
   );
   // The IPA is signed, so iOS takes a new loader only from a reinstall.
   let reinstall = cfg!(target_os = "ios") && update.loader.is_some();
   let subtitle = if busy {
      status.unwrap_or_else(|| "Updating...".to_owned())
   } else if reinstall {
      "Patch a new IPA on the site and install it over this one".to_owned()
   } else {
      let plugins = summary(&update.plugins);
      match (&update.loader, plugins) {
         (Some(_), Some(plugins)) => format!("New loader, and {plugins}"),
         (Some(_), None) => "A new loader, installed in-app".to_owned(),
         (None, plugins) => plugins.unwrap_or_default(),
      }
   };
   let trailing = if busy {
      label("Updating", 14.0, 700, BLURPLE)
   } else if reinstall {
      pill("Site", Press::OpenSite)
   } else {
      pill("Update", Press::ApplyUpdate)
   };
   let mut kids = vec![heading(
      badge(GREEN, 44.0, ICON_RELOAD),
      &title,
      &subtitle,
      Some(trailing),
   )];
   // Plugins update in place, so the site's full download is only for a
   // loader.
   if update.loader.is_some() && !busy && !reinstall {
      kids.push(row(8.0, vec![
         grow(label(
            "Or get the full download from the site",
            13.0,
            400,
            Color::Muted.argb(),
         )),
         pill("Site", Press::OpenSite),
      ]));
   }
   if let Some(status) = phoenix_runtime::update::status().filter(|_| !busy) {
      kids.push(line(&status, Color::Warn.argb()));
   }
   Some(column(12.0, kids))
}

/// The Stable/Prerelease switch. Android installs the other channel's loader
/// in-app; an iOS loader comes only with a new IPA from the site, which
/// patches stable, so iOS stays there.
fn channel_section() -> Option<Tree> {
   use phoenix_runtime::update::{
      self,
      Channel,
   };
   if !cfg!(target_os = "android") {
      return None;
   }
   let chosen = update::channel();
   let subtitle = match (chosen, Channel::of_build()) {
      (Channel::Stable, Channel::Stable) => {
         "Get Sunbird builds from the prerelease branch before they reach a release. They can \
          break, and switching back is one tap."
      },
      (Channel::Prerelease, Channel::Prerelease) => {
         "On prerelease builds. Turn this off, then tap Update to go back to Stable."
      },
      (Channel::Prerelease, Channel::Stable) => {
         "Tap Update above to install the prerelease loader."
      },
      (Channel::Stable, Channel::Prerelease) => "Tap Update above to go back to the stable loader.",
   };
   Some(section("Update channel", vec![switch_row(
      None,
      "Prerelease builds",
      Some(subtitle),
      chosen == Channel::Prerelease,
      Press::ToggleChannel,
      Press::ToggleChannel,
   )]))
}

/// "a, b and 3 more have updates".
fn summary(plugins: &[String]) -> Option<String> {
   match plugins {
      [] => None,
      [one] => Some(format!("{one} has an update")),
      [first, second] => Some(format!("{first} and {second} have updates")),
      [first, second, rest @ ..] => {
         Some(format!(
            "{first}, {second} and {} more have updates",
            rest.len()
         ))
      },
   }
}

/// Discord's own update, with its progress while it runs.
fn discord_item() -> Option<Tree> {
   #[cfg(target_os = "android")]
   {
      use crate::discord_update::State;
      let (title, subtitle, progress, pill_text) = match crate::discord_update::state() {
         State::Current => return None,
         State::Available(build) => {
            (
               format!("Discord {}", build.version_name),
               format!(
                  "Checked for Sunbird \u{00B7} {} MB",
                  crate::discord_update::download_size(&build) >> 20
               ),
               None,
               "View",
            )
         },
         State::Running(build, progress) => {
            let step = progress
               .steps
               .get(progress.at)
               .map_or_default(|step| step.label.clone());
            (
               format!("Discord {}", build.version_name),
               format!("{step} \u{00B7} {}%", progress.percent()),
               Some(progress.fraction()),
               "View",
            )
         },
         State::Failed { build, .. } => {
            (
               format!("Discord {}", build.version_name),
               "The update failed".to_owned(),
               None,
               "Retry",
            )
         },
         State::Handed(build) => {
            (
               format!("Discord {}", build.version_name),
               "Ready to install".to_owned(),
               None,
               "Install",
            )
         },
      };
      let mut kids = vec![heading(
         badge(BLURPLE, 44.0, ICON_RELOAD),
         &title,
         &subtitle,
         Some(pill(pill_text, Press::OpenDiscordUpdate)),
      )];
      kids.extend(progress.map(|fraction| bar(fraction, 6.0, BLURPLE)));
      Some(column(12.0, kids))
   }
   #[cfg(not(target_os = "android"))]
   None
}

/// The site's plugins, each a card with its install button, filtered by the
/// search box and chips and, when `hide_installed`, leaving out the ones
/// already installed. One bundled in the APK cannot go.
fn listed_rows(
   plugins: &[PluginInfo],
   installing: &[String],
   query: &str,
   filter: CatalogFilter,
   hide_installed: bool,
) -> Vec<Tree> {
   let listed = match phoenix_runtime::update::catalog() {
      Catalog::Unfetched | Catalog::Loading => {
         return vec![button_row(
            "Loading the plugin list...",
            ICON_PLUGIN,
            None,
            false,
         )];
      },
      Catalog::Failed(err) => {
         let mut line = log_line(&[(
            format!("The plugin list did not load: {err}"),
            Color::Error.argb(),
         )]);
         line.set(Prop::FONT_FAMILY, None);
         return vec![line];
      },
      Catalog::Loaded(listed) => listed,
   };
   let mut rows = Vec::new();
   let mut shown = 0;
   let mut every_installed = !listed.is_empty();
   for (index, plugin) in listed.iter().enumerate() {
      let present = plugins.iter().find(|other| other.name == plugin.name);
      every_installed &= present.is_some();
      let supported = plugin.platform.supported()
         && !present.is_some_and(|other| !other.state.supported());
      let row_shown = filter.keeps(supported)
         && matches(query, &plugin.name, Some(plugin.description.as_str()))
         && !(hide_installed && present.is_some());
      if row_shown {
         shown += 1;
      }
      let subtitle = plugin.warning.as_ref().map_or_else(
         || plugin.description.clone(),
         |warning| format!("{} \u{26A0} {warning}", plugin.description),
      );
      let action = if !supported {
         label("Unsupported", 14.0, 600, Color::Muted.argb())
      } else {
         match present {
            None if installing.contains(&plugin.name) => {
               label("Installing...", 14.0, 600, Color::Muted.argb())
            },
            None => pill("Install", Press::Listed(index)),
            Some(other) if other.installed => {
               let mut button = pill("Uninstall", Press::Listed(index));
               button.set(prop!("background"), Some(Value::I64(RED)));
               button.set(prop!("activeBackground"), Some(Value::I64(RED & 0xCCFF_FFFF)));
               button
            },
            Some(_) => label("Installed", 14.0, 600, Color::Muted.argb()),
         }
      };
      let mut card = card(vec![
         heading(
            badge(
               if supported {
                  BLURPLE
               } else {
                  Color::Muted.argb()
               },
               40.0,
               ICON_PLUGIN,
            ),
            &plugin.name,
            &subtitle,
            None,
         ),
         row(8.0, vec![grow(action)]),
      ]);
      card.set(prop!("hidden"), Some(Value::Bool(!row_shown)));
      rows.push(card);
   }
   let mut empty = button_row("Every listed plugin is installed", ICON_CHECK, None, false);
   empty.set(
      prop!("hidden"),
      Some(Value::Bool(!(hide_installed && every_installed && shown == 0))),
   );
   rows.push(empty);
   rows
}

fn debug_section() -> Tree {
   let debug_rows = vec![
      button_row("Console", ICON_CONSOLE, Some(Press::OpenConsole), true),
      switch_row(
         None,
         "Staff unlock",
         Some(if cfg!(target_os = "ios") {
            "Unlock Discord's staff settings and developer tools; relaunch Discord to apply"
         } else {
            "Grant the staff flag to unlock Discord experiments"
         }),
         phoenix_runtime::staff_enabled(),
         Press::ToggleStaff,
         Press::ToggleStaff,
      ),
      switch_row(
         None,
         "Remote debug shell",
         Some(
            "Listen on 127.0.0.1:4242 for ADB eval, logs & plugin hot-reload (adb forward \
             tcp:4242 tcp:4242)",
         ),
         phoenix_runtime::remote_shell_enabled(),
         Press::ToggleRemoteShell,
         Press::ToggleRemoteShell,
      ),
   ];
   section("Debug", debug_rows)
}

/// The catalog under its search, filter and hide-installed controls, then the
/// URL and file installs, and the outcome of the last install.
pub fn install_sections(
   status: Option<&(String, i64)>,
   plugins: &[PluginInfo],
   installing: &[String],
   query: &str,
   filter: CatalogFilter,
   hide_installed: bool,
) -> Vec<Tree> {
   let mut sections = vec![
      search_and_filter(
         Field::CatalogSearch,
         query,
         "Search plugins",
         filter_chips(&CatalogFilter::ALL.map(|option| {
            (
               option.label(),
               option == filter,
               Press::SetCatalogFilter(option),
            )
         })),
         Some(switch_row(
            None,
            "Hide installed plugins",
            None,
            hide_installed,
            Press::ToggleHideInstalled,
            Press::ToggleHideInstalled,
         )),
      ),
      section(
         "From Sunbird",
         listed_rows(plugins, installing, query, filter, hide_installed),
      ),
      section("From a URL", vec![text_field(
         Field::Install,
         Some(ICON_PLUGIN),
         "https://example.com/plugin.js",
         "",
         InputKind::Text,
      )]),
      section("From a file", vec![button_row(
         "Choose a .js or .wasm file",
         ICON_FILE,
         Some(Press::PickFile),
         false,
      )]),
   ];
   if let Some((message, color)) = status {
      let mut line = log_line(&[(message.clone(), *color)]);
      line.set(Prop::FONT_FAMILY, None);
      line.set(Prop::FONT_SIZE, Some(Value::F64(14.0)));
      line.set(Prop::LINE_HEIGHT, Some(Value::F64(18.0)));
      sections.push(section("", vec![line]));
   }
   sections
}
