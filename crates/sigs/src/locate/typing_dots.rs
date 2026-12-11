//! Locates the typing indicator's dot animation call site for
//! `no-animation-typing-dots`.
//!
//! `leyline::typing_dots_native::TypingDots` draws each dot from a per-dot
//! closure. When the indicator animates (its mode's tag is 1), the closure
//! calls a small wave function `fn(index: usize, time: f32) -> (f32, f32)`
//! for that dot's lift and opacity. Otherwise it reads a fixed pair. The wave
//! function has another caller outside the typing dots, so only this call
//! site is redirected.

use crate::{
   Found,
   index::{
      Index,
      Isa,
      Op,
   },
};

/// Upper bound on the wave function's size (162 bytes on Windows x86-64
/// 2.0.100825).
const MOST: usize = 0x100;

/// How many steps before the call the mode tag check may sit.
const NEAR: usize = 8;

/// The call site to the dot wave function, `call wave` in the per-dot
/// closure, with the Win64 argument registers `rcx` (dot index) and `xmm1`
/// (time).
pub fn typing_dots(ix: &Index<'_>) -> Found<usize> {
   if ix.isa != (Isa::X86_64 { win64: true }) {
      return Err("Windows x86-64 only".to_owned());
   }
   let funcs = ix.source("leyline/src/typing_dots_native.rs");
   let own = funcs.iter().map(|func| func.start).collect::<Vec<usize>>();
   if own.is_empty() {
      return Err("no typing dots functions".to_owned());
   }
   let mut sites = Vec::new();
   for func in funcs.iter() {
      let steps = func.steps();
      for (at, step) in steps.iter().enumerate() {
         let Op::Call(target) = step.op else {
            continue;
         };
         if own.contains(&target) || !super::rows::hookable(ix, step) {
            continue;
         }
         let before = &steps[at.saturating_sub(NEAR)..at];
         let tagged = before.windows(2).any(|pair| {
            matches!(pair[0].op, Op::CmpMem { size: 4, value: 1, .. })
               && matches!(pair[1].op, Op::Branch(_))
         });
         if tagged && is_wave(ix, target) {
            sites.push(step.at);
         }
      }
   }
   crate::only(sites, "typing dots wave call")
}

/// A small function that starts at `start`, tests no memory in place and
/// makes at most two calls (`sinf` and an easing curve).
fn is_wave(ix: &Index<'_>, start: usize) -> bool {
   let Some(func) = ix.function(start) else {
      return false;
   };
   if func.start != start || func.size() > MOST {
      return false;
   }
   let steps = func.steps();
   let calls = steps
      .iter()
      .filter(|step| matches!(step.op, Op::Call(_)))
      .count();
   (1..=2).contains(&calls)
      && !steps
         .iter()
         .any(|step| matches!(step.op, Op::CmpMem { .. } | Op::TestMem { .. }))
}
