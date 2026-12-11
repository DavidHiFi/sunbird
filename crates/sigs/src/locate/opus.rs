//! Discord's Opus voice encoder, which the Voice & Video stereo settings retune.
//!
//! The hook points follow Phoenix Stereo by Zak (99f9, <https://github.com/99f9>),
//! found here from code rather than byte patterns.
//!
//! The media engine builds its voice encoder in one Rust constructor, which
//! the function that logs `Opus encoder creation failed` calls. The
//! constructor first calls a wrapper that looks the sample rate up in a table
//! of the five Opus rates (`u32`s with libopus 1.5, `u16`s with 1.6) and
//! calls libopus's `opus_encoder_create`, then sets the bitrate, complexity
//! and the rest through one-call wrappers around `opus_encoder_ctl`. The constructor's third argument picks mono or stereo:
//! it creates the encoder with that plus one channels and stores the same
//! count for the pipeline to read back.
//!
//! `opus_encode_float` is the function right before `opus_encoder_ctl` in
//! libopus's `opus_encoder.c`, and a Rust wrapper next to the ctl wrappers
//! calls it.

use crate::{
   Found,
   index::{
      Func,
      Index,
      Isa,
   },
};

/// The libopus entry points and the Rust constructor.
#[derive(Clone, Copy, Debug, serde::Serialize, serde::Deserialize)]
pub struct Encoder {
   /// The Rust constructor, `(out, rate, stereo, config)`, where `stereo` is
   /// 0 for mono and 1 for stereo.
   pub new:          usize,
   /// `opus_encoder_create(fs, channels, application, *error)`.
   pub create:       usize,
   /// `opus_encoder_ctl(st, request, ...)`.
   pub ctl:          usize,
   /// `opus_encode_float(st, pcm, frame_size, data, max_data_bytes)`.
   pub encode_float: usize,
}

/// The five Opus sample rates as little-endian `u32`s, the table the create
/// wrapper indexes on libopus 1.5 builds.
const SAMPLE_RATES: [u8; 20] = rates();

/// The same rates as little-endian `u16`s, the table on libopus 1.6 builds.
const SAMPLE_RATES_U16: [u8; 10] = rates_u16();

const fn rates_u16() -> [u8; 10] {
   let hz: [u16; 5] = [8000, 12000, 16000, 24000, 48000];
   let mut out = [0; 10];
   let mut at = 0;
   while at < 5 {
      let bytes = hz[at].to_le_bytes();
      out[at * 2] = bytes[0];
      out[at * 2 + 1] = bytes[1];
      at += 1;
   }
   out
}

const fn rates() -> [u8; 20] {
   let hz: [u32; 5] = [8000, 12000, 16000, 24000, 48000];
   let mut out = [0; 20];
   let mut at = 0;
   while at < 5 {
      let bytes = hz[at].to_le_bytes();
      out[at * 4] = bytes[0];
      out[at * 4 + 1] = bytes[1];
      out[at * 4 + 2] = bytes[2];
      out[at * 4 + 3] = bytes[3];
      at += 1;
   }
   out
}

/// How far the Rust encode wrapper may sit from the create wrapper. Both come
/// from the same small module, a few hundred bytes apart on 2026-12 builds.
const WRAPPER_REACH: usize = 0x2000;

/// The fewest ctl wrappers the constructor must call for the shared callee to
/// count as `opus_encoder_ctl`.
const MIN_CTL_WRAPPERS: usize = 3;

/// The encoder's entry points, x86-64 builds only, since the hooks pass
/// `opus_encoder_ctl`'s variadic arguments in integer registers, as Win64
/// and System V both do for the ones they keep.
pub fn encoder(ix: &Index<'_>) -> Found<Encoder> {
   if !matches!(ix.isa, Isa::X86_64 { .. }) {
      return Err("the Opus encoder hooks need an x86-64 build".into());
   }
   let failed = ix
      .literal(b"Opus encoder creation failed")
      .one("Opus encoder creation failure")?;
   let table_users = [&SAMPLE_RATES[..], &SAMPLE_RATES_U16[..]]
      .into_iter()
      .flat_map(|rates| ix.text(rates))
      .flat_map(|table| ix.loads_of(table..table + 1))
      .filter_map(|(site, _)| ix.function(site).map(|func| func.start))
      .collect::<Vec<usize>>();
   let new = ix
      .funcs(failed.calls().into_iter().filter_map(|callee| {
         ix.func(callee)
            .ok()
            .filter(|func| {
               func
                  .calls()
                  .first()
                  .is_some_and(|first| table_users.contains(first))
            })
            .map(|func| func.start)
      }))
      .one("Opus encoder constructor")?;
   let create_wrapper = new.call(0)?;
   let create = create_wrapper.call(0)?.start;
   let ctl = shared_ctl(ix, &new)?;
   let encode_float = encode_float(ix, ctl, create_wrapper.start)?;
   Ok(Encoder {
      new: new.start,
      create,
      ctl,
      encode_float,
   })
}

