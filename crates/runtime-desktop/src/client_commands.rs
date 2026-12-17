//! libdiscord's named commands ([`phoenix_sigs::locate::commands`]): a
//! `{"type": name, ...args}` JSON request in, a JSON reply out, through the
//! client's own command runner.
//!
//! Commands run on one Sunbird thread that has entered Discord's Tokio
//! runtime, as plugin HTTP requests do (`discord/outgoing.rs`), and are
//! polled with a real waker until they answer or [`COMMAND_TIMEOUT`] passes.
//! On Discord's own threads, for the chat bar's Reply on the UI thread, and
//! for the `get_state` that tells which account a client is, a command is
//! polled once in place and comes back as
//! [`Error::Pending`] when it would have to wait. Anywhere else a command is
//! never polled outside Discord's runtime: one that spawns a task there takes
//! Discord down, so without the command thread it is refused.

use std::{
   cell::Cell,
   ffi::c_void,
   mem::MaybeUninit,
   sync::{
      Arc,
      Mutex,
      OnceLock,
      PoisonError,
      atomic::{
         AtomicBool,
         AtomicUsize,
         Ordering,
      },
      mpsc::{
         self,
         Receiver,
         RecvTimeoutError,
         Sender,
         SyncSender,
      },
   },
   task::{
      Context,
      Wake,
      Waker,
   },
   thread,
   time::{
      Duration,
      Instant,
   },
};

use phoenix_hook::image::Image;
use phoenix_sigs::locate::commands;

/// `Pin<Box<dyn Future<Output = Vec<u8>>>>`.
#[repr(C)]
struct RawFuture {
   ptr:    *mut u8,
   vtable: *const FutureVtable,
}

