//! Phoenix's pending message actions, which delete your own message on desktop
//! since 2498 and on Android.
//!
//! Desktop hides the row when recording the pending delete. Android keeps it
//! until the server confirms the delete. Both remove it outside the gateway,
//! including when replaying pending actions at startup.

use std::fmt;

use super::Family;
use crate::{
   Found,
   index::{
      Func,
      Index,
   },
};

const KEY: &[u8] = b"libdiscord.pending_message_actions";
/// What the save logs. Its load logs nothing of the kind.
const SAVE: &[u8] = b"pending message actions";
/// The routes every call to [`PendingDelete::record`] builds its request from.
const ENDPOINTS: &str = "http/src/endpoints.rs";
/// The client's message operations, which remove a deleted message.
const MESSAGES: &str = "client/src/ops/messages.rs";
/// The startup replay of actions a previous run left pending.
const REFUSED: &[u8] = b"a pending message edit or delete was refused";

/// The two functions a delete of your own message runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct PendingDelete {
   /// `fn(store, channel: u64, message: u64, action: *mut Action) -> (tag,
   /// id)`, Rust's pair return in the first two return registers. It owns
   /// `*action`, whose first word is `-1` for a delete, and returns tag `0`
   /// when it recorded nothing, which every caller handles.
   pub record:        usize,
   /// `fn(store, channel: u64, message: u64)`, which takes a confirmed
   /// delete's message out of the store. The startup replay calls it too.
   pub remove:        usize,
   /// A copy of `remove` only the startup replay calls (macOS x86-64
   /// 2.0.101557), with `remove`'s signature.
   pub replay_remove: Option<usize>,
}

impl fmt::Display for PendingDelete {
   fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
      write!(f, "record {:#x}, remove {:#x}", self.record, self.remove)?;
      self
         .replay_remove
         .map_or(Ok(()), |copy| write!(f, " (replay copy {copy:#x})"))
   }
}

/// Locates [`PendingDelete`].
///
/// The action list's load and save are the two functions that name its
/// storage key, directly or through a stored `&str` (Windows), the save also
/// naming the list in its log. `record` is the one function calling both that
/// calls no other such function (the others resolve actions by id through a
/// shared helper), whose callers build a request from `http/src/endpoints.rs`
/// (all but one async body on macOS from 2.0.101056) and none of which is
/// such a function. The removal is shared by startup replay and the normal
/// confirm path, sometimes through a platform-specific wrapper.
pub fn pending_delete(ix: &Index<'_>, family: Family) -> Found<PendingDelete> {
   let keyed = key_users(ix);
   let save = keyed
      .iter()
      .filter(|func| names(ix, func, SAVE))
      .copied()
      .collect::<Vec<_>>();
   let [save] = save[..] else {
      return Err(format!("pending actions save matched {} times", save.len()));
   };
   let load = keyed
      .iter()
      .filter(|func| func.start != save.start)
      .copied()
      .collect::<Vec<_>>();
   let [load] = load[..] else {
      return Err(format!("pending actions load matched {} times", load.len()));
   };
   // Linux arm64 calls through outlined stubs.
   let both = load.flat_callers().and(&save.flat_callers());
   let starts = both.iter().map(|func| func.start).collect::<Vec<_>>();
   let routed = ix
      .source(ENDPOINTS)
      .iter()
      .map(|func| func.start)
      .collect::<Vec<_>>();
   let record = both
      .filter(|func| {
         let callers = func.flat_callers();
         !func.calls().iter().any(|callee| starts.contains(callee))
            && callers.iter().any(|caller| routed.contains(&caller.start))
            && !callers.iter().any(|caller| starts.contains(&caller.start))
      })
      .one("pending action record")?;

   let replay = ix.literal(REFUSED).one("pending action replay")?;
   let replayed = replay.calls();
   let mut steps = record
      .flat_callers()
      .iter()
      .flat_map(Func::calls)
      .collect::<Vec<_>>();
   steps.sort_unstable();
   steps.dedup();
   let messages = ix
      .source(MESSAGES)
      .iter()
      .map(|func| func.start)
      .collect::<Vec<_>>();
   // Every candidate is a message operation called by the startup replay.
   // Prefer the ordinary two-caller shape over the platform-specific forms.
   let mut direct = Vec::new();
   let mut alternate = Vec::new();
   for &callee in &replayed {
      if !messages.contains(&callee) {
         continue;
      }
      let Ok(func) = ix.func(callee) else { continue };
      let callers = func.callers();
      if !callers.iter().any(|caller| caller.start == replay.start) {
         continue;
      }
      let others = || callers.iter().filter(|caller| caller.start != replay.start);
      if !others().any(|caller| steps.contains(&caller.start)) {
         continue;
      }
      let outside = others().any(|caller| !steps.contains(&caller.start));
      if callers.len() == 2 && !outside {
         direct.push(callee);
      } else if family == Family::Desktop && outside {
         // macOS x86-64 inlines the wrapper into other confirm paths.
         alternate.push(callee);
      } else if family == Family::Mobile && !outside {
         // Android has one wrapper outside messages.rs, in the record flow.
         let mut wrappers = callers
            .iter()
            .filter(|caller| !messages.contains(&caller.start));
         if wrappers
            .next()
            .is_some_and(|wrapper| steps.contains(&wrapper.start))
            && wrappers.next().is_none()
         {
            alternate.push(callee);
         }
      }
   }
   let mut removes = if direct.is_empty() { alternate } else { direct };
   removes.sort_unstable();
   removes.dedup();
   let [remove] = removes[..] else {
      return Err(format!(
         "pending delete removal matched {} times",
         removes.len()
      ));
   };
   let replay_remove = replay_copy(ix, &replay, &replayed, &messages, remove)?;
   Ok(PendingDelete {
      record: record.start,
      remove,
      replay_remove,
   })
}

