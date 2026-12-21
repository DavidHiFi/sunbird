//! Go Live through Discord's own functions, for `discord-write.share-screen`.
//!
//! The voice panel's button opens the Go Live window through
//! `go_live::open(window, cx)`, its source tiles call `go_live::start(source:
//! String, preset, window, cx)`, and the stream tile's stop calls
//! `watch_and_leave::stop_stream_tile(key: String, cx)`. The start and stop
//! spawn their ops a few single-caller steps above the op's task, whose type
//! name finds them; the opener checks whether the media engine captures in
//! the app before falling back to the browser's picker.
//!
//! `ops-voice/src/voice.rs` then starts every share, from any path. It takes
//! the source's id as an owned `String` (`screen-handle:65641`,
//! `window:<hwnd>`, `camera:<device path>`) and its kind as a byte, 0 for a
//! screen, 1 for a window and 2 for a camera. Its seventh integer argument,
//! counting the return slot, is a byte that turns the share's sound on or off.

use crate::{
   Found,
   index::{
      Func,
      Index,
      op::{
         Op,
         Value,
      },
   },
   locate::abi::{
      Abi,
      Arg::{Ptr, Scalar},
   },
};

const START_AS_OP: &[u8] = b"discord_desktop_voice::voice::op_runner::run<discord_desktop_voice::voice::op_runner::account_op_then<discord_desktop_voice::voice::go_live::start_as::";
const STOP_TILE_OP: &[u8] = b"discord_desktop_voice::voice::op_runner::run<discord_desktop_voice::voice::op_runner::account_op_then<discord_desktop_voice::voice::watch_and_leave::op_offering_feedback<discord_desktop_voice::voice::watch_and_leave::stream_op_with_feedback<discord_desktop_voice::voice::watch_and_leave::stop_stream_tile::";
/// The largest wrapper that opens the window on its default tab, 62 bytes on
/// Windows 101321.
const OPENER: usize = 80;

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct StreamControls {
   /// `go_live::open(window: &mut Window, cx: &mut App)`, which fills the
   /// state the start reads.
   pub open:  usize,
   /// Newer builds register the opener as an action with an unused first argument.
   pub action: bool,
   /// `go_live::start(source, preset, window, cx)`.
   pub start: usize,
   /// `stop_stream_tile(key: String, cx: &mut App)`.
   pub stop:  usize,
}

pub fn controls(ix: &Index<'_>) -> Found<StreamControls> {
   let (open, action) = open_entry(ix)?;
   let found = StreamControls {
      open,
      action,
      start: start_entry(ix)?,
      stop:  walk(ix, STOP_TILE_OP)?.start,
   };
   Abi::plain(&[Ptr, Ptr]).check(ix, "go live open", found.open)?;
   Abi::plain(&[Ptr, Scalar, Scalar, Ptr, Ptr]).check(ix, "go live start", found.start)?;
   Abi::plain(&[Ptr, Ptr]).check(ix, "stop stream tile", found.stop)?;
   Ok(found)
}

/// 101652 inlines the three-argument tile wrapper. Its callee on all three
/// pins saves Window, both optional preset words and the source, then loads App.
fn start_entry(ix: &Index<'_>) -> Found<usize> {
   let [Some(source), Some(preset), Some(value), Some(window)] = [0, 1, 2, 3].map(|n| ix.isa.arg(n)) else {
      return Err("Go Live requires four argument registers".into());
   };
   let tiles = walk(ix, START_AS_OP)?.callers().filter(|f| {
      f.head(20).windows(5).any(|steps| matches!(
         [steps[0].op, steps[1].op, steps[2].op, steps[3].op, steps[4].op],
         [Op::Move { src: a, .. }, Op::Move { src: b, .. }, Op::Move { src: c, .. },
          Op::Store { value: Value::Reg(d), size: 8, .. }, Op::Load { size: 8, .. }]
            if [a, b, c, d] == [window, value, preset, source]
      ))
   });
   Ok(tiles.one("Go Live source tiles")?.start)
}

/// The default tab's opener: a small wrapper, called directly, around the
/// open that picks the in-app or the browser's picker. Its other wrappers sit
/// in tables or pass a tab.
fn open_entry(ix: &Index<'_>) -> Found<(usize, bool)> {
   let open = ix
      .literal(b"MediaEngineStore.supportsInApp")
      .and(&ix.literal(b"browser picker"))
      .one("the Go Live window's open")?;
   let wrappers = || open.callers().filter(|f| f.size() <= OPENER && f.calls().len() == 1);
   let direct = wrappers().filter(|f| !f.callers().is_empty());
   if !direct.is_empty() {
      return Ok((direct.one("Go Live opener")?.start, false));
   }
   // 101652 registers the action directly. The wrapper replaces its unused
   // first argument with the default settings and forwards Window and App.
   let (Some(first), Some(window), Some(app)) = (ix.isa.arg(0), ix.isa.arg(1), ix.isa.arg(2)) else {
      return Err("Go Live action registers unavailable".into());
   };
   let action = wrappers().filter(|f| {
      let steps = f.steps();
      let before = &steps[..steps.iter().position(|s| matches!(s.op, Op::Call(_))).unwrap_or(0)];
      matches!(before.get(1).map(|s| s.op), Some(Op::Offset { reg, .. }) if reg == first)
         && before.iter().all(|s| s.writes & ((1 << window) | (1 << app)) == 0)
         && before.iter().any(|s| matches!(s.op, Op::Store { base, value: Value::Imm(0), size: 2, .. } if base == first))
         && !ix.loaders(f.start..f.start+1).is_empty()
   }).one("default Go Live action")?;
   Ok((action.start, true))
}

