//! Mana's `BackdropBlurred` render effect, which blurs what the window drew
//! behind its child before drawing the child, and the `into_any_element` that
//! erases it.
//!
//! Its type name is loaded only by the panic `Drawable::request_layout`
//! raises when an element is laid out twice. That method's `ElementObject`
//! vtable, reached through the slot pointing at it (or at the one-jump thunk
//! in front of it), is what `into_any_element` stores beside the arena box.

use crate::{
   Found,
   index::{
      Index,
      Isa,
   },
   only,
};

const NAME: &[u8] = b"mana_gpui::components::render_effects::BackdropBlurred";

/// Bytes in a `BackdropBlurred`: its child `AnyElement` (`0x20`), corner
/// radii (`0x20`), the blur's sigma (`0x30`) and two scales of `1.0`
/// (`0x34`), as `BackdropBlurred::new` writes them.
pub const BACKDROP_BLURRED: usize = 0x40;

/// `ElementObject` vtable slots: drop, size, align, `inner_element`,
/// `request_layout`.
const SIZE_SLOT: usize = 8;
const ALIGN_SLOT: usize = 16;
const INNER_SLOT: usize = 24;
const REQUEST_LAYOUT_SLOT: usize = 32;

/// `<BackdropBlurred as IntoElement>::into_any_element(sret, &mut blurred)`.
#[derive(
   Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, serde::Serialize, serde::Deserialize,
)]
pub struct BackdropBlur {
   pub into_any: usize,
}

/// Discord's `BackdropBlurred::into_any_element`, refused unless its element
/// is the [`BACKDROP_BLURRED`] bytes this runtime builds.
pub fn backdrop_blur(ix: &Index<'_>) -> Found<BackdropBlur> {
   let mut found = Vec::new();
   for name in ix.text(NAME) {
      for panic in ix.loaders(name..name + 1).iter() {
         for site in ix.call_sites(panic.start) {
            let Some(request_layout) = ix.image.function_containing(site) else {
               continue;
            };
            for vtable in vtables(ix, request_layout) {
               for func in ix.loaders(vtable..vtable + 1).iter() {
                  if func.size() < 0x200 {
                     found.push(BackdropBlur {
                        into_any: func.start,
                     });
                  }
               }
            }
         }
      }
   }
   found.sort_unstable();
   found.dedup();
   // The public `into_any_element` checks the thread's arena and calls an
   // inner copy that also stores the vtable: keep the one no other calls.
   let inner = |blur: &BackdropBlur| {
      ix.call_sites(blur.into_any).into_iter().any(|site| {
         ix.image.function_containing(site).is_some_and(|caller| {
            caller != blur.into_any && found.iter().any(|other| other.into_any == caller)
         })
      })
   };
   let outer = found.iter().copied().filter(|blur| !inner(blur)).collect();
   only(outer, "BackdropBlurred::into_any_element")
}

/// The `Drawable<BackdropBlurred>` vtables whose `request_layout` slot holds
/// `request_layout` or a lone `jmp request_layout` thunk.
fn vtables(ix: &Index<'_>, request_layout: usize) -> Vec<usize> {
   std::iter::once(request_layout)
      .chain(jump_thunks(ix, request_layout))
      .flat_map(|entry| ix.image.pointers_to(entry))
      .filter_map(|slot| slot.checked_sub(REQUEST_LAYOUT_SLOT))
      .filter(|&vtable| is_drawable(ix, vtable))
      .collect()
}

/// The 16-byte aligned `jmp target` thunks. Leaf thunks have no unwind entry,
/// so the index's call table never decodes them.
fn jump_thunks(ix: &Index<'_>, target: usize) -> Vec<usize> {
   if !matches!(ix.isa, Isa::X86_64 { .. }) {
      return Vec::new();
   }
   let mut found = Vec::new();
   for segment in ix
      .image
      .segments
      .iter()
      .filter(|segment| segment.executable)
   {
      let bytes = &segment.bytes[..];
      let first = segment.addr.next_multiple_of(16) - segment.addr;
      for at in (first..bytes.len().saturating_sub(5)).step_by(16) {
         if bytes[at] != 0xE9 {
            continue;
         }
         let rel = i32::from_le_bytes([bytes[at + 1], bytes[at + 2], bytes[at + 3], bytes[at + 4]]);
         let site = segment.addr + at;
         if (site + 5).checked_add_signed(rel as isize) == Some(target) {
            found.push(site);
         }
      }
   }
   found
}

/// Whether `vtable` is a sized, aligned `ElementObject` vtable whose
/// `inner_element` hands out the element at an offset that leaves exactly
/// [`BACKDROP_BLURRED`] bytes to the end of the `Drawable`.
fn is_drawable(ix: &Index<'_>, vtable: usize) -> bool {
   let word = |slot| ix.image.read_usize(vtable + slot);
   let (Some(drop), Some(size), Some(align), Some(inner)) =
      (word(0), word(SIZE_SLOT), word(ALIGN_SLOT), word(INNER_SLOT))
   else {
      return false;
   };
   ix.image.is_code(drop)
      && align.is_power_of_two()
      && align <= 16
      && inner_offset(ix, inner)
         .is_some_and(|offset| size.checked_sub(offset) == Some(BACKDROP_BLURRED))
}

/// `off` from `inner_element`'s opening `lea rax, [rcx + off]`.
fn inner_offset(ix: &Index<'_>, inner: usize) -> Option<usize> {
   let bytes = ix.image.read(inner, 7)?;
   match bytes {
      [0x48, 0x8D, 0x41, off, ..] => Some(usize::from(*off)),
      [0x48, 0x8D, 0x81, a, b, c, d] => usize::try_from(u32::from_le_bytes([*a, *b, *c, *d])).ok(),
      _ => None,
   }
}