#[repr(C)]
struct FutureVtable {
   drop:  Option<unsafe fn(*mut u8)>,
   size:  usize,
   align: usize,
   /// Rust ABI, `Poll<Vec<u8>>` through the return slot.
   poll:  unsafe fn(*mut u8, *mut Context<'_>) -> RawPoll,
}

/// `Poll<Vec<u8>>`: the reply's `{cap, ptr, len}`, `cap` all ones while
/// pending, when only `cap` is written.
#[repr(C)]
struct RawPoll {
   cap: usize,
   ptr: MaybeUninit<*mut u8>,
   len: MaybeUninit<usize>,
}

const PENDING: usize = usize::MAX;

/// Rust ABI, the box and its vtable returned in two registers.
type RunnerFn = unsafe fn(*const AtomicUsize, *const u8, usize) -> RawFuture;
type GetFn = unsafe extern "C" fn(*mut u8, *const usize, u64) -> *mut u8;
/// `Client::new`'s future poll, Rust ABI.
type ClientPollFn = unsafe fn(*mut u8, *mut c_void) -> ClientPoll;

/// `Poll<Result<Client, E>>` in two registers: the variant, then the
/// client's `Arc` or the error.
#[repr(C)]
#[derive(Clone, Copy)]
struct ClientPoll {
   variant: usize,
   value:   usize,
}

const CLIENT_OK: usize = 0;

static RUNNER: OnceLock<RunnerFn> = OnceLock::new();
static ORIG_GET: OnceLock<GetFn> = OnceLock::new();
static ORIG_CLIENT_POLL: OnceLock<ClientPollFn> = OnceLock::new();
/// The chat bar's client once it has drawn.
static ON_SCREEN: AtomicUsize = AtomicUsize::new(0);
/// Every client seen, oldest first, each holding one strong count. Every
/// signed-in account has its own, and a login signed out stays here (nothing
/// is ever freed), so who is signed in is read from [`held_by_discord`] and
/// the newest login of an account wins.
static KEPT: Mutex<Vec<usize>> = Mutex::new(Vec::new());
/// Each client's user, which never changes: a client is one account's login.
static USERS: Mutex<Vec<(usize, String)>> = Mutex::new(Vec::new());

#[derive(Debug)]
pub enum Error {
   /// The runner is not located, or no client has been seen yet.
   Unavailable,
   /// The command awaits Discord's runtime, which this caller can't wait on.
   Pending,
   /// The command did not answer within [`COMMAND_TIMEOUT`], and was dropped.
   Timeout,
   /// The reply is not UTF-8.
   Reply,
   /// No client is signed in as the account asked for.
   NoAccount,
}

pub fn install(image: &Image<'static>, ix: &crate::located::LazyIndex<'_>) {
   let found = match crate::located::COMMANDS.get(ix) {
      Ok(found) => found,
      Err(err) => {
         log::warn!("commands: {err}, plugins fall back to the UI");
         return;
      },
   };
   // SAFETY: the located runner, whose Rust-ABI signature `RunnerFn` spells.
   let _ = RUNNER.set(unsafe { std::mem::transmute::<usize, RunnerFn>(found.runner) });
   log::info!("commands: runner @ {:#x}", found.runner);
   match found.pending_get {
      // SAFETY: runs from `prepare` before Discord's threads, and
      // `get_detour` has the getter's signature with the return slot first.
      Some(getter) => {
         if let Some(orig) = unsafe {
            crate::hook_sret::<GetFn>(
               image,
               getter,
               get_detour as *const () as usize,
               "commands: pending reply hook failed",
            )
         } {
            let _ = ORIG_GET.set(orig);
         }
      },
      None => {
         log::warn!("commands: no pending reply getter, the newest account's client runs them");
      },
   }
   match crate::located::get("commands::client_new", || commands::client_new(ix)) {
      // SAFETY: runs from `prepare` before Discord builds a client, and
      // `client_poll_detour` has the poll's Rust-ABI signature.
      Ok(poll) => {
         if let Some(orig) = unsafe {
            crate::hook::<ClientPollFn>(
               image,
               poll,
               client_poll_detour as *const () as usize,
               "commands: Client::new hook failed",
            )
         } {
            let _ = ORIG_CLIENT_POLL.set(orig);
         }
      },
      Err(err) => log::warn!("commands: {err}, the client comes from the chat bar"),
   }
}

/// Keeps each client `Client::new` builds, so commands run from startup.
unsafe fn client_poll_detour(future: *mut u8, cx: *mut c_void) -> ClientPoll {
   let orig = *ORIG_CLIENT_POLL
      .get()
      .expect("the detour only runs once ORIG_CLIENT_POLL is set");
   // SAFETY: forwards the poll's arguments.
   let polled = unsafe { orig(future, cx) };
   if polled.variant == CLIENT_OK && polled.value != 0 {
      keep(polled.value);
      log::info!("commands: a client is ready");
   }
   polled
}

/// Keeps `arc` alive with one strong count, the first time it is seen.
fn keep(arc: usize) {
   let mut kept = KEPT.lock().unwrap_or_else(PoisonError::into_inner);
   if !kept.contains(&arc) {
      // ponytail: each client keeps one strong count for the app's life, one
      // per account login, so it never adds up.
      // SAFETY: `arc` is a live client `Arc`, whose strong count is its first
      // word.
      unsafe { (*(arc as *const AtomicUsize)).fetch_add(1, Ordering::Relaxed) };
      kept.push(arc);
   }
}

/// The client of the account in front: the one signed in as Desktop's main
/// account, which follows account switches before any chat bar draws, else
/// the chat bar's once it has drawn, else the newest.
fn client() -> Option<usize> {
   let kept = KEPT.lock().unwrap_or_else(PoisonError::into_inner).clone();
   let on_screen = ON_SCREEN.load(Ordering::Acquire);
   main_client(&kept)
      .or_else(|| (on_screen != 0).then_some(on_screen))
      .or_else(|| kept.last().copied())
}

/// Whether commands run here inside Discord's runtime: the runner is located
/// and this build hands them to its command thread.
pub fn in_runtime() -> bool {
   RUNNER.get().is_some()
}

/// Whose session a plugin's Discord request goes out with.
#[derive(Debug, PartialEq, Eq)]
pub enum Front {
   /// The user id of the account in front.
   User(String),
   /// No client has come up yet, so no account is in front.
   NotReady,
   /// The accounts can't be told apart, for this reason.
   Unknown(&'static str),
}

/// The account in front, the one [`run`] runs commands as.
pub fn front() -> Front {
   if RUNNER.get().is_none() {
      return Front::Unknown("the command runner is not located");
   }
   if ORIG_CLIENT_POLL.get().is_none() && ORIG_GET.get().is_none() {
      return Front::Unknown("neither Client::new nor the chat bar's client is hooked");
   }
   let Some(arc) = client() else {
      return Front::NotReady;
   };
   user_of(arc).map_or(
      Front::Unknown("the client's get_state names no user"),
      Front::User,
   )
}

/// Whether Discord's clients are kept as they come up, so their own memory
/// can say which credential each account signs in with.
pub fn clients_kept() -> bool {
   ORIG_CLIENT_POLL.get().is_some() || ORIG_GET.get().is_some()
}

/// How far into a client's `ArcInner` its session is looked for. 2.0.100825
/// keeps it at 0x338 on Linux.
const SESSION_SPAN: usize = 0x800;
/// A longer string is no credential, which keeps a stray match from reading
/// far.
const MAX_CREDENTIAL: usize = 0x400;

/// The credentials Discord's clients signed in as `user` hold right now, read
/// from each client's own memory to be compared and dropped, never logged or
/// kept.
///
/// A client keeps its credential as an `Arc<String>` directly followed by the
/// user id it signs in as, so a slot counts only when that user id sits right
/// after it. Nothing assumes where the pair sits, and a build that splits it
/// pairs no credential, so plugin requests get no session rather than another
/// account's.
///
/// Only the account's current login counts: its newest client Discord still
/// holds, else (for the account in front, whose requests must keep working
/// if Discord's own count can't be told) its newest client. A login signed
/// out and replaced never lends its credential.
pub fn credentials_of(user: &str) -> Vec<Vec<u8>> {
   let kept = KEPT.lock().unwrap_or_else(PoisonError::into_inner).clone();
   front_login(&kept, user).map_or_else(Vec::new, |arc| credentials_of_client(arc, user))
}

/// The credentials of `user`'s login that Discord still holds, and none when
/// that account has none signed in: for acting as a chosen account, where a
/// login signed out must never be used.
pub fn signed_in_credentials_of(user: &str) -> Vec<Vec<u8>> {
   let kept = KEPT.lock().unwrap_or_else(PoisonError::into_inner).clone();
   signed_in_login(&kept, user).map_or_else(Vec::new, |arc| credentials_of_client(arc, user))
}

fn credentials_of_client(arc: usize, user: &str) -> Vec<Vec<u8>> {
   user.parse::<u64>()
      .map_or_else(|_| Vec::new(), |user| credentials_in(arc, user))
}

/// Whether Discord itself still holds the client `arc`: its strong count is
/// above the one [`keep`] added. A login signed out is dropped by Discord, and
/// only that count is left.
fn held_by_discord(arc: usize) -> bool {
   // SAFETY: `arc` is in `KEPT`, whose strong count keeps its `ArcInner`
   // alive; the strong count is its first word.
   let strong = unsafe { (*(arc as *const AtomicUsize)).load(Ordering::Acquire) };
   held_beyond_ours(strong)
}

const fn held_beyond_ours(strong: usize) -> bool {
   strong > 1
}

/// The newest client in `kept` signed in as `user` that Discord still holds.
/// Clients Discord let go are never asked who they are.
fn signed_in_login(kept: &[usize], user: &str) -> Option<usize> {
   newest_of(kept, user, held_by_discord, user_of)
}

/// [`signed_in_login`], else the newest client in `kept` signed in as `user`.
fn front_login(kept: &[usize], user: &str) -> Option<usize> {
   signed_in_login(kept, user).or_else(|| newest_of(kept, user, |_| true, user_of))
}

/// The newest client in `kept` (oldest first) that passes `live` and that
/// `user_of` names as `user`.
fn newest_of(
   kept: &[usize],
   user: &str,
   live: impl Fn(usize) -> bool,
   user_of: impl Fn(usize) -> Option<String>,
) -> Option<usize> {
   kept.iter()
      .rev()
      .copied()
      .filter(|&arc| live(arc))
      .find(|&arc| user_of(arc).as_deref() == Some(user))
}

/// The `Arc<String>` beside `user` in the client `arc`, which [`keep`] holds
/// alive. Reads go through `read_memory`, so a field Discord swaps meanwhile
/// fails the comparison instead of faulting.
fn credentials_in(arc: usize, user: u64) -> Vec<Vec<u8>> {
   let Some(client) = phoenix_hook::x86::read_memory(arc, SESSION_SPAN) else {
      return Vec::new();
   };
   let words = client
      .as_chunks::<8>()
      .0
      .iter()
      .map(|word| u64::from_le_bytes(*word))
      .collect::<Vec<_>>();
   words
      .windows(2)
      .filter(|pair| pair[1] == user)
      .filter_map(|pair| usize::try_from(pair[0]).ok())
      .filter_map(shared_string)
      .collect()
}

/// The bytes of the `String` in the `ArcInner` at `inner`: the strong and
/// weak counts, then `cap`, `ptr` and `len`.
fn shared_string(inner: usize) -> Option<Vec<u8>> {
   if inner == 0 || !inner.is_multiple_of(8) {
      return None;
   }
   let header = phoenix_hook::x86::read_memory(inner, 0x28).filter(|bytes| bytes.len() == 0x28)?;
   let word = |at: usize| {
      header[at..at + 8]
         .try_into()
         .map_or(0, usize::from_le_bytes)
   };
   let (strong, weak, cap, ptr, len) = (word(0), word(8), word(0x10), word(0x18), word(0x20));
   let shaped = (1..=u32::MAX as usize).contains(&strong)
      && (1..=u32::MAX as usize).contains(&weak)
      && ptr != 0
      && (1..=MAX_CREDENTIAL).contains(&len)
      && len <= cap;
   if !shaped {
      return None;
   }
   phoenix_hook::x86::read_memory(ptr, len).filter(|bytes| bytes.len() == len)
}

/// The client in `kept` of Desktop's main account's current login: never one
/// cached from a login since signed out and signed in again.
fn main_client(kept: &[usize]) -> Option<usize> {
   let main = phoenix_runtime::store::main_account(&phoenix_runtime::state()?.files_dir())?;
   front_login(kept, &main)
}

/// The user `arc` is signed in as, asked once per client.
fn user_of(arc: usize) -> Option<String> {
   let cached = USERS
      .lock()
      .unwrap_or_else(PoisonError::into_inner)
      .iter()
      .find(|(client, _)| *client == arc)
      .map(|(_, user)| user.clone());
   if cached.is_some() {
      return cached;
   }
   let user = ask_user(arc)?;
   USERS
      .lock()
      .unwrap_or_else(PoisonError::into_inner)
      .push((arc, user.clone()));
   Some(user)
}

/// The user `arc` is signed in as, from its own `get_state`.
fn ask_user(arc: usize) -> Option<String> {
   #[derive(serde::Deserialize)]
   struct Reply {
      ok: State,
   }
   #[derive(serde::Deserialize)]
   struct State {
      user: User,
   }
   #[derive(serde::Deserialize)]
   struct User {
      id: String,
   }
   // Polled in place as before: it answers from the cache on its first poll,
   // and who an account is must never hinge on the command thread's queue.
   let runner = *RUNNER.get()?;
   let reply = run_here(runner, arc, r#"{"type":"get_state"}"#).ok()?;
   serde_json::from_str::<Reply>(&reply).ok().map(|reply| reply.ok.user.id)
}

unsafe extern "C" fn get_detour(out: *mut u8, client: *const usize, channel: u64) -> *mut u8 {
   if !client.is_null() {
      // SAFETY: `client` is the live `&Client` the composer passes.
      let arc = unsafe { client.read() };
      if arc != 0 {
         if arc != ON_SCREEN.load(Ordering::Relaxed) {
            keep(arc);
            ON_SCREEN.store(arc, Ordering::Release);
            log::debug!("commands: the account on screen's client took over");
            // An account switch redraws the chat bar with the new account's
            // client, before that account sends anything.
            phoenix_runtime::account::nudge_now();
         }
         #[cfg(any(x86_desktop, target_os = "macos"))]
         if let Some(entity) = crate::composer::active_view() {
            crate::redraw::register(
               crate::redraw::Target::Composer { client: arc, channel },
               entity,
            );
         }
      }
   }
   let orig = *ORIG_GET
      .get()
      .expect("the detour only runs once ORIG_GET is set");
   // SAFETY: forwards the getter's arguments.
   unsafe { orig(out, client, channel) }
}

/// Runs `request` (`{"type": name, ...args}`) as the account in front and
/// returns the reply JSON. Keep the client through invalidation because a
/// command can switch the active account. Before sign-in it blocks until a
/// client shows up, for up to [`CLIENT_WAIT`].
pub fn run(request: &str) -> Result<String, Error> {
   // A plugin's video source ask (see `video_source`): Discord's runner has
   // no such command, and the ask must not wait for a client to be refused.
   if let Some(asked) = crate::video_source::parse(request) {
      return asked.and_then(|asked| crate::video_source::set(&asked));
   }
   let arc = wait_for_client().ok_or_else(unavailable)?;
   let reply = run_on(arc, request, false)?;
   if let Some(channel) = reply_invalidation(request, &reply) {
      invalidate_reply(arc, channel);
   }
   Ok(reply)
}

/// Plugins start before Discord has a client for the signed-in account.
const CLIENT_WAIT: Duration = Duration::from_secs(30);

fn wait_for_client() -> Option<usize> {
   RUNNER.get()?;
   let deadline = deadline_within(CLIENT_WAIT);
   loop {
      if let Some(arc) = client() {
         return Some(arc);
      }
      let left = deadline.saturating_duration_since(Instant::now());
      if left.is_zero() {
         return None;
      }
      std::thread::sleep(left.min(Duration::from_millis(250)));
   }
}

/// Why a command can't run: its caller's deadline passed while it waited,
/// or there is nothing to run it on.
fn unavailable() -> Error {
   let passed = phoenix_runtime::discord::command_deadline()
      .is_some_and(|deadline| Instant::now() >= deadline);
   if passed {
      Error::Timeout
   } else {
      Error::Unavailable
   }
}

/// `wait` from now, or the caller's deadline when that comes sooner.
fn deadline_within(wait: Duration) -> Instant {
   let own = Instant::now() + wait;
   phoenix_runtime::discord::command_deadline().map_or(own, |deadline| deadline.min(own))
}

/// Runs `request` on the login of `user` Discord still holds, and never
/// another account's or a login signed out.
pub fn run_as(user: &str, request: &str) -> Result<String, Error> {
   // As in `run`: refused here until the pick hook is installed, at which
   // point it applies to the next start on any login, like a UI pick.
   if let Some(asked) = crate::video_source::parse(request) {
      return asked.and_then(|asked| crate::video_source::set(&asked));
   }
   let kept = KEPT.lock().unwrap_or_else(PoisonError::into_inner).clone();
   let arc = signed_in_login(&kept, user).ok_or(Error::NoAccount)?;
   let reply = run_on(arc, request, true)?;
   if let Some(channel) = reply_invalidation(request, &reply) {
      invalidate_reply(arc, channel);
   }
   Ok(reply)
}

#[cfg(any(x86_desktop, target_os = "macos"))]
fn invalidate_reply(client: usize, channel: u64) {
   crate::redraw::invalidate_or_fallback(&[crate::redraw::Target::Composer { client, channel }]);
}

#[cfg(not(any(x86_desktop, target_os = "macos")))]
fn invalidate_reply(_client: usize, _channel: u64) {
   crate::accessories::invalidate_discord_windows();
}

fn reply_invalidation(request: &str, reply: &str) -> Option<u64> {
   use serde::Deserialize;

   #[derive(Deserialize)]
   #[serde(tag = "type")]
   enum Command {
      #[serde(rename = "set_pending_reply")]
      SetPendingReply { channel_id: Snowflake },
   }

   #[derive(Deserialize)]
   #[serde(untagged)]
   enum Snowflake {
      Number(u64),
      Text(String),
   }

   #[derive(Deserialize)]
   #[serde(deny_unknown_fields)]
   struct Success {
      #[serde(rename = "ok")]
      _ok: serde_json::Value,
   }

   if !reply.trim_start().starts_with('{') {
      return None;
   }
   let Command::SetPendingReply { channel_id } = serde_json::from_str(request).ok()?;
   serde_json::from_str::<Success>(reply).ok()?;
   match channel_id {
      Snowflake::Number(id) => Some(id),
      Snowflake::Text(id) if id.bytes().all(|byte| byte.is_ascii_digit()) => id.parse().ok(),
      Snowflake::Text(_) => None,
   }
}

/// How long a command may run on Discord's runtime before it is dropped.
const COMMAND_TIMEOUT: Duration = phoenix_runtime::discord::TIMEOUT;
/// How long a command sent while Discord starts waits for its runtime.
const STARTUP_WAIT: Duration = Duration::from_secs(15);
const MOST_IN_FLIGHT: usize = 64;

static IN_FLIGHT: AtomicUsize = AtomicUsize::new(0);

thread_local! {
   /// Set while this thread runs commands in place, as the UI thread's Reply does.
   static IN_PLACE: Cell<bool> = const { Cell::new(false) };
}

/// Runs `request` on `arc`: polled once in place on Discord's own threads,
/// which never wait on its runtime, and on the UI thread's Reply; else on
/// the command thread inside Discord's runtime, or refused without one.
/// With `signed_in_only`, the login must still be held by Discord when the
/// command starts, which the command thread checks again after any wait.
fn run_on(arc: usize, request: &str, signed_in_only: bool) -> Result<String, Error> {
   let runner = *RUNNER.get().ok_or(Error::Unavailable)?;
   if IN_PLACE.get() || crate::discord::on_runtime_thread() {
      if signed_in_only && !held_by_discord(arc) {
         return Err(Error::NoAccount);
      }
      return run_here(runner, arc, request);
   }
   let startup = deadline_within(STARTUP_WAIT).saturating_duration_since(Instant::now());
   let thread = crate::discord::runtime_ready(startup)
      .then(worker)
      .flatten()
      .ok_or_else(unavailable)?;
   run_there(thread, arc, request, signed_in_only)
}

/// Hands `request` to the command thread and waits for its answer.
fn run_there(
   thread: &Sender<Message>,
   arc: usize,
   request: &str,
   signed_in_only: bool,
) -> Result<String, Error> {
   // One deadline for both sides: the command thread never starts a command
   // past it and drops one still running there. A plugin hook Discord's own
   // thread waits on gives its commands far less.
   let deadline = deadline_within(COMMAND_TIMEOUT);
   let wait = deadline.saturating_duration_since(Instant::now());
   if wait.is_zero() {
      return Err(Error::Timeout);
   }
   let slot = IN_FLIGHT
      .try_update(Ordering::AcqRel, Ordering::Acquire, |count| {
         (count < MOST_IN_FLIGHT).then_some(count + 1)
      })
      .map(|_| InFlight)
      .map_err(|_| Error::Unavailable)?;
   let (reply, answer) = mpsc::sync_channel(1);
   thread
      .send(Message::Job(Box::new(Job {
         client: arc,
         request: request.to_owned(),
         signed_in_only,
         reply,
         deadline,
         _slot: slot,
      })))
      .map_err(|_| Error::Unavailable)?;
   // Room for the command thread's own verdict, if it is mid-poll at the
   // deadline.
   let grace = (wait / 10).min(Duration::from_secs(3));
   match answer.recv_timeout(deadline.saturating_duration_since(Instant::now()) + grace) {
      Ok(answer) => answer,
      Err(RecvTimeoutError::Timeout) => Err(Error::Timeout),
      Err(RecvTimeoutError::Disconnected) => Err(Error::Unavailable),
   }
}

/// One of the [`MOST_IN_FLIGHT`] commands, held until the command thread is
/// done with it, whether or not its caller still waits.
struct InFlight;

impl Drop for InFlight {
   fn drop(&mut self) {
      IN_FLIGHT.fetch_sub(1, Ordering::AcqRel);
   }
}

/// Polls `request` once on this thread, as Sunbird always did: a command
/// that would wait is dropped and comes back [`Error::Pending`].
fn run_here(runner: RunnerFn, arc: usize, request: &str) -> Result<String, Error> {
   // `&Client`, a pointer to the `Arc`.
   let client = AtomicUsize::new(arc);
   let mut cx = Context::from_waker(Waker::noop());
   // SAFETY: the runner copies the request out of the borrowed bytes and
   // takes `client` by reference. Its future is polled once and dropped and
   // freed below before returning, so nothing keeps the waker or either
   // reference.
   let polled = unsafe {
      let future = runner(&raw const client, request.as_ptr(), request.len());
      if future.ptr.is_null() || future.vtable.is_null() {
         return Err(Error::Unavailable);
      }
      let vtable = &*future.vtable;
      let polled = (vtable.poll)(future.ptr, &raw mut cx);
      if let Some(drop) = vtable.drop {
         drop(future.ptr);
      }
      free(future.ptr, vtable.size, vtable.align);
      polled
   };
   if polled.cap == PENDING {
      return Err(Error::Pending);
   }
   // SAFETY: a ready reply, freed once copied.
   unsafe { take_reply(&polled) }
}

/// Copies the ready reply `polled` and frees Discord's buffer.
///
/// # Safety
///
/// `polled` is a ready `Vec<u8>` of `len` initialized bytes, never read again.
unsafe fn take_reply(polled: &RawPoll) -> Result<String, Error> {
   // SAFETY: forwarded from the caller; a ready poll writes every word.
   let reply = unsafe {
      let (ptr, len) = (polled.ptr.assume_init(), polled.len.assume_init());
      let bytes = if ptr.is_null() || len == 0 {
         Vec::new()
      } else {
         std::slice::from_raw_parts(ptr, len).to_vec()
      };
      free(ptr, polled.cap, 1);
      bytes
   };
   String::from_utf8(reply).map_err(|_| Error::Reply)
}

struct Job {
   client:   usize,
   request:  String,
   /// Started only while Discord still holds the client (a login not signed
   /// out meanwhile).
   signed_in_only: bool,
   reply:    SyncSender<Result<String, Error>>,
   /// Past it the command is never started, and is dropped if it runs.
   deadline: Instant,
   _slot:    InFlight,
}

enum Message {
   Job(Box<Job>),
   Wake,
}

/// The command thread, started the first time one may run there. None when
/// it could not enter Discord's runtime, and then commands are refused.
fn worker() -> Option<&'static Sender<Message>> {
   static WORKER: OnceLock<Option<Sender<Message>>> = OnceLock::new();
   WORKER
      .get_or_init(|| {
         let (sender, receiver) = mpsc::channel();
         let wakes = sender.clone();
         let (entered, entry) = mpsc::sync_channel(1);
         let spawned = thread::Builder::new()
            .name("sunbird-discord-commands".to_owned())
            .spawn(move || {
               let result = crate::discord::enter_runtime();
               let ok = result.is_ok();
               let _ = entered.send(result);
               if ok {
                  serve(&receiver, wakes);
               }
            });
         if let Err(err) = spawned {
            log::error!("commands: no command thread: {err}");
            return None;
         }
         match entry.recv() {
            Ok(Ok(())) => {
               log::info!("commands: run on Discord's runtime");
               Some(sender)
            },
            Ok(Err(why)) => {
               log::error!("commands: can't enter Discord's runtime, so plugins can't run them: {why}");
               None
            },
            Err(_) => {
               log::error!("commands: the command thread ended before it started");
               None
            },
         }
      })
      .as_ref()
}

/// Wakes the command thread, which polls every command.
struct Wakes {
   sender: Sender<Message>,
   /// A wake is queued and not yet taken, so another adds nothing.
   queued: AtomicBool,
}

impl Wake for Wakes {
   fn wake(self: Arc<Self>) {
      self.wake_by_ref();
   }

