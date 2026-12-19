//! The main page, with its update and debug sections, and the install page.

use phoenix_runtime::{
   PluginInfo,
   repos::{
      self,
      Fetch,
   },
   update::{
      Catalog,
      Listed,
   },
};
use phoenix_ui_mobile::{
   Prop,
   prop,
   templates,
};
use phoenix_wire::Value;

use crate::settings::{
   Field,
   ICON_CHECK,
   ICON_CONSOLE,
   ICON_EXPORT,
   ICON_FILE,
   ICON_PLUGIN,
   ICON_RELOAD,
   ICON_SEARCH,
   ICON_SETTINGS,
   ICON_UNINSTALL,
   Press,
   cards::{
      SURFACE,
      badge,
      bar,
      card,
      column,
      divider,
      grow,
      heading,
      label,
      line,
      pill,
      row,
   },
   rows::{
      InputKind,
      button_row,
      section,
      switch_row,
      switch_widget,
      text_field,
      value_row,
   },
   theme::{
      Color,
      Role,
      template_color,
   },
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

/// The Plugins page: search, then a card per plugin.
pub fn plugins_sections(plugins: &[PluginInfo], query: &str) -> Vec<Tree> {
   let mut sections = vec![search_section(
      Field::PluginSearch,
      query,
      "Search plugins",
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
            .map(|(index, plugin)| plugin_card(index, plugin, query)),
      );
   }
   sections
}

/// A search box and `extra` when a page has more controls.
fn search_section(
   field: Field,
   query: &str,
   placeholder: &str,
   extra: Option<Tree>,
) -> Tree {
   let mut rows = vec![text_field(
      field,
      Some(ICON_SEARCH),
      placeholder,
      query,
      InputKind::Text,
   )];
   rows.extend(extra);
   section("", rows)
}

/// Names Phoenix's own haptic to play when `tree` is pressed.
fn haptic(mut tree: Tree) -> Tree {
   tree.set(prop!("haptic"), Some(Value::Bool(true)));
   tree
}

/// Whether `query` appears in `name` or `description`, ignoring case.
fn matches(query: &str, name: &str, description: Option<&str>) -> bool {
   let query = query.trim().to_lowercase();
   query.is_empty()
      || name.to_lowercase().contains(&query)
      || description.unwrap_or("").to_lowercase().contains(&query)
}

/// A plugin's card: its icon and name over the state line, its native switch,
/// and the description. Its settings button opens the plugin's page.
fn plugin_card(index: usize, plugin: &PluginInfo, query: &str) -> Tree {
   // Cards stay in the tree, hidden when filtered out, so typing in the
   // search box patches props instead of rebuilding the page and losing the
   // box's focus.
   let shown = matches(query, &plugin.name, plugin.header.description.as_deref());
   let supported = plugin.state.supported();
   let subtitle = plugin
      .state
      .error()
      .map(|error| format!("Failed: {error}"))
      .or_else(|| {
         plugin
            .header
            .author
            .as_ref()
            .map(|author| format!("by {author}"))
      })
      .unwrap_or_default();
   let trailing = supported.then(|| {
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
   let mut kids = vec![plugin_heading(
      badge(
         if supported {
            Role::Brand.argb()
         } else {
            Color::Muted.argb()
         },
         40.0,
         ICON_PLUGIN,
      ),
      &plugin.name,
      plugin.header.version.as_deref(),
      &subtitle,
      trailing,
   )];
   if let Some(description) = &plugin.header.description {
      kids.push(line(description, Color::Muted.argb()));
   }
   let mut card = card(kids);
   card.set(prop!("hidden"), Some(Value::Bool(!shown)));
   card
}

/// A plugin's badge, its name and version, the line under them, and what
/// trails them.
fn plugin_heading(
   badge: Tree,
   name: &str,
   version: Option<&str>,
   subtitle: &str,
   trailing: Option<Tree>,
) -> Tree {
   let mut title = row(6.0, vec![label(name, 17.0, 700, Color::Text.argb())]);
   // Hugs the name and version.
   title.set(prop!("width"), None);
   if let Some(version) = version {
      title
         .kids
         .push(label(&format!("v{version}"), 12.0, 500, Color::Muted.argb()));
   }
   let mut lines = vec![title];
   if !subtitle.is_empty() {
      lines.push(label(subtitle, 14.0, 400, Color::Muted.argb()));
   }
   let mut kids = vec![badge, grow(column(2.0, lines))];
   kids.extend(trailing);
   row(14.0, kids)
}

/// A round icon button, for a card's settings shortcut.
pub fn icon_button(icon: &str, label: &str, press: Press) -> Tree {
   let mut button = haptic(badge(template_color(SURFACE), 34.0, icon));
   button.press = Some(press);
   button.set(Prop::ON, Some(Value::Arr(vec![text("press")])));
   button.set(Prop::ROLE, Some(text("button")));
   button.set(Prop::ACCESSIBILITY_LABEL, Some(text(label)));
   button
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
      label("Updating", 14.0, 700, Role::Brand.argb())
   } else if reinstall {
      pill("Site", Press::OpenSite)
   } else {
      pill("Update", Press::ApplyUpdate)
   };
   let mut kids = vec![heading(
      badge(Role::Positive.argb(), 44.0, ICON_RELOAD),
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
         badge(Role::Brand.argb(), 44.0, ICON_RELOAD),
         &title,
         &subtitle,
         Some(pill(pill_text, Press::OpenDiscordUpdate)),
      )];
      kids.extend(progress.map(|fraction| bar(fraction, 6.0, Role::Brand.argb())));
      Some(column(12.0, kids))
   }
   #[cfg(not(target_os = "android"))]
   None
}

/// The site's plugins as cards with their install buttons, filtered by the
/// search box and, when `hide_installed`, leaving out the ones installed. A
/// bundled one cannot go.
fn listed_sections(
   plugins: &[PluginInfo],
   installing: &[String],
   query: &str,
   hide_installed: bool,
) -> Vec<Tree> {
   let listed = match phoenix_runtime::update::catalog() {
      Catalog::Unfetched | Catalog::Loading => {
         return vec![section("From Sunbird", vec![button_row(
            "Loading the plugin list...",
            ICON_PLUGIN,
            None,
            false,
         )])];
      },
      Catalog::Failed(err) => {
         return vec![section("From Sunbird", vec![load_failed(&err)])];
      },
      Catalog::Loaded(listed) => listed,
   };
   // Each card is its own section, so the page spaces them apart.
   let mut sections = vec![section("From Sunbird", Vec::new())];
   // A row keeps its index in the catalog, which its press names it by.
   let mut shown = 0;
   for (index, plugin) in listed.iter().enumerate() {
      let present = plugins.iter().any(|other| other.name == plugin.name);
      let row_shown = matches(query, &plugin.name, Some(plugin.description.as_str()))
         && !(hide_installed && present);
      if row_shown {
         shown += 1;
      }
      let mut row = plugin_row(plugin, plugins, installing, true, Press::Listed(index));
      row.set(prop!("hidden"), Some(Value::Bool(!row_shown)));
      sections.push(row);
   }
   let mut empty = button_row("Every listed plugin is installed", ICON_CHECK, None, false);
   empty.set(
      prop!("hidden"),
      Some(Value::Bool(!(hide_installed && shown == 0))),
   );
   sections.push(section("", vec![empty]));
   sections
}

/// Each repository's plugins as cards under its name, over a row that removes
/// it.
fn repo_sections(
   plugins: &[PluginInfo],
   installing: &[String],
   query: &str,
) -> Vec<Tree> {
   let sources = repos::sources();
   let mut sections = Vec::new();
   for (at, repo) in repos::list().iter().enumerate() {
      sections.push(section(&repo.label(), Vec::new()));
      match &repo.state {
         Fetch::Unfetched | Fetch::Loading => {
            sections.push(section("", vec![button_row(
               "Loading the plugin list...",
               ICON_PLUGIN,
               None,
               false,
            )]));
         },
         Fetch::Failed(err) => {
            sections.push(section("", vec![load_failed(err)]));
            sections.push(section("", vec![button_row(
               "Try again",
               ICON_RELOAD,
               Some(Press::RefetchRepos),
               false,
            )]));
         },
         Fetch::Loaded(listed) => {
            for (index, plugin) in listed.iter().enumerate() {
               // A copy from the site or another repository is not this
               // one's to uninstall.
               let ours = sources.get(&plugin.name) == Some(&repo.url);
               let row_shown = matches(query, &plugin.name, Some(plugin.description.as_str()));
               let mut row = plugin_row(
                  plugin,
                  plugins,
                  installing,
                  ours,
                  Press::RepoListed(at, index),
               );
               row.set(prop!("hidden"), Some(Value::Bool(!row_shown)));
               sections.push(row);
            }
         },
      }
      sections.push(section("", vec![button_row(
         "Remove repository",
         ICON_UNINSTALL,
         Some(Press::RemoveRepo(at)),
         false,
      )]));
   }
   sections
}

fn load_failed(err: &str) -> Tree {
   line(
      &format!("The plugin list did not load: {err}"),
      Color::Error.argb(),
   )
}

/// Whether the client can run `plugin`, given what is installed.
fn supported(plugin: &Listed, plugins: &[PluginInfo]) -> bool {
   plugin.platform.supported()
      && plugins
         .iter()
         .find(|other| other.name == plugin.name)
         .is_none_or(|other| other.state.supported())
}

/// A listed plugin as a plugin card, with its Install button or, when the
/// downloaded copy is `ours`, Uninstall.
fn plugin_row(
   plugin: &Listed,
   plugins: &[PluginInfo],
   installing: &[String],
   ours: bool,
   press: Press,
) -> Tree {
   let present = plugins.iter().find(|other| other.name == plugin.name);
   let supported = supported(plugin, plugins);
   let installing = installing.contains(&plugin.name);
   let subtitle = if !supported {
      "Unsupported"
   } else if installing {
      "Installing..."
   } else {
      ""
   };
   let trailing = if !supported || installing {
      None
   } else {
      match present {
         None => Some(haptic(pill("Install", press))),
         Some(other) if other.installed && ours => {
            let mut button = pill("Uninstall", press);
            button.set(prop!("background"), Some(Value::I64(Role::Danger.argb())));
            button.set(
               prop!("activeBackground"),
               Some(Value::I64(Role::DangerActive.argb())),
            );
            Some(haptic(button))
         },
         Some(_) => None,
      }
   };
   let mut kids = vec![plugin_heading(
      badge(
         if supported {
            Role::Brand.argb()
         } else {
            Color::Muted.argb()
         },
         40.0,
         ICON_PLUGIN,
      ),
      &plugin.name,
      None,
      subtitle,
      trailing,
   )];
   if !plugin.description.is_empty() {
      kids.push(line(&plugin.description, Color::Muted.argb()));
   }
   if let Some(warning) = &plugin.warning {
      kids.push(line(&format!("\u{26A0} {warning}"), Color::Warn.argb()));
   }
   card(kids)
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

/// The catalog under its search and hide-installed controls, then the URL and
/// file installs, and the outcome of the last install.
pub fn install_sections(
   status: Option<&(String, i64)>,
   plugins: &[PluginInfo],
   installing: &[String],
   query: &str,
   hide_installed: bool,
) -> Vec<Tree> {
   let mut sections = vec![search_section(
      Field::CatalogSearch,
      query,
      "Search plugins",
      Some(switch_row(
         None,
         "Hide installed plugins",
         None,
         hide_installed,
         Press::ToggleHideInstalled,
         Press::ToggleHideInstalled,
      )),
   )];
   sections.extend(listed_sections(plugins, installing, query, hide_installed));
   sections.extend([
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
      section("Plugin list", vec![
         button_row(
            "Copy your plugin list",
            ICON_EXPORT,
            Some(Press::ExportList),
            false,
         ),
         button_row(
            "Import a sunbird-plugins.json",
            ICON_FILE,
            Some(Press::ImportList),
            false,
         ),
      ]),
   ]);
   if let Some((message, color)) = status {
      sections.push(section("", vec![line(message, *color)]));
   }
   sections.push(section("From a repository", vec![
      text_field(
         Field::Repository,
         Some(ICON_PLUGIN),
         "owner/repo or an https:// index URL",
         "",
         InputKind::Text,
      ),
      line(
         "Sunbird does not review plugins from repositories. Add only those of people you trust.",
         Color::Muted.argb(),
      ),
   ]));
   sections.extend(repo_sections(plugins, installing, query));
   sections
}
