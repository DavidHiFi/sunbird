//! Go Live quality gates for `phoenix.ui.unlockStreamQuality`.

use std::collections::BTreeSet;

use phoenix_hook::arm64::Insn;

use crate::{
   Found,
   index::{
      Func,
      Index,
      Native,
      Op,
      Reg,
   },
};

/// The first 3 rows (Source at 60, 30 and 15 FPS) of Phoenix's static
/// `ApplicationStreamSettingRequirements` table.
const TABLE_HEAD: [u8; 48] = {
   let mut head = [0; 48];
   let mut row = 0;
   while row < 3 {
      head[row * 16 + 4] = [60, 30, 15][row];
      head[row * 16 + 8] = 0xFF;
      head[row * 16 + 11] = 1;
      row += 1;
   }
   head
};
/// 18 rows of 16 bytes.
const TABLE_LEN: usize = 18 * 16;

/// The premium features for Go Live's mid (720p 60 FPS, 1080p) and high
/// (1440p, Source) tiers.
pub const STREAM_FEATURES: [u8; 2] = [0x0D, 0x0E];

#[derive(Clone, Copy, Debug, serde::Serialize, serde::Deserialize)]
pub enum HdGate {
   /// `store.can_use_hd_stream(store, high_quality) -> bool`, which also
   /// requires a Nitro tier besides the feature check.
   Check(usize),
   /// The premium feature check `(ctx, feature) -> bool`, which builds that
   /// inline `can_use_hd_stream` into its callers.
   Feature(usize),
}

#[derive(Clone, Copy, Debug, serde::Serialize, serde::Deserialize)]
pub struct StreamQuality {
   pub hd:          HdGate,
   /// `perks(out, store) -> out`, which fills the account's `Perks` struct.
   pub perks:       usize,
   /// Byte offsets of the two stream quality booleans in `Perks`.
   pub stream_mid:  u8,
   pub stream_high: u8,
}

pub fn stream_quality(ix: &Index<'_>) -> Found<StreamQuality> {
   let (perks, stream_mid, stream_high) = locate_perks(ix)?;
   Ok(StreamQuality {
      hd: locate_hd(ix)?,
      perks,
      stream_mid,
      stream_high,
   })
}

fn has_imms(func: Func<'_>, imms: &[u64]) -> bool {
   let steps = func.steps();
   imms.iter().all(|&imm| {
      steps
         .iter()
         .any(|step| matches!(step.op, Op::Imm { value, .. } if value == imm))
   })
}

/// Within three calls of the `"Stream in HD resolution"` banner (past
/// Windows' `__chkstk` probe), either the function calling one feature check
/// for both stream features (build 2383 makes one call with `high_quality +
/// 0x0D`), or the feature check called with the high one. macOS reaches the
/// store through two more calls of the entity read wrappers.
fn locate_hd(ix: &Index<'_>) -> Found<HdGate> {
   let banner = ix
      .literal(b"Stream in HD resolution")
      .one("HD stream banner")?;
   let mut near: BTreeSet<usize> = banner.calls().into_iter().take(3).collect();
   let imms = STREAM_FEATURES.map(u64::from);
   let arg = ix.isa.arg(1).ok_or("no second argument register")?;
   for depth in 1..=4 {
      let inner: Vec<usize> = near
         .iter()
         .flat_map(|&at| ix.func(at).map_or_default(|func| func.calls()))
         .collect();
      near.extend(inner);
      if depth < 2 {
         continue;
      }
      let checks: Vec<usize> = near
         .iter()
         .copied()
         .filter(|&at| {
            ix.func(at).is_ok_and(|func| {
               let calls = func.calls();
               calls
                  .iter()
                  .any(|call| calls.iter().filter(|&other| other == call).count() >= 2)
                  && has_imms(func, &imms)
                  || offsets_feature(func, arg)
            })
         })
         .collect();
      if !checks.is_empty() {
         return crate::one("stream HD check", &checks).map(HdGate::Check);
      }
      let features: Vec<usize> = near
         .iter()
         .filter_map(|&at| {
            let mut high = false;
            for step in ix.func(at).ok()?.steps() {
               match step.op {
                  Op::Imm { reg, value } if reg == arg => high = value == imms[1],
                  Op::Call(target) if high => return Some(target),
                  Op::Call(_) => high = false,
                  _ => {},
               }
            }
            None
         })
         .collect::<BTreeSet<_>>()
         .into_iter()
         .collect();
      if !features.is_empty() {
         return crate::one("stream feature check", &features).map(HdGate::Feature);
      }
   }
   Err("stream feature check matched 0 times".into())
}