   fn wake_by_ref(self: &Arc<Self>) {
      if !self.queued.swap(true, Ordering::AcqRel) {
         let _ = self.sender.send(Message::Wake);
      }
   }
}

/// A command in flight on the command thread. Its future is dropped before
/// the client reference and request it borrows, on the command thread.
struct Flight {
   future:   RawFuture,
   _client:  Box<AtomicUsize>,
   _request: String,
   reply:    SyncSender<Result<String, Error>>,
   deadline: Instant,
   _slot:    InFlight,
}

impl Drop for Flight {
   fn drop(&mut self) {
      // SAFETY: the runner's boxed future, owned here and dropped once, on the
      // thread inside Discord's runtime that polled it.
      unsafe {
         let vtable = &*self.future.vtable;
         if let Some(drop) = vtable.drop {
            drop(self.future.ptr);
         }
         free(self.future.ptr, vtable.size, vtable.align);
      }
   }
}

/// Starts and polls every command until it answers or times out. Runs for
/// good on a thread inside Discord's runtime.
fn serve(receiver: &Receiver<Message>, sender: Sender<Message>) {
   let signal = Arc::new(Wakes {
      sender,
      queued: AtomicBool::new(false),
   });
   let waker = Waker::from(Arc::clone(&signal));
   let mut flights = Vec::<Flight>::new();
   loop {
      let wait = flights
         .iter()
         .map(|flight| flight.deadline.saturating_duration_since(Instant::now()))
         .min()
         .unwrap_or(Duration::from_secs(3600));
      match receiver.recv_timeout(wait) {
         Ok(Message::Job(job)) => flights.extend(start(*job)),
         // Taken before the polls, so a wake during them queues another, and
         // acquired, so the polls see what every coalesced waker published.
         Ok(Message::Wake) => {
            signal.queued.swap(false, Ordering::AcqRel);
         },
         Err(RecvTimeoutError::Timeout) => {},
         Err(RecvTimeoutError::Disconnected) => return,
      }
      // Polling a future that wasn't woken is allowed, and there are at most
      // `MOST_IN_FLIGHT`.
      flights.retain_mut(|flight| {
         let answer = if Instant::now() >= flight.deadline {
            Some(Err(Error::Timeout))
         } else {
            advance(flight, &waker)
         };
         let Some(answer) = answer else {
            return true;
         };
         let _ = flight.reply.send(answer);
         false
      });
   }
}

/// Builds `job`'s future on the command thread.
fn start(job: Job) -> Option<Flight> {
   let Job {
      client,
      request,
      signed_in_only,
      reply,
      deadline,
      _slot: slot,
   } = job;
   // Its caller has given up, or is about to: never start it.
   if Instant::now() >= deadline {
      let _ = reply.send(Err(Error::Timeout));
      return None;
   }
   // The account signed out while it waited: never run it on that login.
   if signed_in_only && !held_by_discord(client) {
      let _ = reply.send(Err(Error::NoAccount));
      return None;
   }
   let Some(&runner) = RUNNER.get() else {
      let _ = reply.send(Err(Error::Unavailable));
      return None;
   };
   // `&Client`, a pointer to the `Arc`, which `keep` holds alive for good.
   let client = Box::new(AtomicUsize::new(client));
   // SAFETY: the runner takes `client` by reference and the request's bytes;
   // the flight keeps both until its future is dropped.
   let future = unsafe { runner(&raw const *client, request.as_ptr(), request.len()) };
   if future.ptr.is_null() || future.vtable.is_null() {
      let _ = reply.send(Err(Error::Unavailable));
      return None;
   }
   Some(Flight {
      future,
      _client: client,
      _request: request,
      reply,
      deadline,
      _slot: slot,
   })
}

/// Polls `flight` once: its answer once there is one.
fn advance(flight: &Flight, waker: &Waker) -> Option<Result<String, Error>> {
   let mut cx = Context::from_waker(waker);
   // SAFETY: the flight's live future, not yet ready, polled on the thread
   // inside Discord's runtime.
   let polled = unsafe { ((*flight.future.vtable).poll)(flight.future.ptr, &raw mut cx) };
   if polled.cap == PENDING {
      return None;
   }
   // SAFETY: a ready reply, freed once copied; the flight is dropped next and
   // never polled again.
   Some(unsafe { take_reply(&polled) })
}

/// Frees `size` bytes Discord allocated at `ptr`, or leaks them where its
/// deallocator is not located.
///
/// # Safety
///
/// `ptr` is Discord's allocation of `size` bytes at `align`, or `size` is 0.
unsafe fn free(ptr: *mut u8, size: usize, align: usize) {
   if ptr.is_null() || size == 0 {
      return;
   }
   if let (_, Some(dealloc)) = crate::discord::host_allocator() {
      // SAFETY: the caller's allocation, from Discord's own allocator.
      unsafe { dealloc(ptr, size, align) };
   }
}

/// Puts a pending reply to `message` in its channel's chat bar, as the menu's
/// Reply does. Whether it did.
pub fn reply(message: u64) -> bool {
   let Some((channel, author, own)) = crate::js::ui::message_origin(message) else {
      return false;
   };
   let args = serde_json::json!({
      "channel_id": channel.to_string(),
      "reply": {
         "message_id": message.to_string(),
         "author_id": author.to_string(),
         "should_mention": !own,
         "show_mention_toggle": !own,
         "swiped": false,
      },
   });
   // Runs on Discord's UI thread, which must not wait on the command thread.
   IN_PLACE.set(true);
   let done = phoenix_runtime::discord::command("set_pending_reply", &args.to_string())
      .inspect_err(|err| log::warn!("commands: {err}"))
      .is_ok();
   IN_PLACE.set(false);
   done
}

#[cfg(test)]
mod tests {
   use super::*;

