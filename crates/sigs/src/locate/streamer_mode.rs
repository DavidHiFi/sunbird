//! Streamer Mode's own setter, getter and "turned on automatically" flag, for
//! the `streamer-mode` tweak.
//!
//! Streamer Mode is a local setting of the desktop app (a GPUI global saved
//! under `desktop.streamer_mode`), not one of the synced user settings, so no
//! libdiscord command changes it. Every change goes through one app-level
//! setter, `set(enabled: bool, automatic: bool, cx: &mut App)`: the Toggle
//! Streamer Mode key calls it as `set(!get(cx), false, cx)`, and Auto Streamer
//! Mode marks a flag, `*auto(cx) = 1`, then calls `set(on, true, cx)`. A manual
//! call (`automatic = false`) clears that flag first, `*auto(cx) = 0`, so the
//! flag tells whether the current Streamer Mode is still the automatic one. The
//! setter reads the old value, stores the new one, shows the notice, saves it
//! and ends by reporting the `streamer_mode_toggle` analytics event through a
//! small wrapper. A window variant of the setter reports through the same
//! wrapper and is called by the setter itself, which tells the two apart.
//!
//! x86-64 only: the getter and flag are read from the exact instructions
//! around their calls.
//!
//! The runtime writes a byte through what `auto(cx)` returns, so the flag
//! counts only where its argument is proven to be the setter's own `cx`: in
//! the setter, `rdi` at `call auto` is copied from a callee-saved register the
//! entry block copied `rdx` (the setter's third argument) into, and nothing
//! else in the function writes that register; in Auto Streamer Mode, `rdi` at
//! `call auto` and `rdx` at `call set` are copied from one such single-valued
//! register. Anything else is refused, and the tweak stays off.

use iced_x86::{
   Decoder,
   DecoderOptions,
   FlowControl,
   Instruction,
   Mnemonic,
   OpKind,
   Register,
};

use crate::{
   Found,
   index::{
      Index,
      flow::{
         calls,
         jumps_away,
      },
      op::{
         Op,
         Step,
      },
   },
};

/// Streamer Mode's app-level setter, getter and automatic flag.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct StreamerMode {
   /// `set(enabled, automatic, cx)`.
   pub set:  usize,
   /// `get(cx) -> bool`.
   pub get:  usize,
   /// `auto(cx) -> &mut bool`: set when Auto Streamer Mode turned it on, cleared
   /// by any manual change.
   pub auto: usize,
}

/// `rdi` as a bit of [`Step::writes`] (iced's register number 7).
const RDI: u32 = 1 << 7;

fn decode(ix: &Index<'_>, step: &Step) -> Option<Instruction> {
   let code = ix.image.read(step.at, usize::from(step.len))?;
   let insn = Decoder::with_ip(64, code, step.at as u64, DecoderOptions::NONE).decode();
   (!insn.is_invalid()).then_some(insn)
}

/// `xor al, 1`: the returned bool, negated.
fn negates_al(insn: &Instruction) -> bool {
   insn.mnemonic() == Mnemonic::Xor
      && insn.op0_kind() == OpKind::Register
      && insn.op0_register() == Register::AL
      && matches!(insn.op1_kind(), OpKind::Immediate8 | OpKind::Immediate8to32)
      && insn.immediate(1) == 1
}

/// `movzx edi, al` (or `mov edi, eax`): that bool as the first argument.
fn al_into_edi(insn: &Instruction) -> bool {
   insn.op0_kind() == OpKind::Register
      && matches!(insn.op0_register(), Register::EDI | Register::RDI)
      && insn.op1_kind() == OpKind::Register
      && match insn.mnemonic() {
         Mnemonic::Movzx => insn.op1_register() == Register::AL,
         Mnemonic::Mov => insn.op1_register() == Register::EAX,
         _ => false,
      }
}