/// Whether `func` calls with `arg` set to a register plus the mid stream
/// feature (arm64's `csinc` off a register holding it), which near the banner
/// only `can_use_hd_stream` does.
fn offsets_feature(func: Func<'_>, arg: Reg) -> bool {
   let mut feature = false;
   let mut mid = None;
   for step in func.steps() {
      match (step.op, step.native) {
         (Op::Offset { reg, offset, .. }, _) if reg == arg => {
            feature = offset == isize::from(STREAM_FEATURES[0]);
         },
         (Op::Imm { reg, value }, _) if value == u64::from(STREAM_FEATURES[0]) => mid = Some(reg),
         (_, Native::Arm64(Insn::Csinc { rd, rn, rm, .. })) if rd == arg => {
            feature = rn == rm && mid == Some(rn);
         },
         (Op::Call(_), _) if feature => return true,
         (Op::Call(_), _) => feature = false,
         _ => {},
      }
   }
   false
}

/// Every function reading the requirements table (arm64 unrolls its loops, so
/// they point anywhere inside it). `meetsApplicationStreamRequirements` is the
/// one opening with two byte reads off `&Perks`, and `perks(out, store)` is
/// the one of their callees holding the 10 MiB and 1 GiB upload limits.
fn locate_perks(ix: &Index<'_>) -> Found<(usize, u8, u8)> {
   let users: BTreeSet<usize> = ix
      .image
      .find_data(&TABLE_HEAD)
      .into_iter()
      .flat_map(|table| ix.loads_of(table..table + TABLE_LEN))
      .filter_map(|(site, _)| Some(ix.function(site)?.start))
      .collect();
   let meets: Vec<(usize, u8, u8)> = users
      .iter()
      .filter_map(|&at| {
         let (mid, high) = perk_offsets(ix, ix.func(at).ok()?)?;
         Some((at, mid, high))
      })
      .collect();
   let (check, mid, high) = crate::one("stream quality check", &meets)?;
   // 2.0.101056 no longer inlines the check into the perks builder's caller,
   // and has a second function holding both limits with one caller where the
   // builder has dozens.
   let builders: BTreeSet<usize> = users
      .iter()
      .copied()
      .chain(
         ix.call_sites(check)
            .into_iter()
            .filter_map(|site| Some(ix.function(site)?.start)),
      )
      .filter_map(|at| ix.func(at).ok())
      .flat_map(|func| func.calls())
      .filter(|&at| {
         ix.func(at)
            .is_ok_and(|func| has_imms(func, &[0x00A0_0000, 0x4000_0000]))
      })
      .collect();
   let mut ranked = builders
      .into_iter()
      .map(|at| (ix.call_sites(at).len(), at))
      .collect::<Vec<_>>();
   ranked.sort_unstable_by(|a, b| b.cmp(a));
   match ranked[..] {
      [(_, perks)] => Ok((perks, mid, high)),
      [(most, perks), (next, _), ..] if most > next => Ok((perks, mid, high)),
      _ => Err(format!("perks builder matched {} times", ranked.len())),
   }
}

