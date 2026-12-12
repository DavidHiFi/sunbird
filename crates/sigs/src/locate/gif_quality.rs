//! The `media_format` Discord's GIF API is asked for, which the
//! `gif-quality-<level>` tweak swaps for a smaller one.
//!
//! The GIF picker's search and trending requests are each built by one
//! function that adds its query pairs with a shared
//! `add(out, query, key: &str, value: &str) -> out`, the strs passed as
//! pointer and length. Each builder loads the `media_format` key right before
//! the call that adds it, and the value is the format the picker asked for:
//! `mp4`, `webm`, `webp` or `tinywebp` on Windows 2.0.x. Discord's API also
//! takes `tinymp4`, `nanomp4`, `tinywebm`, `nanowebm`, `tinygif`, `nanogif`
//! and `nanowebp`, the same GIF at a smaller size.

use crate::{
   Found,
   index::{
      Index,
      Isa,
   },
};

/// x86-64 `call rel32`.
const CALL_REL32: u8 = 0xE8;
/// The search request's and the two trending requests'.
const BUILDERS_LEAST: usize = 2;

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct GifQuality {
   /// Each GIF request builder's `call rel32` adding `media_format`, all to
   /// the same `add(out: rcx, query: rdx, key: r8, key_len: r9, value,
   /// value_len) -> rax`.
   pub sites: Vec<usize>,
}

pub fn gif_quality(ix: &Index<'_>) -> Found<GifQuality> {
   if ix.isa != (Isa::X86_64 { win64: true }) {
      return Err("Windows x86-64 only".to_owned());
   }
   let builders = ix
      .literal(b"/gifs/")
      .into_iter()
      .map(|func| func.start)
      .collect::<Vec<usize>>();
   if builders.is_empty() {
      return Err("no GIF request builder loads a /gifs/ path".to_owned());
   }
   let mut adds = Vec::new();
   for key in ix.text(b"media_format") {
      for (load, _) in ix.loads_of(key..key + 1) {
         let Some(func) = ix.function(load) else {
            continue;
         };
         if !builders.contains(&func.start) {
            continue;
         }
         let next = func
            .calls_at()
            .into_iter()
            .find(|&(site, _)| site > load)
            .ok_or_else(|| format!("no call after the media_format load at {load:#x}"))?;
         adds.push(next);
      }
   }
   adds.sort_unstable();
   adds.dedup();
   if adds.len() < BUILDERS_LEAST {
      return Err(format!(
         "media_format is added in {} GIF requests, expected at least {BUILDERS_LEAST}",
         adds.len()
      ));
   }
   crate::only(
      adds.iter().map(|&(_, add)| add).collect(),
      "query pair adder",
   )?;
   for &(site, _) in &adds {
      if ix.image.read(site, 1) != Some(&[CALL_REL32][..]) {
         return Err(format!("{site:#x} is no near call"));
      }
   }
   Ok(GifQuality {
      sites: adds.into_iter().map(|(site, _)| site).collect(),
   })
}