/// `mov byte ptr [rax], value`: a write through the pointer a call returned.
fn stores_byte_through_rax(insn: &Instruction, value: u64) -> bool {
   insn.mnemonic() == Mnemonic::Mov
      && insn.op0_kind() == OpKind::Memory
      && insn.memory_base() == Register::RAX
      && insn.memory_index() == Register::None
      && insn.memory_displacement64() == 0
      && insn.memory_size().size() == 1
      && insn.op1_kind() == OpKind::Immediate8
      && u64::from(insn.immediate8()) == value
}

/// Whether `steps` from `at` are `call get; xor al, 1; movzx edi, al`, then, with
/// no branch, other call or other write to `rdi` between, the call to `setter`:
/// the key's `set(!get(cx), false, cx)`, the getter's bool flowing negated into
/// the setter's first argument.
fn negated_into_setter(ix: &Index<'_>, steps: &[Step], at: usize, setter: usize) -> bool {
   let [_, negate, into_edi, ..] = &steps[at..] else {
      return false;
   };
   if !decode(ix, negate).is_some_and(|insn| negates_al(&insn))
      || !decode(ix, into_edi).is_some_and(|insn| al_into_edi(&insn))
   {
      return false;
   }
   for later in &steps[at + 3..] {
      match later.op {
         Op::Call(callee) => return callee == setter,
         Op::Jump(_) | Op::Branch(_) | Op::Ret => return false,
         _ if later.writes & RDI != 0 => return false,
         // Anything else must fall through: an indirect call or jump the index
         // couldn't resolve ends the flow this checks.
         _ if decode(ix, later).is_none_or(|insn| insn.flow_control() != FlowControl::Next) => {
            return false;
         },
         _ => {},
      }
   }
   false
}

/// The calls in `steps` that are followed at once by
/// `mov byte ptr [rax], value`, as (step index, callee).
fn calls_storing(ix: &Index<'_>, steps: &[Step], value: u64) -> Vec<(usize, usize)> {
   steps
      .windows(2)
      .enumerate()
      .filter_map(|(at, pair)| {
         let Op::Call(callee) = pair[0].op else {
            return None;
         };
         decode(ix, &pair[1])
            .is_some_and(|insn| stores_byte_through_rax(&insn, value))
            .then_some((at, callee))
      })
      .collect()
}

/// The registers System V calls keep.
const CALLEE_SAVED: [Register; 6] = [
   Register::RBX,
   Register::RBP,
   Register::R12,
   Register::R13,
   Register::R14,
   Register::R15,
];

/// `reg` as a bit of [`Step::writes`].
fn bit(reg: Register) -> u32 {
   1 << reg.number()
}

/// `mov dst, src` between two 64-bit registers.
fn copy64(ix: &Index<'_>, step: &Step) -> Option<(Register, Register)> {
   let insn = decode(ix, step)?;
   (insn.mnemonic() == Mnemonic::Mov
      && insn.op0_kind() == OpKind::Register
      && insn.op1_kind() == OpKind::Register
      && insn.op0_register().is_gpr64()
      && insn.op1_register().is_gpr64())
   .then(|| (insn.op0_register(), insn.op1_register()))
}

/// A call (direct or through a register or memory, which may change any
/// caller-saved register), jump, branch or return.
const fn transfers(step: &Step) -> bool {
   matches!(step.op, Op::Call(_) | Op::Jump(_) | Op::Branch(_) | Op::Ret)
      || calls(step)
      || jumps_away(step)
}

/// Where the branches and jumps in `steps` land.
fn landings(steps: &[Step]) -> Vec<usize> {
   steps
      .iter()
      .filter_map(|step| {
         match step.op {
            Op::Jump(target) | Op::Branch(target) => Some(target),
            _ => None,
         }
      })
      .collect()
}

/// Whether `steps` from `at` are only `pop`s up to a `ret` or jump: an
/// epilogue, after which this function reads none of the registers it pops.
fn epilogue(ix: &Index<'_>, steps: &[Step], at: usize) -> bool {
   for step in &steps[at..] {
      if matches!(step.op, Op::Ret | Op::Jump(_)) {
         return true;
      }
      if decode(ix, step).is_none_or(|insn| insn.mnemonic() != Mnemonic::Pop) {
         return false;
      }
   }
   false
}

