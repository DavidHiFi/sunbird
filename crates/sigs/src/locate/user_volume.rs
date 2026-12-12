//! Per-user voice volume, which the `volume-boost` tweak takes past 200%.
//!
//! The context menu's User Volume item builds a slider of perceptual
//! positions (0 to 200) and turns a position into an amplitude with Discord's
//! curve, 200 being about 2x. The user setter caps the amplitude at 200 before
//! it saves it to the synced settings and sends it to the media engine, which
//! caps a participant's gain at 2.0 again. The engine multiplies that gain by a
//! per-participant source gain (capped at 10x), which Discord never sends, so
//! a boost goes out as 200 plus a source gain through the media connection's
//! `set_user_source_gain`. The engine runs in Discord's process, or in the
//! Media Engine helper behind a proxy connection for those enrolled in that
//! experiment, and each connection has its own vtable.

use crate::{
   Found,
   index::{
      Func,
      Index,
      Isa,
      Op,
      Step,
      op,
   },
};

/// `200.0_f32`, the slider's top position and the setter's amplitude cap.
const CAP_F32: u64 = 0x4348_0000;
/// `200.0_f64`, the position cap the amplitude-to-position wrapper passes.
const CAP_F64: u64 = 0x4069_0000_0000_0000;
/// `movss xmm?, [rip + d]` with the addressing byte of `xmm1` (System V) and
/// `xmm2` (Win64), where each ABI passes the slider's maximum.
const MOVSS_RIP: [u8; 3] = [0xF3, 0x0F, 0x10];
const MODRM_XMM1_RIP: u8 = 0x0D;
const MODRM_XMM2_RIP: u8 = 0x15;
/// Steps from x86's maximum load to the slider's call.
const X86_MAX_REACH: usize = 3;
/// Steps the menu may put between the getter's call and the wrapper's, like a
/// `nop` or the argument's move.
const WRAPPER_REACH: usize = 3;
/// The amplitude-to-position wrapper's size at most: a thunk elsewhere, and
/// 0x6e bytes on Windows Discord 2.0 builds, which inline its curve.
const WRAPPER_MAX: usize = 0x80;
/// `fmov s1, w8`, how the slider's outlined call passes its maximum.
const FMOV_S1_W8: u32 = 0x1E27_0101;
/// Instructions from an inline `fmov s1, w8` to the slider's call.
const INLINE_MAX_REACH: usize = 4;
/// `movk x8, #0x8000, lsl #48`, the niche bit of a `ConnectionRequest` tag.
const MOVK_X8_NICHE: u32 = 0xF2F0_0008;
const NICHE: u64 = 1 << 63;
/// Instructions from a proxy method's entry to its tag.
const PROXY_HEAD: usize = 40;
/// `100.0_f32`, which the in-process engine divides the volume by.
const HUNDRED_F32: u64 = 0x42C8_0000;
/// Instructions of the in-process engine's volume clamp.
const CLAMP_HEAD: usize = 24;
/// The in-process `connect_user`'s size: 0x25c on macOS, which keeps its body
/// out of line, and 0x1540 on Linux and 0xf84 on Windows, which inline it.
const CONNECT_MAX: usize = 0x2000;
/// Instructions of an outlined stub ahead of its niche `movk`, which Linux
/// schedules after the stub's argument moves.
const NICHE_STUB_REACH: usize = 4;
/// Bytes of the in-process `set_user_source_gain` thunk.
const GAIN_THUNK_MAX: usize = 0x20;

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct UserVolume {
   /// The User Volume and Stream Volume menu item's builder, taking an sret
   /// slot, the user and whether it is Stream Volume.
   pub menu:        usize,
   /// The slider constructor, taking an sret slot and its minimum, maximum
   /// and value as the first three floats.
   pub slider:      usize,
   /// The bounds of the item's function that calls [`Self::slider`], which
   /// the constructor returns into (through an outlined stub on arm64).
   pub builder:     (usize, usize),
   /// `get(store, user) -> f32`, a user's stored amplitude.
   pub get:         usize,
   /// `set(store, _, user, amplitude)`, which caps, saves and sends it.
   pub set:         usize,
   /// The in-process engine's connection, then the helper's proxy. Windows
   /// Discord 2.0 builds link no engine into the main program, so there they
   /// hold the proxy alone.
   pub connections: Vec<Connection>,
}

