//! GPUI's unit actions, by name with Discord's own `dyn Action` vtable, and
//! `Window::dispatch_action`, which runs a boxed one on a window.
//!
//! Every `#[derive(Action)]` submits an `inventory` node, `{ value: &'static
//! dyn ErasedNode, next }`, at start. Its value is a `MacroActionBuilder`,
//! one pointer to a builder that writes the action's `MacroActionData`
//! through the result slot, and `ActionRegistry::load_actions` walks the list
//! calling each. Nothing in the image holds the list, which constructors link
//! up at start, but every node's value shares the vtable whose `submit`
//! loads the registry `load_actions` reads, so the nodes are the pointers to
//! that vtable.
//!
//! A builder only stores constants: the name as `(ptr, len)` and the action's
//! `build`, among others. A unit action's `build` is `Ok(Box::new(Unit))`
//! dropping the JSON it took: it stores the dangling box, 1, and the action's
//! vtable in its result slot and calls the JSON's drop, branching nowhere.
//! Actions with a payload deserialize it or refuse with an error instead, and
//! are left out.
//!
//! `Window::dispatch_action` is what `App::dispatch_action` hands the active
//! window a `boxed_clone` of the action with.

use std::iter;

use phoenix_hook::arm64::Insn;

use crate::{
   Found,
   index::{
      Funcs,
      Index,
      Native,
      Op,
      Reg,
      Step,
      Value,
      flow::{
         self,
         Val,
      },
      op,
   },
   locate::{
      arg_offset,
      seeded_steps,
      x86_memory,
   },
   only,
};

/// `ActionRegistry::load_actions` panics on a name registered twice.
const LOAD_ACTIONS: &[u8] = b"Action with name `";
/// `App::dispatch_action` logs this when the active window is gone.
const WINDOW_NOT_FOUND: &[u8] = b"window not found";
/// `submit` loads the registry and tail-calls `Registry::submit`, inside a
/// frame on macOS x86-64.
const MOST_SUBMIT: usize = 0x20;
const SUBMIT_STEPS: usize = 6;
/// Builders run 0x4e to 0x80 bytes.
const MOST_BUILDER: usize = 0x200;
/// A unit action's `build` runs 0x23 bytes on x86-64.
const MOST_BUILD: usize = 0x80;
const MOST_STEPS: usize = 0x40;
/// Longer than any action's name.
const MOST_NAME: u64 = 0x100;
/// `Any::type_id`, the first method of a `dyn Action` vtable, past its drop,
/// size and alignment.
const TYPE_ID: isize = 0x18;
/// `Action::boxed_clone`, the next.
const BOXED_CLONE: isize = 0x20;
/// Larger than the closure `App::dispatch_action` updates the window with.
const MOST_CLOSURE: usize = 0x100;
const WORD: usize = size_of::<u64>();
/// Where [`app_dispatch`]'s walk seeds the App and the action's vtable, apart.
const APP: isize = 0;
const VTABLE: isize = 1 << 20;

/// Discord's own unit actions and the function that dispatches one.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Actions {
   /// `Window::dispatch_action(&mut Window, Box<dyn Action>, &mut App)`,
   /// Rust's ABI: the Window, the box's data and vtable, then the App. It
   /// keeps the box and drops it once the window ran the action.
   pub dispatch: usize,
   /// Every action whose `build` makes a unit, in the order of their nodes'
   /// addresses.
   pub units:    Vec<Unit>,
}

/// An action that holds nothing, which a dangling pointer and its vtable
/// make a whole `Box<dyn Action>` of.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Unit {
   /// Its registered name, `namespace::Name`.
   pub name:   String,
   pub vtable: usize,
}

impl std::fmt::Display for Actions {
   fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
      write!(
         out,
         "dispatch {:#x}, {} unit actions",
         self.dispatch,
         self.units.len()
      )
   }
}

impl Actions {
   /// The unit action registered as `name`.
   #[must_use]
   pub fn unit(&self, name: &str) -> Option<&Unit> {
      self.units.iter().find(|unit| unit.name == name)
   }
}