   const REQUEST: &str =
      r#"{"type":"set_pending_reply","channel_id":"9007199254740993","reply":null}"#;

   #[test]
   fn a_credential_counts_only_beside_its_user_id() {
      let credential = std::sync::Arc::new("a-1".to_owned());
      let inner = std::sync::Arc::as_ptr(&credential) as usize - 0x10;
      // A client's words: something else, the credential, then its user id.
      let mut client = vec![0; SESSION_SPAN / 8];
      client[..5].copy_from_slice(&[7, inner, 42, inner, 43]);
      let arc = client.as_ptr() as usize;
      assert_eq!(credentials_in(arc, 42), vec![b"a-1".to_vec()]);
      assert_eq!(credentials_in(arc, 43), vec![b"a-1".to_vec()]);
      assert_eq!(credentials_in(arc, 7), Vec::<Vec<u8>>::new());
      assert_eq!(credentials_in(arc, 1), Vec::<Vec<u8>>::new());
   }

   #[test]
   fn an_account_acts_only_through_its_newest_login_discord_holds() {
      // Logins oldest first: 1 and 3 are one account's, 1 signed out (Discord
      // let go of it), 2 another account's.
      let kept = [1, 2, 3];
      let user = |arc: usize| Some(if arc == 2 { "b" } else { "a" }.to_owned());
      let held = |live: &'static [usize]| move |arc: usize| live.contains(&arc);
      assert_eq!(newest_of(&kept, "a", held(&[1, 2, 3]), user), Some(3));
      assert_eq!(newest_of(&kept, "a", held(&[1, 2]), user), Some(1));
      assert_eq!(newest_of(&kept, "a", held(&[2]), user), None);
      assert_eq!(newest_of(&kept, "b", held(&[1, 3]), user), None);
      assert_eq!(newest_of(&kept, "c", held(&[1, 2, 3]), user), None);
      // A client Discord let go is never asked who it is.
      let asked = std::cell::RefCell::new(Vec::new());
      let asking = |arc: usize| {
         asked.borrow_mut().push(arc);
         user(arc)
      };
      assert_eq!(newest_of(&kept, "b", held(&[2]), asking), Some(2));
      assert_eq!(*asked.borrow(), vec![2]);
      assert!(!held_beyond_ours(1));
      assert!(held_beyond_ours(2));
   }