/// A media connection's vtable slots, each method taking `&self`, the user id
/// as `&str`, and the volume or gain as its one float.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Connection {
   /// `connect_user(self, user, ssrc, video: &[u32], _: bool, volume)`.
   pub connect_slot: usize,
   /// `set_user_volume(self, user, volume)`.
   pub volume_slot:  usize,
   /// `set_user_source_gain(self, user, gain)`, called directly.
   pub source_gain:  usize,
}

pub fn user_volume(ix: &Index<'_>) -> Found<UserVolume> {
   // A neighbouring function loads the same pooled strings, and only the
   // item builds the slider.
   let items = ix
      .literal(b"User Volume")
      .and(&ix.literal(b"Stream Volume"))
      .iter()
      .filter_map(|menu| {
         let (slider, builder) = slider(ix, menu).ok()?;
         Some((menu.start, slider, builder, getter(ix, menu).ok()?))
      })
      .collect::<Vec<_>>();
   let (menu, slider, builder, get) = crate::one("user volume menu item", &items)?;
   Ok(UserVolume {
      menu,
      slider,
      builder,
      get,
      set: setter(ix)?,
      connections: connections(ix)?,
   })
}

/// The constructor behind the menu item's one 200.0 maximum, and the
/// function that calls it. arm64 builds it with a `movz` passed on by an
/// outlined `fmov s1, w8; …; b ctor` called right after it (macOS, Linux) or
/// by an inline `fmov s1, w8` ahead of the call (Windows, which outlines
/// nothing). x86 loads it from a constant into the maximum's register.
fn slider(ix: &Index<'_>, menu: &Func<'_>) -> Found<(usize, (usize, usize))> {
   let mut found = Vec::new();
   for callee in menu.calls() {
      let Ok(builder) = ix.func(callee) else {
         continue;
      };
      let steps = builder.steps();
      for at in 0..steps.len() {
         let ctor = match ix.isa {
            Isa::Aarch64 => arm64_ctor(ix, &steps, at),
            _ => x86_ctor(ix, &steps, at),
         };
         if let Some(ctor) = ctor
            && !found.contains(&(ctor, (builder.start, builder.end)))
         {
            found.push((ctor, (builder.start, builder.end)));
         }
      }
   }
   crate::one("user volume slider", &found)
}

fn arm64_ctor(ix: &Index<'_>, steps: &[Step], at: usize) -> Option<usize> {
   if !matches!(steps[at].op, Op::Imm {
      reg:   8,
      value: CAP_F32,
   }) {
      return None;
   }
   match steps.get(at + 1) {
      Some(Step {
         op: Op::Call(stub), ..
      }) => outlined_max(ix, *stub),
      Some(fmov) if ix.image.read_u32(fmov.at) == Some(FMOV_S1_W8) => {
         first_call(&steps[at + 2..], INLINE_MAX_REACH)
      },
      _ => None,
   }
}

fn x86_ctor(ix: &Index<'_>, steps: &[Step], at: usize) -> Option<usize> {
   let load = &steps[at];
   let modrm = match ix.isa {
      Isa::X86_64 { win64: true } => MODRM_XMM2_RIP,
      _ => MODRM_XMM1_RIP,
   };
   let bytes = ix.image.read(load.at, 4)?;
   if bytes[..3] != MOVSS_RIP || bytes[3] != modrm || constant(ix, load, 4) != Some(CAP_F32) {
      return None;
   }
   first_call(&steps[at + 1..], X86_MAX_REACH)
}