/// The function most single-call wrappers the constructor calls go to. Some
/// builds also call a few one-call helpers that aren't ctl wrappers, so the
/// ctl target must be reached by more wrappers than any other, and by at least
/// [`MIN_CTL_WRAPPERS`].
fn shared_ctl(ix: &Index<'_>, new: &Func<'_>) -> Found<usize> {
   let mut wrappers = new
      .calls()
      .into_iter()
      .filter_map(|callee| ix.func(callee).ok())
      .filter_map(|wrapper| {
         match wrapper.calls()[..] {
            [only] => Some((wrapper.start, only)),
            _ => None,
         }
      })
      .collect::<Vec<(usize, usize)>>();
   wrappers.sort_unstable();
   wrappers.dedup();
   if wrappers.is_empty() {
      return Err(format!("{new:?} calls no ctl wrapper"));
   }
   most_shared(wrappers.iter().map(|&(_, target)| target))
      .ok_or_else(|| format!("{new:?}'s one-call wrappers reach no single most common function"))
      .and_then(|(ctl, count)| {
         if count < MIN_CTL_WRAPPERS {
            Err(format!(
               "{new:?} calls {count} ctl wrappers, expected {MIN_CTL_WRAPPERS} or more"
            ))
         } else {
            Ok(ctl)
         }
      })
}

/// The target reached most often and how often, or `None` on a tie for first.
fn most_shared(targets: impl Iterator<Item = usize>) -> Option<(usize, usize)> {
   let mut counts = std::collections::BTreeMap::<usize, usize>::new();
   for target in targets {
      *counts.entry(target).or_default() += 1;
   }
   let mut ranked = counts.into_iter().collect::<Vec<(usize, usize)>>();
   ranked.sort_unstable_by_key(|a| std::cmp::Reverse(a.1));
   match ranked[..] {
      [first, second, ..] if first.1 == second.1 => None,
      [first, ..] => Some(first),
      [] => None,
   }
}

/// The one pointer slot calls into `target` (`opus_encode_float`,
/// `opus_encoder_ctl`) go through.
///
/// Linux's media library makes every call into libopus through the GOT
/// (`call [rip + slot]`). Hooking the slot leaves the function's own entry
/// free for a plugin's native hook, and tells Discord's own calls from others.
pub fn call_slot(ix: &Index<'_>, target: usize) -> Found<usize> {
   let mut slots = Vec::new();
   for site in ix.call_sites(target) {
      // A direct call (from inside libopus) isn't Discord's own and reaches
      // the entry; only calls through a slot count.
      let Some(&[0xFF, 0x15, a, b, c, d]) = ix.image.read(site, 6) else {
         continue;
      };
      let disp = isize::try_from(i32::from_le_bytes([a, b, c, d]))
         .map_err(|_| format!("the call at {site:#x} has no displacement"))?;
      let slot = (site + 6)
         .checked_add_signed(disp)
         .filter(|&slot| ix.image.read_usize(slot) == Some(target))
         .ok_or_else(|| {
            format!("the slot the call at {site:#x} reads does not hold {target:#x}")
         })?;
      slots.push(slot);
   }
   slots.sort_unstable();
   slots.dedup();
   match slots[..] {
      [slot] => Ok(slot),
      _ => {
         Err(format!(
            "{target:#x} is called through {} slots, expected 1",
            slots.len()
         ))
      },
   }
}

/// The function right before `ctl`, called from a wrapper beside
/// `create_wrapper`.
fn encode_float(ix: &Index<'_>, ctl: usize, create_wrapper: usize) -> Found<usize> {
   let before = (1..=64)
      .find_map(|back| ix.function(ctl.checked_sub(back)?))
      .ok_or_else(|| format!("no function before opus_encoder_ctl {ctl:#x}"))?;
   if before.next().map(|func| func.start) != Some(ctl) {
      return Err(format!("{before:?} is not the function before {ctl:#x}"));
   }
   let near = create_wrapper.saturating_sub(WRAPPER_REACH)..create_wrapper + WRAPPER_REACH;
   if !before
      .callers()
      .iter()
      .any(|caller| near.contains(&caller.start))
   {
      return Err(format!(
         "{before:?} has no caller beside the create wrapper {create_wrapper:#x}"
      ));
   }
   Ok(before.start)
}

#[cfg(test)]
mod tests {
   #[test]
   fn rate_table_is_little_endian() {
      assert_eq!(&super::SAMPLE_RATES[..4], &8000_u32.to_le_bytes());
      assert_eq!(&super::SAMPLE_RATES[16..], &48000_u32.to_le_bytes());
   }

   #[test]
   fn ctl_is_the_most_shared_target() {
      let most = |targets: &[usize]| super::most_shared(targets.iter().copied());
      assert_eq!(most(&[7, 7, 7, 9]), Some((7, 3)));
      assert_eq!(most(&[9, 7, 7, 7]), Some((7, 3)));
      assert_eq!(most(&[7, 7, 9, 9]), None);
      assert_eq!(most(&[]), None);
   }
}
