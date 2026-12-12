//! Where the channel permissions page reads whether to open in its advanced
//! view, which the `advanced-permissions` tweak makes the default.
//!
//! The page keeps the choice under the stored key
//! `libdiscord.channel_permissions.advanced_mode`, passed by reference as a
//! `&str` with one more word. It reads it in two places, each loading the key
//! right before one call to a shared reader
//! `read(key: rcx, cx: rdx) -> u8`, which parses the stored text and returns
//! 1 for `true`, 0 for `false` and 2 when nothing is stored. The page's first
//! render keeps `read(..) & 1` as its view, so a fresh install opens simple.
//! The toggle reads it again and flips the stored value, or the page's view
//! when nothing is stored, then writes the result back.

use crate::{
   Found,
   index::{
      Index,
      Isa,
   },
};

/// The stored key the page reads its view from.
const KEY: &[u8] = b"libdiscord.channel_permissions.advanced_mode";
/// x86-64 `call rel32`.
const CALL_REL32: u8 = 0xE8;
/// The first render's read and the toggle's.
const READS_LEAST: usize = 2;
/// How far past a key load its read may sit.
const READ_REACH: usize = 0x40;
/// The reader's `cmp dword ptr [..], "true"` immediate.
const TRUE: &[u8] = b"true";
/// The reader's `xor ecx, "fals"` immediate.
const FALS: &[u8] = b"fals";

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct AdvancedPermissions {
   /// Each `call rel32` reading the stored view, all to the same
   /// `read(key: rcx, cx: rdx) -> al` returning 0, 1, or 2 when unset.
   pub sites: Vec<usize>,
}

pub fn advanced_permissions(ix: &Index<'_>) -> Found<AdvancedPermissions> {
   if ix.isa != (Isa::X86_64 { win64: true }) {
      return Err("Windows x86-64 only".to_owned());
   }
   let keys = ix
      .text(KEY)
      .into_iter()
      .flat_map(|hit| ix.strs_over(hit).filter(move |slot| slot.ptr == hit))
      .filter(|slot| slot.len == KEY.len())
      .map(|slot| slot.slot)
      .collect::<Vec<usize>>();
   if keys.is_empty() {
      return Err("no stored &str holds the advanced_mode key".to_owned());
   }
   let mut reads = Vec::new();
   for &key in &keys {
      // The key is copied as three words, so its loads land anywhere in them.
      for (load, _) in ix.loads_of(key..key + 3 * 8) {
         let Some(func) = ix.function(load) else {
            continue;
         };
         let next = func
            .calls_at()
            .into_iter()
            .find(|&(site, _)| site > load)
            .ok_or_else(|| format!("no call after the advanced_mode load at {load:#x}"))?;
         if next.0 - load > READ_REACH {
            return Err(format!(
               "the call after the advanced_mode load at {load:#x} is {:#x} bytes away",
               next.0 - load
            ));
         }
         reads.push(next);
      }
   }
   reads.sort_unstable();
   reads.dedup();
   if reads.len() < READS_LEAST {
      return Err(format!(
         "advanced_mode is read {} times, expected at least {READS_LEAST}",
         reads.len()
      ));
   }
   let read = crate::only(
      reads.iter().map(|&(_, read)| read).collect(),
      "stored bool reader",
   )?;
   let func = ix
      .function(read)
      .ok_or_else(|| format!("no function at the reader {read:#x}"))?;
   let body = ix
      .image
      .read(func.start, func.size())
      .ok_or_else(|| format!("cannot read the reader at {read:#x}"))?;
   if !contains(body, TRUE) || !contains(body, FALS) {
      return Err(format!(
         "the reader at {read:#x} does not parse true and false"
      ));
   }
   for &(site, _) in &reads {
      if ix.image.read(site, 1) != Some(&[CALL_REL32][..]) {
         return Err(format!("{site:#x} is no near call"));
      }
   }
   Ok(AdvancedPermissions {
      sites: reads.into_iter().map(|(site, _)| site).collect(),
   })
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
   haystack
      .windows(needle.len())
      .any(|window| window == needle)
}
