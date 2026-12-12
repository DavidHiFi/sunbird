//! Asks Discord's GIF API for smaller GIFs for the `gif-quality-<level>`
//! tweak ([`phoenix_sigs::locate::gif_quality`]).
//!
//! Each GIF search and trending request adds its `media_format` with one call
//! to the query pair adder. Those calls go to [`add_detour`], which swaps the
//! format for the same kind at a smaller size while a level is held: `tiny`
//! at level 1 and `nano` at level 2. Every other query pair, and these ones
//! while no level is held, reach the adder untouched.

use std::sync::{
   OnceLock,
   atomic::{
      AtomicBool,
      AtomicU8,
      Ordering,
   },
};

use phoenix_hook::image::Image;
use phoenix_sigs::locate::gif_quality;

/// `add(out, query, key, key_len, value, value_len) -> out`.
type AddFn = unsafe extern "C" fn(usize, usize, usize, usize, *const u8, usize) -> usize;

/// The smallest level: Discord's `nano` formats.
pub const MOST: u8 = 2;

static ADD: OnceLock<AddFn> = OnceLock::new();
static READY: AtomicBool = AtomicBool::new(false);
/// 0 while no plugin holds a level.
static LEVEL: AtomicU8 = AtomicU8::new(0);

pub fn install(image: &Image<'static>, ix: &crate::located::LazyIndex<'_>) {
   let found = match crate::located::get("gif_quality::gif_quality", || {
      gif_quality::gif_quality(ix)
   }) {
      Ok(found) => found,
      Err(err) => {
         log::warn!("gif quality: {err}");
         return;
      },
   };
   let detour = add_detour as *const () as usize;
   for &site in &found.sites {
      // SAFETY: runs before Discord's threads, and the detour keeps the
      // adder's ABI.
      let Some(add) = (unsafe { crate::hook_call::<AddFn>(image, site, detour, "gif quality") })
      else {
         return;
      };
      let _ = ADD.set(add);
   }
   READY.store(true, Ordering::Release);
   log::info!("gif quality: hooked {} GIF requests", found.sites.len());
}

pub fn ready() -> bool {
   READY.load(Ordering::Acquire)
}

/// Asks for the smallest of the `held` levels, or what Discord asks for when
/// it is empty.
pub fn set(held: impl IntoIterator<Item = u8>) {
   let level = held.into_iter().max().unwrap_or(0).min(MOST);
   LEVEL.store(level, Ordering::Release);
}

/// The format to ask for in place of `format` at `level`, or `None` to keep
/// it.
fn smaller(format: &[u8], level: u8) -> Option<&'static str> {
   const TINY: [&str; 4] = ["tinymp4", "tinywebm", "tinywebp", "tinygif"];
   const NANO: [&str; 4] = ["nanomp4", "nanowebm", "nanowebp", "nanogif"];
   let kind = match format {
      b"mp4" | b"loopedmp4" | b"tinymp4" | b"nanomp4" => 0,
      b"webm" | b"tinywebm" | b"nanowebm" => 1,
      b"webp" | b"tinywebp" | b"nanowebp" => 2,
      b"gif" | b"mediumgif" | b"tinygif" | b"nanogif" => 3,
      _ => return None,
   };
   let pick = match level {
      1 => TINY[kind],
      MOST => NANO[kind],
      _ => return None,
   };
   // Never ask for a larger size than Discord did.
   (!format.starts_with(b"nano") && pick.as_bytes() != format).then_some(pick)
}

extern "C" fn add_detour(
   out: usize,
   query: usize,
   key: usize,
   key_len: usize,
   value: *const u8,
   value_len: usize,
) -> usize {
   let (mut value, mut value_len) = (value, value_len);
   let level = LEVEL.load(Ordering::Acquire);
   if level != 0 && !value.is_null() {
      // SAFETY: the builder passes the format as a str's pointer and length.
      let format = unsafe { std::slice::from_raw_parts(value, value_len) };
      if let Some(pick) = smaller(format, level) {
         (value, value_len) = (pick.as_ptr(), pick.len());
      }
   }
   // SAFETY: forwards to the adder with its arguments, the value a static str
   // that outlives the request.
   unsafe { ADD.wait()(out, query, key, key_len, value, value_len) }
}

#[cfg(test)]
mod tests {
   use super::smaller;

   #[test]
   fn smaller_keeps_the_kind() {
      assert_eq!(smaller(b"mp4", 1), Some("tinymp4"));
      assert_eq!(smaller(b"webm", 2), Some("nanowebm"));
      assert_eq!(smaller(b"webp", 1), Some("tinywebp"));
      assert_eq!(smaller(b"tinywebp", 2), Some("nanowebp"));
      assert_eq!(smaller(b"mediumgif", 2), Some("nanogif"));
   }

   #[test]
   fn smaller_never_grows() {
      assert_eq!(smaller(b"tinywebp", 1), None);
      assert_eq!(smaller(b"nanomp4", 1), None);
      assert_eq!(smaller(b"nanogif", 2), None);
   }

   #[test]
   fn smaller_leaves_the_rest() {
      assert_eq!(smaller(b"mp4", 0), None);
      assert_eq!(smaller(b"mp4", 3), None);
      assert_eq!(smaller(b"avif", 1), None);
   }
}