/// Which of the function's `steps` its entry reaches without unwinding:
/// falling through (calls return), and through its own branches and jumps.
/// `None` when an indirect jump hides where the flow goes, or when code it
/// doesn't reach (a landing pad) jumps back into code it does.
fn reached(steps: &[Step]) -> Option<Vec<bool>> {
   let index_of = |target: usize| steps.binary_search_by_key(&target, |step| step.at).ok();
   let mut seen = vec![false; steps.len()];
   let mut todo = vec![0];
   while let Some(at) = todo.pop() {
      if at >= steps.len() || seen[at] {
         continue;
      }
      seen[at] = true;
      let step = &steps[at];
      match step.op {
         Op::Ret => {},
         // Out of the function, a tail call.
         Op::Jump(target) => todo.extend(index_of(target)),
         Op::Branch(target) => todo.extend(index_of(target).into_iter().chain([at + 1])),
         _ if jumps_away(step) => return None,
         _ => todo.push(at + 1),
      }
   }
   let rejoins = steps.iter().zip(&seen).any(|(step, &reached)| {
      !reached
         && match step.op {
            Op::Jump(target) | Op::Branch(target) => index_of(target).is_some_and(|to| seen[to]),
            _ => false,
         }
   });
   (!rejoins).then_some(seen)
}

/// The one write that gives callee-saved `reg` its value everywhere the
/// function `steps` runs without unwinding: it sits in the entry block (before
/// any call, branch or return, and where no branch lands at or before it),
/// and the code the entry reaches writes `reg` nowhere else but in epilogue
/// pops. Its step index.
fn single_value(ix: &Index<'_>, steps: &[Step], reg: Register) -> Option<usize> {
   if !CALLEE_SAVED.contains(&reg) {
      return None;
   }
   let reached = reached(steps)?;
   let entry_end = steps.iter().position(transfers).unwrap_or(steps.len());
   let mut def = None;
   for (at, step) in steps.iter().enumerate() {
      if step.writes & bit(reg) == 0 || !reached[at] {
         continue;
      }
      if at < entry_end && def.is_none() {
         def = Some(at);
      } else if !epilogue(ix, steps, at) {
         return None;
      }
   }
   let def = def?;
   let first = steps.first()?.at;
   let def_at = steps[def].at;
   if landings(steps)
      .iter()
      .any(|&target| (first..=def_at).contains(&target))
   {
      return None;
   }
   Some(def)
}

/// The single-valued register ([`single_value`]) `arg` is copied from right
/// before the call `steps[call]`, with no other write to `arg`, transfer or
/// branch landing between the copy and the call, and its write's index.
fn arg_from(ix: &Index<'_>, steps: &[Step], call: usize, arg: Register) -> Option<(Register, usize)> {
   // A call only unwinding reaches proves nothing about the normal flow.
   if !reached(steps)?.get(call).copied().unwrap_or(false) {
      return None;
   }
   let landings = landings(steps);
   for back in (0..call).rev() {
      let step = &steps[back];
      if transfers(step) || landings.contains(&steps[back + 1].at) {
         return None;
      }
      if step.writes & bit(arg) != 0 {
         let (dst, src) = copy64(ix, step)?;
         if dst != arg {
            return None;
         }
         return single_value(ix, steps, src).map(|def| (src, def));
      }
   }
   None
}

/// Whether `rdi` at the setter's own `call auto` (`steps[call]`) is the
/// setter's `cx`: a register its entry block copied `rdx` into, before any
/// write to `rdx`.
fn takes_setters_cx(ix: &Index<'_>, steps: &[Step], call: usize) -> bool {
   let Some((_, def)) = arg_from(ix, steps, call, Register::RDI) else {
      return false;
   };
   copy64(ix, &steps[def]).is_some_and(|(_, src)| src == Register::RDX)
      && steps[..def]
         .iter()
         .all(|step| step.writes & bit(Register::RDX) == 0)
}

