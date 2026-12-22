//! The user whose profile popout is open, and the pressable role rows wasm
//! plugins draw in it ([`phoenix_runtime::Decoration::ProfileRole`]).
//!
//! Each profile popout fetches `/users/{id}/profile` when it opens, so the
//! request's user id is the one the popout draws. The popout's `ProfileView`
//! render is hooked through [`crate::views`], and the rows plugins drew for
//! that user go in it as cells, each pressing its own decorator.

use std::{
   ffi::c_void,
   panic,
   ptr,
   sync::{
      OnceLock,
      atomic::{
         AtomicU64,
         Ordering,
      },
      mpsc,
   },
};

use crate::{
   accessories::RenderedAccessory,
   gpui::{
      self,
      RawAnyElement,
      RawDiv,
      RcFnVtbl,
      h_row,
      zoomed,
   },
   members,
   modal,
};

/// The view of an open profile popout.
const PROFILE_VIEW: &str = "discord_desktop_profile::nav::profile::ProfileView";

/// The user of the last profile fetched, whose popout the hooked view draws.
static VIEWED: AtomicU64 = AtomicU64::new(0);

/// The user whose profile popout is open, or 0 before one opened.
#[must_use]
pub fn viewed_user() -> u64 {
   VIEWED.load(Ordering::Acquire)
}

/// Notes the user of a `GET /users/{id}/profile` request.
pub fn note_request(method: &str, url: &str) {
   if !method.eq_ignore_ascii_case("GET") {
      return;
   }
   let Some(path) = phoenix_runtime::discord::api_path(url) else {
      return;
   };
   let path = path.split(['?', '#']).next().unwrap_or(path);
   let Some(rest) = path.strip_prefix("/users/") else {
      return;
   };
   let Some(id) = rest.strip_suffix("/profile") else {
      return;
   };
   if let Ok(id) = id.parse::<u64>() {
      VIEWED.store(id, Ordering::Release);
   }
}

/// Hooks the profile popout's view so the role rows draw in it.
pub fn install() {
   if let Err(err) = crate::views::add_wrapper(PROFILE_VIEW) {
      log::warn!("profile roles: {err}");
   }
}

/// Draws the rows plugins decorated the open profile with into `out`, the
/// element the profile view just rendered.
pub fn wrap_element(out: *mut RawAnyElement) {
   let user = viewed_user();
   if user < members::MIN_SNOWFLAKE || out.is_null() || !members::PROFILE.active() {
      return;
   }
   let Some(items) = members::PROFILE.lookup(user) else {
      return;
   };
   let Some(row) = row(&items) else {
      return;
   };
   // SAFETY: the caller holds a whole `AnyElement` the render just wrote.
   unsafe { crate::views::insert(out, Vec::new(), vec![row], false) };
}

/// `items` as one row of pressable cells, the ones a wasm decorator drew.
fn row(items: &[RenderedAccessory]) -> Option<RawAnyElement> {
   let mut row = h_row(6.0, true)?;
   let mut any = false;
   for item in items {
      let Some(decorator) = item.decorator else {
         continue;
      };
      let Some(cell) = cell(item, decorator) else {
         continue;
      };
      row = gpui::push_div(row, cell);
      any = true;
   }
   any.then(|| gpui::div_any(row)).flatten()
}

/// One pressable cell showing `item`'s text.
fn cell(item: &RenderedAccessory, decorator: u64) -> Option<RawDiv> {
   let mut cell = h_row(4.0, false)?;
   gpui::style_div(&mut cell, |s| {
      s.set(s.at.mouse_cursor, CURSOR_POINTING_HAND);
      s.lengths(&s.at.padding, zoomed(3.0));
   });
   let piece = gpui::Piece {
      text:  item.text.clone(),
      color: item.color,
      icons: Vec::new(),
   };
   if !gpui::append_pieces((&raw mut cell).cast(), &[piece], 0.0) {
      return None;
   }
   // The decorator id is never 0, so the data pointer is never null.
   modal::listen_mouse_down(&mut cell, decorator as *mut u8, &MOUSE_VTBL);
   Some(cell)
}

/// The pointing hand cursor's value in GPUI's `CursorStyle`.
const CURSOR_POINTING_HAND: u8 = 5;

/// A press on a role cell. It is zero-sized, so the decorator's id rides in
/// its data pointer, which GPUI never reads or frees.
static MOUSE_VTBL: RcFnVtbl = RcFnVtbl {
   drop_in_place: noop_drop as *const c_void,
   size:          0,
   align:         1,
   call_once:     mouse_press as *const c_void,
   call_mut:      mouse_press as *const c_void,
   call:          mouse_press as *const c_void,
   extra:         ptr::null(),
};

const unsafe extern "C" fn noop_drop(_data: *mut u8) {}

/// Rust ABI like the `Fn::call` slot it fills, see `modal::scrim_press`.
unsafe fn mouse_press(
   data: *const u8,
   _event: *mut u8,
   phase: u8,
   hitbox: *const c_void,
   window: *const c_void,
   _app: *mut u8,
) {
   let _ = panic::catch_unwind(|| {
      if phase == modal::PHASE_BUBBLE && modal::hovered(hitbox, window) {
         press(data as u64);
      }
   });
}

/// Hands decorator `id`'s press to the one worker that calls into the
/// plugins.
fn press(id: u64) {
   static WORKER: OnceLock<mpsc::Sender<u64>> = OnceLock::new();
   let worker = WORKER.get_or_init(|| {
      let (tx, rx) = mpsc::channel::<u64>();
      let _ = std::thread::Builder::new()
         .name("sunbird-profile-press".to_owned())
         .spawn(move || {
            while let Ok(id) = rx.recv() {
               phoenix_runtime::wasm_decorator_pressed(id);
            }
         });
      tx
   });
   let _ = worker.send(id);
}

#[cfg(test)]
mod tests {
   use super::*;

   #[test]
   fn a_profile_request_names_its_user() {
      note_request(
         "GET",
         "https://discord.com/api/v9/users/123456789012345678/profile?with_mutual=true",
      );
      assert_eq!(viewed_user(), 123_456_789_012_345_678);
      note_request("POST", "https://discord.com/api/v9/users/999/profile");
      note_request("GET", "https://discord.com/api/v9/channels/5/messages");
      note_request("GET", "https://discord.com/api/v9/users/abc/profile");
      assert_eq!(viewed_user(), 123_456_789_012_345_678);
   }
}
