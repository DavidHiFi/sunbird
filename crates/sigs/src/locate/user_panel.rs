//! The user area's panel stack, where `phoenix.ui.addUserPanel` draws.
//!
//! `discord-desktop/src/ui/user_panel.rs` renders the stack that holds the
//! voice, activity and account panels above the channel list's foot, a div it
//! names `user-panels` (labelled "User status and settings"). The runtime marks
//! that render and catches the name through its `Div::id` detour, which makes
//! room for the plugin panels just above the account row. The stack's
//! background is a later child that would paint over them, so the runtime also
//! takes the render's last call, which wraps the finished stack into the
//! element it returns, and appends them there.

use crate::{
   Found,
   index::{
      Index,
      Isa,
      Op,
      Reg,
      Step,
      Value,
      flow,
   },
};

#[derive(Clone, Copy, Debug, serde::Serialize, serde::Deserialize)]
pub struct UserPanel {
   /// The render, which takes five arguments and returns its element through
   /// the return slot.
   pub render:  usize,
   /// The render's call that wraps the finished stack `Div` into the returned
   /// element, which x86 builds redirect.
   pub wrap:    usize,
   /// What that call reaches, which arm64 builds hook and tell this call from
   /// the others by its return address.
   pub wrapper: usize,
}

/// The user panel render: a function naming the `user-panels` stack, with one
/// caller (the user panel view), so a shared helper is never taken.
///
/// Newer builds load the stack name from more than one function, so the
/// candidates are first narrowed to the ones that also name the
/// `user-panel-avatar` when any do, and the wrap call then decides between
/// what is left: exactly one candidate may have one caller and a wrap call.
pub fn user_panels(ix: &Index<'_>) -> Found<UserPanel> {
   let named = ix.literal(b"user-panels");
   let named_starts = named
      .iter()
      .map(|render| render.start)
      .collect::<Vec<_>>();
   let avatar = ix.literal(b"user-panel-avatar");
   let both = named_starts
      .iter()
      .copied()
      .filter(|start| avatar.iter().any(|render| render.start == *start))
      .collect::<Vec<_>>();
   // The one candidate with one caller whose wrap call resolves, or why
   // this candidate was turned away.
   let attempt = |start: usize| -> Result<UserPanel, String> {
      let render = ix.func(start)?;
      let callers = render.callers().len();
      if callers != 1 {
         return Err(format!("{start:#x} has {callers} callers"));
      }
      let (wrap, target) = wrap_call(ix.isa, &render.flat_steps())
         .map_err(|err| format!("{start:#x} {err}"))?;
      let wrapper = render
         .through_outlined(target)
         .ok_or_else(|| format!("the wrap call at {wrap:#x} reaches no function"))?;
      Ok(UserPanel {
         render: render.start,
         wrap,
         wrapper,
      })
   };
   let try_pool = |starts: &[usize]| -> (Vec<UserPanel>, Vec<String>) {
      let mut found = Vec::new();
      let mut rejected = Vec::new();
      for &start in starts {
         match attempt(start) {
            Ok(panel) => found.push(panel),
            Err(reason) => rejected.push(reason),
         }
      }
      (found, rejected)
   };
   let preferred = if both.is_empty() {
      &named_starts
   } else {
      &both
   };
   let (mut found, mut rejected) = try_pool(preferred);
   if found.is_empty() && preferred.len() < named_starts.len() {
      (found, rejected) = try_pool(&named_starts);
   }
   match found[..] {
      [only] => Ok(only),
      _ => Err(format!(
         "user panel render matched {} times, {} with one caller and a wrap call ({})",
         named_starts.len(),
         found.len(),
         rejected.join("; ")
      )),
   }
}

/// The frame pointer Windows builds address the render's locals from, where
/// ELF builds use the stack pointer.
const RBP: Reg = 5;
/// How many steps into the render the prologue saves the return slot. Newer
/// macOS builds save it 252 steps in, counting the stubs they outline.
const PROLOGUE: usize = 320;
/// A `call rel32` or `call [rip + slot]`, the calls `hook_call` redirects.
const CALL_LENS: [u8; 2] = [5, 6];
/// How many steps before the wrap call set up its arguments.
const SETUP: usize = 8;

