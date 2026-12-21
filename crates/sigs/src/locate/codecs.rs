//! The codec list a voice connection advertises to Discord's voice server.
//!
//! `SelectProtocol` (op 1, in its `udp` and `webrtc` forms) and the codec
//! update (op 14) turn their `codecs: Vec<Codec>` into a `serde_json::Value`
//! through one function, `fn(out, &Vec<Codec>)`, the one caller of `Codec`'s
//! serializer that steps through a `Vec` by its size. `Codec`'s derived
//! `Serialize` passes each field's address, which gives its layout.

use std::collections::HashSet;

use crate::{
   Found,
   index::{
      Index,
      Op,
   },
   locate::serde_layout,
};

/// Every field `Codec` serializes, all of which the size accounts for.
const FIELDS: [&[u8]; 7] = [
   b"name",
   b"type",
   b"priority",
   b"payload_type",
   b"rtx_payload_type",
   b"encode",
   b"decode",
];

/// Calls from the list serializer down to `Codec`'s: the element serializer,
/// then on Windows a thunk dereferencing `&&Codec`.
const MOST_HOPS: usize = 4;

/// Steps of the list serializer that read the `Vec`'s pointer and length.
const HEAD_STEPS: usize = 32;

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct CodecList {
   /// `fn(out: *mut Result<Value, Error>, codecs: &Vec<Codec>)`.
   pub serialize: usize,
   /// `size_of::<Codec>()`, the list serializer's stride.
   pub size:      usize,
   /// `name: String`.
   pub name:      usize,
   /// `type: String`, `"audio"` or `"video"`.
   pub kind:      usize,
   /// `priority: u32`, lower first.
   pub priority:  usize,
   /// `encode: Option<bool>`.
   pub encode:    usize,
   /// `decode: Option<bool>`.
   pub decode:    usize,
}

pub fn codec_list(ix: &Index<'_>) -> Found<CodecList> {
   let codec = serde_layout::struct_serializer(ix, b"Codec", &FIELDS)?;
   let steps = codec.flat_steps();
   let at = |name: &[u8]| serde_layout::offset(ix, &steps, name);
   // Each field's offset and size: `String` is three words, `Option<u8>` two
   // bytes, `Option<bool>` and `u8` one.
   let fields = [
      (at(b"name")?, 24),
      (at(b"type")?, 24),
      (at(b"priority")?, 4),
      (at(b"payload_type")?, 1),
      (at(b"rtx_payload_type")?, 2),
      (at(b"encode")?, 1),
      (at(b"decode")?, 1),
   ];
   let mut spans = fields.to_vec();
   spans.sort_unstable();
   if spans.windows(2).any(|pair| pair[0].0 + pair[0].1 > pair[1].0)
      || fields[..2].iter().any(|&(offset, _)| offset % 8 != 0)
      || fields[2].0 % 4 != 0
   {
      return Err(format!("Codec fields overlap or are misaligned: {fields:x?}"));
   }
   let size = spans
      .iter()
      .map(|&(offset, len)| offset + len)
      .max()
      .unwrap_or_default()
      .next_multiple_of(8);
   let serialize = list_serializer(ix, codec.start, size)?;
   Ok(CodecList {
      serialize,
      size,
      name: fields[0].0,
      kind: fields[1].0,
      priority: fields[2].0,
      encode: fields[5].0,
      decode: fields[6].0,
   })
}

/// The caller of `codec`, within [`MOST_HOPS`] calls, that reads a `Vec`
/// through its first argument and steps through it by `size`. From 2.0.101557
/// the serializers calling it store the `codecs` key as immediates.
fn list_serializer(ix: &Index<'_>, codec: usize, size: usize) -> Found<usize> {
   let mut seen = HashSet::from([codec]);
   let mut level = vec![codec];
   for _ in 0..MOST_HOPS {
      level = level
         .iter()
         .flat_map(|&func| callers(ix, func))
         .filter(|&caller| seen.insert(caller))
         .collect();
      let found = level
         .iter()
         .copied()
         .filter(|&func| reads_vec(ix, func, size))
         .collect::<Vec<_>>();
      if !found.is_empty() {
         return crate::one("codec list serializer", &found);
      }
   }
   Err(format!(
      "no caller of Codec's serializer {codec:#x} steps through a Vec by {size:#x}"
   ))
}

/// The functions calling `func`, or loading a pointer to it: Linux builds
/// call the element serializer through a pointer read once before the loop.
fn callers(ix: &Index<'_>, func: usize) -> Vec<usize> {
   let direct = ix
      .call_sites(func)
      .into_iter()
      .filter_map(|site| ix.function(site));
   let through = ix
      .image
      .pointers_to(func)
      .into_iter()
      .flat_map(|slot| ix.loaders(slot..slot + 1));
   direct.chain(through).map(|caller| caller.start).collect()
}

/// Whether `func` loads a `Vec { cap, ptr, len }`'s pointer and length through
/// its first argument and advances a pointer by `size`.
fn reads_vec(ix: &Index<'_>, func: usize, size: usize) -> bool {
   let (Some(arg), Ok(func), Ok(size)) = (ix.isa.slot_arg(0), ix.func(func), isize::try_from(size))
   else {
      return false;
   };
   // arm64 builds load the `Vec` in outlined stubs.
   let steps = func.flat_steps();
   let head = &steps[..steps.len().min(HEAD_STEPS)];
   let loads = |offset: isize| {
      head.iter().any(|step| {
         match step.op {
            Op::Load {
               base, offset: at, ..
            } => base == arg && at == offset,
            Op::LoadPair {
               base, offset: at, ..
            } => base == arg && (at == offset || at + 8 == offset),
            _ => false,
         }
      })
   };
   loads(8)
      && loads(16)
      && steps.iter().any(|step| {
         matches!(step.op, Op::Offset { reg, base, offset } if reg == base && offset == size)
            || step.writeback.is_some_and(|(_, by)| by == size)
      })
}
