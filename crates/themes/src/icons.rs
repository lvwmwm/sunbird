//! Icon names, shared by the mobile and desktop runtimes.

/// The Phoenix icon name for a pack key or an icon asset name. A name
/// already written `ic_mana_*` is kept, anything else (`AccessibilityIcon`)
/// becomes snake case under that prefix, and a trailing `_icon` is dropped,
/// since phones and desktop spell the same icon with and without it.
pub fn icon_name(name: &str) -> String {
   let mut snake = if name.starts_with("ic_mana_") {
      String::new()
   } else {
      "ic_mana_".to_owned()
   };
   for (at, letter) in name.chars().enumerate() {
      if letter == '-' {
         snake.push('_');
      } else if letter.is_ascii_uppercase() {
         if at > 0 && !snake.ends_with('_') {
            snake.push('_');
         }
         snake.push(letter.to_ascii_lowercase());
      } else {
         snake.push(letter);
      }
   }
   match snake.strip_suffix("_icon") {
      Some(base) if !base.ends_with('_') => base.to_owned(),
      _ => snake,
   }
}

#[cfg(test)]
mod tests {
   use super::icon_name;

   #[test]
   fn the_same_icon_gets_one_name_on_every_platform() {
      assert_eq!(icon_name("AccessibilityIcon"), "ic_mana_accessibility");
      assert_eq!(icon_name("ic_mana_accessibility"), "ic_mana_accessibility");
      assert_eq!(icon_name("ic_mana_accessibility_icon"), "ic_mana_accessibility");
      assert_eq!(icon_name("AngleBrackets"), "ic_mana_angle_brackets");
      assert_eq!(icon_name("chat-icon"), "ic_mana_chat");
      assert_eq!(icon_name("ic_mana_chat"), "ic_mana_chat");
   }
}
