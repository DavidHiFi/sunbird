//! `set_video_source {id, kind}` for plugins (hc-deck's screen keys).
//!
//! The client command that starts a stream (`start_stream`) takes no
//! source, so a screen key has to set the source first. Discord's own op
//! for that is `SetVideoSource {id, kind}` (with `PrepareStreamSource
//! {source_id, kind, capture, quality}` beside it); both are live in
//! DiscordDevelopment.exe's voice op table, located by
//! [`phoenix_sigs::locate::stream::video_source_op`]. The snake-case
//! command names are not libdiscord commands: sending one to Discord's
//! command runner only earns an unknown-variant error, which is why this
//! hook intercepts the request here instead.
//!
//! Dispatching the op is not landed yet. The op value is known:
//! SetVideoSource is `ConnectionRequest` variant tag 32 (`0x20`),
//! niche-encoded as `0x8000_0000_0000_0020`, and it is dispatched through the
//! media connection trait object (12 slots after `set_user_volume`), whose
//! method the engine thread executes. What is still missing is the static
//! slot address and the thread that owns the handle, so this refuses every
//! request with [`Error::Unavailable`] rather than guessing at a call that
//! could crash Discord or share the wrong screen silently. The evidence is
//! with the op locator in `phoenix_sigs::locate::stream`. Callers see that as
//! a command that is not up yet, so they fall back to starting the stream
//! with no source set (the primary screen) and retry on the next press.

use serde::Deserialize;

use crate::client_commands::Error;

/// A request to choose what a stream shares: one screen from Discord's own
/// source list, by the id that list gave it.
#[derive(Debug, PartialEq, Eq)]
pub struct Request {
   pub id:   String,
   pub kind: String,
}

/// The longest source id a screen list entry carries, in chars. Longer than
/// that is not a source id any list hands out.
const MAX_ID: usize = 256;
/// The longest kind name (`screen`, `window`, ..), in chars.
const MAX_KIND: usize = 64;

#[derive(Deserialize)]
#[serde(tag = "type")]
enum Command {
   #[serde(rename = "set_video_source")]
   SetVideoSource { id: Id, kind: Option<String> },
   #[serde(rename = "set_stream_source")]
   SetStreamSource { id: Id, kind: Option<String> },
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Id {
   Text(String),
   Number(serde_json::Number),
}

impl Id {
   fn into_string(self) -> String {
      match self {
         Id::Text(text) => text,
         Id::Number(number) => number.to_string(),
      }
   }
}

/// Parses `request` as a video source ask. `None` when the request is not
/// one (every other command runs as before); `Some(Err(_))` when it is one
/// but malformed, which refuses like a not-yet-landed hook instead of
/// handing Discord a name it does not know.
#[must_use]
pub fn parse(request: &str) -> Option<Result<Request, Error>> {
   #[derive(Deserialize)]
   struct Kind {
      #[serde(rename = "type")]
      kind: String,
   }
   let kind = serde_json::from_str::<Kind>(request).ok()?.kind;
   if kind != "set_video_source" && kind != "set_stream_source" {
      return None;
   }
   let asked = match serde_json::from_str::<Command>(request) {
      Ok(Command::SetVideoSource { id, kind } | Command::SetStreamSource { id, kind }) => {
         Request {
            id:   id.into_string(),
            kind: kind.unwrap_or_else(|| "screen".to_owned()),
         }
      },
      Err(_) => return Some(Err(Error::Unavailable)),
   };
   Some(validate(asked))
}

fn validate(asked: Request) -> Result<Request, Error> {
   let clean = |value: &str, max: usize| {
      !value.is_empty()
         && value.chars().count() <= max
         && value.chars().all(|c| !c.is_control())
   };
   let kind_clean = clean(&asked.kind, MAX_KIND)
      && asked
         .kind
         .chars()
         .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-');
   if clean(&asked.id, MAX_ID) && kind_clean {
      Ok(asked)
   } else {
      Err(Error::Unavailable)
   }
}

/// Sets the video source to `asked` and answers as a command reply would.
/// Refuses until the op dispatch is located (see the module note): the
/// caller then starts the stream with no source set, as it always did.
pub fn set(asked: &Request) -> Result<String, Error> {
   log::warn!(
      "video source: set_video_source is not landed yet (kind {}, id {} chars), \
       the chosen screen will not be shared",
      asked.kind,
      asked.id.chars().count()
   );
   Err(Error::Unavailable)
}

#[cfg(test)]
mod tests {
   use super::*;

   fn asked(request: &str) -> Option<Result<Request, Error>> {
      parse(request)
   }

   fn ok(request: &str) -> Request {
      asked(request)
         .expect("the request is a video source ask")
         .expect("the ask is well formed")
   }

   #[test]
   fn parses_set_video_source_with_a_screen_kind() {
      assert_eq!(
         ok(r#"{"type":"set_video_source","id":"screen:left","kind":"screen"}"#),
         Request {
            id:   "screen:left".to_owned(),
            kind: "screen".to_owned(),
         }
      );
   }

   #[test]
   fn parses_the_older_name_and_defaults_the_kind_to_screen() {
      assert_eq!(
         ok(r#"{"type":"set_stream_source","id":"screen:main"}"#),
         Request {
            id:   "screen:main".to_owned(),
            kind: "screen".to_owned(),
         }
      );
   }

   #[test]
   fn a_numeric_id_becomes_its_text() {
      assert_eq!(
         ok(r#"{"type":"set_video_source","id":7,"kind":"window"}"#),
         Request {
            id:   "7".to_owned(),
            kind: "window".to_owned(),
         }
      );
   }

   #[test]
   fn other_commands_are_not_ours() {
      assert!(asked(r#"{"type":"start_stream"}"#).is_none());
      assert!(asked(r#"{"type":"voice_screens"}"#).is_none());
      assert!(asked("not json").is_none());
   }

   #[test]
   fn a_malformed_ask_refuses_instead_of_reaching_discord() {
      for request in [
         r#"{"type":"set_video_source"}"#,
         r#"{"type":"set_video_source","id":""}"#,
         r#"{"type":"set_video_source","id":true}"#,
         r#"{"type":"set_video_source","id":"screen:left","kind":"scr een"}"#,
         r#"{"type":"set_video_source","id":"screen:left","kind":3}"#,
      ] {
         assert!(
            matches!(asked(request), Some(Err(Error::Unavailable))),
            "{request}"
         );
      }
      let long_id = format!(r#"{{"type":"set_video_source","id":"{}"}}"#, "x".repeat(MAX_ID + 1));
      assert!(matches!(asked(&long_id), Some(Err(Error::Unavailable))));
   }

   #[test]
   fn setting_a_source_refuses_until_the_dispatch_is_located() {
      let asked = Request {
         id:   "screen:left".to_owned(),
         kind: "screen".to_owned(),
      };
      assert!(matches!(set(&asked), Err(Error::Unavailable)));
   }
}
