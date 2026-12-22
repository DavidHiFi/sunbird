//! Custom pictures behind Discord's image hashes on Desktop Phoenix.
//!
//! Plugins like `global-badges` inject custom badges into `/users/{id}/profile`
//! (as `icon: "phx_u_<hex>"`, which Desktop Phoenix turns into
//! `{cdn}/badge-icons/phx_u_<hex>.png`) and `/users/{id}/badges` (as
//! `simple_icon_url: "https://cdn.discordapp.com/badge-icons/phx_u_<hex>.png"`).
//! The same hash in a user's `avatar` or `banner`, or a member's, becomes
//! `{cdn}/avatars/{user}/phx_u_<hex>.png`, `{cdn}/banners/{user}/phx_u_<hex>.png`
//! or `{cdn}/guilds/{guild}/users/{user}/{avatars,banners}/phx_u_<hex>.png`.
//!
//! On Desktop Phoenix, image fetches run through `libdiscord_media::fetch`
//! (building its own `reqwest::RequestBuilder`, separate from
//! `ReqwestTransport::send`). Hooking `libdiscord_media::fetch` and unwrapping
//! a `phx_u_<hex>` file name under one of those folders back to the real
//! `https://` URL draws the picture natively wherever Discord draws that
//! badge, avatar or banner. `sunbird_sdk::custom_picture` builds the hash.

use std::{
   ffi::c_void,
   panic::{
      self,
      AssertUnwindSafe,
   },
   slice,
   str,
   sync::OnceLock,
};

use phoenix_hook::image::Image;
use phoenix_sigs::locate;

use crate::gpui;

const MARKER: &str = "phx_u_";
/// The CDN folders whose file names are image hashes a plugin may replace.
const FOLDERS: [&str; 3] = ["badge-icons", "avatars", "banners"];

#[repr(C)]
#[derive(Clone, Copy)]
struct RawPinnedFuture {
   data:   *mut c_void,
   vtable: *const c_void,
}

/// Rust-ABI signature of `libdiscord_media::fetch`:
/// `fn(this, url_ptr, url_len, max_bytes) -> Pin<Box<dyn Future>>` in
/// `RAX:RDX`. The Linux build takes two more words in `R8`/`R9` (8 and 0 at
/// its one call site) and returns the box in `RAX` alone, so the detour
/// forwards six words. On Win64 the last two are caller stack slots the
/// original ignores.
type MediaFetchFn =
   unsafe fn(*const c_void, *const u8, usize, usize, usize, usize) -> RawPinnedFuture;

static ORIG_MEDIA_FETCH: OnceLock<MediaFetchFn> = OnceLock::new();

/// Locates and inline-hooks `libdiscord_media::fetch` during
/// [`crate::prepare`].
pub fn install(image: &Image<'static>, ix: &crate::located::LazyIndex<'_>) {
   let func = match crate::located::get("locate::media_fetch", || {
      locate::media_fetch(ix).map(|func| func.start)
   }) {
      Ok(func) => func,
      Err(err) => {
         log::warn!("desktop badges: {err}, custom badge icons disabled");
         return;
      },
   };
   // SAFETY: runs from `prepare` before Discord threads execute;
   // `media_fetch_detour` matches `libdiscord_media::fetch`'s exact Rust ABI
   // (`this, url.ptr, url.len, max_bytes -> Pin<Box<dyn Future>>`).
   let trampoline =
      match unsafe { image.hook_entry(func, media_fetch_detour as *const () as usize) } {
         Ok(trampoline) => trampoline,
         Err(err) => {
            log::warn!("desktop badges: media_fetch hook failed: {err}");
            return;
         },
      };
   // SAFETY: `trampoline` replays the 15-byte prologue and jumps to `func +
   // 15`.
   let orig = unsafe { std::mem::transmute::<usize, MediaFetchFn>(trampoline) };
   let _ = ORIG_MEDIA_FETCH.set(orig);
   log::info!("desktop badges: hooked libdiscord_media::fetch @ {func:#x}");
}

fn decode_hex_url(hex: &str) -> Option<String> {
   if hex.is_empty() || !hex.len().is_multiple_of(2) {
      return None;
   }
   let mut bytes = Vec::with_capacity(hex.len() / 2);
   for pair in hex.as_bytes().as_chunks::<2>().0 {
      let hi = (pair[0] as char).to_digit(16)?;
      let lo = (pair[1] as char).to_digit(16)?;
      bytes.push(u8::try_from((hi << 4) | lo).ok()?);
   }
   let url = String::from_utf8(bytes).ok()?;
   url.starts_with("https://").then_some(url)
}

