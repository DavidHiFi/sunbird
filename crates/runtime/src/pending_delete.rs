//! Keeps your own deleted message on screen when a plugin's `MESSAGE_DELETE`
//! hook drops its delete, as `message-logger` does.
//!
//! Desktop hides the row when recording a pending delete. Android keeps it
//! until confirmation, so leave its record intact for replay after a restart.
//! Both clients bypass the gateway when removing the confirmed message.

use std::{
   ffi::c_void,
   sync::OnceLock,
};

use phoenix_sigs::locate::pending::PendingDelete;

/// `(store, channel, message, action) -> (tag, id)`. Rust returns the pair in
/// the first two return registers on every 64-bit platform, which a C return
/// of a 16-byte struct does not on Windows.
type RecordFn = unsafe extern "Rust" fn(*mut c_void, u64, u64, *mut u64) -> (u64, u64);
type RemoveFn = unsafe extern "C" fn(*mut c_void, u64, u64);

static RECORD: OnceLock<RecordFn> = OnceLock::new();
static REMOVE: OnceLock<RemoveFn> = OnceLock::new();
static REPLAY_REMOVE: OnceLock<RemoveFn> = OnceLock::new();

/// The first word of a delete's action, which an edit fills with its text.
const DELETE: u64 = u64::MAX;

/// Hooks what `found` holds through `attach`, which points a function at a
/// detour and returns its trampoline, or logs why it could not.
///
/// # Safety
///
/// `found` is of the running 64-bit client, and `attach` returns code that
/// runs its target's original body.
pub unsafe fn install(found: PendingDelete, attach: impl Fn(usize, usize) -> Option<usize>) {
   if !cfg!(target_os = "android")
      && let Some(record) = attach(found.record, record_detour as *const () as usize)
   {
      // SAFETY: the trampoline runs the record, which has this ABI.
      let _ = RECORD.set(unsafe { std::mem::transmute::<usize, RecordFn>(record) });
   }
   let removals = [
      (Some(found.remove), remove_detour as *const (), &REMOVE),
      (
         found.replay_remove,
         replay_remove_detour as *const (),
         &REPLAY_REMOVE,
      ),
   ];
   for (target, detour, original) in removals {
      if let Some(remove) = target.and_then(|target| attach(target, detour as usize)) {
         // SAFETY: as above, for the removal or its copy.
         let _ = original.set(unsafe { std::mem::transmute::<usize, RemoveFn>(remove) });
      }
   }
   log::info!(
      "pending delete: hooked record @ {:#x} ({}) and removal @ {:#x} ({})",
      found.record,
      RECORD.get().is_some(),
      found.remove,
      REMOVE.get().is_some()
   );
}

/// Whether a plugin keeps the message, so the client must not take it off.
fn kept(channel: u64, message: u64) -> bool {
   channel != 0
      && message != 0
      && std::panic::catch_unwind(|| crate::gateway::check_optimistic_delete(channel, message))
         .unwrap_or(false)
}

unsafe extern "Rust" fn record_detour(
   store: *mut c_void,
   channel: u64,
   message: u64,
   action: *mut u64,
) -> (u64, u64) {
   // SAFETY: `action` is the caller's live action, whose first word tells a
   // delete apart.
   let delete = !action.is_null() && unsafe { action.read_unaligned() } == DELETE;
   if delete && kept(channel, message) {
      // Tag 0 is what the record returns when its feature is off, after
      // dropping the action, and a delete's action holds nothing to drop.
      return (0, 0);
   }
   // SAFETY: forwards the record's own arguments.
   unsafe { RECORD.wait()(store, channel, message, action) }
}

unsafe extern "C" fn remove_detour(store: *mut c_void, channel: u64, message: u64) {
   if !kept(channel, message) {
      // SAFETY: forwards the removal's own arguments.
      unsafe { REMOVE.wait()(store, channel, message) }
   }
}

unsafe extern "C" fn replay_remove_detour(store: *mut c_void, channel: u64, message: u64) {
   if !kept(channel, message) {
      // SAFETY: forwards the removal's own arguments.
      unsafe { REPLAY_REMOVE.wait()(store, channel, message) }
   }
}
