//! The account's activity, shown through the client's own local RPC socket
//! (`discord-ipc-N`) as a game's SDK sets it.
//!
//! It needs nothing located in the binary. Discord keeps a connection's activity only while it stays
//! open, so each plugin and application holds one, shared by every handle to
//! it, and closing it clears what it showed.

use std::{
   collections::HashMap,
   io::{
      Read,
      Write,
   },
   sync::{
      Arc,
      LazyLock,
      Mutex,
      PoisonError,
      atomic::{
         AtomicU64,
         Ordering,
      },
   },
};

use serde_json::{
   Value,
   json,
};

const HANDSHAKE: u32 = 0;
const FRAME: u32 = 1;
const CLOSE: u32 = 2;
const PING: u32 = 3;
const PONG: u32 = 4;

/// Longer replies are not Discord's.
const MAX_FRAME: usize = 64 * 1024;
/// Frames read past others before a reply counts as lost.
const MAX_SKIPPED: usize = 16;
/// Open connections over every plugin. Discord shows one activity per
/// application, so a plugin needs one or two.
const MAX_CONNECTIONS: usize = 8;

#[cfg(windows)]
type Stream = std::fs::File;
#[cfg(unix)]
type Stream = std::os::unix::net::UnixStream;

struct Connection {
   stream: Arc<Mutex<Stream>>,
   /// Live handles.
   held:   usize,
}

type Key = (String, u64);

static OPEN: LazyLock<Mutex<HashMap<Key, Connection>>> = LazyLock::new(Mutex::default);
static NONCE: AtomicU64 = AtomicU64::new(1);

/// Keeps an application's activity up while it lives.
pub struct Holding {
   key: Key,
}

impl Drop for Holding {
   fn drop(&mut self) {
      let mut open = OPEN.lock().unwrap_or_else(PoisonError::into_inner);
      if let Some(connection) = open.get_mut(&self.key) {
         connection.held -= 1;
         if connection.held == 0 {
            // Closing the socket is what clears the activity.
            open.remove(&self.key);
         }
      }
   }
}

/// Shows `activity` (an RPC `SET_ACTIVITY` activity object, or null to show
/// none) for `plugin` as application `client_id`. Blocks on the socket, so
/// never call it from a UI thread.
pub fn show(plugin: &str, client_id: u64, activity: &str) -> Result<Holding, String> {
   let activity = serde_json::from_str::<Value>(activity)
      .map_err(|err| format!("the activity is not JSON: {err}"))?;
   if !(activity.is_object() || activity.is_null()) {
      return Err("the activity is not an object or null".to_owned());
   }
   let key = (plugin.to_owned(), client_id);
   let stream = if let Some(stream) = hold(&key) {
      stream
   } else {
      let open = OPEN.lock().unwrap_or_else(PoisonError::into_inner).len();
      if open >= MAX_CONNECTIONS {
         return Err(format!("{MAX_CONNECTIONS} activities are open already"));
      }
      let mut stream = connect()?;
      handshake(&mut stream, client_id)?;
      adopt(&key, stream)
   };
   // Holds a count from here, so a failure lets go of it on the way out.
   let holding = Holding { key };
   let mut stream = stream.lock().unwrap_or_else(PoisonError::into_inner);
   let nonce = NONCE.fetch_add(1, Ordering::Relaxed).to_string();
   set_activity(&mut *stream, std::process::id(), &nonce, &activity)?;
   drop(stream);
   Ok(holding)
}

/// Another count on the connection `key` already has.
fn hold(key: &Key) -> Option<Arc<Mutex<Stream>>> {
   let mut open = OPEN.lock().unwrap_or_else(PoisonError::into_inner);
   let connection = open.get_mut(key)?;
   connection.held += 1;
   let stream = Arc::clone(&connection.stream);
   drop(open);
   Some(stream)
}

/// Keeps `stream` for `key` with one count, or counts the one another call
/// opened meanwhile and closes `stream`.
fn adopt(key: &Key, stream: Stream) -> Arc<Mutex<Stream>> {
   let mut open = OPEN.lock().unwrap_or_else(PoisonError::into_inner);
   let connection = open.entry(key.clone()).or_insert_with(|| {
      Connection {
         stream: Arc::new(Mutex::new(stream)),
         held:   0,
      }
   });
   connection.held += 1;
   let stream = Arc::clone(&connection.stream);
   drop(open);
   stream
}