pub fn actions(ix: &Index<'_>) -> Found<Actions> {
   let mut fields = None;
   let mut units = Vec::new();
   let slots = node_vtables(ix)?
      .into_iter()
      .flat_map(|vtable| ix.image.pointers_to(vtable));
   for slot in slots {
      let Some(builder) = slot
         .checked_sub(WORD)
         .and_then(|value| ix.image.read_usize(value))
         .and_then(|value| ix.image.read_usize(value))
         .filter(|&builder| ix.image.is_code(builder))
      else {
         continue;
      };
      let Some((at, unit)) = built_unit(ix, builder) else {
         continue;
      };
      if *fields.get_or_insert(at) != at {
         return Err(format!(
            "unit action builders keep name and build at {at:x?} and {fields:x?}"
         ));
      }
      units.push(unit);
   }
   if units.is_empty() {
      return Err("no action builds a unit".to_owned());
   }
   Ok(Actions {
      dispatch: window_dispatch(ix, app_dispatch(ix)?)?,
      units,
   })
}

/// The vtables of the action nodes' values, `[null drop, 8, 8, submit]`,
/// one per codegen unit on some builds. Their `submit` loads the registry
/// `load_actions` reads the list's head from, or the slot holding its address,
/// and tail-calls `Registry::submit`.
fn node_vtables(ix: &Index<'_>) -> Found<Vec<usize>> {
   let load = ix
      .literal(LOAD_ACTIONS)
      .one("ActionRegistry::load_actions")?;
   let read = load
      .steps()
      .iter()
      .filter_map(|step| {
         match step.op {
            Op::Global {
               target,
               store: false,
            }
            | Op::Addr { target, .. } => Some(target),
            _ => None,
         }
      })
      .collect::<Vec<_>>();
   let registry = |submit: usize| {
      let steps = op::decode_head(ix.image, ix.isa, submit, submit + MOST_SUBMIT, SUBMIT_STEPS);
      let Some(jump) = steps.iter().position(|step| matches!(step.op, Op::Jump(_))) else {
         return false;
      };
      let head = &steps[..jump];
      let target = head.iter().rev().find_map(|step| {
         match step.op {
            Op::Global { target, .. } | Op::Addr { target, .. } => Some(target),
            _ => None,
         }
      });
      let Some(target) = target else {
         return false;
      };
      !head
         .iter()
         .any(|step| flow::calls(step) || matches!(step.op, Op::Branch(_) | Op::Ret))
         && read.iter().any(|&loaded| {
            loaded == target
               || ix.image.read_usize(loaded) == Some(target)
               || ix.image.read_usize(target) == Some(loaded)
         })
   };
   let header = [0, WORD, WORD].map(usize::to_le_bytes).concat();
   let (vtables, submits): (Vec<_>, Vec<_>) = ix
      .image
      .find_data(&header)
      .into_iter()
      .filter(|vtable| vtable % WORD == 0)
      .filter_map(|vtable| {
         let submit = ix.image.read_usize(vtable + 3 * WORD)?;
         (ix.image.is_code(submit) && registry(submit)).then_some((vtable, submit))
      })
      .unzip();
   only(submits, "the action nodes' submit")?;
   Ok(vtables)
}

/// What straight-line code leaves in each register: the constant it holds,
/// an address, an immediate or a pointer read from a fixed slot, and whether
/// it still holds what the result slot or one argument held on entry.
struct Held {
   known: [Option<u64>; 32],
   /// A bit per register holding the result slot.
   slots: u32,
   /// A bit per register holding the argument.
   args:  u32,
}

impl Held {
   const fn new(slot: Reg, arg: Reg) -> Self {
      Self {
         known: [None; 32],
         slots: 1 << slot,
         args:  1 << arg,
      }
   }

   fn value(&self, ix: &Index<'_>, value: Value) -> Option<u64> {
      match value {
         Value::Imm(imm) => Some(imm),
         Value::Reg(reg) if ix.isa.zero() == Some(reg) => Some(0),
         Value::Reg(reg) => self.known[usize::from(reg)],
      }
   }

