//! Loads chat images at the size they were uploaded at for the
//! `original-images` tweak ([`phoenix_sigs::locate::image_size`]).
//!
//! The media proxy query builder leaves `width` and `height` out when the
//! fit function answers the image's own size. While on, the fit function's
//! shim answers that size to the builder's call, so the proxy sends the
//! image unscaled. Layout's call and images of unknown size still go to the
//! fit function. Off, the shim jumps to it untouched.

use std::sync::atomic::{
   AtomicBool,
   AtomicUsize,
   Ordering,
};

use phoenix_hook::image::Image;
use phoenix_sigs::locate::image_size;

/// The fit function's trampoline, which the shim jumps to otherwise.
static FIT: AtomicUsize = AtomicUsize::new(0);
/// Where the query builder's call to the fit function returns to.
static QUERY_RETURN: AtomicUsize = AtomicUsize::new(0);
/// Read by the shim as a byte.
static ON: AtomicBool = AtomicBool::new(false);
static READY: AtomicBool = AtomicBool::new(false);

pub fn install(image: &Image<'static>, ix: &crate::located::LazyIndex<'_>) {
   let found = match crate::located::get("image_size::image_size", || image_size::image_size(ix)) {
      Ok(found) => found,
      Err(err) => {
         log::warn!("image size: {err}");
         return;
      },
   };
   QUERY_RETURN.store(found.query_return, Ordering::Release);
   // SAFETY: runs before Discord's threads, and the shim keeps the fit
   // function's ABI.
   let fit = unsafe {
      crate::hook::<usize>(image, found.fit, fit_shim as *const () as usize, "image fit")
   };
   let Some(fit) = fit else {
      return;
   };
   FIT.store(fit, Ordering::Release);
   READY.store(true, Ordering::Release);
   log::info!("image size: hooked @ {:#x}", found.fit);
}

pub fn ready() -> bool {
   READY.load(Ordering::Acquire)
}

pub fn enable(on: bool) {
   ON.store(on, Ordering::Release);
}

/// `fit(size: rcx, bounds: rdx, scale: xmm2) -> (xmm0, xmm1)`. While on, a
/// call returning to the query builder with a known size (a nonzero tag
/// byte) gets that size back as two `f64`s.
#[unsafe(naked)]
extern "C" fn fit_shim() {
   core::arch::naked_asm!(
      "cmp byte ptr [rip + {on}], 0",
      "je 2f",
      "mov rax, qword ptr [rsp]",
      "cmp rax, qword ptr [rip + {query_return}]",
      "jne 2f",
      "cmp byte ptr [rcx], 0",
      "je 2f",
      "mov eax, dword ptr [rcx + 4]",
      "cvtsi2sd xmm0, rax",
      "mov eax, dword ptr [rcx + 8]",
      "cvtsi2sd xmm1, rax",
      "ret",
      "2:",
      "jmp qword ptr [rip + {original}]",
      on = sym ON,
      query_return = sym QUERY_RETURN,
      original = sym FIT,
   );
}