/// The frame Discord's RPC socket takes: opcode and length, little-endian,
/// then the JSON.
fn encode(op: u32, payload: &str) -> Vec<u8> {
   let len = u32::try_from(payload.len()).unwrap_or(u32::MAX);
   let mut frame = Vec::with_capacity(8 + payload.len());
   frame.extend_from_slice(&op.to_le_bytes());
   frame.extend_from_slice(&len.to_le_bytes());
   frame.extend_from_slice(payload.as_bytes());
   frame
}

fn read_frame(stream: &mut impl Read) -> Result<(u32, Value), String> {
   let mut header = [0; 8];
   stream
      .read_exact(&mut header)
      .map_err(|err| format!("the RPC socket closed: {err}"))?;
   let [o0, o1, o2, o3, l0, l1, l2, l3] = header;
   let op = u32::from_le_bytes([o0, o1, o2, o3]);
   let len = usize::try_from(u32::from_le_bytes([l0, l1, l2, l3])).unwrap_or(usize::MAX);
   if len > MAX_FRAME {
      return Err(format!("the RPC socket sent a {len} byte frame"));
   }
   let mut body = vec![0; len];
   stream
      .read_exact(&mut body)
      .map_err(|err| format!("the RPC socket closed: {err}"))?;
   let body = serde_json::from_slice(&body).map_err(|err| format!("the RPC reply: {err}"))?;
   Ok((op, body))
}

/// Why Discord closed or refused, from a `CLOSE` frame or an `ERROR` reply.
fn reason(body: &Value) -> String {
   let message = body
      .pointer("/data/message")
      .or_else(|| body.get("message"))
      .and_then(Value::as_str)
      .unwrap_or("no reason given");
   format!("Discord refused: {message}")
}

fn handshake(stream: &mut (impl Read + Write), client_id: u64) -> Result<(), String> {
   let hello = json!({ "v": 1, "client_id": client_id.to_string() }).to_string();
   stream
      .write_all(&encode(HANDSHAKE, &hello))
      .map_err(|err| format!("the RPC socket: {err}"))?;
   match read_frame(stream)? {
      (FRAME, body) if body.get("evt").and_then(Value::as_str) == Some("READY") => Ok(()),
      (_, body) => Err(reason(&body)),
   }
}

fn set_activity(
   stream: &mut (impl Read + Write),
   pid: u32,
   nonce: &str,
   activity: &Value,
) -> Result<(), String> {
   let command = json!({
      "cmd": "SET_ACTIVITY",
      "args": { "pid": pid, "activity": activity },
      "nonce": nonce,
   });
   stream
      .write_all(&encode(FRAME, &command.to_string()))
      .map_err(|err| format!("the RPC socket: {err}"))?;
   for _ in 0..MAX_SKIPPED {
      match read_frame(stream)? {
         (PING, body) => {
            stream
               .write_all(&encode(PONG, &body.to_string()))
               .map_err(|err| format!("the RPC socket: {err}"))?;
         },
         (CLOSE, body) => return Err(reason(&body)),
         (FRAME, body) if body.get("nonce").and_then(Value::as_str) == Some(nonce) => {
            return match body.get("evt").and_then(Value::as_str) {
               Some("ERROR") => Err(reason(&body)),
               _ => Ok(()),
            };
         },
         _ => {},
      }
   }
   Err("Discord never answered SET_ACTIVITY".to_owned())
}

/// This client's own RPC socket: several clients can run at once, each
/// taking the lowest free `discord-ipc-N`.
#[cfg(windows)]
fn connect() -> Result<Stream, String> {
   use std::os::windows::io::AsRawHandle;

   #[link(name = "kernel32")]
   unsafe extern "system" {
      fn GetNamedPipeServerProcessId(pipe: *mut std::ffi::c_void, pid: *mut u32) -> i32;
   }

   let own = std::process::id();
   for n in 0..10 {
      let path = format!(r"\\.\pipe\discord-ipc-{n}");
      let Ok(pipe) = std::fs::OpenOptions::new().read(true).write(true).open(&path) else {
         continue;
      };
      let mut server = 0;
      // SAFETY: `pipe` is an open pipe client handle and `server` a valid out
      // pointer.
      let known = unsafe { GetNamedPipeServerProcessId(pipe.as_raw_handle(), &raw mut server) };
      if known != 0 && server == own {
         return Ok(pipe);
      }
   }
   Err("this client's RPC socket is not open".to_owned())
}

/// The first `discord-ipc-N` in the client's runtime folders, which belongs
/// to it unless another client shares the folder.
#[cfg(unix)]
fn connect() -> Result<Stream, String> {
   let folders = ["XDG_RUNTIME_DIR", "TMPDIR", "TMP", "TEMP"]
      .iter()
      .filter_map(std::env::var_os)
      .map(std::path::PathBuf::from)
      .chain([std::path::PathBuf::from("/tmp")]);
   for folder in folders {
      for n in 0..10 {
         if let Ok(stream) = Stream::connect(folder.join(format!("discord-ipc-{n}"))) {
            return Ok(stream);
         }
      }
   }
   Err("this client's RPC socket is not open".to_owned())
}