/// The one call that takes the render's return slot (reloaded from where the
/// prologue saved it, or copied from a register still holding it) and two of
/// the render's locals, the stack `Div` and the `Rc`, as its arguments, set
/// up by the steps just before it.
#[allow(clippy::too_many_lines, reason = "one helper walks prologue, setup and call shape")]
fn wrap_call(isa: Isa, steps: &[Step]) -> Result<(usize, usize), String> {
   let (Some(slot_reg), Some(div_reg), Some(rc_reg)) =
      (isa.slot(), isa.slot_arg(0), isa.slot_arg(1))
   else {
      return Err("no argument registers".to_owned());
   };
   // The prologue keeps the slot in the frame, on arm64 by way of a
   // callee-saved register. Windows arm64 frames over a page address their
   // locals from a copy of `sp` taken after `__chkstk`.
   let prologue = &steps[..steps.len().min(PROLOGUE)];
   let sp_copy = prologue.iter().find_map(|step| {
      match step.op {
         Op::Move { dst, src } if src == isa.sp() && isa == Isa::Aarch64 => Some(dst),
         _ => None,
      }
   });
   let mut saves = Vec::new();
   flow::follow(isa, prologue, slot_reg, |step, holds| {
      if let Op::Store {
         value: Value::Reg(reg),
         base,
         offset,
         size: 8,
      } = step.op
         && holds(reg)
         && (base == isa.sp()
            || Some(base) == sp_copy
            || isa == (Isa::X86_64 { win64: true }) && base == RBP)
      {
         saves.push((base, offset));
      }
   });
   let [(frame, slot)] = saves[..] else {
      return Err(format!("{} saves of the return slot, not 1", saves.len()));
   };
   // The steps setting up the call at `at`: those after the previous call.
   let setup = |at: usize| {
      let from = at.saturating_sub(SETUP);
      let after = steps[from..at]
         .iter()
         .rposition(|step| matches!(step.op, Op::Call(_)))
         .map_or(from, |call| from + call + 1);
      &steps[after..at]
   };
   // What last wrote `reg` among `steps`.
   let last_write = |steps: &[Step], reg: Reg| {
      steps
         .iter()
         .rposition(|step| step.writes & 1 << reg != 0)
         .map(|at| (at, steps[at].op))
   };
   // Whether `reg` holds the address of one of the frame's locals, which
   // arm64 forms in two adds past 4 KB.
   let local = |steps: &[Step], reg: Reg| {
      let mut steps = steps;
      loop {
         match last_write(steps, reg) {
            Some((_, Op::Offset { base, .. })) if base == frame => return true,
            Some((at, Op::Offset { base, .. })) if base == reg => steps = &steps[..at],
            _ => return false,
         }
      }
   };
   // Whether the setup leaves `reg` reloaded from the saved slot, directly or
   // through a callee-saved register Windows arm64 reloads it into earlier.
   // On x86 some builds never reload it: the prologue copied the slot into a
   // callee-saved register instead, and the setup copies it back out of
   // there, so what carries the slot is tracked from the entry register.
   let reloads = |before: &[Step], setup: &[Step], reg: Reg| {
      let reload = |reg| {
         Op::Load {
            reg,
            base: frame,
            offset: slot,
            size: 8,
         }
      };
      match last_write(setup, reg) {
         Some((_, op)) if op == reload(reg) => true,
         Some((_, Op::Move { src, .. })) if isa == Isa::Aarch64 => {
            last_write(before, src).map(|(_, op)| op) == Some(reload(src))
         },
         Some((at, Op::Move { src, .. })) => {
            carries(isa, before, reg, src, before.len() - setup.len() + at)
         },
         _ => false,
      }
   };
   let sites = steps
      .iter()
      .enumerate()
      .filter(|&(at, call)| {
         let setup = setup(at);
         matches!(call.op, Op::Call(_))
            && (isa == Isa::Aarch64 || CALL_LENS.contains(&call.len))
            && reloads(&steps[..at], setup, slot_reg)
            && local(setup, div_reg)
            && local(setup, rc_reg)
      })
      .filter_map(|(_, call)| {
         match call.op {
            Op::Call(target) => Some((call.at, target)),
            _ => None,
         }
      })
      .collect::<Vec<_>>();
   match sites[..] {
      [site] => Ok(site),
      _ => Err(format!("{} wrap calls, not 1", sites.len())),
   }
}

/// Whether `src` carries what `entry` held on entry just before the step at
/// `at` in `steps`: a copy of it, or a reload of a slot it was spilled to,
/// with calls clobbering the caller-saved copies.
fn carries(isa: Isa, steps: &[Step], entry: Reg, src: Reg, at: usize) -> bool {
   let mut held = false;
   let mut index = 0;
   flow::follow(isa, &steps[..=at], entry, |_, holds| {
      if index == at {
         held = holds(src);
      }
      index += 1;
   });
   held
}