/// The `https://` URL a CDN link like `{cdn}/banners/{user}/phx_u_<hex>.png`
/// stands for. Only the file name counts, and only in [`FOLDERS`], so a
/// marker anywhere else in a link (a query, an attachment name) is fetched
/// as it is.
fn unwrap_custom_url(url: &str) -> Option<String> {
   let path = url.split(['?', '#']).next().unwrap_or(url);
   let (folders, file) = path.rsplit_once('/')?;
   let hex = file.strip_prefix(MARKER)?;
   let hex = hex.split('.').next().unwrap_or(hex);
   let mut up = folders.rsplit('/');
   let parent = up.next()?;
   // `badge-icons/<file>` and a member's `.../avatars/<file>`, or a user's
   // `avatars/<user>/<file>`.
   let named = FOLDERS.contains(&parent)
      || (!parent.is_empty()
         && parent.bytes().all(|b| b.is_ascii_digit())
         && up.next().is_some_and(|folder| FOLDERS[1..].contains(&folder)));
   if !named {
      return None;
   }
   decode_hex_url(hex)
}

unsafe fn media_fetch_detour(
   this: *const c_void,
   url_ptr: *const u8,
   url_len: usize,
   max_bytes: usize,
   extra0: usize,
   extra1: usize,
) -> RawPinnedFuture {
   let orig = ORIG_MEDIA_FETCH
      .get()
      .copied()
      .expect("media_fetch_detour only runs after install");

   let rewritten = if !url_ptr.is_null() && url_len > MARKER.len() && url_len <= 8192 {
      panic::catch_unwind(AssertUnwindSafe(|| {
         // SAFETY: `url_ptr..url_ptr + url_len` is a valid `&str` passed by
         // `libdiscord_media`.
         let bytes = unsafe { slice::from_raw_parts(url_ptr, url_len) };
         let url = str::from_utf8(bytes).ok()?;
         let decoded = unwrap_custom_url(url)?;
         // The returned future borrows `&str` across `.await` points, so intern
         // it to `'static` lifetime (bounded by distinct custom URLs seen).
         Some(gpui::intern_str(&decoded))
      }))
      .ok()
      .flatten()
   } else {
      None
   };

   if let Some(real_url) = rewritten {
      // SAFETY: `real_url` is a `'static` UTF-8 string slice.
      return unsafe {
         orig(
            this,
            real_url.as_ptr(),
            real_url.len(),
            max_bytes,
            extra0,
            extra1,
         )
      };
   }
   // SAFETY: forward untouched arguments to original `libdiscord_media::fetch`.
   unsafe { orig(this, url_ptr, url_len, max_bytes, extra0, extra1) }
}

#[cfg(test)]
mod tests {
   use std::fmt::Write;

   use super::*;

   fn hex(text: &str) -> String {
      text.bytes().fold(String::new(), |mut hex, b| {
         let _ = write!(hex, "{b:02x}");
         hex
      })
   }

   #[test]
   fn unwraps_valid_https_badge_urls() {
      let real = "https://badges.equicord.org/icon.png";
      let wrapped = format!(
         "https://cdn.discordapp.com/badge-icons/phx_u_{}.png?size=64",
         hex(real)
      );
      assert_eq!(unwrap_custom_url(&wrapped).as_deref(), Some(real));
   }

   #[test]
   fn unwraps_avatars_and_banners() {
      let real = "https://usrbg.is-hardly.online/usrbg/v2/1?abc";
      let code = hex(real);
      for wrapped in [
         format!("https://cdn.discordapp.com/avatars/1/phx_u_{code}.webp?size=128"),
         format!("https://cdn.discordapp.com/banners/1/phx_u_{code}.png?size=600"),
         format!("https://cdn.discordapp.com/guilds/2/users/1/avatars/phx_u_{code}.png"),
         format!("https://cdn.discordapp.com/guilds/2/users/1/banners/phx_u_{code}.gif"),
      ] {
         assert_eq!(unwrap_custom_url(&wrapped).as_deref(), Some(real), "{wrapped}");
      }
   }

   #[test]
   fn leaves_other_folders_and_places_alone() {
      let code = hex("https://example.com/a.png");
      for url in [
         format!("https://cdn.discordapp.com/attachments/1/2/phx_u_{code}.png"),
         format!("https://cdn.discordapp.com/emojis/phx_u_{code}.png"),
         format!("https://cdn.discordapp.com/avatars/1/abc.png?phx_u_{code}"),
         format!("https://cdn.discordapp.com/avatars/phx_u_{code}/abc.png"),
         format!("https://cdn.discordapp.com/badge-icons/1/phx_u_{code}.png"),
         format!("https://cdn.discordapp.com/icons/1/phx_u_{code}.png"),
      ] {
         assert_eq!(unwrap_custom_url(&url), None, "{url}");
      }
   }

   #[test]
   fn rejects_non_https_or_malformed_badge_urls() {
      let wrapped = format!(
         "https://cdn.discordapp.com/badge-icons/phx_u_{}.png",
         hex("http://example.com/a.png")
      );
      assert_eq!(unwrap_custom_url(&wrapped), None);
      assert_eq!(
         unwrap_custom_url("https://cdn.discordapp.com/badge-icons/phx_u_zz.png"),
         None
      );
      assert_eq!(
         unwrap_custom_url("https://cdn.discordapp.com/badge-icons/normal.png"),
         None
      );
   }
}
