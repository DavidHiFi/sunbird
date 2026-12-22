//! Field offsets and enum discriminants from Discord's compact `Debug`
//! impls, for types it stopped serializing.
//!
//! 2.0.101368 derives `Debug` through one helper per shape. A struct's impl
//! passes the type and field names as one space-separated string, its length,
//! and an array of `(&field, vtable)` pairs in field order, the last one
//! through a stack slot:
//!
//! ```text
//! lea r9, [rsp + values]
//! lea r10, [self + offset]; mov [r9 + 16 * n], r10
//! lea r10, [rip + vtable];  mov [r9 + 16 * n + 8], r10
//! lea rdx, [rip + "MediaItem kind index .."]; mov r8d, len; call debug_struct
//! ```
//!
//! A fieldless enum's impl indexes a byte table of name offsets with its
//! discriminant and passes the space-separated names along.

use crate::{
   Found,
   index::{
      Index,
      Op,
      Reg,
      Step,
      Value,
      op,
   },
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Val {
   Unknown,
   /// `&Self`.
   This,
   Field(usize),
   Addr(usize),
   Stack(isize),
   Imm(u64),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DebugField {
   pub name:   String,
   pub offset: usize,
   /// The field type's `Debug` vtable.
   pub vtable: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DebugStruct {
   pub fields: Vec<DebugField>,
}

impl DebugStruct {
   fn field(&self, name: &str) -> Found<&DebugField> {
      self
         .fields
         .iter()
         .find(|field| field.name == name)
         .ok_or_else(|| format!("Debug impl names no field {name}"))
   }

   pub fn offset(&self, name: &str) -> Found<usize> {
      self.field(name).map(|field| field.offset)
   }

   pub fn vtable(&self, name: &str) -> Found<usize> {
      self.field(name).map(|field| field.vtable)
   }
}

/// Register values and every 8-byte store into the frame, by frame offset.
struct Trace {
   regs:  [Val; 32],
   stack: Vec<(isize, Val)>,
}

impl Trace {
   fn new(ix: &Index<'_>) -> Self {
      let mut regs = [Val::Unknown; 32];
      if let Some(this) = ix.isa.arg(0) {
         regs[usize::from(this)] = Val::This;
      }
      regs[usize::from(ix.isa.sp())] = Val::Stack(0);
      Self {
         regs,
         stack: Vec::new(),
      }
   }

   fn get(&self, reg: Reg) -> Val {
      self.regs.get(usize::from(reg)).copied().unwrap_or(Val::Unknown)
   }

   fn set(&mut self, reg: Reg, val: Val) {
      if let Some(slot) = self.regs.get_mut(usize::from(reg)) {
         *slot = val;
      }
   }

   fn at(&self, offset: isize) -> Val {
      self
         .stack
         .iter()
         .rev()
         .find(|&&(at, _)| at == offset)
         .map_or(Val::Unknown, |&(_, val)| val)
   }

   fn store(&mut self, base: Reg, offset: isize, val: Val) {
      if let Val::Stack(slot) = self.get(base) {
         self.stack.push((slot + offset, val));
      }
   }

   fn step(&mut self, step: &Step, deref_this: bool) {
      // Stores read registers as they were before the step.
      match step.op {
         Op::Store {
            value,
            base,
            offset,
            size: 8,
         } => {
            let val = match value {
               Value::Reg(reg) => self.get(reg),
               Value::Imm(imm) => Val::Imm(imm),
            };
            self.store(base, offset, val);
         },
         Op::StorePair {
            values,
            base,
            offset,
            size: 8,
         } => {
            let vals = values.map(|reg| self.get(reg));
            self.store(base, offset, vals[0]);
            self.store(base, offset + 8, vals[1]);
         },
         _ => {},
      }
      let before = self.regs;
      let old = |reg: Reg| before.get(usize::from(reg)).copied().unwrap_or(Val::Unknown);
      for reg in 0..32u8 {
         if step.writes & (1 << reg) != 0 {
            self.set(reg, Val::Unknown);
         }
      }
      match step.op {
         // `<&T as Debug>::fmt` inlined: the impl first reads `&T` out of
         // its `&&T`.
         Op::Load {
            reg,
            base,
            offset: 0,
            size: 8,
         } if deref_this && old(base) == Val::This => self.set(reg, Val::This),
         Op::Load {
            reg,
            base,
            offset,
            size: 8,
         } => {
            if let Val::Stack(slot) = old(base) {
               let val = self.at(slot + offset);
               self.set(reg, val);
            }
         },
         Op::Offset { reg, base, offset } => {
            let val = match old(base) {
               Val::This => usize::try_from(offset).map_or(Val::Unknown, Val::Field),
               Val::Field(at) => at.checked_add_signed(offset).map_or(Val::Unknown, Val::Field),
               Val::Stack(at) => Val::Stack(at + offset),
               _ => Val::Unknown,
            };
            self.set(reg, val);
         },
         Op::Addr { reg, target } => self.set(reg, Val::Addr(target)),
         Op::Imm { reg, value } => self.set(reg, Val::Imm(value)),
         Op::Move { dst, src } => self.set(dst, old(src)),
         _ => {},
      }
      if let Some((reg, by)) = step.writeback
         && let Val::Stack(at) = old(reg)
      {
         self.set(reg, Val::Stack(at + by));
      }
   }
}

/// The names string's words and where each starts in it.
fn words(names: &[u8]) -> Vec<(usize, &[u8])> {
   let mut out = Vec::new();
   let mut start = 0;
   for (at, word) in names.split(|&b| b == b' ').map(|word| {
      let at = start;
      start += word.len() + 1;
      (at, word)
   }) {
      if !word.is_empty() {
         out.push((at, word));
      }
   }
   out
}

/// `name`'s fields as each of its compact `Debug` impls lays them out.
///
/// The copies must agree on names, offsets and each field vtable's size and
/// alignment: on 2.0.101321 the same impl is duplicated per codegen unit,
/// so its vtables (and duplicated drop/`fmt` functions) sit at different
/// addresses in every copy while those agree. The first copy stands for
/// all; its vtables are the ones downstream checks read.
pub fn struct_fields(ix: &Index<'_>, name: &[u8]) -> Found<DebugStruct> {
   let mut needle = name.to_vec();
   needle.push(b' ');
   let mut found = Vec::new();
   for hit in ix.text(&needle) {
      for (site, _) in ix.loads_of(hit..hit + 1) {
         let Some(func) = ix.function(site) else {
            continue;
         };
         if let Some(layout) = decode_struct(ix, &func.steps(), hit) {
            found.push(layout);
         }
      }
   }
   match found.as_slice() {
      [first, rest @ ..]
         if rest.iter().all(|layout| same_layout(ix, layout, first)) =>
      {
         Ok(first.clone())
      },
      [] => {
         Err(format!(
            "no {} Debug impl",
            String::from_utf8_lossy(name)
         ))
      },
      _ => {
         Err(format!(
            "{} {} Debug impls disagree",
            found.len(),
            String::from_utf8_lossy(name)
         ))
      },
   }
}

/// A `Debug` vtable's size and alignment words, the second and third
/// pointers a `Debug` vtable (`drop`, size, align, `fmt`) carries.
fn vtable_shape(ix: &Index<'_>, vtable: usize) -> Option<(usize, usize)> {
   let width = ix.image.pointer_width;
   Some((
      ix.image.read_usize(vtable + width)?,
      ix.image.read_usize(vtable + 2 * width)?,
   ))
}

/// Whether two decoded layouts are the same layout: same field names at
/// the same offsets, with vtables of the same size and alignment (an
/// unreadable vtable must match by address instead). Duplicated impls
/// pass this even though every vtable address differs.
fn same_layout(ix: &Index<'_>, a: &DebugStruct, b: &DebugStruct) -> bool {
   a.fields.len() == b.fields.len()
      && a.fields.iter().zip(&b.fields).all(|(x, y)| {
         x.name == y.name
            && x.offset == y.offset
            && match (vtable_shape(ix, x.vtable), vtable_shape(ix, y.vtable)) {
               (Some(shape_x), Some(shape_y)) => shape_x == shape_y,
               _ => x.vtable == y.vtable,
            }
      })
}

/// Whether two `Debug` vtables are one type's.
///
/// Duplicated vtables sit at different addresses with duplicated `fmt`
/// functions for local types, so this compares size and alignment and,
/// where the `fmt` is shared, the `fmt` itself. Equal addresses match.
pub fn vtable_same(ix: &Index<'_>, a: usize, b: usize) -> bool {
   a == b
      || (vtable_shape(ix, a).is_some_and(|shape| Some(shape) == vtable_shape(ix, b))
         && vtable_fmt(ix, a).is_ok_and(|fmt| Some(fmt) == vtable_fmt(ix, b).ok()))
}

/// Whether `vtable` is a `&String`'s `Debug` vtable.
///
/// As `GifFavorite.gif_src` is on 2.0.101321: one pointer wide with no
/// drop, whose `fmt` dereferences the pointer and prints the pointee
/// `String`'s bytes, tail-jumping to the same writer `string_vtable`'s
/// `fmt` tail-jumps to.
pub fn string_ref(ix: &Index<'_>, vtable: usize, string_vtable: usize) -> bool {
   let width = ix.image.pointer_width;
   vtable_shape(ix, vtable) == Some((width, width))
      && ix.image.read_usize(vtable) == Some(0)
      && vtable_fmt(ix, string_vtable).is_ok_and(|string_fmt| {
         let write = head_at(ix, string_fmt, 8)
            .iter()
            .find_map(|step| if let Op::Jump(target) = step.op { Some(target) } else { None });
         let Some(write) = write else {
            return false;
         };
         let Ok(fmt) = vtable_fmt(ix, vtable) else {
            return false;
         };
         let steps = head_at(ix, fmt, 8);
         let mut loads = steps.iter().filter_map(|step| match step.op {
            Op::Load { reg, base, offset, size } => Some((reg, base, offset, size)),
            _ => None,
         });
         let next = loads.by_ref();
         matches!(
            (next.next(), next.next(), next.next()),
            (
               Some((pointed, base, 0, size)),
               Some((_, at_ptr, ptr_at, _)),
               Some((_, at_len, len_at, _)),
            ) if Some(base) == ix.isa.arg(0)
               && at_ptr == pointed
               && at_len == pointed
               && size == u8::try_from(width).unwrap_or(0)
               && ptr_at == isize::try_from(width).unwrap_or(-1)
               && len_at == isize::try_from(2 * width).unwrap_or(-1)
         ) && steps.iter().any(|step| step.op == Op::Jump(write))
      })
}

fn decode_struct(ix: &Index<'_>, steps: &[Step], names_at: usize) -> Option<DebugStruct> {
   let (len_reg, values_reg) = (ix.isa.arg(2)?, ix.isa.arg(3)?);
   let mut trace = Trace::new(ix);
   let mut named = false;
   for step in steps {
      if named && matches!(step.op, Op::Call(_) | Op::Jump(_)) {
         return fields_at(ix, &trace, names_at, len_reg, values_reg);
      }
      if matches!(step.op, Op::Addr { target, .. } if target == names_at) {
         named = true;
      }
      let deref = !trace.regs.iter().any(|val| matches!(val, Val::Field(_)));
      trace.step(step, deref);
   }
   None
}

fn fields_at(
   ix: &Index<'_>,
   trace: &Trace,
   names_at: usize,
   len_reg: Reg,
   values_reg: Reg,
) -> Option<DebugStruct> {
   let Val::Imm(len) = trace.get(len_reg) else {
      return None;
   };
   let Val::Stack(values) = trace.get(values_reg) else {
      return None;
   };
   let names = ix.image.read(names_at, usize::try_from(len).ok()?)?;
   let mut fields = Vec::new();
   for (n, &(_, word)) in words(names).iter().skip(1).enumerate() {
      let pair = values + 16 * isize::try_from(n).ok()?;
      let field = |val| {
         match val {
            Val::Field(at) => Some(at),
            Val::This => Some(0),
            _ => None,
         }
      };
      let offset = match trace.at(pair) {
         // The last field goes as `&&field`.
         Val::Stack(slot) => field(trace.at(slot))?,
         val => field(val)?,
      };
      let Val::Addr(vtable) = trace.at(pair + 8) else {
         return None;
      };
      fields.push(DebugField {
         name: String::from_utf8(word.to_vec()).ok()?,
         offset,
         vtable,
      });
   }
   (!fields.is_empty()).then_some(DebugStruct { fields })
}

/// The `fmt` a `Debug` vtable points at.
pub fn vtable_fmt(ix: &Index<'_>, vtable: usize) -> Found<usize> {
   let width = ix.image.pointer_width;
   ix.image
      .read_usize(vtable + 3 * width)
      .ok_or_else(|| format!("Debug vtable {vtable:#x} is unreadable"))
}

/// The first instructions at `start`, whether or not unwind data names it
/// (leaf `fmt`s have none).
fn head_at(ix: &Index<'_>, start: usize, count: usize) -> Vec<Step> {
   ix.func(start).map_or_else(
      |_| op::decode_head(ix.image, ix.isa, start, start + 0x100, count),
      |func| func.head(count),
   )
}

/// `variant`'s discriminant, from the fieldless enum `Debug` `fmt` at `fmt`.
pub fn enum_variant(ix: &Index<'_>, fmt: usize, variant: &[u8]) -> Found<u64> {
   let len_reg = ix.isa.arg(2).ok_or("ISA has no arg2 register")?;
   let steps = head_at(ix, fmt, 16);
   let mut addrs = Vec::new();
   let mut len = None;
   for step in &steps {
      match step.op {
         Op::Addr { target, .. } => addrs.push(target),
         Op::Imm { reg, value } if reg == len_reg => len = Some(value),
         _ => {},
      }
      if matches!(step.op, Op::Call(_) | Op::Jump(_)) {
         break;
      }
   }
   let len = len
      .and_then(|len| usize::try_from(len).ok())
      .ok_or_else(|| format!("enum Debug at {fmt:#x} passes no names length"))?;
   let printable = |at: usize| {
      ix.image
         .read(at, len)
         .filter(|bytes| bytes.iter().all(|&b| b == b' ' || b.is_ascii_alphanumeric() || b == b'_'))
   };
   let (names_at, names) = addrs
      .iter()
      .find_map(|&at| Some((at, printable(at)?)))
      .ok_or_else(|| format!("enum Debug at {fmt:#x} loads no names"))?;
   let words = words(names);
   let start = words
      .iter()
      .find(|&&(_, word)| word == variant)
      .map(|&(start, _)| start)
      .ok_or_else(|| format!("enum Debug at {fmt:#x} names no {}", String::from_utf8_lossy(variant)))?;
   let table = addrs
      .iter()
      .copied()
      .find(|&at| at != names_at)
      .ok_or_else(|| format!("enum Debug at {fmt:#x} has no name table"))?;
   let entries = ix
      .image
      .read(table, words.len())
      .ok_or_else(|| format!("enum Debug name table {table:#x} is unreadable"))?;
   let hits = entries
      .iter()
      .enumerate()
      .filter(|&(_, &at)| usize::from(at) == start)
      .map(|(n, _)| n as u64)
      .collect::<Vec<_>>();
   match hits[..] {
      [disc] => Ok(disc),
      _ => {
         Err(format!(
            "enum Debug at {fmt:#x} maps {} to {hits:?}",
            String::from_utf8_lossy(variant)
         ))
      },
   }
}

/// Whether the `Option<T>` `Debug` `fmt` at `fmt` tests its first word for
/// `u64::MAX`, the niche of a `T` that starts with a `String`.
pub fn none_is_max(ix: &Index<'_>, fmt: usize) -> bool {
   let arg0 = ix.isa.arg(0);
   let steps = head_at(ix, fmt, 12);
   steps.iter().enumerate().any(|(n, step)| {
      match step.op {
         Op::CmpMem {
            base,
            offset: 0,
            size: 8,
            value: u64::MAX,
         } => Some(base) == arg0,
         Op::Load {
            reg,
            base,
            offset: 0,
            size: 8,
         } if Some(base) == arg0 => {
            steps[n + 1..].iter().take(3).any(|next| {
               matches!(next.op, Op::Cmp { reg: compared, value: u64::MAX } if compared == reg)
            })
         },
         _ => false,
      }
   })
}

/// Whether the `Debug` `fmt` at `fmt` is `Option<String>`'s, which tells
/// `None` by the capacity niche `isize::MIN`: a `movabs` of it, or a compare
/// against it.
pub fn none_is_min_cap(ix: &Index<'_>, fmt: usize) -> bool {
   const NICHE: u64 = 1 << 63;
   head_at(ix, fmt, 16).iter().any(|step| {
      matches!(step.op,
         Op::Imm { value: NICHE, .. } | Op::Cmp { value: NICHE, .. } | Op::CmpMem { value: NICHE, .. })
   })
}

#[cfg(test)]
mod tests {
   use super::words;

   #[test]
   fn words_keep_their_starts() {
      assert_eq!(words(b"Image Video EmbedImage"), vec![
         (0, &b"Image"[..]),
         (6, &b"Video"[..]),
         (12, &b"EmbedImage"[..]),
      ]);
      assert_eq!(words(b""), Vec::<(usize, &[u8])>::new());
   }
}
