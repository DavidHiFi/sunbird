//! Keeps incoming video and Go Live running while Discord's window is hidden.
//!
//! Discord's video policy cuts both 30 s after the app is hidden (closed to
//! the tray, or on another workspace) and logs "hidden-app timer expired:
//! incoming video and Go Live cut". A stream to friends then stops while the
//! streamer plays. The policy learns the app's visibility only through
//! `set_app_visible`, so the hook hands it `true` every time: the timer never
//! starts, and nothing else in the policy changes. `keep_video_when_hidden=false`
//! in `launcher.conf` leaves Discord's own policy.

use std::{
   ffi::c_void,
   sync::{
      OnceLock,
      atomic::{
         AtomicBool,
         AtomicU64,
         Ordering,
      },
   },
};

use phoenix_hook::image::Image;

/// `set_app_visible(&mut policy, visible, now) -> changed`. It is Rust ABI,
/// which passes these as the C ABI does: in `rdi`, `sil` and `rdx` on System V
/// x86-64, in `rcx`, `dl` and `r8` on Win64, and returns in `al`. The detour
/// takes every argument register and returns `rax` so what it forwards is
/// exactly what Discord passed, `visible` aside. On Win64 the last two are
/// caller stack slots the function never reads.
type SetVisibleFn =
   unsafe extern "C" fn(*mut c_void, usize, usize, usize, usize, usize) -> usize;

static ORIGINAL: OnceLock<SetVisibleFn> = OnceLock::new();
/// Whether the hook keeps the app visible to the policy.
static ON: AtomicBool = AtomicBool::new(true);
/// How many hides the hook has kept from the policy, for the log.
static KEPT: AtomicU64 = AtomicU64::new(0);

pub fn install(image: &Image<'static>, ix: &crate::located::LazyIndex<'_>, on: bool) {
   ON.store(on, Ordering::Relaxed);
   if !on {
      log::info!("hidden video: off in launcher.conf, Discord's own policy stays");
      return;
   }
   let found = match crate::located::APP_VISIBLE.get(ix) {
      Ok(found) => found,
      Err(err) => {
         log::warn!("hidden video: {err}, video still stops 30 s after the app hides");
         return;
      },
   };
   // SAFETY: installed from `prepare` before Discord's threads run; the
   // detour has the function's own signature.
   if let Some(original) = unsafe {
      crate::hook::<SetVisibleFn>(
         image,
         found.func,
         detour as *const () as usize,
         "hidden video: set_app_visible",
      )
   } {
      let _ = ORIGINAL.set(original);
      log::info!("hidden video: on, Go Live and incoming video stay when the app hides");
   }
}

/// Whether `launcher.conf` in `home` leaves the hook on: everything but a
/// `keep_video_when_hidden=false` line. The launchers rewrite the file with
/// their own keys only, which puts the default back.
pub fn wanted(home: &std::path::Path) -> bool {
   std::fs::read_to_string(home.join("launcher.conf")).map_or(true, |text| {
      !text
         .lines()
         .any(|line| line.trim() == "keep_video_when_hidden=false")
   })
}

unsafe extern "C" fn detour(
   policy: *mut c_void,
   visible: usize,
   now: usize,
   rcx: usize,
   r8: usize,
   r9: usize,
) -> usize {
   let original = *ORIGINAL.wait();
   // A Rust `bool` in the register's low byte: the rest is the caller's.
   let visible = visible & 0xff != 0;
   let keep = !visible && ON.load(Ordering::Relaxed);
   if keep {
      let kept = KEPT.fetch_add(1, Ordering::Relaxed) + 1;
      if kept.is_power_of_two() {
         log::info!("hidden video: the app hid, video kept ({kept} so far)");
      }
   }
   // SAFETY: forwards Discord's own policy, clock and registers; only the
   // flag differs.
   unsafe { original(policy, usize::from(visible || keep), now, rcx, r8, r9) }
}
