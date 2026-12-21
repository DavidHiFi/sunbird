//! Stream codec preferences, applied to the codec list a voice connection
//! advertises. They only reorder, reprioritize and stop encoding codecs the
//! client already offers.

use std::{
   collections::BTreeMap,
   str::FromStr,
   sync::{
      Mutex,
      PoisonError,
      atomic::{
         AtomicBool,
         Ordering,
      },
   },
};

use crate::{
   Holding,
   UiRefusal,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Preferences {
   video:    Option<&'static str>,
   fallback: Option<&'static str>,
   audio:    Option<&'static str>,
   force:    bool,
}

impl FromStr for Preferences {
   type Err = ();

   fn from_str(value: &str) -> Result<Self, ()> {
      let mut parts = value.split(':');
      let video = |s: &str| {
         ["AV1", "H265", "H264", "VP9", "VP8"]
            .into_iter()
            .find(|&name| name == s)
            .ok_or(())
      };
      let primary = match parts.next().ok_or(())? {
         "auto" => None,
         name => Some(video(name)?),
      };
      let fallback = match parts.next().ok_or(())? {
         "none" => None,
         name => Some(video(name)?),
      };
      let audio = match parts.next().ok_or(())? {
         "auto" => None,
         "opus" => Some("opus"),
         "G722" => Some("G722"),
         _ => return Err(()),
      };
      let force = parts.next().ok_or(())?.parse().map_err(drop)?;
      if parts.next().is_some() {
         return Err(());
      }
      Ok(Self {
         video: primary,
         fallback,
         audio,
         force,
      })
   }
}

/// Held preferences by hold id. The newest one applies.
static HELD: Mutex<BTreeMap<u64, Preferences>> = Mutex::new(BTreeMap::new());
/// Set once the platform hooked the codec list.
static READY: AtomicBool = AtomicBool::new(false);

/// Called by a platform once it rewrites the codec list through [`select`].
pub fn ready() {
   READY.store(true, Ordering::Release);
}

/// # Errors
/// Returns `NotFoundInThisBuild` until the platform hooked the codec list.
pub fn take(preferences: Preferences) -> Result<Holding, UiRefusal> {
   if !READY.load(Ordering::Acquire) {
      return Err(UiRefusal::NotFoundInThisBuild);
   }
   let mut held = HELD.lock().unwrap_or_else(PoisonError::into_inner);
   let id = held
      .last_key_value()
      .map_or(0, |(&id, _)| id)
      .checked_add(1)
      .ok_or(UiRefusal::Failed)?;
   held.insert(id, preferences);
   drop(held);
   Ok(Holding::StreamCodecs(id))
}

pub fn release(id: u64) {
   HELD
      .lock()
      .unwrap_or_else(PoisonError::into_inner)
      .remove(&id);
}

/// The codecs to advertise in place of `advertised` under the newest held
/// preferences, or `None` to leave the list as it is.
#[must_use]
pub fn select(advertised: &[Codec<'_>]) -> Option<Vec<Pick>> {
   let preferences = HELD
      .lock()
      .unwrap_or_else(PoisonError::into_inner)
      .last_key_value()
      .map(|(_, preferences)| *preferences)?;
   preferences.select(advertised)
}

/// One codec of the client's own list.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Codec<'a> {
   pub name:     &'a str,
   /// `"audio"` or `"video"`.
   pub kind:     &'a str,
   pub encode:   Option<bool>,
   pub decode:   Option<bool>,
   /// Lower is preferred.
   pub priority: u32,
}

/// A slot of the list to advertise: advertised codec `index`, with `priority`
/// and `encode` in place of its own.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Pick {
   pub index:    usize,
   pub priority: u32,
   pub encode:   Option<bool>,
}

impl Codec<'_> {
   fn sends(&self, kind: &str) -> bool {
      // Repair formats, comfort noise and DTMF accompany the selected encoder.
      const AUXILIARY: &[&str] = &[
         "rtx",
         "red",
         "ulpfec",
         "flexfec-03",
         "cn",
         "telephone-event",
      ];
      self.kind == kind
         && self.encode != Some(false)
         && !AUXILIARY
            .iter()
            .any(|name| self.name.eq_ignore_ascii_case(name))
   }
}

fn prefer(
   entries: &mut Vec<(usize, Codec<'_>)>,
   kind: &str,
   primary: &str,
   fallback: Option<&str>,
   force: bool,
) -> bool {
   let rank = |entry: &Codec<'_>| {
      if entry.name.eq_ignore_ascii_case(primary) {
         0
      } else if fallback.is_some_and(|s| entry.name.eq_ignore_ascii_case(s)) {
         1
      } else {
         2
      }
   };
   if !entries
      .iter()
      .any(|(_, entry)| entry.sends(kind) && rank(entry) < 2)
   {
      return false;
   }
   // Disabling an encoder must not remove the matching decoder or its RTX mapping.
   if force {
      entries.retain_mut(|(_, entry)| {
         if !entry.sends(kind) || rank(entry) < 2 {
            return true;
         }
         if entry.decode == Some(false) {
            return false;
         }
         entry.encode = Some(false);
         true
      });
   }
   let mut selected: Vec<_> = entries
      .iter()
      .filter(|(_, entry)| entry.sends(kind))
      .copied()
      .collect();
   selected.sort_by_key(|(_, entry)| rank(entry));
   let slots = entries.iter_mut().filter(|(_, entry)| entry.sends(kind));
   for ((slot, mut entry), priority) in slots.zip(selected).zip(1_u32..) {
      entry.1.priority = priority.saturating_mul(1000);
      *slot = entry;
   }
   true
}

