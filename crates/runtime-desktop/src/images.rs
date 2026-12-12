//! Plugins' image URL rewrites, applied in GPUI's `Img` builder.
//!
//! The builder runs on Discord's render threads, so the detour never waits on
//! a plugin: it answers from a cache, and a worker thread asks the plugins and
//! redraws once the answers are in. The first draw of a URL uses the original.

use std::{
   collections::HashMap,
   ffi::{
      CString,
      c_void,
   },
   sync::{
      Mutex,
      OnceLock,
      PoisonError,
      mpsc,
   },
   time::Duration,
};

use crate::gpui::RawImg;

type NewFn = unsafe extern "C" fn(*mut RawImg, *const u8, usize) -> *mut RawImg;
type NewCxFn = unsafe extern "C" fn(*mut RawImg, *const u8, usize, *mut c_void) -> *mut RawImg;

/// The most URLs remembered; the cache empties when it fills.
const CACHE_CAP: usize = 4096;
/// The most URLs waiting for the worker.
const QUEUE: usize = 256;
/// How long the worker collects answers before one redraw.
const BATCH: Duration = Duration::from_millis(50);

static PLAIN: OnceLock<NewFn> = OnceLock::new();
static WITH_CX: OnceLock<NewCxFn> = OnceLock::new();
static CACHE: Mutex<Option<HashMap<String, Option<String>>>> = Mutex::new(None);
static SENDER: OnceLock<Option<mpsc::SyncSender<String>>> = OnceLock::new();

/// Hooks `img` at `new`, which takes `cx` on builds where `takes_cx`.
pub fn install(new: usize, takes_cx: bool) {
   let Some(state) = phoenix_runtime::state() else {
      log::warn!("image rewrite: Sunbird has not started");
      return;
   };
   let (detour, name) = if takes_cx {
      (with_cx_detour as usize, "with cx")
   } else {
      (plain_detour as usize, "plain")
   };
   // SAFETY: `new` is GPUI's `img` builder, and each detour has its exact ABI.
   match unsafe { state.image.hook_entry(new, detour) } {
      Ok(original) => {
         let stored = if takes_cx {
            // SAFETY: the hook answered `img`'s entry, with the ABI of `NewCxFn`.
            WITH_CX.set(unsafe { std::mem::transmute::<usize, NewCxFn>(original) }).is_ok()
         } else {
            // SAFETY: as above, with the ABI of `NewFn`.
            PLAIN.set(unsafe { std::mem::transmute::<usize, NewFn>(original) }).is_ok()
         };
         log::info!("image rewrite: hooked img ({name}) @ {new:#x}, stored {stored}");
      },
      Err(err) => log::warn!("image rewrite: hooking img @ {new:#x}: {err}"),
   }
}

/// Forgets every answer, so a changed set of rewriters is asked again.
pub fn clear() {
   if let Ok(mut cache) = CACHE.lock() {
      if let Some(map) = cache.as_mut() {
         map.clear();
      }
   }
   crate::accessories::invalidate_discord_windows();
}

unsafe extern "C" fn plain_detour(
   out: *mut RawImg,
   ptr: *const u8,
   len: usize,
) -> *mut RawImg {
   let Some(original) = PLAIN.get() else {
      return out;
   };
   let Some(rewritten) = rewritten(ptr, len) else {
      // SAFETY: the detour forwards the render's arguments to the original.
      return unsafe { original(out, ptr, len) };
   };
   // SAFETY: as above, with the rewritten URL.
   unsafe { original(out, rewritten.as_ptr().cast(), rewritten.len()) }
}

unsafe extern "C" fn with_cx_detour(
   out: *mut RawImg,
   ptr: *const u8,
   len: usize,
   cx: *mut c_void,
) -> *mut RawImg {
   let Some(original) = WITH_CX.get() else {
      return out;
   };
   let Some(rewritten) = rewritten(ptr, len) else {
      // SAFETY: the detour forwards the render's arguments to the original.
      return unsafe { original(out, ptr, len, cx) };
   };
   // SAFETY: as above, with the rewritten URL.
   unsafe { original(out, rewritten.as_ptr().cast(), rewritten.len(), cx) }
}

/// The URL at `ptr`/`len`, rewritten by the plugins if they answered for it,
/// kept alive for the call.
fn rewritten(ptr: *const u8, len: usize) -> Option<CString> {
   if !phoenix_runtime::wasm_rewrites_images() {
      return None;
   }
   // SAFETY: `img` receives a live string of `len` bytes.
   let url = std::str::from_utf8(unsafe { std::slice::from_raw_parts(ptr, len) }).ok()?;
   if !url.starts_with("https://") && !url.starts_with("http://") {
      return None;
   }
   let known = CACHE
      .lock()
      .unwrap_or_else(PoisonError::into_inner)
      .as_ref()
      .and_then(|cache| cache.get(url).cloned());
   match known {
      Some(Some(rewritten)) => CString::new(rewritten).ok(),
      Some(None) => None,
      None => {
         ask(url);
         None
      },
   }
}

fn ask(url: &str) {
   let sender = SENDER.get_or_init(|| {
      let (send, receive) = mpsc::sync_channel::<String>(QUEUE);
      std::thread::Builder::new()
         .name("sunbird-image-rewrite".to_owned())
         .spawn(move || {
            let mut batch = Vec::new();
            loop {
               let Ok(first) = receive.recv() else {
                  return;
               };
               batch.push(first);
               std::thread::sleep(BATCH);
               while let Ok(more) = receive.try_recv() {
                  batch.push(more);
               }
               let mut rewrote = false;
               for url in batch.drain(..) {
                  let answer = phoenix_runtime::wasm_rewrite_image(&url);
                  rewrote |= answer.is_some();
                  let mut cache = CACHE.lock().unwrap_or_else(PoisonError::into_inner);
                  let map = cache.get_or_insert_with(HashMap::new);
                  if map.len() >= CACHE_CAP {
                     map.clear();
                  }
                  map.insert(url, answer);
               }
               if rewrote {
                  crate::accessories::invalidate_discord_windows();
               }
            }
         })
         .map_err(|err| log::warn!("image rewrite: {err}"))
         .ok()
         .map(|_| send)
   });
   if let Some(sender) = sender {
      let _ = sender.try_send(url.to_owned());
   }
}

/// The URLs and answers held, for tests.
#[cfg(test)]
fn cached() -> usize {
   CACHE
      .lock()
      .unwrap_or_else(PoisonError::into_inner)
      .as_ref()
      .map_or(0, HashMap::len)
}

#[cfg(test)]
mod tests {
   use super::*;

   #[test]
   fn only_web_urls_are_worth_asking_about() {
      // No rewriter is registered in a test, so every URL passes through.
      let url = b"https://cdn.discordapp.com/attachments/1/2/a.png";
      assert!(rewritten(url.as_ptr(), url.len()).is_none());
      let icon = b"icons/logo.svg";
      assert!(rewritten(icon.as_ptr(), icon.len()).is_none());
      assert_eq!(cached(), 0);
   }
}