/// The target of the first call among the first `reach` steps.
fn first_call(steps: &[Step], reach: usize) -> Option<usize> {
   steps.iter().take(reach).find_map(|step| {
      match step.op {
         Op::Call(target) => Some(target),
         _ => None,
      }
   })
}

/// The constant `step` puts in a register: an immediate, or on x86 the
/// `width` bytes its rip-relative load reads.
fn constant(ix: &Index<'_>, step: &Step, width: usize) -> Option<u64> {
   match step.op {
      Op::Imm { value, .. } => Some(value),
      Op::Global {
         target,
         store: false,
      } if !matches!(ix.isa, Isa::Aarch64) => {
         let mut word = [0; 8];
         word.get_mut(..width)?.copy_from_slice(ix.image.read(target, width)?);
         Some(u64::from_le_bytes(word))
      },
      _ => None,
   }
}

/// The jump target of an outlined stub that opens with `fmov s1, w8`.
fn outlined_max(ix: &Index<'_>, stub: usize) -> Option<usize> {
   if ix.image.read_u32(stub)? != FMOV_S1_W8 {
      return None;
   }
   let stub = ix.func(stub).ok()?;
   if stub.size() > 0x20 {
      return None;
   }
   stub.steps().iter().find_map(|step| {
      match step.op {
         Op::Jump(target) if !(stub.start..stub.end).contains(&target) => Some(target),
         _ => None,
      }
   })
}

/// The getter whose call leads into the wrapper that turns its amplitude into
/// a position with a 200.0 cap: the menu calls the stream getter on the other
/// branch.
fn getter(ix: &Index<'_>, menu: &Func<'_>) -> Found<usize> {
   let steps = menu.steps();
   let mut found = Vec::new();
   for (at, step) in steps.iter().enumerate() {
      let Op::Call(get) = step.op else {
         continue;
      };
      let Some(wrapper) = steps[at + 1..]
         .iter()
         .take(WRAPPER_REACH + 1)
         .find(|step| matches!(step.op, Op::Call(_) | Op::Jump(_) | Op::Branch(_) | Op::Ret))
         .and_then(|step| {
            match step.op {
               Op::Call(wrapper) => Some(wrapper),
               _ => None,
            }
         })
      else {
         continue;
      };
      let Ok(wrapper) = ix.func(wrapper) else {
         continue;
      };
      if wrapper.size() > WRAPPER_MAX {
         continue;
      }
      let caps = wrapper
         .steps()
         .iter()
         .filter(|step| constant(ix, step, 8) == Some(CAP_F64))
         .count();
      if caps == 1 && !found.contains(&get) {
         found.push(get);
      }
   }
   crate::one("user volume getter", &found)
}

/// The user setter, the one function that caps at 200.0 and forwards the
/// volume tagged `"user"`. Linux inlines the getter into the setter's caller
/// that calls both on macOS and Windows, so the setter is found by its tag.
fn setter(ix: &Index<'_>) -> Found<usize> {
   let found = ix
      .literal(b"user")
      .iter()
      .filter(|func| is_user_setter(ix, func))
      .map(|func| func.start)
      .collect::<Vec<_>>();
   crate::one("user volume setter", &found)
}

fn is_user_setter(ix: &Index<'_>, func: &Func<'_>) -> bool {
   let steps = func.steps();
   let caps = steps
      .iter()
      .any(|step| constant(ix, step, 4) == Some(CAP_F32));
   caps
      && steps.windows(3).any(|window| {
         let Op::Addr { target, .. } = window[0].op else {
            return false;
         };
         ix.image.read(target, 4) == Some(b"user")
            && window[1..]
               .iter()
               .any(|step| matches!(step.op, Op::Imm { value: 4, .. }))
      })
}