/// The replayed `messages.rs` function only the replay calls whose calls are
/// `remove`'s with at most one left out, a second copy of the removal, or
/// `None` when no function is.
fn replay_copy(
   ix: &Index<'_>,
   replay: &Func<'_>,
   replayed: &[usize],
   messages: &[usize],
   remove: usize,
) -> Found<Option<usize>> {
   let calls = ix.func(remove)?.calls();
   let mut copies = replayed
      .iter()
      .copied()
      .filter(|&callee| callee != remove && messages.contains(&callee))
      .filter(|&callee| {
         ix.func(callee).is_ok_and(|func| {
            let theirs = func.calls();
            func
               .callers()
               .iter()
               .all(|caller| caller.start == replay.start)
               && theirs.len() + 1 >= calls.len()
               && theirs.iter().all(|call| calls.contains(call))
         })
      })
      .collect::<Vec<_>>();
   copies.sort_unstable();
   copies.dedup();
   match copies[..] {
      [] => Ok(None),
      [copy] => Ok(Some(copy)),
      _ => {
         Err(format!(
            "pending delete removal has {} replay copies",
            copies.len()
         ))
      },
   }
}

/// The functions that load the storage key's first byte or a stored `&str` of
/// it. macOS pools the storage keys, so loads of the key before it fall
/// within a literal's reach of this one.
fn key_users<'ix>(ix: &'ix Index<'ix>) -> Vec<Func<'ix>> {
   let mut found = Vec::new();
   for hit in ix.text(KEY) {
      found.extend(ix.loaders(hit..hit + 1));
      for slot in ix.strs_over(hit) {
         if slot.ptr == hit && slot.len == KEY.len() {
            found.extend(ix.loaders(slot.slot..slot.slot + 1));
         }
      }
   }
   found.sort_unstable_by_key(|func| func.start);
   found.dedup_by_key(|func| func.start);
   found
}

/// Whether `func` loads the literal holding `needle`.
fn names(ix: &Index<'_>, func: &Func<'_>, needle: &[u8]) -> bool {
   ix.literal(needle)
      .iter()
      .any(|named| named.start == func.start)
}
