//! `messages.hook-files`: files dropped on Discord or pasted into its message
//! box that plugins take before Discord's upload list sees them.

use std::{
   path::PathBuf,
   sync::{
      Mutex,
      Weak,
   },
};

use wasmtime::component::Resource;

use crate::wasm::{
   Guest,
   bindings::sunbird::plugin::{
      messages,
      types::{
         FileData,
         FileFilter,
         Place,
      },
   },
   imports::{
      SAVE_MOST,
      next_id,
   },
   lock,
   session::Session,
};

struct Hook {
   id:         u64,
   session:    Weak<Session>,
   tag:        u32,
   extensions: Vec<String>,
   min_size:   u64,
   drops:      bool,
   pastes:     bool,
}

impl Hook {
   fn takes(&self, name: &str, size: u64, pasted: bool) -> bool {
      (if pasted { self.pastes } else { self.drops })
         && size >= self.min_size
         && (self.extensions.is_empty()
            || extension(name).is_some_and(|extension| self.extensions.contains(&extension)))
   }
}

/// `name`'s extension, lowercase and without its dot.
fn extension(name: &str) -> Option<String> {
   let (stem, extension) = name.rsplit_once('.')?;
   (!stem.is_empty() && !extension.is_empty()).then(|| extension.to_lowercase())
}

static HOOKS: Mutex<Vec<Hook>> = Mutex::new(Vec::new());

/// A `messages.file-hook`, which gives files back to Discord once dropped.
pub struct FileHook(u64);

impl Drop for FileHook {
   fn drop(&mut self) {
      lock(&HOOKS).retain(|hook| hook.id != self.0);
   }
}

impl Guest {
   pub(crate) fn hook_files(
      &mut self,
      tag: u32,
      filter: &FileFilter,
   ) -> wasmtime::Result<Resource<FileHook>> {
      let id = next_id();
      let extensions = filter
         .extensions
         .iter()
         .map(|extension| extension.trim().trim_start_matches('.').to_lowercase())
         .filter(|extension| !extension.is_empty())
         .collect();
      lock(&HOOKS).push(Hook {
         id,
         session: self.session.clone(),
         tag,
         extensions,
         min_size: filter.min_size,
         drops: filter.drops,
         pastes: filter.pastes,
      });
      Ok(self.table.push(FileHook(id))?)
   }
}

impl messages::HostFileHook for Guest {
   fn drop(&mut self, hook: Resource<FileHook>) -> wasmtime::Result<()> {
      self.table.delete(hook)?;
      Ok(())
   }
}

/// Whether a plugin takes any files.
#[must_use]
pub fn hooked() -> bool {
   !lock(&HOOKS).is_empty()
}

/// The hook taking each of `files`, in order, or `None` for those Discord keeps.
///
/// Each file is its name and size, or `None` for one that is no file. `pasted`
/// when they came by Ctrl+V rather than a drop. Files over [`SAVE_MOST`], and
/// those past it in total, stay Discord's.
#[must_use]
pub fn takers(files: &[Option<(String, u64)>], pasted: bool) -> Vec<Option<u64>> {
   let hooks = lock(&HOOKS);
   let most = u64::try_from(SAVE_MOST).unwrap_or(u64::MAX);
   let mut total = 0_u64;
   files
      .iter()
      .map(|file| {
         let (name, size) = file.as_ref()?;
         let hook = hooks.iter().find(|hook| hook.takes(name, *size, pasted))?;
         let after = total.checked_add(*size).filter(|&after| after <= most)?;
         total = after;
         Some(hook.id)
      })
      .collect()
}

/// Reads `taken`, each the hook from [`takers`] and the file's path, off the
/// calling thread and hands each hook's files to its plugin.
pub fn taken(taken: Vec<(u64, PathBuf)>, channel: Option<u64>) {
   if taken.is_empty() {
      return;
   }
   let spawned = std::thread::Builder::new()
      .name("sunbird-wasm-files".to_owned())
      .spawn(move || give(taken, channel));
   if let Err(err) = spawned {
      log::warn!("hook-files: no thread to read the files on: {err}");
   }
}