   #[test]
   fn reply_invalidation_accepts_success_with_string_or_number_snowflake() {
      assert_eq!(
         reply_invalidation(REQUEST, r#"{"ok":null}"#),
         Some(9_007_199_254_740_993)
      );
      let number = r#"{"type":"set_pending_reply","channel_id":18446744073709551615}"#;
      assert_eq!(
         reply_invalidation(number, r#" {"ok":{"updated":true}} "#),
         Some(u64::MAX)
      );
   }

   #[test]
   fn reply_invalidation_rejects_other_commands_and_invalid_channels() {
      for request in [
         r#"{"type":"get_pending_reply","channel_id":"1"}"#,
         r#"{"type":"set_pending_reply"}"#,
         r#"{"type":"set_pending_reply","channel_id":"+1"}"#,
         r#"{"type":"set_pending_reply","channel_id":-1}"#,
         r#"{"type":"set_pending_reply","channel_id":1.0}"#,
         r#"{"type":"set_pending_reply","channel_id":"18446744073709551616"}"#,
         r#"{"type":"set_pending_reply","channel_id":"1","channel_id":"2"}"#,
      ] {
         assert_eq!(reply_invalidation(request, r#"{"ok":null}"#), None);
      }
   }

   #[test]
   fn reply_invalidation_rejects_failure_and_malformed_envelopes() {
      for reply in [
         r#"{"error":"failed"}"#,
         r#"{"ok":null,"error":"failed"}"#,
         r#"{"ok":null,"ok":null}"#,
         r#"{"ok":}"#,
         r#"{"ok":null}false"#,
         r#"{"ok":1e400}"#,
         "[null]",
         "{}",
         "null",
      ] {
         assert_eq!(reply_invalidation(REQUEST, reply), None);
      }
   }
}
