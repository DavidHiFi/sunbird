//! Opens links without the Leaving Discord and suspicious download prompts
//! for the `always-trust` tweak ([`phoenix_sigs::locate::link_trust`]).
//!
//! Each check's entry goes through a shim. While on, the trusted domain
//! check answers `true` and the suspicious download check answers `None`,
//! so the link opens as a trusted, harmless one would. Off, each shim jumps
//! to its check untouched. The blocked domain and protocol checks still run.

use std::sync::atomic::{
   AtomicBool,
   AtomicUsize,
   Ordering,
};

use phoenix_hook::image::Image;
use phoenix_sigs::locate::link_trust;

/// The checks' trampolines, which the shims jump to while off.
static TRUSTED_DOMAIN: AtomicUsize = AtomicUsize::new(0);
static SUSPICIOUS_DOWNLOAD: AtomicUsize = AtomicUsize::new(0);
/// Read by the shims as a byte.
static ON: AtomicBool = AtomicBool::new(false);
static READY: AtomicBool = AtomicBool::new(false);

pub fn install(image: &Image<'static>, ix: &crate::located::LazyIndex<'_>) {
   let found = match crate::located::get("link_trust::link_trust", || link_trust::link_trust(ix)) {
      Ok(found) => found,
      Err(err) => {
         log::warn!("link trust: {err}");
         return;
      },
   };
   // SAFETY: runs before Discord's threads, and each shim keeps its check's
   // ABI.
   let domain = unsafe {
      crate::hook::<usize>(
         image,
         found.trusted_domain,
         domain_shim as *const () as usize,
         "trusted domain check",
      )
   };
   let Some(domain) = domain else {
      return;
   };
   TRUSTED_DOMAIN.store(domain, Ordering::Release);
   // SAFETY: as above.
   let download = unsafe {
      crate::hook::<usize>(
         image,
         found.suspicious_download,
         download_shim as *const () as usize,
         "suspicious download check",
      )
   };
   let Some(download) = download else {
      return;
   };
   SUSPICIOUS_DOWNLOAD.store(download, Ordering::Release);
   READY.store(true, Ordering::Release);
   log::info!(
      "link trust: hooked @ {:#x}, {:#x}",
      found.trusted_domain,
      found.suspicious_download
   );
}

/// Whether both checks are hooked. With only the domain check hooked its
/// shim still passes through while off.
pub fn ready() -> bool {
   READY.load(Ordering::Acquire)
}

pub fn enable(on: bool) {
   ON.store(on, Ordering::Release);
}

/// `is_trusted_domain(store: rcx, url: rdx, len: r8) -> bool`.
#[unsafe(naked)]
extern "C" fn domain_shim() {
   core::arch::naked_asm!(
      "cmp byte ptr [rip + {on}], 0",
      "je 2f",
      "mov eax, 1",
      "ret",
      "2:",
      "jmp qword ptr [rip + {original}]",
      on = sym ON,
      original = sym TRUSTED_DOMAIN,
   );
}

/// `suspicious_download(slot: rcx, url: rdx, len: r8) -> slot`, writing
/// `None` as `-1` in the slot's first word.
#[unsafe(naked)]
extern "C" fn download_shim() {
   core::arch::naked_asm!(
      "cmp byte ptr [rip + {on}], 0",
      "je 2f",
      "mov qword ptr [rcx], -1",
      "mov rax, rcx",
      "ret",
      "2:",
      "jmp qword ptr [rip + {original}]",
      on = sym ON,
      original = sym SUSPICIOUS_DOWNLOAD,
   );
}