/// The in-process connection and the helper's proxy. Both vtables keep the
/// trait's methods in the order of the `ConnectionRequest` variants, whose
/// tags give the slots' distances.
fn connections(ix: &Index<'_>) -> Found<Vec<Connection>> {
   let mut in_process = Vec::new();
   let mut proxies = Vec::new();
   for tags in variant_tags(ix) {
      in_process.extend(in_process_connections(ix, tags));
      proxies.extend(proxy_connections(ix, tags));
   }
   in_process.dedup();
   proxies.dedup();
   let mut found = Vec::new();
   if !in_process.is_empty() {
      found.push(crate::one("in-process media connection", &in_process)?);
   }
   found.push(crate::one("media connection proxy", &proxies)?);
   Ok(found)
}

/// The slots `tags` apart from `volume_slot`, or `None` past the vtable's
/// start.
fn slots(tags: Tags, volume_slot: usize) -> Option<(usize, usize)> {
   let back = usize::try_from(tags.volume.checked_sub(tags.connect)?).ok()?;
   let on = usize::try_from(tags.gain.checked_sub(tags.volume)?).ok()?;
   Some((volume_slot.checked_sub(back * 8)?, volume_slot + on * 8))
}

/// Whether the slot holds a function that `is_method` accepts.
fn holds(ix: &Index<'_>, slot: usize, is_method: impl Fn(&Func<'_>) -> bool) -> Option<usize> {
   let func = ix.func(ix.image.read_usize(slot)?).ok()?;
   is_method(&func).then_some(func.start)
}

/// The in-process `set_user_volume` and `connect_user` both pass the volume
/// through one clamp to 0..200 divided by 100, which the proxy's leave to the
/// helper.
fn in_process_connections(ix: &Index<'_>, tags: Tags) -> Vec<Connection> {
   let clamps = ix.heads(CLAMP_HEAD, |head| {
      let has = |want: u64| head.iter().any(|step| constant(ix, step, 4) == Some(want));
      has(CAP_F32) && has(HUNDRED_F32)
   });
   let mut found = Vec::new();
   for clamp in clamps.iter().filter(|clamp| clamp.size() <= 0x80) {
      let calls_clamp =
         |func: &Func<'_>| func.size() <= CONNECT_MAX && func.calls().contains(&clamp.start);
      for volume in clamp.callers().iter().filter(|func| func.size() <= 0x80) {
         for volume_slot in ix.image.pointers_to(volume.start) {
            let Some((connect_slot, gain_slot)) = slots(tags, volume_slot) else {
               continue;
            };
            let gain = ix
               .image
               .read_usize(gain_slot)
               .filter(|&gain| forwards_engine(ix, volume, gain));
            if let (Some(_), Some(source_gain)) = (holds(ix, connect_slot, calls_clamp), gain) {
               found.push(Connection {
                  connect_slot,
                  volume_slot,
                  source_gain,
               });
            }
         }
      }
   }
   found
}

/// Whether `gain` is a thunk that takes the engine from the same field of
/// `self` as `volume` and jumps on, as the in-process `set_user_source_gain`
/// does. Windows leaves the thunk, a leaf, out of `.pdata`, so it is decoded
/// up to its jump.
fn forwards_engine(ix: &Index<'_>, volume: &Func<'_>, gain: usize) -> bool {
   let this = ix.isa.arg(0);
   let engine = |steps: &[Step]| {
      steps.iter().find_map(|step| {
         match step.op {
            Op::Load {
               base,
               offset,
               size: 8,
               ..
            } if Some(base) == this => Some(offset),
            _ => None,
         }
      })
   };
   let end = gain + GAIN_THUNK_MAX;
   let mut steps = match ix.func(gain) {
      Ok(func) if func.size() <= GAIN_THUNK_MAX => func.steps(),
      Err(_) if ix.image.is_code(gain) => op::decode(ix.image, ix.isa, gain, end),
      _ => return false,
   };
   if let Some(jump) = steps
      .iter()
      .position(|step| matches!(step.op, Op::Jump(_) | Op::Ret))
   {
      steps.truncate(jump + 1);
   }
   let leaves = matches!(steps.last().map(|step| step.op),
      Some(Op::Jump(target)) if !(gain..end).contains(&target));
   leaves && engine(&steps).is_some() && engine(&steps) == engine(&volume.steps())
}