fn give(taken: Vec<(u64, PathBuf)>, channel: Option<u64>) {
   let mut batches: Vec<(u64, Vec<FileData>)> = Vec::new();
   for (hook, path) in taken {
      let Some(name) = path.file_name().map(|name| name.to_string_lossy().into_owned()) else {
         continue;
      };
      let bytes = match std::fs::read(&path) {
         Ok(bytes) => bytes,
         Err(err) => {
            log::warn!("hook-files: a taken file would not read: {}", err.kind());
            continue;
         },
      };
      let file = FileData { name, bytes };
      match batches.iter_mut().find(|(id, _)| *id == hook) {
         Some((_, files)) => files.push(file),
         None => batches.push((hook, vec![file])),
      }
   }
   for (hook, files) in batches {
      let found = lock(&HOOKS)
         .iter()
         .find(|candidate| candidate.id == hook)
         .map(|hook| (hook.session.clone(), hook.tag));
      let Some((session, tag)) = found else {
         continue;
      };
      let Some(session) = session.upgrade() else {
         continue;
      };
      let place = Place {
         channel,
         guild: None,
      };
      session.run(Box::new(move |accessor, exports| {
         Box::pin(async move {
            match exports.composer.as_ref() {
               Some(handler) => handler.call_on_files(accessor, tag, files, place).await,
               None => Ok(()),
            }
         })
      }));
   }
}

#[cfg(test)]
mod tests {
   use super::*;

   fn hook(id: u64, extensions: &[&str], min_size: u64) -> Hook {
      Hook {
         id,
         session: Weak::new(),
         tag: 0,
         extensions: extensions.iter().map(|&extension| extension.to_owned()).collect(),
         min_size,
         drops: true,
         pastes: true,
      }
   }

   #[test]
   fn extensions_ignore_case_and_need_a_name() {
      assert_eq!(extension("Game.ISO").as_deref(), Some("iso"));
      assert_eq!(extension(".gitignore"), None);
      assert_eq!(extension("README"), None);
      assert_eq!(extension("a.tar.gz").as_deref(), Some("gz"));
   }

   #[test]
   fn hooks_take_by_extension_and_size() {
      let zips = hook(1, &["exe", "iso"], 0);
      assert!(zips.takes("setup.EXE", 1, false));
      assert!(!zips.takes("photo.png", 1, false));
      let big = hook(2, &[], 10);
      assert!(big.takes("anything", 10, true));
      assert!(!big.takes("anything", 9, true));
   }

   #[test]
   fn hooks_take_only_the_ways_they_asked_for() {
      let drops = Hook { pastes: false, ..hook(3, &[], 0) };
      assert!(drops.takes("a.png", 1, false));
      assert!(!drops.takes("a.png", 1, true));
      let pastes = Hook { drops: false, ..hook(4, &[], 0) };
      assert!(pastes.takes("a.png", 1, true));
      assert!(!pastes.takes("a.png", 1, false));
   }

   #[test]
   fn takers_pick_the_first_hook_and_keep_the_total_down() {
      let mut hooks = lock(&HOOKS);
      let before = hooks.len();
      hooks.push(hook(u64::MAX - 1, &["sunbirdtest"], 0));
      hooks.push(hook(u64::MAX, &["sunbirdtest", "sunbirdother"], 0));
      drop(hooks);
      let most = u64::try_from(SAVE_MOST).unwrap();
      let taken = takers(&[
         Some(("a.sunbirdtest".to_owned(), 1)),
         Some(("b.sunbirdother".to_owned(), 1)),
         None,
         Some(("c.png".to_owned(), 1)),
         Some(("d.sunbirdtest".to_owned(), most)),
      ], false);
      assert_eq!(taken, [Some(u64::MAX - 1), Some(u64::MAX), None, None, None]);
      lock(&HOOKS).retain(|hook| hook.id < u64::MAX - 1);
      assert_eq!(lock(&HOOKS).len(), before);
   }
}
