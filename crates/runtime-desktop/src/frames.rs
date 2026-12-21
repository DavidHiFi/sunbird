//! Continuous present-only frames for native libraries: turns off GPUI's
//! damage switch, hooks `Window::present` to re-arm `needs_present` when a
//! draw asks for another frame, and runs a pump thread to restart stalled
//! frames.

#[cfg(all(x86_desktop, any(windows, target_os = "linux")))]
pub use imp::{
   available,
   install,
   present_again,
   set_animating,
};
#[cfg(all(windows, x86_desktop))]
pub use imp::{
   hold_damage_off,
   hook_for_meters,
   meters_shown,
   present_meters,
};

#[cfg(not(all(x86_desktop, any(windows, target_os = "linux"))))]
pub const fn install(_ix: &crate::located::LazyIndex<'_>) {}

#[cfg(not(all(x86_desktop, any(windows, target_os = "linux"))))]
pub const fn available() -> bool {
   false
}

#[cfg(not(all(x86_desktop, any(windows, target_os = "linux"))))]
pub const fn set_animating(_on: bool) -> bool {
   false
}

#[cfg(not(all(x86_desktop, any(windows, target_os = "linux"))))]
pub const fn present_again(_pace_with_display: bool) {}

#[cfg(all(x86_desktop, any(windows, target_os = "linux")))]
mod imp {
   use std::{
      cell::Cell,
      ffi::c_void,
      ptr::NonNull,
      sync::{
         Mutex,
         OnceLock,
         PoisonError,
         atomic::{
            AtomicBool,
            AtomicPtr,
            AtomicU8,
            Ordering,
         },
      },
      time::Duration,
   };
   #[cfg(windows)]
   use std::{
      sync::atomic::AtomicU64,
      time::Instant,
   };

   use phoenix_sigs::locate::frames::WindowFrames;

   use crate::os::{
      DesktopOs,
      Os,
   };

   static FOUND: OnceLock<WindowFrames> = OnceLock::new();
   static ANIMATING: AtomicBool = AtomicBool::new(false);
   static PUMPING: AtomicBool = AtomicBool::new(false);
   /// What Phoenix's damage switch held before animation turned it off.
   static DAMAGE_BEFORE: Mutex<Option<u8>> = Mutex::new(None);
   /// The entry that runs `gpui::Window::present`, once hooked.
   static PRESENT: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());

   /// How often the frame thread looks, about 60 times a second.
   const TICK: Duration = Duration::from_millis(16);
   /// How long GPUI's own frames may leave the window still before the frame
   /// thread asks for one, in milliseconds. GPUI presents at least 30 times a
   /// second while `needs_present` is armed, even without focus.
   #[cfg(windows)]
   const STALLED_MS: u64 = 100;
   /// After this long without a drawn frame, in milliseconds, Discord is
   /// minimized or hidden and draws nothing however often it's asked, so the
   /// frame thread only looks every [`IDLE_TICK`].
   #[cfg(windows)]
   const IDLE_MS: u64 = 2000;
   #[cfg(windows)]
   const IDLE_TICK: Duration = Duration::from_millis(250);
   #[cfg(windows)]
   static DRAWN_AT: AtomicU64 = AtomicU64::new(0);
   #[cfg(windows)]
   static EPOCH: OnceLock<Instant> = OnceLock::new();
   /// Where an `Rc`'s value starts, after its strong and weak counts.
   const RC_VALUE: usize = 2 * size_of::<usize>();

   type PresentFn = unsafe extern "C" fn(usize);

   thread_local! {
      /// Set during a window's present when a native library asks for another
      /// frame: 0 none, 1 `needs_present`, 2 `needs_present` + `Os::frame_again`.
      static PRESENT_AGAIN: Cell<u8> = const { Cell::new(0) };
   }

   pub fn install(ix: &crate::located::LazyIndex<'_>) {
      match crate::located::WINDOW_FRAMES.get(ix) {
         Ok(found) => {
            let _ = FOUND.set(found);
         },
         Err(err) => log::warn!("window frames: disabled: {err}"),
      }
   }

   pub fn available() -> bool {
      FOUND.get().is_some()
   }

   pub fn set_animating(on: bool) -> bool {
      if !on {
         ANIMATING.store(false, Ordering::Release);
         sync_damage_tracking(full_frames());
         return true;
      }
      if FOUND.get().is_none() || !hook_present() {
         return false;
      }
      ANIMATING.store(true, Ordering::Release);
      sync_damage_tracking(true);
      start_pump();
      true
   }

   /// Whether something besides animation needs every frame drawn whole.
   fn full_frames() -> bool {
      #[cfg(windows)]
      let full = METERS_FULL.load(Ordering::Acquire);
      #[cfg(not(windows))]
      let full = false;
      full
   }

   /// How long a window showing voice meters may go without a present before
   /// it's asked for a frame, in milliseconds.
   #[cfg(windows)]
   const METERS_STALLED_MS: u64 = 250;
   /// How long before such a window counts as closed, hidden or minimized. One
   /// that comes back presents, which counts it in again.
   #[cfg(windows)]
   const METERS_GONE_MS: u64 = 10_000;
   /// The least time between two asks.
   #[cfg(windows)]
   const METERS_ASK_MS: u64 = 500;

   /// A window that showed voice meters.
   #[cfg(windows)]
   struct MeterWindow {
      /// Where its `needs_present` sits.
      flag:      usize,
      /// Whether its last scene had meters.
      shown:     bool,
      presented: u64,
   }

   #[cfg(windows)]
   static METER_WINDOWS: Mutex<Vec<MeterWindow>> = Mutex::new(Vec::new());
   /// Whether voice meters need Discord's damage tracking off.
   #[cfg(windows)]
   static METERS_FULL: AtomicBool = AtomicBool::new(false);

   /// Hooks what moving voice meters takes. False when it can't be.
   #[cfg(windows)]
   pub fn hook_for_meters() -> bool {
      hook_present()
   }

   /// Keeps Discord's damage tracking off for voice meters, or lets it back on.
   #[cfg(windows)]
   pub fn hold_damage_off(on: bool) {
      if METERS_FULL.swap(on, Ordering::AcqRel) != on {
         sync_damage_tracking(on || ANIMATING.load(Ordering::Acquire));
      }
   }

   /// Whether any window's last scene had voice meters.
   #[cfg(windows)]
   pub fn meters_shown() -> bool {
      METER_WINDOWS
         .lock()
         .unwrap_or_else(PoisonError::into_inner)
         .iter()
         .any(|window| window.shown)
   }

   /// Notes whether the scene `window` just presented had voice meters.
   #[cfg(windows)]
   fn note_meters(window: usize) {
      let shown = crate::voice_meters::take_drawn();
      if !crate::voice_meters::armed() {
         return;
      }
      let Some(flag) = FOUND
         .get()
         .and_then(|found| needs_present(window, found.needs_present))
      else {
         return;
      };
      if shown && crate::voice_meters::moving() {
         // A bar still glides towards its last reading: present again on the
         // window's next frame, so it moves at the display's rate until it
         // settles, and readings set it going again.
         // SAFETY: as in `present_detour`, the window's live `needs_present`
         // on the thread presenting it.
         unsafe { std::ptr::with_exposed_provenance_mut::<u8>(flag).write(1) };
      }
      let mut windows = METER_WINDOWS
         .lock()
         .unwrap_or_else(PoisonError::into_inner);
      if let Some(known) = windows.iter_mut().find(|known| known.flag == flag) {
         known.shown = shown;
         known.presented = now_ms();
      } else if shown {
         // SAFETY: the strong count of the `Rc` that `needs_present` just
         // read, on the thread it belongs to. It is never let go, so the flag
         // stays readable after the window closes: a few bytes per window.
         unsafe {
            let strong = std::ptr::with_exposed_provenance_mut::<usize>(flag - RC_VALUE);
            strong.write(strong.read() + 1);
         }
         windows.push(MeterWindow {
            flag,
            shown,
            presented: now_ms(),
         });
      }
   }

   /// Has every window showing voice meters present its last scene again, from
   /// any thread.
   #[cfg(windows)]
   pub fn present_meters() {
      static ASKED: AtomicU64 = AtomicU64::new(0);
      let now = now_ms();
      let mut stalled = false;
      for window in METER_WINDOWS
         .lock()
         .unwrap_or_else(PoisonError::into_inner)
         .iter_mut()
         .filter(|window| window.shown)
      {
         let still = now.saturating_sub(window.presented);
         if still > METERS_GONE_MS {
            window.shown = false;
            continue;
         }
         // SAFETY: a `bool` in an `Rc` that `note_meters` keeps alive. GPUI
         // reads and writes it as a plain byte on its thread, so at worst a
         // present is early or one tick late.
         let flag =
            unsafe { AtomicU8::from_ptr(std::ptr::with_exposed_provenance_mut(window.flag)) };
         flag.store(1, Ordering::Release);
         stalled |= still >= METERS_STALLED_MS;
      }
      if stalled && now.saturating_sub(ASKED.load(Ordering::Relaxed)) >= METERS_ASK_MS {
         ASKED.store(now, Ordering::Relaxed);
         Os::request_frames();
      }
   }

   pub fn present_again(pace_with_display: bool) {
      let want = if pace_with_display { 2 } else { 1 };
      PRESENT_AGAIN.set(PRESENT_AGAIN.get().max(want));
   }

   /// Discord's GPUI tracks damage: it redraws only what changed and skips the
   /// frames where nothing did, which would freeze animated content between UI
   /// changes. While animation is active, this sets Phoenix's
   /// `DISCORD_GPUI_DAMAGE` switch to `off`, as if Discord had started with
   /// it, and puts the old value back once none is.
   fn sync_damage_tracking(on: bool) {
      /// The switch once `off` was read.
      const OFF: u8 = 1;
      /// The highest value it holds, for `verify`.
      const VERIFY: u8 = 3;
      static TOLD: AtomicBool = AtomicBool::new(false);
      let Some(found) = FOUND.get() else {
         return;
      };
      if Os::read_memory(found.damage_switch, 1).is_none() {
         return;
      }
      // SAFETY: `damage_switch` is the byte the locator found Phoenix's switch
      // in, probed just above, which lives as long as Discord and is only ever
      // accessed atomically.
      let switch =
         unsafe { AtomicU8::from_ptr(std::ptr::with_exposed_provenance_mut(found.damage_switch)) };
      let mut before = DAMAGE_BEFORE.lock().unwrap_or_else(PoisonError::into_inner);
      if !on {
         if let Some(old) = before.take() {
            let _ = switch.compare_exchange(OFF, old, Ordering::Relaxed, Ordering::Relaxed);
         }
         return;
      }
      if before.is_some() {
         return;
      }
      let old = switch.load(Ordering::Relaxed);
      if old > VERIFY {
         if !TOLD.swap(true, Ordering::Relaxed) {
            log::warn!(
               "window frames: Phoenix's damage switch holds {old}, frames only move when Discord \
                redraws"
            );
         }
         return;
      }
      switch.store(OFF, Ordering::Relaxed);
      *before = Some(old);
   }

   /// Hooks GPUI's `Window::present`, which draws a window's last scene again
   /// without laying anything out. Only done once a library asks for frames.
   fn hook_present() -> bool {
      static HOOKED: OnceLock<bool> = OnceLock::new();
      *HOOKED.get_or_init(|| {
         let Some(found) = FOUND.get() else {
            return false;
         };
         let target = NonNull::new(std::ptr::with_exposed_provenance_mut::<c_void>(
            found.present,
         ));
         let detour = NonNull::new((present_detour as *const ()).cast_mut().cast());
         let (Some(target), Some(detour)) = (target, detour) else {
            return false;
         };
         // SAFETY: `found.present` is `Window::present(&self)`, whose
         // signature the detour has, and the detour reads the original from
         // the slot sunhook fills before the jump.
         match unsafe { phoenix_hook::Inline::attach_into(target, detour, &PRESENT) } {
            Ok(_) => {
               log::info!(
                  "window frames: hooked Window::present @ {:#x}",
                  found.present
               );
               true
            },
            Err(err) => {
               log::warn!("window frames: hooking Window::present: {err}");
               false
            },
         }
      })
   }

   unsafe extern "C" fn present_detour(window: usize) {
      let entry = PRESENT.load(Ordering::Acquire);
      // SAFETY: sunhook stores the original's entry before the jump goes in.
      let orig = unsafe { std::mem::transmute::<*mut c_void, PresentFn>(entry) };
      let outer = PRESENT_AGAIN.replace(0);
      // SAFETY: forwarding `&self`.
      unsafe { orig(window) };
      let wanted = PRESENT_AGAIN.replace(outer);
      #[cfg(windows)]
      note_meters(window);
      if wanted == 0 || !ANIMATING.load(Ordering::Acquire) {
         return;
      }
      let Some(found) = FOUND.get() else {
         return;
      };
      let Some(flag) = needs_present(window, found.needs_present) else {
         return;
      };
      // SAFETY: `flag` is the value of the window's `Rc<Cell<bool>>`, which
      // read as one, alive while it presents, and GPUI only reads or sets it
      // on this thread, the one presenting.
      unsafe { std::ptr::with_exposed_provenance_mut::<u8>(flag).write(1) };
      #[cfg(windows)]
      DRAWN_AT.store(now_ms(), Ordering::Relaxed);
      #[cfg(target_os = "linux")]
      if wanted >= 2 {
         Os::frame_again();
      }
   }

   /// Where the `bool` of `window`'s `needs_present` sits, when the word at
   /// `offset` in it reads as an `Rc<Cell<bool>>`: an aligned pointer to
   /// counts that hold it and a value that is a `bool`.
   fn needs_present(window: usize, offset: usize) -> Option<usize> {
      let word = |bytes: &[u8]| Some(usize::from_ne_bytes(bytes.try_into().ok()?));
      let slot = window.checked_add(offset)?;
      let rc = word(&Os::read_memory(slot, size_of::<usize>())?)?;
      if rc == 0 || !rc.is_multiple_of(align_of::<usize>()) {
         return None;
      }
      let rc_box = Os::read_memory(rc, RC_VALUE + 1)?;
      let (counts, value) = rc_box.split_at_checked(RC_VALUE)?;
      let (strong, weak) = counts.split_at_checked(size_of::<usize>())?;
      // The window holds it, and every `Rc` keeps one weak count.
      let held = word(strong)? > 0 && word(weak)? > 0;
      let at = rc.checked_add(RC_VALUE)?;
      (held && value.first().is_some_and(|&flag| flag <= 1)).then_some(at)
   }

   #[cfg(windows)]
   fn now_ms() -> u64 {
      u64::try_from(EPOCH.get_or_init(Instant::now).elapsed().as_millis()).unwrap_or(u64::MAX)
   }

   /// Restarts present-only frames when GPUI's own refresh chain stalls.
   fn start_pump() {
      // ANIMATING was set before: see the frame thread's fence.
      std::sync::atomic::fence(Ordering::SeqCst);
      if PUMPING.swap(true, Ordering::AcqRel) {
         return;
      }
      let spawned = std::thread::Builder::new()
         .name("sunbird-window-frames".to_owned())
         .spawn(|| {
            loop {
               if !ANIMATING.load(Ordering::Acquire) {
                  PUMPING.store(false, Ordering::Release);
                  // With the one in `start_pump`: either this sees ANIMATING
                  // set again, or that sees PUMPING cleared and starts a
                  // thread.
                  std::sync::atomic::fence(Ordering::SeqCst);
                  if !ANIMATING.load(Ordering::Acquire) || PUMPING.swap(true, Ordering::AcqRel) {
                     return;
                  }
               }
               // Wayland requests while frames chain change nothing.
               #[cfg(windows)]
               let still = now_ms().saturating_sub(DRAWN_AT.load(Ordering::Relaxed));
               #[cfg(windows)]
               let (stalled, tick) = (
                  still >= STALLED_MS,
                  if still >= IDLE_MS { IDLE_TICK } else { TICK },
               );
               #[cfg(not(windows))]
               let (stalled, tick) = (true, TICK);
               if stalled {
                  Os::request_frames();
               }
               std::thread::sleep(tick);
            }
         });
      if let Err(err) = spawned {
         PUMPING.store(false, Ordering::Release);
         log::warn!("window frames: starting the frame thread: {err}");
      }
   }
}