   /// The 8-byte stores `step` makes through the result slot, by offset.
   fn stores(&self, ix: &Index<'_>, step: &Step) -> Vec<(isize, Option<u64>)> {
      match step.op {
         Op::Store {
            value,
            base,
            offset,
            size: 8,
         } if self.slots & 1 << base != 0 => vec![(offset, self.value(ix, value))],
         Op::StorePair {
            values: [first, second],
            base,
            offset,
            size: 8,
         } if self.slots & 1 << base != 0 => {
            vec![
               (offset, self.value(ix, Value::Reg(first))),
               (offset + 8, self.value(ix, Value::Reg(second))),
            ]
         },
         _ => Vec::new(),
      }
   }

   /// What the registers hold after `step`, a call aside. A load from a fixed
   /// slot holds the pointer in it, as Linux reads one out of its GOT.
   fn step(&mut self, ix: &Index<'_>, step: &Step) {
      let set = match step.op {
         Op::Addr { reg, target } => Some((reg, u64::try_from(target).ok())),
         Op::Imm { reg, value } => Some((reg, Some(value))),
         Op::Move { dst, src } => Some((dst, self.known[usize::from(src)])),
         Op::Global {
            target,
            store: false,
         } if step.writes.is_power_of_two() => {
            Reg::try_from(step.writes.trailing_zeros()).ok().map(|reg| {
               let held = ix
                  .image
                  .read_usize(target)
                  .and_then(|at| u64::try_from(at).ok());
               (reg, held)
            })
         },
         _ => None,
      };
      let (slots, args) = match step.op {
         Op::Move { dst, src } => {
            let copied = |mask: u32| mask & !(1 << dst) | u32::from(mask & 1 << src != 0) << dst;
            (copied(self.slots), copied(self.args))
         },
         _ => (self.slots & !step.writes, self.args & !step.writes),
      };
      (self.slots, self.args) = (slots, args);
      for (reg, known) in self.known.iter_mut().enumerate() {
         if step.writes & 1 << reg != 0 {
            *known = None;
         }
      }
      if let Some((reg, held)) = set {
         self.known[usize::from(reg)] = held;
      }
   }

   /// What the registers hold after a call.
   fn call(&mut self, ix: &Index<'_>) {
      let clobbered = ix.isa.caller_saved();
      (self.slots, self.args) = (self.slots & !clobbered, self.args & !clobbered);
      for (reg, known) in self.known.iter_mut().enumerate() {
         if clobbered & 1 << reg != 0 {
            *known = None;
         }
      }
   }
}

/// The steps of the function at `start`, with macOS arm64's outlined stubs
/// in place, or of its first `most` bytes where the unwind table leaves a leaf
/// out, as Windows does.
fn steps_of(ix: &Index<'_>, start: usize, most: usize) -> Vec<Step> {
   ix.func(start).map_or_else(
      |_| op::decode_head(ix.image, ix.isa, start, start + most, MOST_STEPS),
      |func| func.flat_steps(),
   )
}

/// What a builder stores through its result slot, by offset, before it
/// returns without calling or branching.
fn stored(ix: &Index<'_>, builder: usize) -> Option<Vec<(isize, Option<u64>)>> {
   let (slot, arg) = (ix.isa.slot()?, ix.isa.slot_arg(0)?);
   let mut held = Held::new(slot, arg);
   let mut stores = Vec::new();
   for step in &steps_of(ix, builder, MOST_BUILDER) {
      if matches!(step.op, Op::Ret) {
         return Some(stores);
      }
      if flow::calls(step) || matches!(step.op, Op::Branch(_) | Op::Jump(_)) {
         return None;
      }
      stores.extend(held.stores(ix, step));
      held.step(ix, step);
   }
   None
}

/// The unit a builder describes, with the offsets of its name and `build`:
/// one `(ptr, len)` naming it and one `build` of [`unit_vtable`]'s shape.
fn built_unit(ix: &Index<'_>, builder: usize) -> Option<((isize, isize), Unit)> {
   let stores = stored(ix, builder)?;
   let at = |offset: isize| {
      stores
         .iter()
         .find(|&&(stored, _)| stored == offset)
         .and_then(|&(_, value)| value)
   };
   let names = stores
      .iter()
      .filter_map(|&(offset, value)| {
         let len = at(offset + 8).filter(|len| (1..=MOST_NAME).contains(len))?;
         let text = ix
            .image
            .read(usize::try_from(value?).ok()?, usize::try_from(len).ok()?)?;
         let name = str::from_utf8(text).ok()?;
         action_name(name).then(|| (offset, name.to_owned()))
      })
      .collect::<Vec<_>>();
   let builds = stores
      .iter()
      .filter_map(|&(offset, value)| {
         let build = usize::try_from(value?).ok()?;
         ix.image
            .is_code(build)
            .then(|| unit_vtable(ix, build))
            .flatten()
            .map(|vtable| (offset, vtable))
      })
      .collect::<Vec<_>>();
   let ([(name_at, name)], [(build_at, vtable)]) = (names.as_slice(), builds.as_slice()) else {
      return None;
   };
   Some(((*name_at, *build_at), Unit {
      name:   name.clone(),
      vtable: *vtable,
   }))
}

