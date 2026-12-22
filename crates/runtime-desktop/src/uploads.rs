//! The upload hooks on the client's own outgoing attachment requests and
//! message sends.
//!
//! Discord uploads a message's files before it posts the message: the
//! `POST /channels/{id}/attachments` request names them, the bytes go to the
//! storage host, and the message then refers to them by id. The hooks run on
//! the two requests the client makes, so a plugin sees every file from
//! drag-drop, paste or the Upload button, and may rename, drop or reorder them.
//! Files a plugin adds need bytes the client has already sent, so the desktop
//! leaves those out with a log line; a host that carries the bytes (the
//! harness) sends them.

use phoenix_runtime::wasm::imports::UploadFile;
use serde_json::Value;

/// The channel of `path` and the array its body holds the files in, for the two requests
/// that carry them: the attachment request and the message that refers to it.
fn request(path: &str) -> Option<(&str, &'static str)> {
   let clean = path.split(['?', '#']).next()?;
   let rest = clean.strip_prefix("/channels/")?;
   let (channel, tail) = rest.split_once('/')?;
   if channel.is_empty() || !channel.bytes().all(|byte| byte.is_ascii_digit()) {
      return None;
   }
   let key = match tail {
      "attachments" => "files",
      "messages" => "attachments",
      _ => return None,
   };
   Some((channel, key))
}

/// The files `body`'s `key` array holds, for the hooks.
fn files_of(body: &Value, key: &str) -> Vec<UploadFile> {
   let Some(files) = body.get(key).and_then(Value::as_array) else {
      return Vec::new();
   };
   files
      .iter()
      .enumerate()
      .map(|(index, file)| UploadFile {
         file:         u32::try_from(index).ok(),
         filename:     text(file, "filename").unwrap_or_default(),
         content_type: text(file, "content_type").or_else(|| text(file, "contentType")),
         size:         file
            .get("size")
            .or_else(|| file.get("file_size"))
            .and_then(Value::as_u64),
         bytes:        None,
      })
      .collect()
}

fn text(file: &Value, key: &str) -> Option<String> {
   file.get(key)?.as_str().map(str::to_owned)
}

/// Renames at the attachment request, where nothing else is safe: the client pairs the
/// upload slots it gets back with its own files by place, so the list must keep every file,
/// in order. Says whether a name changed.
fn apply_picked(body: &mut Value, key: &str, answer: Vec<UploadFile>) -> bool {
   let Some(array) = body.get_mut(key).and_then(Value::as_array_mut) else {
      return false;
   };
   let in_order = answer.len() == array.len()
      && answer
         .iter()
         .enumerate()
         .all(|(index, file)| file.file == u32::try_from(index).ok());
   if !in_order {
      log::warn!("uploads: a hook at the attachment request must keep every file, in order");
      return false;
   }
   let original = array.clone();
   for (entry, file) in array.iter_mut().zip(answer) {
      if let Some(object) = entry.as_object_mut() {
         object.insert("filename".to_owned(), Value::String(file.filename));
      }
   }
   *array != original
}

/// Puts `answer` in `body`'s `key` array and says whether that changed it. A file naming
/// one of the client's keeps it, renamed when its name differs; one the client sent with
/// bytes to add is left out here, since its bytes never reach this request.
fn apply(body: &mut Value, key: &str, answer: Vec<UploadFile>) -> bool {
   let Some(array) = body.get_mut(key).and_then(Value::as_array_mut) else {
      return false;
   };
   let original = array.clone();
   let mut kept = Vec::with_capacity(answer.len());
   for file in answer {
      let Some(index) = file.file.and_then(|index| usize::try_from(index).ok()) else {
         log::warn!(
            "uploads: a plugin added {:?}, which the client's own upload can't carry",
            file.filename
         );
         continue;
      };
      let Some(mut entry) = original.get(index).cloned() else {
         continue;
      };
      if let Some(object) = entry.as_object_mut() {
         object.insert("filename".to_owned(), Value::String(file.filename));
      }
      kept.push(entry);
   }
   let changed = kept != original;
   *array = kept;
   changed
}

