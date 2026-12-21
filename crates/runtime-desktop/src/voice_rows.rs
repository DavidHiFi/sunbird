//! Adds plugins' decorations to people's rows in voice channels and to the
//! tiles of a call, and the voice meters ([`crate::voice_meters`]) they ask
//! for.

use std::{
   ffi::c_void,
   sync::{
      OnceLock,
      atomic::{
         AtomicUsize,
         Ordering,
      },
   },
};

use phoenix_hook::image::Image;
use phoenix_sigs::locate::{
   Frame,
   voice_row::{
      CallTile,
      VoiceRow,
   },
};

use crate::{
   accessories::RenderedAccessory,
   gpui,
   members::{
      Decorations,
      MIN_SNOWFLAKE,
      STREAMS,
      TILES,
      VOICE,
   },
   os::{
      DesktopOs,
      Os,
   },
   voice_meters::{
      self,
      Ground,
      Place,
      Spec,
   },
   voice_tiles::{
      self,
      Look,
   },
};

/// `Div::child(out, div, child)` and `Div::children(out, div, vec)`.
pub type ChildFn = unsafe extern "C" fn(*mut c_void, *mut c_void, *mut c_void) -> *mut c_void;
/// The same with the caller's frame, which the hook adds.
pub type Detour =
   unsafe extern "C" fn(*mut c_void, *mut c_void, *mut c_void, *const u8) -> *mut c_void;

static ORIG_ROW: OnceLock<ChildFn> = OnceLock::new();
static ROW_USER: AtomicUsize = AtomicUsize::new(0);
static ORIG_USER_TILE: OnceLock<ChildFn> = OnceLock::new();
static ORIG_STREAM_TILE: OnceLock<ChildFn> = OnceLock::new();
static TILE: OnceLock<CallTile> = OnceLock::new();
static METERS: OnceLock<bool> = OnceLock::new();

/// Whether meters can be drawn and moved here.
pub fn meters() -> bool {
   METERS.get() == Some(&true)
}

/// Hooks both renders, each on its own: one that is not found leaves the other
/// and Discord as they are.
pub fn install(image: &Image<'static>, ix: &crate::located::LazyIndex<'_>) {
   if !gpui::supports_accessories() {
      log::warn!("voice rows: disabled: children cannot be added to elements");
      return;
   }
   gpui::locate_svg(ix);
   let meters = crate::gpui_theme::draw_hooked() && crate::frames::hook_for_meters();
   if !meters {
      log::warn!("voice rows: no voice meters, the renderer or the present hook is missing");
   }
   let _ = METERS.set(meters);
   match crate::located::VOICE_ROW.get(ix) {
      Ok(VoiceRow { site, user, .. }) => {
         ROW_USER.store(user, Ordering::Release);
         hook(image, "voice row", site, &ORIG_ROW, row_detour);
      },
      Err(err) => log::warn!("voice rows: row decorations disabled: {err}"),
   }
   match crate::located::CALL_TILE.get(ix) {
      Ok(tile) => {
         let (user, stream) = (tile.user_site, tile.stream_site);
         let _ = TILE.set(tile);
         hook(image, "call tile", user, &ORIG_USER_TILE, user_tile_detour);
         hook(
            image,
            "stream tile",
            stream,
            &ORIG_STREAM_TILE,
            stream_tile_detour,
         );
         voice_tiles::install(image, ix);
      },
      Err(err) => log::warn!("voice rows: tile decorations disabled: {err}"),
   }
}

/// Sends the call at `site` through `detour`, which finds its target in `orig`.
pub fn hook(
   image: &Image<'static>,
   what: &str,
   site: usize,
   orig: &'static OnceLock<ChildFn>,
   detour: Detour,
) {
   let Some((_, target)) = image
      .read(site, 6)
      .or_else(|| image.read(site, 5))
      .and_then(|code| phoenix_hook::x86::call_target(image, code, site))
   else {
      log::warn!("voice rows: the {what}'s call @ {site:#x} has no target");
      return;
   };
   // SAFETY: `target` is the call's own `Div::child` or `Div::children`,
   // stored before a call can reach the detour.
   let _ = orig.set(unsafe { std::mem::transmute::<usize, ChildFn>(target) });
   let abi = phoenix_hook::x86::Abi::of(image);
   let island = Frame::of(abi).island(abi.arg(3));
   // SAFETY: runs from `prepare` before Discord threads execute; the island
   // only sets the fourth argument register, which the three-argument original
   // does not read.
   match unsafe { image.hook_call(site, &island, detour as *const () as usize) } {
      Ok(_) => log::info!("voice rows: hooked the {what} @ {site:#x}"),
      Err(err) => log::warn!("voice rows: hooking the {what}: {err}"),
   }
}

