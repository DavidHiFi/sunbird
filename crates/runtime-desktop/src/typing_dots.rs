//! Holds the typing indicator's dots still for the
//! `no-animation-typing-dots` tweak ([`phoenix_sigs::locate::typing_dots`]).
//!
//! Redirects only the dots' call to their wave function through a shim. While
//! enabled the shim passes dot 0 and time 0 to every dot, so all three sit
//! at the same resting pose. Off, it jumps to the wave function untouched.

use std::sync::atomic::{
   AtomicBool,
   AtomicUsize,
   Ordering,
};

use phoenix_hook::image::Image;
use phoenix_sigs::locate::typing_dots;

/// The wave function, which the shim jumps to.
static WAVE: AtomicUsize = AtomicUsize::new(0);
/// Read by the shim as a byte.
static ON: AtomicBool = AtomicBool::new(false);
static READY: AtomicBool = AtomicBool::new(false);

pub fn install(image: &Image<'static>, ix: &crate::located::LazyIndex<'_>) {
   let site = match crate::located::get("typing_dots::typing_dots", || typing_dots::typing_dots(ix))
   {
      Ok(site) => site,
      Err(err) => {
         log::warn!("typing dots: {err}");
         return;
      },
   };
   // SAFETY: runs before Discord's threads; the shim keeps the wave
   // function's ABI and only rewrites its two arguments.
   let Some(wave) = (unsafe {
      crate::hook_call::<usize>(image, site, shim as *const () as usize, "typing dots")
   }) else {
      return;
   };
   WAVE.store(wave, Ordering::Release);
   READY.store(true, Ordering::Release);
   log::info!("typing dots: hooked @ {site:#x}");
}

pub fn ready() -> bool {
   READY.load(Ordering::Acquire)
}

pub fn enable(on: bool) {
   ON.store(on, Ordering::Release);
}

/// `wave(index: usize in rcx, time: f32 in xmm1) -> (f32, f32)`.
#[unsafe(naked)]
extern "C" fn shim() {
   core::arch::naked_asm!(
      "cmp byte ptr [rip + {on}], 0",
      "je 2f",
      "xor ecx, ecx",
      "xorps xmm1, xmm1",
      "2:",
      "jmp qword ptr [rip + {wave}]",
      on = sym ON,
      wave = sym WAVE,
   );
}
