//! Discord's video policy, which cuts incoming video and Go Live 30 s after
//! the app is hidden (its "hidden-app timer").
//!
//! `set_app_visible(&mut policy, visible, now)` keeps the app's visibility in
//! the policy: hiding starts the timer, showing clears it and resumes video.
//! It opens by comparing `visible` with the flag it keeps and returns early
//! when nothing changed. Linux builds do so in their first instruction, Windows
//! builds once they have saved registers and made their stack frame:
//!
//! ```text
//! System V                             Win64
//!                                      push rsi; push rdi; push rbx
//!                                      sub rsp, 90h
//! cmp sil, byte ptr [rdi + flag]       cmp dl, byte ptr [rcx + flag]
//! je  <return false>                   je  <return false>
//! ```

use iced_x86::{
   Code,
   Decoder,
   DecoderOptions,
   Instruction,
   Mnemonic,
   OpKind,
   Register,
};

use crate::{
   Found,
   index::{
      Index,
      Isa,
   },
};

/// The video policy's `set_app_visible` and the byte it keeps the app's
/// visibility in.
#[derive(Clone, Copy, Debug, serde::Serialize, serde::Deserialize)]
pub struct AppVisible {
   pub func: usize,
   /// Offset of the `bool` in the policy.
   pub flag: usize,
}

/// Loaded only by `set_app_visible`, when the app hides.
const STARTED: &[u8] = b"video policy: hidden-app timer started";
/// Loaded only by `set_app_visible`, when the app shows again.
const SHOWN: &[u8] = b"video policy: app shown: incoming video and Go Live resume";

/// Enough bytes for every register push, the frame and the compare.
const HEAD: usize = 48;

/// The one function that logs both the timer starting and the app showing,
/// when it opens with the compare of `visible` (the second argument) against a
/// byte of the policy (the first). ISAs other than x86-64 are refused.
pub fn set_app_visible(ix: &Index<'_>) -> Found<AppVisible> {
   let Isa::X86_64 { win64 } = ix.isa else {
      return Err("the video policy hook needs an x86-64 build".into());
   };
   let func = ix
      .literal(STARTED)
      .and(&ix.literal(SHOWN))
      .one("the video policy's set_app_visible")?;
   let head = ix
      .image
      .read(func.start, HEAD)
      .ok_or_else(|| format!("{func:?} is outside the image"))?;
   let flag = opening_flag(head, win64).ok_or_else(|| {
      format!("{func:?} doesn't open by comparing `visible` with a byte of the policy")
   })?;
   Ok(AppVisible {
      func: func.start,
      flag,
   })
}

/// The policy offset `head` compares `visible` with before anything but
/// register pushes and the stack frame, when a `je` follows.
fn opening_flag(head: &[u8], win64: bool) -> Option<usize> {
   let (policy, visible) = if win64 {
      (Register::RCX, Register::DL)
   } else {
      (Register::RDI, Register::SIL)
   };
   let mut code = Decoder::new(64, head, DecoderOptions::NONE)
      .into_iter()
      .skip_while(is_prologue);
   let compare = code.next()?;
   let compares_flag = compare.code() == Code::Cmp_r8_rm8
      && compare.op0_register() == visible
      && compare.op1_kind() == OpKind::Memory
      && compare.memory_base() == policy
      && compare.memory_index() == Register::None;
   if !compares_flag || code.next()?.mnemonic() != Mnemonic::Je {
      return None;
   }
   usize::try_from(compare.memory_displacement64()).ok()
}

/// A register push or the `sub rsp` that makes the frame, neither of which
/// touches an argument.
fn is_prologue(instruction: &Instruction) -> bool {
   match instruction.mnemonic() {
      Mnemonic::Push => true,
      Mnemonic::Sub => instruction.op0_register() == Register::RSP,
      _ => false,
   }
}

#[cfg(test)]
mod tests {
   use super::opening_flag;

   /// Discord 2.0.100825 for Windows, `set_app_visible` at `0x14df229c5`.
   const WIN64: &[u8] = &[
      0x56, 0x57, 0x53, // push rsi; push rdi; push rbx
      0x48, 0x81, 0xEC, 0x90, 0x00, 0x00, 0x00, // sub rsp, 90h
      0x3A, 0x51, 0x28, // cmp dl, [rcx+28h]
      0x0F, 0x84, 0xCB, 0x01, 0x00, 0x00, // je
      0x4C, 0x89, 0xC7, // mov rdi, r8
   ];

   #[test]
   fn reads_the_flag_behind_a_win64_prologue() {
      assert_eq!(opening_flag(WIN64, true), Some(0x28));
   }

   #[test]
   fn reads_the_flag_of_a_linux_build() {
      // cmp sil, [rdi+28h]; je rel32, then the same with je rel8.
      let far = [0x40, 0x3A, 0x77, 0x28, 0x0F, 0x84, 0xCB, 0x01, 0x00, 0x00];
      let near = [0x40, 0x3A, 0x77, 0x28, 0x74, 0x10];
      assert_eq!(opening_flag(&far, false), Some(0x28));
      assert_eq!(opening_flag(&near, false), Some(0x28));
   }

   #[test]
   fn refuses_any_other_opening() {
      // The other ABI's registers.
      assert_eq!(opening_flag(WIN64, false), None);
      // mov rdi, r8 before the compare.
      let moved = [0x4C, 0x89, 0xC7, 0x3A, 0x51, 0x28, 0x74, 0x10];
      assert_eq!(opening_flag(&moved, true), None);
      // cmp dl, [rcx+28h] with a jne after it.
      assert_eq!(opening_flag(&[0x3A, 0x51, 0x28, 0x75, 0x10], true), None);
      // cmp dl, [rdx+28h]: a byte of something else.
      assert_eq!(opening_flag(&[0x3A, 0x52, 0x28, 0x74, 0x10], true), None);
      assert_eq!(opening_flag(&[], true), None);
   }
}
