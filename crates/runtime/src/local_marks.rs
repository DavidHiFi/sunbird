//! Messages a plugin made on this device only (`rewrite.mark-local`).
//! Discord's own requests that would act on one are dropped before they
//! leave, whatever state the plugin that made it is in.

use std::{
   collections::BTreeMap,
   sync::{
      Mutex,
      PoisonError,
      atomic::{
         AtomicBool,
         Ordering,
      },
   },
};

/// The most marks one Discord process keeps.
pub const MOST: usize = 2000;

/// The header that names a multipart body's JSON part.
const PAYLOAD: &[u8] = b"name=\"payload_json\"";

/// A marked message: its channel and the plugin that marked it.
struct Mark {
   channel: u64,
   owner:   String,
}

/// Marked message id to its mark.
static MARKS: Mutex<BTreeMap<u64, Mark>> = Mutex::new(BTreeMap::new());
/// Whether any mark is held, so requests skip the lock when none is.
static ANY: AtomicBool = AtomicBool::new(false);

/// Marks message `id` in `channel` for plugin `owner`. False for id or
/// channel 0, past [`MOST`] marks, or an id another plugin or another channel
/// already holds.
pub fn mark(owner: &str, channel: u64, id: u64) -> bool {
   if id == 0 || channel == 0 {
      return false;
   }
   let mut marks = MARKS.lock().unwrap_or_else(PoisonError::into_inner);
   let refused = marks
      .get(&id)
      .map_or(marks.len() >= MOST, |held| held.owner != owner || held.channel != channel);
   if refused {
      return false;
   }
   ANY.store(true, Ordering::Release);
   marks.insert(id, Mark {
      channel,
      owner: owner.to_owned(),
   });
   drop(marks);
   true
}

/// Drops `owner`'s mark on message `id`; another plugin's stays.
pub fn unmark(owner: &str, id: u64) {
   let mut marks = MARKS.lock().unwrap_or_else(PoisonError::into_inner);
   if marks.get(&id).is_some_and(|held| held.owner == owner) {
      marks.remove(&id);
   }
   ANY.store(!marks.is_empty(), Ordering::Release);
}

/// Whether a request other than a read acts on a marked message: the message
/// in its path (`/channels/<channel>/messages/<id>...`,
/// `/channels/<channel>/messages/pins/<id>` or `/channels/<channel>/pins/<id>`,
/// in the mark's own channel), a `"message_id"` field in its JSON (a reply or
/// forward; in a multipart body only its `payload_json` part, never its
/// files), or one of a bulk delete's ids in the mark's channel.
#[must_use]
pub fn names_marked(method: &str, path: &str, body: &[u8]) -> bool {
   if method.eq_ignore_ascii_case("GET") || method.eq_ignore_ascii_case("HEAD") {
      return false;
   }
   if !ANY.load(Ordering::Acquire) {
      return false;
   }
   let marks = MARKS.lock().unwrap_or_else(PoisonError::into_inner);
   let in_channel =
      |channel: u64, id: u64| marks.get(&id).is_some_and(|mark| mark.channel == channel);
   let path = path.split(['?', '#']).next().unwrap_or_default();
   let mut parts = path.trim_matches('/').split('/');
   if parts.next() == Some("channels")
      && let Some(channel) = parts.next().and_then(|part| part.parse::<u64>().ok())
   {
      let named = match (parts.next(), parts.next(), parts.next()) {
         (Some("messages"), Some("bulk-delete"), None) => {
            numbers(json_of(body)).any(|id| in_channel(channel, id))
         },
         (Some("messages"), Some("pins"), Some(id)) | (Some("messages" | "pins"), Some(id), _) => {
            id.parse::<u64>().is_ok_and(|id| in_channel(channel, id))
         },
         _ => false,
      };
      if named {
         return true;
      }
   }
   message_id_fields(json_of(body)).any(|id| marks.contains_key(&id))
}

/// The JSON a request body carries: the body itself, or a multipart body's
/// `payload_json` part, whose files are never read. Nothing for a multipart
/// body without one.
fn json_of(body: &[u8]) -> &[u8] {
   let Some(rest) = body.strip_prefix(b"--") else {
      return body;
   };
   let Some(boundary) = rest
      .windows(2)
      .position(|pair| pair == b"\r\n")
      .map(|end| &body[..end + 2])
      .filter(|delimiter| delimiter.len() <= 2 + 200)
   else {
      return body;
   };
   let mut parts = Vec::new();
   let mut at = 0;
   while let Some(found) = body.get(at..).and_then(|tail| {
      tail.windows(boundary.len()).position(|window| window == boundary)
   }) {
      parts.push(at + found + boundary.len());
      at += found + boundary.len();
   }
   for (index, &start) in parts.iter().enumerate() {
      let end = parts.get(index + 1).map_or(body.len(), |next| next - boundary.len());
      let part = &body[start.min(end)..end];
      let Some(split) = part.windows(4).position(|window| window == b"\r\n\r\n") else {
         continue;
      };
      let headers = &part[..split];
      if headers.windows(PAYLOAD.len()).any(|window| window.eq_ignore_ascii_case(PAYLOAD)) {
         let content = &part[split + 4..];
         return content.strip_suffix(b"\r\n").unwrap_or(content);
      }
   }
   &[]
}