/// `namespace::Name`, as `#[derive(Action)]` names an action.
fn action_name(name: &str) -> bool {
   name.contains("::")
      && name
         .bytes()
         .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b':')
}

/// The vtable a unit action's `build` returns: it stores 1 and the vtable
/// through its result slot, at most dropping the JSON it took first and
/// touching no memory but those and its own frame, branching nowhere. What
/// follows drops the JSON, which macOS x86-64 2.0.101557 inlines with
/// branches. The vtable must describe a type of size 0 and alignment 1.
fn unit_vtable(ix: &Index<'_>, build: usize) -> Option<usize> {
   let (slot, json, first) = (ix.isa.slot()?, ix.isa.slot_arg(0)?, ix.isa.arg(0)?);
   let sp = ix.isa.sp();
   let mut held = Held::new(slot, json);
   let mut stores = Vec::new();
   let mut dropped = false;
   for step in &steps_of(ix, build, MOST_BUILD) {
      let tail =
         matches!(step.op, Op::Jump(target) if !(build..build + MOST_BUILD).contains(&target));
      if flow::calls(step) || tail {
         let direct = matches!(step.op, Op::Call(_) | Op::Jump(_));
         if dropped || !direct || held.args & 1 << first == 0 {
            return None;
         }
         dropped = true;
         if tail {
            break;
         }
         held.call(ix);
         continue;
      }
      let through = held.stores(ix, step);
      let elsewhere = match step.op {
         Op::Ret => break,
         Op::Store { base, .. }
         | Op::StorePair { base, .. }
         | Op::VecStore { base, .. }
         | Op::VecStorePair { base, .. }
         | Op::Load { base, .. }
         | Op::LoadPair { base, .. }
         | Op::VecLoad { base, .. }
         | Op::VecLoadPair { base, .. } => base != sp && through.is_empty(),
         Op::Branch(_)
         | Op::Jump(_)
         | Op::Global { .. }
         | Op::LoadIndexed { .. }
         | Op::LogicMem { .. }
         | Op::Atomic { .. } => true,
         _ => flow::jumps_away(step),
      };
      if elsewhere {
         return None;
      }
      stores.extend(through);
      held.step(ix, step);
      if stores.len() == 2 {
         break;
      }
   }
   let ([(0, Some(1)), (8, Some(vtable))] | [(8, Some(vtable)), (0, Some(1))]) = stores.as_slice()
   else {
      return None;
   };
   let vtable = usize::try_from(*vtable).ok()?;
   (ix.image.read_usize(vtable + WORD) == Some(0)
      && ix.image.read_usize(vtable + 2 * WORD) == Some(1))
   .then_some(vtable)
}