impl Preferences {
   #[must_use]
   pub fn select(self, advertised: &[Codec<'_>]) -> Option<Vec<Pick>> {
      if advertised.len() > 256 || (self.video.is_none() && self.audio.is_none()) {
         return None;
      }
      let mut entries = advertised.iter().copied().enumerate().collect::<Vec<_>>();
      let video = self
         .video
         .is_some_and(|name| prefer(&mut entries, "video", name, self.fallback, self.force));
      let audio = self
         .audio
         .is_some_and(|name| prefer(&mut entries, "audio", name, None, self.force));
      let unchanged = entries.len() == advertised.len()
         && entries
            .iter()
            .enumerate()
            .all(|(at, &(index, entry))| index == at && entry == advertised[at]);
      ((video || audio) && !unchanged).then(|| {
         entries
            .into_iter()
            .map(|(index, entry)| {
               Pick {
                  index,
                  priority: entry.priority,
                  encode: entry.encode,
               }
            })
            .collect()
      })
   }
}

#[cfg(test)]
mod tests {
   use super::*;

   const fn codec(
      name: &'static str,
      kind: &'static str,
      priority: u32,
      encode: Option<bool>,
      decode: Option<bool>,
   ) -> Codec<'static> {
      Codec {
         name,
         kind,
         encode,
         decode,
         priority,
      }
   }

   const OFFER: [Codec<'static>; 6] = [
      codec("VP8", "video", 1, Some(false), Some(true)),
      codec("H264", "video", 2, None, None),
      codec("opus", "audio", 3, None, None),
      codec("av1", "video", 4, None, None),
      codec("RTX", "video", 5, None, None),
      codec("VP9", "video", 6, None, Some(false)),
   ];

   fn apply(options: &str, offer: &[Codec<'static>]) -> Option<Vec<Codec<'static>>> {
      let picks = options.parse::<Preferences>().unwrap().select(offer)?;
      Some(
         picks
            .into_iter()
            .map(|pick| {
               Codec {
                  priority: pick.priority,
                  encode: pick.encode,
                  ..offer[pick.index]
               }
            })
            .collect(),
      )
   }

   #[test]
   fn newest_hold_wins_until_released() {
      ready();
      let acquire = |value: &str| {
         let Holding::StreamCodecs(id) = take(value.parse().unwrap()).unwrap() else {
            panic!()
         };
         id
      };
      assert!(select(&OFFER).is_none());
      let first = acquire("AV1:none:auto:false");
      assert_eq!(select(&OFFER).unwrap()[1].index, 3);
      let second = acquire("auto:none:auto:true");
      assert!(select(&OFFER).is_none());
      release(second);
      assert_eq!(select(&OFFER).unwrap()[1].index, 3);
      release(first);
      assert!(select(&OFFER).is_none());
   }

   #[test]
   fn forced_selection_preserves_decoding_and_other_media() {
      let entries = apply("AV1:none:auto:true", &OFFER).unwrap();
      assert_eq!(entries.len(), 5);
      assert_eq!(entries[0].encode, Some(false));
      assert_eq!(entries[1].encode, Some(false));
      assert_eq!(entries[2].priority, 3);
      assert_eq!(entries[3].name, "av1");
      assert_eq!(entries[3].priority, 1000);
      assert_eq!(entries[4].name, "RTX");
   }

   #[test]
   fn fallback_and_auto_do_not_invent_encoders() {
      for options in [
         "auto:H264:auto:true",
         "VP8:none:auto:true",
         "H265:none:G722:false",
      ] {
         assert!(apply(options, &OFFER).is_none());
      }
      let entries = apply("H265:H264:auto:true", &OFFER).unwrap();
      assert_eq!(entries[1].name, "H264");
      assert_eq!(entries[1].priority, 1000);
      let entries = apply("AV1:H264:auto:false", &OFFER).unwrap();
      assert_eq!(entries[1].name, "av1");
      assert_eq!(entries[3].name, "H264");
      assert_eq!(entries[5].name, "VP9");
      assert_eq!(entries[2].priority, 3);
   }

   #[test]
   fn audio_preference_does_not_reorder_video() {
      let offer = [
         codec("G722", "audio", 1, None, Some(true)),
         codec("VP9", "video", 50, None, None),
         codec("OPUS", "audio", 2, None, None),
      ];
      let entries = apply("auto:none:opus:false", &offer).unwrap();
      assert_eq!(entries[0].name, "OPUS");
      assert_eq!(entries[1].name, "VP9");
      assert_eq!(entries[1].priority, 50);
      assert_eq!(entries[2].name, "G722");
      let entries = apply("auto:none:opus:true", &offer).unwrap();
      assert_eq!(entries[0].encode, Some(false));
      assert_eq!(entries[0].decode, Some(true));
   }

   #[test]
   fn forcing_media_keeps_repair_formats_and_dtmf() {
      let mut offer = vec![
         codec("AV1", "video", 1, None, None),
         codec("opus", "audio", 2, None, None),
      ];
      for name in [
         "RTX",
         "red",
         "ulpfec",
         "flexfec-03",
         "CN",
         "telephone-event",
      ] {
         let kind = if matches!(name, "CN" | "telephone-event") {
            "audio"
         } else {
            "video"
         };
         offer.push(codec(name, kind, 3, None, Some(false)));
      }
      let selected = apply("AV1:none:opus:true", &offer).unwrap();
      assert_eq!(selected[2..], offer[2..]);
      assert!(apply("AV1:none:opus:true", &selected).is_none());
   }

   #[test]
   fn malformed_options_pass_through() {
      assert!("AV1:none:auto:true:extra".parse::<Preferences>().is_err());
      assert!("invalid:none:auto:false".parse::<Preferences>().is_err());
   }
}
