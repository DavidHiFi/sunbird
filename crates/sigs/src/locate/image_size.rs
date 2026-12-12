//! The size Discord asks its media proxy to scale an image to, which the
//! `original-images` tweak drops.
//!
//! One function builds a media proxy image's query: `format=webp`,
//! `quality=lossless`, `width=W&height=H` and `animated=true`. It gets the
//! image's own size as `Option<(u32, u32)>` and asks a fit function
//! `fit(size: &Option<(u32, u32)>, bounds: &Bounds, scale: f32) -> (f64, f64)`
//! what size to draw it at. When the answer is the image's own size it leaves
//! `width` and `height` out, and the proxy sends the image as uploaded.
//!
//! The fit function has one other caller, a small wrapper that sizes an image
//! in layout. Only the builder's call is answered, by its return address.

use crate::{
   Found,
   index::{
      Index,
      Isa,
   },
};

/// x86-64 `call rel32`.
const CALL_REL32: u8 = 0xE8;
const CALL_REL32_LEN: usize = 5;

#[derive(Clone, Copy, Debug, serde::Serialize, serde::Deserialize)]
pub struct ImageSize {
   /// `fit(size: rcx, bounds: rdx, scale: xmm2) -> (xmm0, xmm1)`, where
   /// `size` is `Option<(u32, u32)>` with its tag in the first byte and the
   /// width and height at offsets 4 and 8.
   pub fit:          usize,
   /// Where the query builder's call to `fit` returns to.
   pub query_return: usize,
}

pub fn image_size(ix: &Index<'_>) -> Found<ImageSize> {
   if ix.isa != (Isa::X86_64 { win64: true }) {
      return Err("Windows x86-64 only".to_owned());
   }
   let query = ix
      .literal(b"animated=true")
      .and(&ix.literal(b"quality=lossless"))
      .and(&ix.literal(b"&height="));
   let query = query.one("media proxy query builder")?;
   let mut fits = query
      .calls_at()
      .into_iter()
      .filter(|&(_, callee)| is_fit(ix, query.start, callee))
      .collect::<Vec<(usize, usize)>>();
   fits.dedup();
   let (site, fit) = crate::one("image fit", &fits)?;
   if ix.image.read(site, 1) != Some(&[CALL_REL32][..]) {
      return Err(format!("{site:#x} is no near call"));
   }
   Ok(ImageSize {
      fit,
      query_return: site + CALL_REL32_LEN,
   })
}

/// Whether `callee` is called once from `query` and once from a small
/// wrapper that calls nothing else.
fn is_fit(ix: &Index<'_>, query: usize, callee: usize) -> bool {
   const WRAPPER_MOST: usize = 0x100;
   let sites = ix.call_sites(callee);
   if sites.len() != 2 {
      return false;
   }
   let callers = ix.funcs(sites.iter().copied());
   let others = callers
      .iter()
      .filter(|func| func.start != query)
      .collect::<Vec<_>>();
   let [wrapper] = others.as_slice() else {
      return false;
   };
   wrapper.size() < WRAPPER_MOST && wrapper.calls() == [callee]
}