/// Discord's voice ops that choose what a stream shares, by their entries in
/// the op table. The client command that starts a stream takes no source,
/// so a plugin sharing a chosen screen has to set one of these ops first:
///
/// - `SetVideoSource {id, kind}`
/// - `PrepareStreamSource {source_id, kind, capture, quality}`
///
/// Only the table entries are located here. Dispatching an op (the op
/// runner's call and the op value's layout) is the remaining piece, so this
/// is deliberately not registered in the checks table until a runtime hook
/// uses it: a check nobody runs would claim more than is proven.
///
/// What is known about the value, read from Discord 2.0.101321's
/// DiscordDevelopment.exe (image base 0x140000000, RVAs below):
///
/// - SetVideoSource is `ConnectionRequest` variant tag 32 (`0x20`). The
///   variant registry stores `(group, name, tag)` triples of `&str` + `u64`
///   in `.rdata`: the triple at RVA 0x161a48e8 holds the name
///   `set_video_source` (RVA 0x161a48d8, 16 bytes) and tag 32 at RVA
///   0x161a4908. `crate::locate::user_volume::variant_tags` reads the same
///   layout (tag at the name slot + `2 * pointer_width`) and gets 14, 20 and
///   25 for `connect_user`, `set_user_volume` and `set_user_source_gain`.
/// - The tag word is niche-encoded as `0x8000_0000_0000_0000 | tag` (the
///   niche bit `user_volume` documents), so SetVideoSource's is
///   `0x8000_0000_0000_0020`.
/// - The Debug/name match at RVA 0xcf48d80 flips that bit (`btc`) and jumps
///   through RVA 0x161bf840; index 32 lands on RVA 0xcf49747, which loads
///   `SetVideoSource id kind`. The same table's arms hold the three
///   variants above at indexes 14, 20 and 25, so index equals tag.
/// - The payload behind the tag is `id` (a Rust `String`) and `kind` (a
///   tagged value and a trailing byte); the field offsets and `kind`'s
///   values are not pinned yet.
/// - Dispatch is a media connection trait object whose slots follow the
///   variant tags: SetVideoSource is `set_user_volume`'s slot + 12 slots
///   (or `set_user_source_gain`'s + 7), and the engine thread that owns the
///   connection executes it. Trait object slots live in a runtime vtable, so
///   no static address is proven for the call, nor which thread owns the
///   handle; those are what a hook needs before it may call it.
#[derive(Clone, Copy, Debug, serde::Serialize, serde::Deserialize)]
pub struct VideoSourceOp {
   /// The `SetVideoSource id kind` op table entry.
   pub set_video_source:       usize,
   /// The `PrepareStreamSource source_id kind capture quality` entry.
   pub prepare_stream_source: usize,
}

pub fn video_source_op(ix: &Index<'_>) -> Found<VideoSourceOp> {
   let set_video_source = crate::one(
      "set video source op",
      &ix.image.find_data(b"SetVideoSource id kind"),
   )?;
   let prepare_stream_source = crate::one(
      "prepare stream source op",
      &ix
         .image
         .find_data(b"PrepareStreamSource source_id kind capture quality"),
   )?;
   Ok(VideoSourceOp {
      set_video_source,
      prepare_stream_source,
   })
}

/// The two byte offsets `func` reads off its first argument in its opening
/// instructions.
fn perk_offsets(ix: &Index<'_>, func: Func<'_>) -> Option<(u8, u8)> {
   let arg = ix.isa.arg(0)?;
   let mut offsets = Vec::new();
   for step in func.head(12) {
      if let Op::Load {
         base,
         offset,
         size: 1,
         ..
      }
      | Op::CmpMem {
         base,
         offset,
         size: 1,
         ..
      }
      | Op::TestMem {
         base,
         offset,
         size: 1,
         ..
      } = step.op
         && base == arg
         && let Ok(offset) = u8::try_from(offset)
         && !offsets.contains(&offset)
      {
         offsets.push(offset);
      }
   }
   match offsets[..] {
      [mid, high] => Some((mid, high)),
      _ => None,
   }
}