/// `body`, the JSON of the client's `POST` to `path`, after the upload hooks, or `None`
/// when none changed it. Blocks on each plugin.
#[must_use]
pub fn rewrite(path: &str, body: &[u8]) -> Option<Vec<u8>> {
   let (channel, key) = request(path)?;
   if !phoenix_runtime::wasm_intercepts_uploads() {
      return None;
   }
   let mut json: Value = serde_json::from_slice(body).ok()?;
   let files = files_of(&json, key);
   if files.is_empty() {
      return None;
   }
   let answer = phoenix_runtime::wasm_on_upload(files, Some(channel))?;
   let changed = if key == "files" {
      apply_picked(&mut json, key, answer)
   } else {
      apply(&mut json, key, answer)
   };
   if !changed {
      return None;
   }
   serde_json::to_vec(&json).ok()
}

#[cfg(test)]
mod tests {
   use serde_json::json;

   use super::*;

   fn file(index: u32, name: &str) -> UploadFile {
      UploadFile {
         file:         Some(index),
         filename:     name.to_owned(),
         content_type: None,
         size:         None,
         bytes:        None,
      }
   }

   #[test]
   fn only_the_clients_own_file_requests_are_matched() {
      assert_eq!(request("/channels/1/attachments"), Some(("1", "files")));
      assert_eq!(request("/channels/1/messages"), Some(("1", "attachments")));
      assert_eq!(
         request("/channels/1/messages?x=1"),
         Some(("1", "attachments"))
      );
      assert_eq!(request("/channels/1/messages/2"), None);
      assert_eq!(request("/channels/x/messages"), None);
      assert_eq!(request("/users/@me/attachments"), None);
   }

   #[test]
   fn files_come_in_order_with_their_sizes() {
      let body = json!({"files": [
         {"id": "0", "filename": "a.png", "file_size": 12, "content_type": "image/png"},
         {"id": "1", "filename": "b.txt", "size": 3}
      ]});
      let files = files_of(&body, "files");
      assert_eq!(files.len(), 2);
      assert_eq!(files[0], UploadFile {
         file:         Some(0),
         filename:     "a.png".to_owned(),
         content_type: Some("image/png".to_owned()),
         size:         Some(12),
         bytes:        None
      });
      assert_eq!(files[1].file, Some(1));
      assert_eq!(files[1].size, Some(3));
   }

   #[test]
   fn a_kept_file_can_be_renamed_and_others_dropped() {
      let mut body = json!({"attachments": [
         {"id": "1", "filename": "one.png", "uploaded_filename": "up/one"},
         {"id": "2", "filename": "two.txt", "uploaded_filename": "up/two"}
      ]});
      assert!(apply(&mut body, "attachments", vec![
         file(1, "two.txt"),
         file(0, "renamed.png")
      ]));
      let sent = &body["attachments"];
      assert_eq!(sent[0]["filename"], "two.txt");
      assert_eq!(sent[0]["uploaded_filename"], "up/two", "the upload stays");
      assert_eq!(sent[1]["filename"], "renamed.png");
      assert_eq!(sent[1]["uploaded_filename"], "up/one");
   }

   #[test]
   fn the_attachment_request_only_takes_renames_in_order() {
      let mut body = json!({"files": [{"filename": "a.png"}, {"filename": "b.txt"}]});
      assert!(
         !apply_picked(&mut body, "files", vec![file(1, "b.txt"), file(0, "a.png")]),
         "a reorder would pair the upload slots with the wrong files"
      );
      assert_eq!(body, json!({"files": [{"filename": "a.png"}, {"filename": "b.txt"}]}));
      assert!(!apply_picked(&mut body, "files", vec![file(0, "a.png")]));
      assert!(apply_picked(&mut body, "files", vec![
         file(0, "x.png"),
         file(1, "b.txt")
      ]));
      assert_eq!(body, json!({"files": [{"filename": "x.png"}, {"filename": "b.txt"}]}));
   }

   #[test]
   fn an_unchanged_answer_leaves_the_body_alone() {
      let mut body = json!({"files": [{"filename": "a.png"}]});
      assert!(!apply(&mut body, "files", vec![file(0, "a.png")]));
      assert_eq!(body, json!({"files": [{"filename": "a.png"}]}));
   }

   #[test]
   fn a_file_with_no_bytes_to_add_is_left_out() {
      let mut body = json!({"files": [{"filename": "a.png"}]});
      let added = UploadFile {
         file:         None,
         filename:     "b.png".to_owned(),
         content_type: Some("image/png".to_owned()),
         size:         None,
         bytes:        Some(vec![1, 2]),
      };
      assert!(!apply(&mut body, "files", vec![file(0, "a.png"), added]));
      assert_eq!(body, json!({"files": [{"filename": "a.png"}]}));
   }
}
