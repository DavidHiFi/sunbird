//! Checks and quiets the WAV files plugins hand to `play-sound`.

/// The largest WAV a plugin may hand over, in bytes.
pub const MOST: usize = 4 << 20;

/// How a WAV's samples are stored, from its `fmt ` chunk.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Samples {
   Unsigned8,
   Signed16,
   Signed24,
   Signed32,
   Float32,
}

/// The `fmt ` sample layout and the `data` chunk's range in `wav`, or `None`
/// when `wav` is not a RIFF WAVE file with both chunks inside it.
fn layout(wav: &[u8]) -> Option<(Option<Samples>, std::ops::Range<usize>)> {
   if wav.len() > MOST || wav.get(..4)? != b"RIFF" || wav.get(8..12)? != b"WAVE" {
      return None;
   }
   let u16_at = |at: usize| Some(u16::from_le_bytes(wav.get(at..at + 2)?.try_into().ok()?));
   let mut samples = None;
   let mut format = false;
   let mut at = 12;
   while let Some(head) = wav.get(at..at + 8) {
      let len = usize::try_from(u32::from_le_bytes(head[4..].try_into().ok()?)).ok()?;
      let start = at + 8;
      let end = start.checked_add(len)?;
      match &head[..4] {
         b"fmt " if len >= 16 => {
            format = true;
            let tag = u16_at(start)?;
            let tag = if tag == 0xfffe && len >= 40 { u16_at(start + 24)? } else { tag };
            samples = match (tag, u16_at(start + 14)?) {
               (1, 8) => Some(Samples::Unsigned8),
               (1, 16) => Some(Samples::Signed16),
               (1, 24) => Some(Samples::Signed24),
               (1, 32) => Some(Samples::Signed32),
               (3, 32) => Some(Samples::Float32),
               _ => None,
            };
         },
         b"data" if format => return Some((samples, start..end.min(wav.len()))),
         _ => {},
      }
      at = end.checked_add(len & 1)?;
   }
   None
}

/// Whether `wav` is a WAV file the host will hand to the OS.
#[must_use]
pub fn check(wav: &[u8]) -> bool {
   layout(wav).is_some()
}

/// Scales `wav`'s samples to `percent` of their loudness. False, with `wav`
/// unchanged, when it isn't a WAV or stores samples some other way, like
/// ADPCM.
pub fn scale(wav: &mut [u8], percent: u8) -> bool {
   let Some((Some(samples), data)) = layout(wav) else {
      return false;
   };
   if percent >= 100 {
      return true;
   }
   let gain = f32::from(percent) / 100.0;
   let percent = i64::from(percent);
   let data = &mut wav[data];
   match samples {
      Samples::Unsigned8 => {
         for sample in data.iter_mut() {
            let quiet = (i64::from(*sample) - 128) * percent / 100 + 128;
            *sample = u8::try_from(quiet).unwrap_or(128);
         }
      },
      Samples::Signed16 => {
         for sample in data.as_chunks_mut::<2>().0 {
            let quiet = i64::from(i16::from_le_bytes(*sample)) * percent / 100;
            *sample = i16::try_from(quiet).unwrap_or(0).to_le_bytes();
         }
      },
      Samples::Signed24 => {
         for sample in data.as_chunks_mut::<3>().0 {
            let loud = i32::from_le_bytes([0, sample[0], sample[1], sample[2]]) >> 8;
            let quiet = i64::from(loud) * percent / 100;
            let quiet = i32::try_from(quiet).unwrap_or(0).to_le_bytes();
            sample.copy_from_slice(&quiet[..3]);
         }
      },
      Samples::Signed32 => {
         for sample in data.as_chunks_mut::<4>().0 {
            let quiet = i64::from(i32::from_le_bytes(*sample)) * percent / 100;
            *sample = i32::try_from(quiet).unwrap_or(0).to_le_bytes();
         }
      },
      Samples::Float32 => {
         for sample in data.as_chunks_mut::<4>().0 {
            *sample = (f32::from_le_bytes(*sample) * gain).to_le_bytes();
         }
      },
   }
   true
}

#[cfg(test)]
mod tests {
   use super::{
      MOST,
      check,
      scale,
   };

   /// A WAV whose `fmt ` chunk says `tag` and `bits`, holding `data`.
   fn wav(tag: u16, bits: u16, data: &[u8]) -> Vec<u8> {
      let mut wav = b"RIFF\0\0\0\0WAVEfmt \x10\0\0\0".to_vec();
      wav.extend_from_slice(&tag.to_le_bytes());
      wav.extend_from_slice(&1u16.to_le_bytes());
      wav.extend_from_slice(&8000u32.to_le_bytes());
      wav.extend_from_slice(&16000u32.to_le_bytes());
      wav.extend_from_slice(&2u16.to_le_bytes());
      wav.extend_from_slice(&bits.to_le_bytes());
      wav.extend_from_slice(b"LIST\x03\0\0\0abc\0");
      wav.extend_from_slice(b"data");
      wav.extend_from_slice(&u32::try_from(data.len()).unwrap().to_le_bytes());
      wav.extend_from_slice(data);
      wav
   }

   #[test]
   fn only_capped_riff_waves_with_format_and_data_pass() {
      assert!(check(&wav(1, 16, &[0; 4])));
      assert!(!check(b"OggS"));
      assert!(!check(&[]));
      assert!(!check(&wav(1, 16, &[0; 4])[..20]));
      let mut data_first = b"RIFF\0\0\0\0WAVEdata\x02\0\0\0\0\0".to_vec();
      data_first.extend_from_slice(&wav(1, 16, &[])[12..]);
      assert!(check(&data_first));
      let mut huge = wav(1, 16, &[]);
      huge.resize(MOST + 1, 0);
      assert!(!check(&huge));
      let mut lying = wav(1, 16, &[0; 4]);
      lying[16..20].copy_from_slice(&u32::MAX.to_le_bytes());
      assert!(!check(&lying));
   }

   #[test]
   fn scaling_quiets_each_sample_layout() {
      let mut eight = wav(1, 8, &[228, 28, 128]);
      assert!(scale(&mut eight, 50));
      assert!(eight.ends_with(&[178, 78, 128]));

      let mut sixteen = wav(1, 16, &[0x10, 0x27, 0xf0, 0xd8]);
      assert!(scale(&mut sixteen, 50));
      assert!(sixteen.ends_with(&[0x88, 0x13, 0x78, 0xec]));

      let mut twenty_four = wav(1, 24, &(-2000i32).to_le_bytes()[..3]);
      assert!(scale(&mut twenty_four, 25));
      assert!(twenty_four.ends_with(&(-500i32).to_le_bytes()[..3]));

      let mut float = wav(3, 32, &0.5f32.to_le_bytes());
      assert!(scale(&mut float, 50));
      assert!(float.ends_with(&0.25f32.to_le_bytes()));

      let loud = wav(1, 16, &[0x10, 0x27]);
      let mut full = loud.clone();
      assert!(scale(&mut full, 100));
      assert_eq!(full, loud);
   }

   #[test]
   fn unknown_sample_layouts_are_left_alone() {
      let adpcm = wav(2, 4, &[1, 2, 3]);
      let mut quiet = adpcm.clone();
      assert!(check(&adpcm));
      assert!(!scale(&mut quiet, 50));
      assert_eq!(quiet, adpcm);
   }
}