/// The proxy's methods each build their request with its tag.
fn proxy_connections(ix: &Index<'_>, tags: Tags) -> Vec<Connection> {
   let gains = ix.heads(PROXY_HEAD, |head| {
      head
         .iter()
         .any(|step| matches!(step.op, Op::Imm { value, .. } if value & !NICHE == tags.gain))
   });
   let mut found = Vec::new();
   for gain in gains.iter().filter(|gain| sends(ix, gain, tags.gain)) {
      for gain_slot in ix.image.pointers_to(gain.start) {
         let Some(on) = usize::try_from(tags.gain - tags.volume).ok() else {
            continue;
         };
         let Some(volume_slot) = gain_slot.checked_sub(on * 8) else {
            continue;
         };
         let Some((connect_slot, _)) = slots(tags, volume_slot) else {
            continue;
         };
         let volume = holds(ix, volume_slot, |func| sends(ix, func, tags.volume));
         let connect = holds(ix, connect_slot, |func| sends(ix, func, tags.connect));
         if volume.is_some() && connect.is_some() {
            found.push(Connection {
               connect_slot,
               volume_slot,
               source_gain: gain.start,
            });
         }
      }
   }
   found
}

/// Whether `func` builds request `tag` with the niche bit set inline (in any
/// register on x86, `x8` on arm64) or on arm64 by an outlined stub it calls
/// next, which opens with the `movk` on macOS and moves the call's arguments
/// first on Linux.
fn sends(ix: &Index<'_>, func: &Func<'_>, tag: u64) -> bool {
   if func.size() > 0x200 {
      return false;
   }
   let steps = func.steps();
   steps.iter().enumerate().any(|(at, step)| {
      match step.op {
         Op::Imm { reg, value } if value == tag | NICHE => {
            reg == 8 || !matches!(ix.isa, Isa::Aarch64)
         },
         Op::Imm { reg: 8, value } if value == tag && matches!(ix.isa, Isa::Aarch64) => {
            matches!(steps.get(at + 1).map(|next| next.op), Some(Op::Call(stub))
               if sets_niche(ix, stub))
         },
         _ => false,
      }
   })
}

/// Whether the outlined stub at `stub` sets the niche bit within its first
/// few instructions.
fn sets_niche(ix: &Index<'_>, stub: usize) -> bool {
   ix.func(stub).is_ok_and(|stub| {
      stub.size() <= 0x20
         && (stub.start..stub.end)
            .step_by(4)
            .take(NICHE_STUB_REACH)
            .any(|at| ix.image.read_u32(at) == Some(MOVK_X8_NICHE))
   })
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Tags {
   connect: u64,
   volume:  u64,
   gain:    u64,
}

/// The requests' tags, from the `(name, len, tag)` triples that name each
/// `ConnectionRequest` variant.
fn variant_tags(ix: &Index<'_>) -> Vec<Tags> {
   let width = ix.image.pointer_width;
   let tags_of = |want: &str| {
      let mut tags = ix
         .strs()
         .iter()
         .filter(|&&slot| ix.str_of(slot) == want)
         .filter_map(|slot| ix.image.read_usize(slot.slot + 2 * width))
         .filter(|&tag| tag < 0x100)
         .filter_map(|tag| u64::try_from(tag).ok())
         .collect::<Vec<_>>();
      tags.sort_unstable();
      tags.dedup();
      tags
   };
   let (connects, volumes, gains) = (
      tags_of("connect_user"),
      tags_of("set_user_volume"),
      tags_of("set_user_source_gain"),
   );
   let mut found = Vec::new();
   for &connect in &connects {
      for &volume in &volumes {
         for &gain in &gains {
            if connect < volume && volume < gain {
               found.push(Tags {
                  connect,
                  volume,
                  gain,
               });
            }
         }
      }
   }
   found
}