/// `App::dispatch_action`: of the functions logging [`WINDOW_NOT_FOUND`], from
/// the literal or from its own address, which macOS x86-64 0.1.0.2498 keeps in
/// its code segment too, the one that falls back to the global listeners the
/// way only it does: it raises `propagate_event`, a flag of the App, and
/// reads `type_id` out of the vtable of the action it takes, which
/// `App::is_action_available` reads too.
fn app_dispatch(ix: &Index<'_>) -> Found<usize> {
   let (Some(app), Some(vtable)) = (ix.isa.arg(0), ix.isa.arg(2)) else {
      return Err("ISA has no argument registers".to_owned());
   };
   let literal = ix.literal(WINDOW_NOT_FOUND);
   let exact = ix
      .image
      .find_bytes(WINDOW_NOT_FOUND)
      .into_iter()
      .map(|at| ix.loaders(at..at + 1))
      .collect::<Vec<_>>();
   let found = literal
      .iter()
      .chain(exact.iter().flat_map(Funcs::iter))
      .filter(|func| {
         let steps = seeded_steps(ix, func.steps(), &[(app, APP), (vtable, VTABLE)]);
         let (mut type_id, mut raised) = (false, false);
         flow::walk(ix.isa, &steps, |_, step, regs| {
            let of = |base: Reg| arg_offset(regs[usize::from(base)]);
            match step.op {
               Op::Load {
                  base,
                  offset: TYPE_ID,
                  size: 8,
                  ..
               } if of(base) == Some(VTABLE) => type_id = true,
               Op::Store {
                  value,
                  base,
                  size: 1,
                  ..
               } if of(base) == Some(APP) && flow::imm_of(value, regs) == Some(1) => raised = true,
               _ => {},
            }
         });
         type_id && raised
      })
      .map(|func| func.start)
      .collect();
   only(found, "App::dispatch_action")
}

/// `Window::dispatch_action`: what `App::dispatch_action`, `app_dispatch`,
/// hands the active window `action.boxed_clone()` with, the call right after
/// the clone taking the box it returned. The clone runs in the closure the
/// window is updated with, or inline.
fn window_dispatch(ix: &Index<'_>, app_dispatch: usize) -> Found<usize> {
   let closures = ix
      .func(app_dispatch)?
      .steps()
      .iter()
      .filter_map(|step| {
         match step.op {
            Op::Addr { target, .. } => Some(target),
            _ => None,
         }
      })
      .filter(|&vtable| {
         ix.image
            .read_usize(vtable + WORD)
            .is_some_and(|size| size <= MOST_CLOSURE)
            && ix.image.read_usize(vtable + 2 * WORD) == Some(WORD)
      })
      .flat_map(|vtable| [3, 4].map(|slot| ix.image.read_usize(vtable + slot * WORD)))
      .flatten()
      .filter(|&method| ix.image.is_code(method))
      .collect::<Vec<_>>();
   let callees = closures
      .iter()
      .filter_map(|&method| ix.func(method).ok())
      .flat_map(|method| method.calls())
      .collect::<Vec<_>>();
   let found = iter::once(app_dispatch)
      .chain(closures)
      .chain(callees)
      .flat_map(|func| handed_clones(ix, &steps_of(ix, func, MOST_CLOSURE)))
      .collect();
   only(found, "Window::dispatch_action")
}

/// The functions `steps` call right after a `boxed_clone`, with the box's data
/// as their second argument.
fn handed_clones(ix: &Index<'_>, steps: &[Step]) -> Vec<usize> {
   let Some(data) = ix.isa.arg(1) else {
      return Vec::new();
   };
   let mut handed = Vec::new();
   for (at, step) in steps.iter().enumerate() {
      if !flow::calls(step) || matches!(step.op, Op::Call(_)) || !clones(ix, steps, at) {
         continue;
      }
      let mut next = None;
      flow::walk_returned(ix.isa, &steps[at..], |index, step, regs| {
         if let (None, Op::Call(target), 1..) = (next, step.op, index) {
            next = Some((target, regs[usize::from(data)] == Val::Returned(0)));
         }
      });
      if let Some((target, true)) = next {
         handed.push(target);
      }
   }
   handed
}

/// Whether the indirect call at `steps[at]` goes through a vtable's
/// `boxed_clone`: its own operand on x86-64, or the register it calls, `rax`
/// for Windows' CFG dispatch, last loaded from there.
fn clones(ix: &Index<'_>, steps: &[Step], at: usize) -> bool {
   let target = match steps[at].native {
      Native::Arm64(Insn::Blr { rn }) => rn,
      Native::X86(_) => {
         if x86_memory(ix, &steps[at])
            .is_some_and(|(_, offset, size)| offset == BOXED_CLONE && size == WORD)
         {
            return true;
         }
         ix.isa.ret()
      },
      _ => return false,
   };
   steps[..at]
      .iter()
      .rev()
      .find(|step| step.writes & 1 << target != 0)
      .is_some_and(|step| {
         matches!(step.op, Op::Load {
            reg,
            offset: BOXED_CLONE,
            size: 8,
            ..
         } if reg == target)
      })
}