/// Whether `rdi` at `call auto` (`steps[call]`) is the `cx` some call to
/// `setter` in the same function passes in `rdx`.
fn takes_callers_cx(ix: &Index<'_>, steps: &[Step], call: usize, setter: usize) -> bool {
   let Some((holder, _)) = arg_from(ix, steps, call, Register::RDI) else {
      return false;
   };
   steps.iter().enumerate().any(|(at, step)| {
      step.op == Op::Call(setter)
         && arg_from(ix, steps, at, Register::RDX).is_some_and(|(reg, _)| reg == holder)
   })
}

/// Streamer Mode's setter, getter and automatic flag.
///
/// The setter through the analytics event it reports, the getter through the
/// Toggle Streamer Mode key's `set(!get(cx), ..)`, and the automatic flag
/// through the setter's `*auto(cx) = 0` and Auto Streamer Mode's
/// `*auto(cx) = 1`.
pub fn streamer_mode(ix: &Index<'_>) -> Found<StreamerMode> {
   let event = ix
      .literal(b"streamer_mode_toggle")
      .one("the streamer_mode_toggle event")?;
   let wrapper = event
      .callers()
      .one("the streamer_mode_toggle event's caller")?;
   let reporters = wrapper.callers();
   let starts = reporters.iter().map(|func| func.start).collect::<Vec<_>>();
   // The app-level setter calls the window variant; the variant calls neither.
   let setters = reporters
      .iter()
      .filter(|func| {
         func
            .calls()
            .iter()
            .any(|callee| *callee != func.start && starts.contains(callee))
      })
      .collect::<Vec<_>>();
   let [setter] = setters[..] else {
      return Err(format!(
         "{} of the {} streamer_mode_toggle reporters call another one",
         setters.len(),
         starts.len()
      ));
   };
   let setter_steps = setter.steps();
   let setter_calls = setter.calls();
   let callers = ix.funcs(ix.call_sites(setter.start));
   let mut getters = Vec::new();
   for caller in callers.iter() {
      let steps = caller.steps();
      for (at, step) in steps.iter().enumerate() {
         let Op::Call(candidate) = step.op else {
            continue;
         };
         if candidate == setter.start || !setter_calls.contains(&candidate) {
            continue;
         }
         if negated_into_setter(ix, &steps, at, setter.start) && !getters.contains(&candidate) {
            getters.push(candidate);
         }
      }
   }
   let [get] = getters[..] else {
      return Err(format!(
         "{:#x}: {} candidate Streamer Mode getters",
         setter.start,
         getters.len()
      ));
   };
   // A getter is small: it reads one global.
   let getter = ix.func(get)?;
   if getter.end - getter.start > 0x200 {
      return Err(format!("{get:#x} is too large to be Streamer Mode's getter"));
   }
   // The flag: the setter clears it through the pointer a call on its own
   // `cx` returns, and another caller of the setter (Auto Streamer Mode) sets
   // it the same way, on the `cx` it passes the setter.
   let cleared = calls_storing(ix, &setter_steps, 0)
      .into_iter()
      .filter(|&(at, _)| takes_setters_cx(ix, &setter_steps, at))
      .map(|(_, callee)| callee)
      .collect::<Vec<_>>();
   let mut autos = Vec::new();
   for caller in callers.iter() {
      let steps = caller.steps();
      for (at, candidate) in calls_storing(ix, &steps, 1) {
         if cleared.contains(&candidate)
            && !autos.contains(&candidate)
            && takes_callers_cx(ix, &steps, at, setter.start)
         {
            autos.push(candidate);
         }
      }
   }
   let [auto] = autos[..] else {
      return Err(format!(
         "{:#x}: {} candidate Auto Streamer Mode flags taking the setter's cx",
         setter.start,
         autos.len()
      ));
   };
   // The flag's accessor is small too: it finds one field of the app's state.
   let accessor = ix.func(auto)?;
   if accessor.end - accessor.start > 0x200 {
      return Err(format!("{auto:#x} is too large to be the Auto Streamer Mode flag's accessor"));
   }
   Ok(StreamerMode {
      set: setter.start,
      get,
      auto,
   })
}
