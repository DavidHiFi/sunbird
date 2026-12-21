//! The codec list a voice connection advertises, for `stream-codecs` holds.
//!
//! Discord turns its `Vec<Codec>` into JSON through one function. The detour
//! hands it a copy of the list's bytes instead, reordered, with priorities and
//! encode flags replaced. Discord's own list never changes, and the copy owns
//! nothing: its strings stay the list's, which outlives the call.

use std::{
   ffi::c_void,
   panic::{
      self,
      AssertUnwindSafe,
   },
   ptr,
   slice,
   str,
   sync::OnceLock,
};

use phoenix_hook::image::Image;
use phoenix_runtime::codecs::{
   self,
   Codec,
};
use phoenix_sigs::locate::codecs::CodecList;

use crate::discord::RawVec;

/// `fn(out, &Vec<Codec>) -> out`, in x86 order.
type SerializeFn = unsafe extern "C" fn(*mut c_void, *const RawVec) -> *mut c_void;

/// Discord advertises about a dozen.
const MOST_CODECS: usize = 64;
const MOST_NAME: usize = 64;

static HOOKED: OnceLock<(SerializeFn, CodecList)> = OnceLock::new();

pub fn install(image: &Image<'static>, ix: &crate::located::LazyIndex<'_>) {
   let found = match crate::located::get("codecs::codec_list", || {
      phoenix_sigs::locate::codecs::codec_list(ix)
   }) {
      Ok(found) => found,
      Err(err) => {
         log::warn!("stream codecs: {err}");
         return;
      },
   };
   // SAFETY: runs before Discord's threads, and `serialize` takes the list
   // serializer's arguments in x86 order.
   let hooked = unsafe {
      crate::hook_sret::<SerializeFn>(
         image,
         found.serialize,
         serialize as *const () as usize,
         "codec list",
      )
   };
   let Some(original) = hooked else {
      return;
   };
   let _ = HOOKED.set((original, found));
   codecs::ready();
   log::info!("stream codecs: hooked the codec list @ {:#x}", found.serialize);
}

unsafe extern "C" fn serialize(out: *mut c_void, list: *const RawVec) -> *mut c_void {
   let (original, at) = HOOKED.wait();
   // SAFETY: Discord passes its live list, which no one changes while it
   // serializes.
   let copy = panic::catch_unwind(AssertUnwindSafe(|| unsafe { rewrite(at, &*list) }))
      .ok()
      .flatten();
   let Some((mut words, len)) = copy else {
      // SAFETY: Discord's own arguments.
      return unsafe { original(out, list) };
   };
   let copied = RawVec {
      cap: len,
      ptr: words.as_mut_ptr().cast(),
      len,
   };
   // SAFETY: `copied` holds `len` codecs laid out as Discord's, which the
   // serializer only reads.
   unsafe { original(out, &raw const copied) }
}

/// The list's bytes as the held preferences pick them, in words, and how many
/// codecs they hold, or `None` to send Discord's own list.
///
/// # Safety
///
/// `list` is Discord's live `Vec<Codec>`, laid out as `at` says.
unsafe fn rewrite(at: &CodecList, list: &RawVec) -> Option<(Vec<u64>, usize)> {
   if list.ptr.is_null() || list.len > MOST_CODECS || !at.size.is_multiple_of(8) {
      return None;
   }
   // SAFETY: the list holds `len` codecs of `size` bytes.
   let bytes = unsafe { slice::from_raw_parts(list.ptr, list.len * at.size) };
   let views = bytes
      .chunks_exact(at.size)
      // SAFETY: each chunk is one live codec.
      .map(|codec| unsafe { view(at, codec) })
      .collect::<Option<Vec<_>>>()?;
   let picks = codecs::select(&views)?;
   log::info!(
      "stream codecs: advertising {}",
      picks
         .iter()
         .map(|pick| format!("{} {}", views[pick.index].name, pick.priority))
         .collect::<Vec<_>>()
         .join(", ")
   );
   let mut words = vec![0_u64; picks.len() * at.size / 8];
   let out = words.as_mut_ptr().cast::<u8>();
   for (slot, pick) in picks.iter().enumerate() {
      let codec = &bytes[pick.index * at.size..][..at.size];
      // SAFETY: `words` has room for `picks.len()` codecs, and the fields sit
      // inside one.
      unsafe {
         let to = out.add(slot * at.size);
         ptr::copy_nonoverlapping(codec.as_ptr(), to, at.size);
         to.add(at.priority)
            .cast::<u32>()
            .write_unaligned(pick.priority);
         to.add(at.encode).write(pick.encode.map_or(2, u8::from));
      }
   }
   Some((words, picks.len()))
}

/// # Safety
///
/// `codec` is one live codec laid out as `at` says.
unsafe fn view<'a>(at: &CodecList, codec: &'a [u8]) -> Option<Codec<'a>> {
   let word = |offset: usize| {
      Some(usize::from_ne_bytes(
         codec.get(offset..offset + 8)?.try_into().ok()?,
      ))
   };
   let text = |offset: usize| -> Option<&'a str> {
      let (data, len) = (word(offset + 8)?, word(offset + 16)?);
      if data == 0 || len > MOST_NAME {
         return None;
      }
      // SAFETY: a live `String`'s buffer, owned by the codec.
      str::from_utf8(unsafe { slice::from_raw_parts(data as *const u8, len) }).ok()
   };
   let flag = |offset: usize| {
      match codec.get(offset)? {
         0 => Some(Some(false)),
         1 => Some(Some(true)),
         2 => Some(None),
         _ => None,
      }
   };
   Some(Codec {
      name:     text(at.name)?,
      kind:     text(at.kind)?,
      encode:   flag(at.encode)?,
      decode:   flag(at.decode)?,
      priority: u32::from_ne_bytes(codec.get(at.priority..at.priority + 4)?.try_into().ok()?),
   })
}
