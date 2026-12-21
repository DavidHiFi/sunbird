//! First-run themes for the desktop client. Existing files and selections belong to the user.

use std::{
   fs,
   io::{self, Write},
   path::Path,
};

const PACK: &[(&str, &str)] = include!("../community/index.rs");
const RECEIPT: &str = ".halocord-community-1";

/// The legacy Mocha plugin sets inline colours every time it loads.
/// Let it own the original Mocha profile, but never cover a selected preset.
#[must_use]
pub fn keep_selection(plugin: &str, active: Option<&str>) -> bool {
   plugin == "hc-mocha-look" && active.is_some_and(|name| PACK.iter().any(|(file, _)| *file == name))
}

/// Only seed once. Deleting a theme in Settings must survive the next launch.
/// Temporary files are linked into place so a simultaneous import always wins.
pub fn install(dir: &Path) -> io::Result<()> {
   let receipt = dir.join(RECEIPT);
   if receipt.try_exists()? {
      return Ok(());
   }
   fs::create_dir_all(dir)?;
   if fs::symlink_metadata(dir)?.file_type().is_symlink() {
      return Err(io::Error::other("linked themes folder"));
   }
   for &(file, css) in PACK {
      let target = dir.join(file);
      if target.try_exists()? {
         continue;
      }
      let pending = dir.join(format!(".{file}.{}.tmp", std::process::id()));
      let mut staging = fs::File::create_new(&pending)?;
      let written = staging.write_all(css.as_bytes());
      drop(staging);
      let result = written.and_then(|()| fs::hard_link(&pending, &target));
      fs::remove_file(pending)?;
      match result {
         Err(e) if e.kind() != io::ErrorKind::AlreadyExists => return Err(e),
         _ => {},
      }
   }
   fs::File::create_new(receipt).map(|_| ())
}

#[cfg(test)]
mod tests {
   use super::*;
   use crate::{ThemeMode, import, list_themes};
   #[test]
   fn all_themes_import_and_user_choices_survive() {
      let dir = std::env::temp_dir().join(format!(
         "hc-pack-{}-{:?}",
         std::process::id(),
         std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
      ));
      fs::create_dir(&dir).unwrap();
      let custom = dir.join(PACK[0].0);
      fs::write(&custom, "my custom theme").unwrap();
      install(&dir).unwrap();
      assert_eq!(PACK.len(), 56);
      assert!(keep_selection("hc-mocha-look", Some(PACK[0].0)));
      assert!(!keep_selection("hc-mocha-look", Some("MochaCord.theme.css")));
      assert!(!keep_selection("hc-mocha-look", None));
      assert!(!keep_selection("custom", Some(PACK[0].0)));
      assert_eq!(list_themes(&dir).len(), PACK.len());
      for &(file, css) in PACK {
         let parsed = import::prepare(file, css.as_bytes()).unwrap();
         assert_eq!(parsed.file, file);
         let resolved = parsed.spec.resolve(ThemeMode::Dark);
         assert_eq!(resolved, parsed.spec.resolve(ThemeMode::Light));
         assert!(resolved.tokens.len() > 700);
         assert_eq!(
            resolved.needs_opaque_canvas(),
            resolved.mode == ThemeMode::Light
         );
         let mut translucent = resolved;
         translucent
            .tokens
            .get_mut("chat-background-default")
            .unwrap()
            .a = 0;
         assert!(!translucent.needs_opaque_canvas());
         if file != PACK[0].0 {
            assert_eq!(fs::read_to_string(dir.join(file)).unwrap(), css);
         }
      }
      assert_eq!(fs::read_to_string(custom).unwrap(), "my custom theme");
      fs::remove_file(dir.join(PACK[1].0)).unwrap();
      install(&dir).unwrap();
      assert_eq!(list_themes(&dir).len(), PACK.len() - 1);
      assert!(!dir.join("themes.json").exists());
      fs::remove_dir_all(dir).unwrap();
   }
}