/// The ids in `"message_id": <id>` or `"message_id": "<id>"` fields anywhere
/// in `body`. A message's own text holds no such field: JSON escapes its
/// quotes.
fn message_id_fields(body: &[u8]) -> impl Iterator<Item = u64> + '_ {
   const FIELD: &[u8] = b"\"message_id\"";
   let mut at = 0;
   std::iter::from_fn(move || {
      loop {
         let found = body.get(at..)?.windows(FIELD.len()).position(|window| window == FIELD)?;
         let mut rest = &body[at + found + FIELD.len()..];
         at += found + FIELD.len();
         rest = rest.trim_ascii_start();
         let Some(after) = rest.strip_prefix(b":") else {
            continue;
         };
         let after = after.trim_ascii_start();
         let after = after.strip_prefix(b"\"").unwrap_or(after);
         let digits = after.iter().take_while(|byte| byte.is_ascii_digit()).count();
         if let Some(id) = std::str::from_utf8(&after[..digits]).ok().and_then(|run| run.parse().ok()) {
            return Some(id);
         }
      }
   })
}

/// Every run of ASCII digits in `bytes` that fits a `u64`.
fn numbers(bytes: &[u8]) -> impl Iterator<Item = u64> + '_ {
   bytes
      .split(|byte| !byte.is_ascii_digit())
      .filter(|run| !run.is_empty() && run.len() <= 20)
      .filter_map(|run| std::str::from_utf8(run).ok()?.parse::<u64>().ok())
}

#[cfg(test)]
mod tests {
   use super::*;

   // One test owns the global marks, so parallel tests never see each other's.
   #[test]
   fn marked_messages_stop_writes_that_act_on_them_only() {
      let (fake, channel) = (1_444_000_000_000_000_001_u64, 22);
      let mine = "fake-messages";
      assert!(!names_marked("POST", &format!("/channels/{channel}/messages/{fake}/ack"), b""));
      assert!(!mark(mine, channel, 0));
      assert!(!mark(mine, 0, fake));
      assert!(mark(mine, channel, fake));
      // Another plugin can neither take nor drop the mark.
      assert!(!mark("other", 23, fake));
      unmark("other", fake);
      // Reactions, edits, deletes, read marks and pins name it in the path.
      assert!(names_marked("PUT", &format!("/channels/22/messages/{fake}/reactions/x/@me"), b""));
      assert!(names_marked("PATCH", &format!("/channels/22/messages/{fake}"), b"{}"));
      assert!(names_marked("DELETE", &format!("/channels/22/messages/{fake}"), b""));
      assert!(names_marked("POST", &format!("/channels/22/messages/{fake}/ack"), b"{}"));
      assert!(names_marked("PUT", &format!("/channels/22/pins/{fake}"), b""));
      assert!(names_marked("PUT", &format!("/channels/22/messages/pins/{fake}"), b""));
      assert!(!names_marked("PUT", "/channels/22/messages/pins/5", b""));
      // A mark can't move to another channel.
      assert!(!mark(mine, 23, fake));
      assert!(names_marked("POST", "/channels/22/messages/bulk-delete", format!(r#"{{"messages":["{fake}"]}}"#).as_bytes()));
      // Only in its own channel.
      assert!(!names_marked("DELETE", &format!("/channels/23/messages/{fake}"), b""));
      assert!(!names_marked("POST", "/channels/23/messages/bulk-delete", format!(r#"{{"messages":["{fake}"]}}"#).as_bytes()));
      // A reply or forward names it in its body, quoted or not.
      let reply = format!(r#"{{"content":"hi","message_reference":{{"message_id":"{fake}"}}}}"#);
      assert!(names_marked("POST", "/channels/22/messages", reply.as_bytes()));
      let forward = format!(r#"{{"message_reference":{{"type":1,"message_id": {fake},"channel_id":"22"}}}}"#);
      assert!(names_marked("POST", "/channels/9/messages", forward.as_bytes()));
      // In a multipart body, its payload_json after a large file, but never a file's own text.
      let part = |name: &str, content: &[u8]| {
         let mut part = format!("--b0und\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\n")
            .into_bytes();
         part.extend_from_slice(content);
         part.extend_from_slice(b"\r\n");
         part
      };
      let file = format!(r#"{{"message_id":"{fake}"}}"#);
      let mut multipart = part("files[0]", &vec![0xAB_u8; 3 << 20]);
      multipart.extend(part("payload_json", reply.as_bytes()));
      multipart.extend_from_slice(b"--b0und--\r\n");
      assert!(names_marked("POST", "/channels/22/messages", &multipart));
      let mut upload = part("payload_json", br#"{"content":"a file"}"#);
      upload.extend(part("files[0]", file.as_bytes()));
      upload.extend_from_slice(b"--b0und--\r\n");
      assert!(!names_marked("POST", "/channels/22/messages", &upload));
      // A message that only quotes the id in its text, or a file holding it, goes out.
      let quoted = format!(r#"{{"content":"see {fake} and \"message_id\":\"{fake}\""}}"#);
      assert!(!names_marked("POST", "/channels/22/messages", quoted.as_bytes()));
      assert!(!names_marked("POST", "/x", format!("[{fake}]").as_bytes()));
      // Reads still go out, so history pages around it load.
      assert!(!names_marked("GET", &format!("/channels/22/messages?before={fake}"), b""));
      // Other ids, and longer numbers that merely contain it, pass.
      assert!(!names_marked("POST", "/channels/22/messages/1444000000000000002/ack", b""));
      assert!(!names_marked("DELETE", &format!("/channels/22/messages/{fake}9"), b""));
      unmark(mine, fake);
      assert!(!names_marked("DELETE", &format!("/channels/22/messages/{fake}"), b""));
      // The cap holds, and a mark already held may be renewed at the cap.
      for id in 1..=MOST as u64 {
         assert!(mark(mine, 1, id));
      }
      assert!(!mark(mine, 1, MOST as u64 + 1));
      assert!(mark(mine, 1, 5));
      for id in 1..=MOST as u64 {
         unmark(mine, id);
      }
      assert!(!ANY.load(Ordering::Acquire));
   }
}
