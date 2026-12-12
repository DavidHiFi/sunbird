//! The two checks behind the prompts a clicked link can raise, which the
//! `always-trust` tweak answers.
//!
//! `ops-chat/src/masked_links.rs` decides how a link opens. It asks
//! `is_trusted_domain(store, url: &str) -> bool` whether the link's host is
//! in the set saved under `libdiscord.masked_link.trusted`, and an http(s)
//! link whose host is not gets the Leaving Discord prompt. Before that it asks
//! `markup/src/suspicious_download.rs`'s
//! `suspicious_download(url: &str) -> Option<_>` whether the link downloads a
//! file type that warns first, and a link that does gets the suspicious
//! download prompt. Attachment links ask it too. The blocked domain, protocol
//! and other checks are left alone.

use crate::{
   Found,
   index::{
      Index,
      Isa,
      Op,
      Value,
   },
};

/// The setting the trusted domains are saved under.
const TRUSTED_KEY: &str = "libdiscord.masked_link.trusted";

#[derive(Clone, Copy, Debug, serde::Serialize, serde::Deserialize)]
pub struct LinkTrust {
   /// `is_trusted_domain(store, url_ptr, url_len) -> bool`.
   pub trusted_domain:      usize,
   /// `suspicious_download(sret, url_ptr, url_len)`, which writes `None` as
   /// `-1` in the slot's first word.
   pub suspicious_download: usize,
}

pub fn link_trust(ix: &Index<'_>) -> Found<LinkTrust> {
   if ix.isa != (Isa::X86_64 { win64: true }) {
      return Err("Windows x86-64 only".to_owned());
   }
   let downloads = ix.source("markup/src/suspicious_download.rs");
   let downloads = downloads
      .iter()
      .map(|func| func.start)
      .collect::<Vec<usize>>();
   if downloads.is_empty() {
      return Err("no suspicious download functions".to_owned());
   }
   // The decision is the masked link function that asks about downloads.
   let deciders = ix
      .source("ops-chat/src/masked_links.rs")
      .filter(|func| func.calls().iter().any(|callee| downloads.contains(callee)));
   let decide = deciders.one("masked link decision")?;
   let mut suspicious = decide
      .calls()
      .into_iter()
      .filter(|callee| downloads.contains(callee))
      .collect::<Vec<usize>>();
   suspicious.dedup();
   let suspicious_download = crate::one("suspicious download check", &suspicious)?;
   if !writes_none(ix, suspicious_download) {
      return Err(format!(
         "{suspicious_download:#x} writes no -1 None into its slot"
      ));
   }
   Ok(LinkTrust {
      trusted_domain: trusted_domain(ix, &decide.calls())?,
      suspicious_download,
   })
}

/// The decision's callee that opens by reading the trusted set: it calls a
/// function that loads the setting's key first. The trusted protocol check
/// reads the same set only after its own built-in list, and the functions
/// that add to the set call the check first.
fn trusted_domain(ix: &Index<'_>, callees: &[usize]) -> Found<usize> {
   let keys = ix
      .strs()
      .iter()
      .filter(|&&slot| ix.str_of(slot) == TRUSTED_KEY)
      .map(|slot| slot.slot)
      .collect::<Vec<usize>>();
   if keys.is_empty() {
      return Err(format!("no {TRUSTED_KEY:?} key"));
   }
   let readers = keys
      .iter()
      .flat_map(|&slot| {
         ix.loaders(slot..slot + 1)
            .iter()
            .map(|func| func.start)
            .collect::<Vec<_>>()
      })
      .collect::<Vec<usize>>();
   let mut found = callees
      .iter()
      .copied()
      .filter(|&callee| {
         ix.func(callee).is_ok_and(|func| {
            func
               .calls()
               .first()
               .is_some_and(|first| readers.contains(first))
         })
      })
      .collect::<Vec<usize>>();
   found.sort_unstable();
   found.dedup();
   crate::one("trusted domain check", &found)
}

/// Whether `func` stores `-1` as a whole word at offset 0 of some register,
/// how it writes `None` into its return slot.
fn writes_none(ix: &Index<'_>, func: usize) -> bool {
   ix.func(func).is_ok_and(|func| {
      func.steps().iter().any(|step| {
         matches!(step.op, Op::Store {
            value: Value::Imm(u64::MAX),
            offset: 0,
            size: 8,
            ..
         })
      })
   })
}