unsafe extern "C" fn row_detour(
   out: *mut c_void,
   div: *mut c_void,
   child: *mut c_void,
   frame: *const u8,
) -> *mut c_void {
   let Some(orig) = ORIG_ROW.get().copied() else {
      return out;
   };
   // SAFETY: forwards `Div::child`'s own arguments.
   let row = unsafe { orig(out, div, child) };
   if VOICE.active() && !row.is_null() && !frame.is_null() {
      // SAFETY: `frame` is the row render's own frame, live during its call,
      // and the locator decoded where it keeps the user's id.
      let user = unsafe {
         frame
            .add(ROW_USER.load(Ordering::Relaxed))
            .cast::<u64>()
            .read_unaligned()
      };
      let _ = std::panic::catch_unwind(|| decorate(row, &VOICE, Place::Row, user, false));
   }
   row
}

unsafe extern "C" fn user_tile_detour(
   out: *mut c_void,
   div: *mut c_void,
   children: *mut c_void,
   frame: *const u8,
) -> *mut c_void {
   // SAFETY: forwarded.
   unsafe { tile_detour(&ORIG_USER_TILE, [out, div, children], frame, false) }
}

unsafe extern "C" fn stream_tile_detour(
   out: *mut c_void,
   div: *mut c_void,
   children: *mut c_void,
   frame: *const u8,
) -> *mut c_void {
   // SAFETY: forwarded.
   unsafe { tile_detour(&ORIG_STREAM_TILE, [out, div, children], frame, true) }
}

/// # Safety
///
/// `args` must be the hooked call's own, and `frame` its caller's frame.
unsafe fn tile_detour(
   orig: &OnceLock<ChildFn>,
   [out, div, children]: [*mut c_void; 3],
   frame: *const u8,
   stream: bool,
) -> *mut c_void {
   let Some(orig) = orig.get().copied() else {
      return out;
   };
   let decorations = if stream { &STREAMS } else { &TILES };
   let user = (decorations.active() && !frame.is_null())
      .then(|| participant(frame, stream))
      .flatten();
   let place = Place::Tile(Ground {
      large:   user.is_none() || tile_width(frame).is_none_or(|width| width >= LARGE_TILE),
      picture: (!stream).then(|| voice_tiles::picture(frame)).flatten(),
   });
   // SAFETY: forwards `Div::children`'s own arguments.
   let tile = unsafe { orig(out, div, children) };
   if let Some(user) = user
      && !tile.is_null()
   {
      let _ =
         std::panic::catch_unwind(|| decorate(tile, decorations, place, user, stream));
   }
   tile
}

/// How wide a tile is when Discord draws its large picture and insets its
/// controls further.
pub const LARGE_TILE: f32 = 124.0;

/// The width the render at `frame` was handed for its tile.
pub fn tile_width(frame: *const u8) -> Option<f32> {
   let slot = TILE.get()?.width?;
   // SAFETY: `frame` is the tile render's own frame, live during its call, and
   // the locator decoded where it keeps the width.
   let width = unsafe { frame.add(slot).cast::<f32>().read_unaligned() };
   (1.0..10_000.0).contains(&width).then_some(width)
}

/// Whose tile the render at `frame` draws, when its participant is of the kind
/// this call is for.
pub fn participant(frame: *const u8, stream: bool) -> Option<u64> {
   let found = TILE.get()?;
   let slot = if stream {
      found.stream_slot
   } else {
      found.user_slot
   };
   // SAFETY: `frame` is the tile render's own frame, live during its call, and
   // the locator decoded where it keeps the participant.
   let at = unsafe { frame.add(slot).cast::<usize>().read_unaligned() };
   // Probed, as the slot only holds a participant if the decode was right.
   participant_of(&Os::read_memory(at, PARTICIPANT)?, found, stream)
}

/// How much of a participant is read.
const PARTICIPANT: usize = 0x20;
/// The first word of a user participant, which the capacity that starts a
/// stream's key cannot be.
const USER_TAG: u64 = 1 << 63;

