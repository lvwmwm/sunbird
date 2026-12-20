//! The Icon packs page: every pack found, and which one shows.

use crate::{
   icons,
   settings::{
      ICON_THEMES,
      Press,
      rows::{
         button_row,
         section,
         select_row,
      },
      theme::Color,
      tree::Tree,
   },
};

pub fn sections() -> Vec<Tree> {
   let showing = icons::showing();
   let packs = icons::packs();
   let rows = if packs.is_empty() {
      vec![button_row("No icon packs yet", ICON_THEMES, None, false)]
   } else {
      let mut rows = vec![select_row(
         "Discord's own icons",
         showing.is_none(),
         Press::SetIconPack(None),
      )];
      rows.extend(packs.iter().enumerate().map(|(index, pack)| {
         select_row(
            &format!("{} ({} icons)", pack.name, pack.icons),
            showing.as_deref() == Some(pack.folder.as_str()),
            Press::SetIconPack(Some(index)),
         )
      }));
      rows
   };
   vec![
      section("Icon packs", rows),
      section("", vec![super::cards::line(
         "Each pack is a folder in Sunbird's icon-packs folder with a manifest.json. Restart Discord to see a change.",
         Color::Muted.argb(),
      )]),
   ]
}