/// Walks up from the op's task while each function has exactly one caller.
fn walk<'ix>(ix: &'ix Index<'ix>, op: &[u8]) -> Found<Func<'ix>> {
   let mut func = ix.literal(op).one("a Go Live op")?;
   for _ in 0..8 {
      match func.callers().one("") {
         Ok(caller) => func = caller,
         Err(_) => return Ok(func),
      }
   }
   Err(format!(
      "no Go Live entry above the op at {:#x}",
      func.start
   ))
}

/// How far into the start it takes its arguments. Build 100825's Windows
/// start saves both within its first dozen instructions.
const HEAD: usize = 48;

/// The op every share starts through, which takes the source's `String` and
/// its kind as its second and third arguments past the return slot.
pub fn op(ix: &Index<'_>) -> Found<usize> {
   let start = ix
      .literal(b"go live: no preset picked")
      .and(&ix.literal(b"join a voice channel first"))
      .and(&ix.source("ops-voice/src/voice.rs"))
      .one("go live start")?;
   // The thunk the op table calls, and the debug strobe source.
   let callers = start.callers().len();
   if callers > 2 {
      return Err(format!("{start:?} has {callers} callers, a shared helper"));
   }
   takes_source(ix, &start)?;
   takes_sound(ix, &start)?;
   Ok(start.start)
}

/// Checks that `start` saves its source pointer and reads its kind before it
/// writes either register or calls anything.
fn takes_source(ix: &Index<'_>, start: &Func<'_>) -> Found<()> {
   let (Some(source), Some(kind)) = (ix.isa.slot_arg(1), ix.isa.slot_arg(2)) else {
      return Err("no argument registers for the source and kind".into());
   };
   let (mut saved, mut read) = (false, false);
   for step in start.head(HEAD) {
      match step.op {
         Op::Call(_) | Op::Jump(_) | Op::Ret => break,
         Op::Store {
            value: Value::Reg(reg),
            size: 8,
            ..
         } if reg == source => saved = true,
         Op::Move { src, .. } if src == source => saved = true,
         // 101321 stores the kind's byte, 100825 copies its register.
         Op::Move { src, .. }
         | Op::Store {
            value: Value::Reg(src),
            ..
         } if src == kind => read = true,
         _ => {},
      }
      let written = |reg: u8| step.writes & (1 << reg) != 0;
      if (written(source) && !saved) || (written(kind) && !read) {
         return Err(format!(
            "{start:?} writes an argument register at {:#x}",
            step.at
         ));
      }
      if saved && read {
         return Ok(());
      }
   }
   Err(format!(
      "{start:?} takes no source and kind in its first {HEAD} instructions"
   ))
}

/// The sound flag's argument, counting the return slot.
const SOUND: usize = 6;

/// Checks that where the sound flag is passed on the stack, `start` takes it
/// (8 arguments on 100825, 10 on 101321) and reads it as one byte, so the
/// slot a shim writes is the flag.
fn takes_sound(ix: &Index<'_>, start: &Func<'_>) -> Found<()> {
   // arm64 passes it in a register.
   if ix.isa.arg(SOUND).is_some() {
      return Ok(());
   }
   let arity = crate::locate::stack_arity(ix, start);
   if arity.is_none_or(|arity| arity <= SOUND) {
      return Err(format!(
         "{start:?} takes {arity:?} arguments, no sound flag"
      ));
   }
   let mut sizes = Vec::new();
   crate::index::flow::walk(
      ix.isa,
      &crate::locate::framed_steps(start),
      |_, step, vals| {
         if let Op::Load {
            base, offset, size, ..
         } = step.op
            && let crate::index::flow::Val::Stack(at) = vals[usize::from(base)]
            && crate::locate::stack_arg(ix, at + offset) == Some(SOUND)
         {
            sizes.push(size);
         }
      },
   );
   if sizes.is_empty() || sizes.iter().any(|&size| size != 1) {
      return Err(format!("{start:?} reads its sound flag as {sizes:?} bytes"));
   }
   Ok(())
}