#[cfg(test)]
mod tests {
   use std::io::Cursor;

   use super::*;

   /// Replies queued in `input`, and what was written to it.
   struct Fake {
      input:  Cursor<Vec<u8>>,
      output: Vec<u8>,
   }

   impl Fake {
      fn replying(frames: &[(u32, Value)]) -> Self {
         let input = frames
            .iter()
            .flat_map(|(op, body)| encode(*op, &body.to_string()))
            .collect();
         Self {
            input:  Cursor::new(input),
            output: Vec::new(),
         }
      }

      fn sent(&self) -> Vec<(u32, Value)> {
         let mut out = Cursor::new(self.output.clone());
         let mut frames = Vec::new();
         while let Ok(frame) = read_frame(&mut out) {
            frames.push(frame);
         }
         frames
      }
   }

   impl Read for Fake {
      fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
         self.input.read(buf)
      }
   }

   impl Write for Fake {
      fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
         self.output.write(buf)
      }

      fn flush(&mut self) -> std::io::Result<()> {
         Ok(())
      }
   }

   #[test]
   fn a_frame_is_its_opcode_length_then_json() {
      assert_eq!(encode(1, "{}"), [1, 0, 0, 0, 2, 0, 0, 0, b'{', b'}']);
      let mut back = Cursor::new(encode(3, r#"{"a":1}"#));
      assert_eq!(read_frame(&mut back).unwrap(), (3, json!({ "a": 1 })));
   }

   #[test]
   fn an_oversized_frame_is_refused_unread() {
      let mut huge = Cursor::new([1, 0, 0, 0, 0, 0, 2, 0].to_vec());
      assert!(read_frame(&mut huge).unwrap_err().contains("byte frame"));
   }

   #[test]
   fn the_handshake_sends_the_application_and_waits_for_ready() {
      let mut fake = Fake::replying(&[(FRAME, json!({ "cmd": "DISPATCH", "evt": "READY" }))]);
      handshake(&mut fake, 1_470_554_657_506_984_069).unwrap();
      assert_eq!(fake.sent(), [(HANDSHAKE, json!({
         "v": 1,
         "client_id": "1470554657506984069",
      }))]);
   }

   #[test]
   fn a_refused_handshake_says_why() {
      let mut fake = Fake::replying(&[(CLOSE, json!({ "code": 4000, "message": "Invalid Client ID" }))]);
      assert_eq!(handshake(&mut fake, 1).unwrap_err(), "Discord refused: Invalid Client ID");
   }

   #[test]
   fn set_activity_answers_pings_and_skips_other_replies() {
      let mut fake = Fake::replying(&[
         (PING, json!({ "n": 1 })),
         (FRAME, json!({ "evt": null, "nonce": "other" })),
         (FRAME, json!({ "cmd": "SET_ACTIVITY", "evt": null, "nonce": "7" })),
      ]);
      set_activity(&mut fake, 42, "7", &json!({ "details": "x" })).unwrap();
      assert_eq!(fake.sent(), [
         (FRAME, json!({
            "cmd": "SET_ACTIVITY",
            "args": { "pid": 42, "activity": { "details": "x" } },
            "nonce": "7",
         })),
         (PONG, json!({ "n": 1 })),
      ]);
   }

   #[test]
   fn an_error_reply_fails_with_discords_message() {
      let mut fake = Fake::replying(&[(FRAME, json!({
         "evt": "ERROR",
         "nonce": "1",
         "data": { "code": 4000, "message": "child \"activity\" fails" },
      }))]);
      let err = set_activity(&mut fake, 1, "1", &Value::Null).unwrap_err();
      assert_eq!(err, "Discord refused: child \"activity\" fails");
   }

   #[test]
   fn a_socket_that_never_answers_gives_up() {
      let frames = vec![(FRAME, json!({ "nonce": "other" })); MAX_SKIPPED];
      let mut fake = Fake::replying(&frames);
      assert!(set_activity(&mut fake, 1, "1", &Value::Null).is_err());
   }

   #[test]
   fn only_objects_and_null_show() {
      assert!(matches!(show("p", 1, "[1]"), Err(err) if err.contains("not an object")));
      assert!(matches!(show("p", 1, "{"), Err(err) if err.contains("not JSON")));
   }
}