fn participant_of(bytes: &[u8], found: &CallTile, stream: bool) -> Option<u64> {
   let word = |at: usize| {
      let word = bytes.get(at..at.checked_add(8)?)?;
      Some(u64::from_le_bytes(word.try_into().ok()?))
   };
   let tag = word(0)?;
   let (fits, id) = if stream {
      (tag < USER_TAG, found.owner)
   } else {
      (tag == USER_TAG, found.user)
   };
   fits
      .then(|| word(id))
      .flatten()
      .filter(|&id| id >= MIN_SNOWFLAKE)
}

/// Adds what plugins draw for `user` as `div`'s last children: meters on their
/// own, and what is between them as one line of text and icons.
fn decorate(
   div: *mut c_void,
   decorations: &'static Decorations,
   place: Place,
   user: u64,
   stream: bool,
) {
   if user < MIN_SNOWFLAKE {
      return;
   }
   let Some(items) = decorations.lookup(user) else {
      return;
   };
   if matches!(place, Place::Tile(_))
      && let Some(look) = Look::among(&items)
   {
      // SAFETY: `div` is the live `Div` its builder call just returned. First,
      // so meters go over the tile's own lines.
      unsafe { voice_tiles::dress(div, &look, user, stream) };
   }
   let mut pieces = Vec::new();
   for item in &items {
      if let Some(spec) = Spec::parse(&item.text) {
         append(div, place, &mut pieces);
         meter(div, place, &spec, user, stream);
      } else if voice_tiles::is_look(&item.text) {
         // Dressed above, and nothing to write on a row.
      } else if !item.text.is_empty() || !item.icons.is_empty() {
         pieces.push(RenderedAccessory::piece(item));
      }
   }
   append(div, place, &mut pieces);
}

fn append(div: *mut c_void, place: Place, pieces: &mut Vec<gpui::Piece>) {
   let pieces = std::mem::take(pieces);
   if pieces.is_empty() {
      return;
   }
   if place == Place::Row {
      gpui::append_pieces(div, &pieces, Some(4.0), false);
   } else {
      // A tile lays its children over each other, so only icons go on one, in
      // its corner.
      gpui::append_corner_icons(div, pieces);
   }
}

fn meter(div: *mut c_void, place: Place, spec: &Spec, user: u64, stream: bool) {
   if !meters() {
      return;
   }
   let element = voice_meters::slot(user, stream, spec).and_then(|slot| {
      let tile = matches!(place, Place::Tile(_));
      let number = voice_meters::number(user, slot, spec, tile);
      voice_meters::element(slot, place, spec, number.as_ref())
   });
   if let Some(element) = element {
      add(div, element);
   }
}

/// Adds `child` as the last child of the live `Div` at `div`.
pub fn add(div: *mut c_void, child: gpui::RawDiv) {
   let Some(children) = gpui::layout().map(|layout| layout.div.children) else {
      return;
   };
   let Some(mut element) = gpui::div_any(child) else {
      return;
   };
   // SAFETY: `div` is the live `Div` its builder call just returned, whose
   // children sit at the decoded offset.
   let children = unsafe { div.cast::<u8>().add(children).cast::<c_void>() };
   gpui::push_child(children, &mut element);
}

#[cfg(test)]
mod tests {
   use super::*;

   const FOUND: CallTile = CallTile {
      func:        0,
      user_site:   0,
      stream_site: 0,
      user_slot:   0,
      stream_slot: 0,
      user:        8,
      owner:       0x18,
      width:       None,
   };
   const ID: u64 = 1_094_341_283_714_101_279;

   fn bytes(words: [u64; 4]) -> Vec<u8> {
      words.into_iter().flat_map(u64::to_le_bytes).collect()
   }

   #[test]
   fn a_user_tile_is_its_users() {
      let user = bytes([USER_TAG, ID, 0, 0]);
      assert_eq!(participant_of(&user, &FOUND, false), Some(ID));
      assert_eq!(participant_of(&user, &FOUND, true), None);
   }

   #[test]
   fn a_stream_tile_is_its_owners() {
      let stream = bytes([48, 0x1234_5678, 44, ID]);
      assert_eq!(participant_of(&stream, &FOUND, true), Some(ID));
      assert_eq!(participant_of(&stream, &FOUND, false), None);
   }

   #[test]
   fn anything_else_is_nobodys() {
      let small = bytes([USER_TAG, 3, 0, 0]);
      assert_eq!(participant_of(&small, &FOUND, false), None);
      let odd = bytes([USER_TAG + 1, 0, 0, ID]);
      assert_eq!(participant_of(&odd, &FOUND, true), None);
      assert_eq!(participant_of(&[0; 16], &FOUND, true), None);
   }
}
