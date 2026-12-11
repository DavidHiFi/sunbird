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
         _ if !decode(ix, later).is_some_and(|insn| insn.flow_control() == FlowControl::Next) => {
            return false;
         },
         _ => {},
      }
   }
   false
}

/// The callees in `steps` that are followed at once by
/// `mov byte ptr [rax], value`.
fn calls_storing(ix: &Index<'_>, steps: &[Step], value: u64) -> Vec<usize> {
   steps
      .windows(2)
      .filter_map(|pair| {
         let Op::Call(callee) = pair[0].op else {
            return None;
         };
         decode(ix, &pair[1])
            .is_some_and(|insn| stores_byte_through_rax(&insn, value))
            .then_some(callee)
      })
      .collect()
}

/// Finds the setter through the analytics event it reports, the getter through
/// the Toggle Streamer Mode key's `set(!get(cx), ..)`, and the automatic flag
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
   // The flag: the setter clears it through the pointer a call returns, and
   // another caller of the setter (Auto Streamer Mode) sets it the same way.
   let cleared = calls_storing(ix, &setter_steps, 0);
   let mut autos = Vec::new();
   for caller in callers.iter() {
      for candidate in calls_storing(ix, &caller.steps(), 1) {
         if cleared.contains(&candidate) && !autos.contains(&candidate) {
            autos.push(candidate);
         }
      }
   }
   let [auto] = autos[..] else {
      return Err(format!(
         "{:#x}: {} candidate Auto Streamer Mode flags",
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
