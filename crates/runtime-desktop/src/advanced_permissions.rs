//! Opens the channel permissions page in its advanced view for the
//! `advanced-permissions` tweak
//! ([`phoenix_sigs::locate::advanced_permissions`]).
//!
//! The page reads its stored view with two calls to a shared bool reader.
//! Those calls go to [`read_detour`], which answers `true` while the tweak is
//! held and nothing is stored. A view the user picked with the toggle is
//! stored and kept, so the toggle still works and is remembered.

use std::sync::{
   OnceLock,
   atomic::{
      AtomicBool,
      Ordering,
   },
};

use phoenix_hook::image::Image;
use phoenix_sigs::locate::advanced_permissions;

/// `read(key, cx) -> 0 | 1 | UNSET`.
type ReadFn = unsafe extern "C" fn(usize, usize) -> u8;

/// What the reader returns when nothing is stored.
const UNSET: u8 = 2;

static READ: OnceLock<ReadFn> = OnceLock::new();
static READY: AtomicBool = AtomicBool::new(false);
static ON: AtomicBool = AtomicBool::new(false);

pub fn install(image: &Image<'static>, ix: &crate::located::LazyIndex<'_>) {
   let found = match crate::located::get("advanced_permissions::advanced_permissions", || {
      advanced_permissions::advanced_permissions(ix)
   }) {
      Ok(found) => found,
      Err(err) => {
         log::warn!("advanced permissions: {err}");
         return;
      },
   };
   let detour = read_detour as *const () as usize;
   for &site in &found.sites {
      // SAFETY: runs before Discord's threads, and the detour keeps the
      // reader's ABI.
      let Some(read) =
         (unsafe { crate::hook_call::<ReadFn>(image, site, detour, "advanced permissions") })
      else {
         return;
      };
      let _ = READ.set(read);
   }
   READY.store(true, Ordering::Release);
   log::info!(
      "advanced permissions: hooked {} view reads",
      found.sites.len()
   );
}

pub fn ready() -> bool {
   READY.load(Ordering::Acquire)
}

pub fn enable(on: bool) {
   ON.store(on, Ordering::Release);
}

/// The view to use for `stored`, the reader's answer.
const fn view(stored: u8, on: bool) -> u8 {
   if on && stored == UNSET { 1 } else { stored }
}

extern "C" fn read_detour(key: usize, cx: usize) -> u8 {
   // SAFETY: forwards to the reader with its arguments.
   let stored = unsafe { READ.wait()(key, cx) };
   view(stored, ON.load(Ordering::Acquire))
}

#[cfg(test)]
mod tests {
   use super::{
      UNSET,
      view,
   };

   #[test]
   fn view_opens_advanced_when_unset() {
      assert_eq!(view(UNSET, true), 1);
   }

   #[test]
   fn view_keeps_a_stored_choice() {
      assert_eq!(view(0, true), 0);
      assert_eq!(view(1, true), 1);
   }

   #[test]
   fn view_is_untouched_while_off() {
      assert_eq!(view(UNSET, false), UNSET);
      assert_eq!(view(0, false), 0);
   }
}
