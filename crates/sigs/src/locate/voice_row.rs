//! The voice participant rows of the channel list and the call tiles, which
//! the runtime adds decorations and voice meters to. Win64 only.
//!
//! The row render keys its name box by the user's id and ends with
//! `row.child(icons)`, the icons after the name. The tile render draws both
//! kinds of tile, each ending in `tile.children(vec)`.

use crate::{
   Found,
   index::{
      Func,
      Index,
      Isa,
      Op,
      Reg,
      Step,
      Value,
   },
   locate::{
      channel::{
         ID_WINDOW,
         PROLOGUE,
         RBP,
         WINDOWS_ONLY,
         frame_arg,
         setter_of,
      },
      rows,
   },
   one,
};

const ROW_ICONS_ID: &[u8] = b"voice-user-icons";
const ROW_NAME_ID: &[u8] = b"voice-user-name-box";
const TILE_CHILD: &[u8] = b"CallTile.module__tileChild";
const SPEAKING: &[u8] = b"tile-speaking-leaf";

/// How many calls after its id the icons element may take to build.
const ICON_CALLS: usize = 8;

/// The voice participant row.
#[derive(Clone, Copy, Debug, serde::Serialize, serde::Deserialize)]
pub struct VoiceRow {
   pub func: usize,
   /// `row.child(icons)`, the row's last child.
   pub site: usize,
   /// `[rbp+user]` is the participant's user id.
   pub user: usize,
}

/// Finds [`VoiceRow`] from the ids the row gives its name box and its icons.
pub fn voice_row(ix: &Index<'_>) -> Found<VoiceRow> {
   if ix.isa != (Isa::X86_64 { win64: true }) {
      return Err(WINDOWS_ONLY.to_owned());
   }
   let funcs = ix
      .literal(ROW_ICONS_ID)
      .and(&ix.literal(ROW_NAME_ID));
   crate::locate::one_decoded("voice row", funcs, |func| row(ix, &func))
}

fn row(ix: &Index<'_>, func: &Func<'_>) -> Found<VoiceRow> {
   let steps = func.steps();
   let (icons_at, _) = literal_load(ix, &steps, ROW_ICONS_ID)?;
   let call = icons_child(ix, &steps, icons_at)?;
   if !rows::hookable(ix, &call) {
      return Err(format!("the voice row's icons call at {:#x} cannot be hooked", call.at));
   }
   Ok(VoiceRow {
      func: func.start,
      site: call.at,
      user: row_user(ix, &steps)?,
   })
}

/// The call adding the icons element to the row. The id is built, set on the
/// element, and each call after that takes the element the last one returned,
/// until one takes it as the child of another.
///
/// ```text
/// lea rdx,["voice-user-icons"]; lea rcx,[id];  call ElementId::from
/// lea r8,[id];  lea rdx,[div];  lea rcx,[a];   call Div::id
/// lea rdx,[a];  lea rcx,[b];                   call <builder>
/// lea r8,[b];   lea rdx,[row];  lea rcx,[out]; call Div::child
/// ```
fn icons_child(ix: &Index<'_>, steps: &[Step], icons_at: usize) -> Found<Step> {
   const LOST: &str = "the voice row's icons element is not built as decoded";
   let mut calls = direct_calls(steps, icons_at + 1);
   let id = calls
      .next()
      .and_then(|at| slots(ix, steps, at)[0])
      .ok_or(LOST)?;
   let [Some(mut icons), _, Some(takes)] = calls
      .next()
      .map(|at| slots(ix, steps, at))
      .ok_or(LOST)?
   else {
      return Err(LOST.to_owned());
   };
   if takes != id {
      return Err(LOST.to_owned());
   }
   for at in calls.take(ICON_CALLS) {
      match slots(ix, steps, at) {
         [Some(_), Some(parent), Some(child)] if child == icons && parent != icons => {
            return Ok(steps[at]);
         },
         [Some(out), Some(source), _] if source == icons => icons = out,
         _ => break,
      }
   }
   Err(LOST.to_owned())
}

/// The frame slot the row keys its name box's id by.
///
/// ```text
/// mov rax,[rbp+user]
/// lea rcx,["voice-user-name-box"]
/// mov [r8],rcx
/// mov [r8+10h],rax
/// ```
fn row_user(ix: &Index<'_>, steps: &[Step]) -> Found<usize> {
   let (name_at, name) = literal_load(ix, steps, ROW_NAME_ID)?;
   let stores = (name_at + 1..steps.len().min(name_at + 1 + ID_WINDOW))
      .filter_map(|at| {
         match steps[at].op {
            Op::Store {
               value: Value::Reg(reg),
               base,
               offset,
               size: 8,
            } => Some((at, reg, base, offset)),
            _ => None,
         }
      })
      .collect::<Vec<_>>();
   let ids = stores
      .iter()
      .filter(|&&(_, reg, _, offset)| reg == name && offset == 0)
      .map(|&(_, _, base, _)| base)
      .collect::<Vec<_>>();
   let id = one("voice row name id store", &ids)?;
   let users = stores
      .iter()
      .filter(|&&(_, _, base, offset)| base == id && offset == 0x10)
      .map(|&(at, reg, ..)| (at, reg))
      .collect::<Vec<_>>();
   let (stored_at, reg) = one("voice row user id store", &users)?;
   let slot = setter_of(ix, steps, stored_at, reg)
      .and_then(|at| frame_load(&steps[at]))
      .map(|(_, slot)| slot)
      .ok_or("the voice row's user id is not loaded from the frame")?;
   one("voice row user id write", &frame_stores(steps, slot))?;
   usize::try_from(slot).map_err(|_| "the voice row's user id sits below the frame".to_owned())
}

/// The call tile render.
///
/// It is handed a participant, an enum whose first word tags a user and is
/// the capacity of the stream key's `String` for a stream:
///
/// ```text
/// user:   { 1 << 63, user id, .. }
/// stream: { key: String, owner's user id, .. }
/// ```
#[derive(Clone, Copy, Debug, serde::Serialize, serde::Deserialize)]
pub struct CallTile {
   pub func:        usize,
   /// `tile.children(vec)` for a user's tile, its last children.
   pub user_site:   usize,
   /// The same for a stream's tile.
   pub stream_site: usize,
   /// `[rbp+user_slot]` points at the participant at `user_site`.
   pub user_slot:   usize,
   /// `[rbp+stream_slot]` points at it at `stream_site`.
   pub stream_slot: usize,
   /// The user id in a user participant.
   pub user:        usize,
   /// The owner's id in a stream participant.
   pub owner:       usize,
   /// `[rbp+width]` is the tile's width, an `f32`, when it was found.
   pub width:       Option<usize>,
}

/// Finds [`CallTile`] from the class the tile gives its child.
pub fn call_tile(ix: &Index<'_>) -> Found<CallTile> {
   if ix.isa != (Isa::X86_64 { win64: true }) {
      return Err(WINDOWS_ONLY.to_owned());
   }
   crate::locate::one_decoded("call tile", ix.literal(TILE_CHILD), |func| tile(ix, &func))
}

fn tile(ix: &Index<'_>, func: &Func<'_>) -> Found<CallTile> {
   let steps = func.steps();
   let classes = literal_loads(ix, &steps, TILE_CHILD)
      .into_iter()
      .map(|(at, _)| classed(ix, &steps, at).ok_or("a tile's class goes on no children"))
      .collect::<Result<Vec<_>, _>>()?;
   let participant = kept_arg(ix, &steps, 2).ok_or("the tile's participant is not spilled")?;
   let (split_at, stream_slot, owner) = stream_split(&steps, participant)?;
   if frame_stores(&steps, participant).len() != 2 {
      return Err("the tile's participant slot is written elsewhere".to_owned());
   }
   // 100825 only gives the user's tile its class, 101321 the stream's first.
   let (user, stream) = match classes[..] {
      [user] => (steps[user], stream_children(ix, &steps, split_at, steps[user].op)?),
      [stream, user] if split_at < stream && steps[stream].op == steps[user].op => {
         (steps[user], steps[stream])
      },
      _ => return Err(format!("the call tile's class is set {} times", classes.len())),
   };
   for call in [user, stream] {
      if !rows::hookable(ix, &call) {
         return Err(format!("the tile children call at {:#x} cannot be hooked", call.at));
      }
   }
   let slot = |offset| {
      usize::try_from(offset).map_err(|_| "the tile's participant sits below the frame".to_owned())
   };
   Ok(CallTile {
      func: func.start,
      user_site: user.at,
      stream_site: stream.at,
      user_slot: slot(participant)?,
      stream_slot: slot(stream_slot)?,
      user: slot(user_field(&steps, participant)?)?,
      owner: slot(owner)?,
      width: tile_width(ix, &steps),
   })
}

/// What fills a call tile: the picture or camera, and the border drawn around
/// someone who speaks.
#[derive(Clone, Copy, Debug, serde::Serialize, serde::Deserialize)]
pub struct TilePicture {
   /// `content.child(picture or camera)`.
   pub content_site:  usize,
   /// `tile.child(speaking border)`.
   pub speaking_site: usize,
   /// The byte at `[rbp+camera]` is zero when the content is the picture.
   pub camera:        usize,
   /// `[rbp+height]` is the height the tile was handed, an `f32`.
   pub height:        usize,
   /// `[[rbp+context]]` is the `&mut App`.
   pub context:       usize,
}

/// Finds [`TilePicture`] in the same render as [`CallTile`].
pub fn tile_picture(ix: &Index<'_>) -> Found<TilePicture> {
   if ix.isa != (Isa::X86_64 { win64: true }) {
      return Err(WINDOWS_ONLY.to_owned());
   }
   crate::locate::one_decoded("call tile picture", ix.literal(TILE_CHILD), |func| {
      picture(ix, &func)
   })
}

/// How far behind its jump the picture's path may note that it is no camera.
const CAMERA_WITHIN: usize = 200;

/// The picture is built into a frame slot, and its path alone clears the flag
/// that says whether the content is a camera:
///
/// ```text
/// lea rcx,[rbp+content]
/// call picture
/// xor r15d,r15d
/// jmp on
/// ```
///
/// The content is then moved into `content.child(...)`, the same `Div::child`
/// the speaking border goes through.
fn picture(ix: &Index<'_>, func: &Func<'_>) -> Found<TilePicture> {
   let steps = func.steps();
   let raw = |step: &Step| ix.image.read(step.at, usize::from(step.len));
   let (border, _) = literal_load(ix, &steps, SPEAKING)?;
   let built = direct_calls(&steps, 0)
      .filter_map(|at| {
         let after = steps.get(at + 1..at + 5)?;
         let (flag, target) = after.windows(2).find_map(|pair| {
            match (pair[0].op, pair[1].op) {
               (Op::Imm { reg, value: 0 }, Op::Jump(target)) => Some((reg, target)),
               _ => None,
            }
         })?;
         let content = slots(ix, &steps, at)[0]?;
         let low = usize::try_from(content).ok()?;
         let mut copies = steps
            .windows(2)
            .enumerate()
            .filter(|(_, pair)| {
               let half = |step, code: &[u8]| raw(step).and_then(|bytes| frame_disp(bytes, code));
               half(&pair[0], &[0x0F, 0x28, 0x85]) == Some(low)
                  && half(&pair[1], &[0x0F, 0x28, 0x8D]) == Some(low + 16)
            })
            .map(|(moved, _)| moved);
         let (Some(moved), None) = (copies.next(), copies.next()) else {
            return None;
         };
         Some((direct_calls(&steps, moved).next()?, flag, target))
      })
      .collect::<Vec<_>>();
   let (content, flag, target) = one("tile picture", &built)?;
   let content = steps[content];
   let speaking = direct_calls(&steps, border)
      .map(|at| steps[at])
      .find(|step| step.op == content.op)
      .ok_or("the speaking border goes on no tile")?;
   for call in [content, speaking] {
      if !rows::hookable(ix, &call) {
         return Err(format!(
            "the tile's call at {:#x} cannot be hooked",
            call.at
         ));
      }
   }
   let from = steps
      .iter()
      .position(|step| step.at == target)
      .ok_or("the picture's path leaves the tile")?;
   let camera = steps[from..]
      .iter()
      .take(CAMERA_WITHIN)
      .take_while(|step| step.writes & (1 << flag) == 0)
      .find_map(|step| {
         match step.op {
            Op::Store {
               value: Value::Reg(reg),
               base: RBP,
               offset,
               size: 4,
            } if reg == flag => usize::try_from(offset).ok(),
            _ => None,
         }
      })
      .ok_or("the tile does not note what fills it")?;
   let tested = steps.iter().any(|step| {
      raw(step)
         .and_then(|bytes| bytes.strip_suffix(&[0]))
         .and_then(|bytes| frame_disp(bytes, &[0x80, 0xBD]))
         == Some(camera)
   });
   if !tested {
      return Err("the tile does not look at what fills it".to_owned());
   }
   let (height, frame_context) = height_and_context(ix, &steps)?;
   Ok(TilePicture {
      content_site: content.at,
      speaking_site: speaking.at,
      camera,
      height,
      context: frame_context,
   })
}

/// Where the tile's fifth and ninth arguments sit in its frame, its height
/// and its context, from the prologue that makes the frame:
///
/// ```text
/// mov eax,size
/// call __chkstk
/// sub rsp,rax
/// lea rbp,[rsp+base]
/// ```
fn height_and_context(ix: &Index<'_>, steps: &[Step]) -> Found<(usize, usize)> {
   const HEIGHT: usize = 4;
   const CONTEXT: usize = 8;
   let raw = |step: &Step| ix.image.read(step.at, usize::from(step.len));
   let mut pushes = 0;
   let mut made = None;
   for (at, step) in steps.iter().take(PROLOGUE).enumerate() {
      match raw(step) {
         Some([0x50..=0x57] | [0x41, 0x50..=0x57]) => pushes += 1,
         Some(bytes) => {
            made = frame_disp(bytes, &[0xB8]).map(|size| (at, size));
            break;
         },
         None => break,
      }
   }
   let (at, size) = made.ok_or("the tile's frame has no size")?;
   let base = match steps.get(at + 1..at + 4) {
      Some([check, sub, lea])
         if matches!(check.op, Op::Call(_))
            && raw(sub).is_some_and(|code| code == [0x48, 0x29, 0xC4]) =>
      {
         raw(lea).and_then(|bytes| frame_disp(bytes, &[0x48, 0x8D, 0xAC, 0x24]))
      },
      _ => None,
   }
   .ok_or("the tile's frame has no base")?;
   let slot = |argument: usize| {
      (size + 8 * (pushes + 1 + argument))
         .checked_sub(base)
         .ok_or("the tile's arguments sit below its frame")
   };
   let (height, context) = (slot(HEIGHT)?, slot(CONTEXT)?);
   // `movss xmm,[rbp+height]`, into any register.
   let reads_height = steps.iter().any(|step| {
      match raw(step) {
         Some(
            &([0xF3, 0x0F, 0x10, modrm, a, b, c, d] | [0xF3, 0x44, 0x0F, 0x10, modrm, a, b, c, d]),
         ) => {
            modrm & 0xC7 == 0x85 && usize::try_from(i32::from_le_bytes([a, b, c, d])) == Ok(height)
         },
         _ => false,
      }
   });
   let reads_app = steps
      .iter()
      .take(2 * PROLOGUE)
      .enumerate()
      .filter_map(|(at, step)| frame_load(step).map(|(reg, slot)| (at, reg, slot)))
      .find(|&(_, _, slot)| usize::try_from(slot) == Ok(context))
      .is_some_and(|(at, reg, _)| {
         steps[at + 1..]
            .iter()
            .take(PROLOGUE)
            .any(|step| matches!(step.op, Op::Load { base, offset: 0, size: 8, .. } if base == reg))
      });
   let kept = [height, context]
      .into_iter()
      .all(|slot| isize::try_from(slot).is_ok_and(|slot| frame_stores(steps, slot).is_empty()));
   if reads_height && reads_app && kept {
      Ok((height, context))
   } else {
      Err("the tile's height and context are not where they should be".to_owned())
   }
}

/// The frame slot of the width the tile picks its picture's size by:
///
/// ```text
/// movss xmm0,[124.0]
/// ucomiss xmm0,[rbp+width]
/// ```
fn tile_width(ix: &Index<'_>, steps: &[Step]) -> Option<usize> {
   const LARGE: f32 = 124.0;
   let raw = |step: &Step| ix.image.read(step.at, usize::from(step.len));
   let mut slots = steps
      .windows(4)
      .filter_map(|window| {
         let &[0xF3, 0x0F, 0x10, 0x05, a, b, c, d] = raw(&window[0])? else {
            return None;
         };
         let disp = isize::try_from(i32::from_le_bytes([a, b, c, d])).ok()?;
         let at = window[0].at.checked_add(8)?.checked_add_signed(disp)?;
         let value = f32::from_le_bytes(ix.image.read(at, 4)?.try_into().ok()?);
         if value.to_bits() != LARGE.to_bits() {
            return None;
         }
         window[1..]
            .iter()
            .find_map(|step| frame_disp(raw(step)?, &[0x0F, 0x2E, 0x85]))
      })
      .collect::<Vec<_>>();
   slots.sort_unstable();
   slots.dedup();
   match slots[..] {
      [slot] => Some(slot),
      _ => None,
   }
}

/// The `disp32` that ends an instruction starting with `code`, such as
/// `ucomiss xmm0,[rbp+disp32]`, whose operands the index does not decode.
fn frame_disp(bytes: &[u8], code: &[u8]) -> Option<usize> {
   let disp = bytes.strip_prefix(code)?.try_into().ok()?;
   usize::try_from(i32::from_le_bytes(disp)).ok()
}

/// Where the stream's path keeps the participant and moves the old slot on to
/// the owner's id: the step, the new slot and the id's offset.
///
/// ```text
/// mov rax,[rbp+participant]
/// mov [rbp+stream],rax
/// add rax,18h
/// mov [rbp+participant],rax
/// ```
fn stream_split(steps: &[Step], participant: isize) -> Found<(usize, isize, isize)> {
   let splits = steps
      .windows(4)
      .enumerate()
      .filter_map(|(at, window)| {
         let (reg, slot) = frame_load(&window[0])?;
         let (kept, stream) = frame_store(&window[1])?;
         let (moved, back) = frame_store(&window[3])?;
         let Op::Offset {
            reg: to,
            base,
            offset,
         } = window[2].op
         else {
            return None;
         };
         ([kept, to, base, moved] == [reg; 4] && slot == participant && back == participant)
            .then_some((at, stream, offset))
      })
      .collect::<Vec<_>>();
   one("stream tile's participant", &splits)
}

/// The user id's offset in the participant, whose address the user's path
/// takes right after loading the participant.
fn user_field(steps: &[Step], participant: isize) -> Found<isize> {
   let mut fields = steps
      .windows(2)
      .filter_map(|pair| {
         let (reg, slot) = frame_load(&pair[0])?;
         match pair[1].op {
            Op::Offset {
               reg: to,
               base,
               offset,
            } if slot == participant && base == reg && to != reg => Some(offset),
            _ => None,
         }
      })
      .collect::<Vec<_>>();
   fields.sort_unstable();
   fields.dedup();
   one("call tile's user id", &fields)
}

/// The stream tile's `children` call, whose result is at once turned into the
/// element the render returns.
fn stream_children(
   ix: &Index<'_>,
   steps: &[Step],
   split_at: usize,
   children: Op,
) -> Found<Step> {
   let returned = kept_sret(ix, steps).ok_or("the tile's return slot is not spilled")?;
   let found = direct_calls(steps, split_at)
      .filter(|&at| steps[at].op == children)
      .filter_map(|at| {
         let [Some(out), Some(_), Some(_)] = slots(ix, steps, at) else {
            return None;
         };
         let next = direct_calls(steps, at + 1).next()?;
         let into = setter_of(ix, steps, next, ix.isa.arg(0)?)?;
         (slots(ix, steps, next)[1] == Some(out)
            && frame_load(&steps[into]).is_some_and(|(_, slot)| slot == returned))
         .then_some(steps[at])
      })
      .collect::<Vec<_>>();
   one("stream tile children call", &found)
}

/// The call adding the children of the tile that gets its class, loaded at
/// `class_at`: the last one before it, returning what the class goes on.
fn classed(ix: &Index<'_>, steps: &[Step], class_at: usize) -> Option<usize> {
   let on = direct_calls(steps, class_at)
      .next()
      .and_then(|at| slots(ix, steps, at)[1])?;
   let children = direct_calls(steps, 0)
      .take_while(|&at| at < class_at)
      .last()?;
   match slots(ix, steps, children) {
      [Some(out), Some(_), Some(_)] if out == on => Some(children),
      _ => None,
   }
}

/// The one load of the literal `text` in `steps`, and its register.
fn literal_load(ix: &Index<'_>, steps: &[Step], text: &[u8]) -> Found<(usize, Reg)> {
   one(
      &format!("{} load", String::from_utf8_lossy(text)),
      &literal_loads(ix, steps, text),
   )
}

fn literal_loads(ix: &Index<'_>, steps: &[Step], text: &[u8]) -> Vec<(usize, Reg)> {
   let hits = ix.text(text);
   steps
      .iter()
      .enumerate()
      .filter_map(|(at, step)| {
         match step.op {
            Op::Addr { reg, target } if hits.contains(&target) => Some((at, reg)),
            _ => None,
         }
      })
      .collect()
}

fn direct_calls(steps: &[Step], from: usize) -> impl Iterator<Item = usize> {
   (from..steps.len()).filter(|&at| matches!(steps[at].op, Op::Call(_)))
}

/// The frame slots the call at `at` is handed the addresses of, for its first
/// three arguments.
fn slots(ix: &Index<'_>, steps: &[Step], at: usize) -> [Option<isize>; 3] {
   [0, 1, 2].map(|arg| frame_arg(ix, steps, at, ix.isa.arg(arg)?))
}

const fn frame_load(step: &Step) -> Option<(Reg, isize)> {
   match step.op {
      Op::Load {
         reg,
         base: RBP,
         offset,
         size: 8,
         ..
      } => Some((reg, offset)),
      _ => None,
   }
}

const fn frame_store(step: &Step) -> Option<(Reg, isize)> {
   match step.op {
      Op::Store {
         value: Value::Reg(reg),
         base: RBP,
         offset,
         size: 8,
      } => Some((reg, offset)),
      _ => None,
   }
}

fn frame_stores(steps: &[Step], slot: isize) -> Vec<usize> {
   steps
      .iter()
      .filter(|step| {
         matches!(
            step.op,
            Op::Store { base: RBP, offset, size, .. }
               if offset < slot + 8 && slot < offset + isize::from(size)
         )
      })
      .map(|step| step.at)
      .collect()
}

/// The frame slot the prologue spills the return slot's address to.
fn kept_sret(ix: &Index<'_>, steps: &[Step]) -> Option<isize> {
   let sret = ix.isa.sret();
   steps
      .iter()
      .take(PROLOGUE)
      .find_map(|step| frame_store(step).filter(|&(reg, _)| reg == sret))
      .map(|(_, slot)| slot)
}

/// The frame slot argument `arg` is first kept in, through the callee-saved
/// register the prologue moves it to.
fn kept_arg(ix: &Index<'_>, steps: &[Step], arg: usize) -> Option<isize> {
   let arg = ix.isa.arg(arg)?;
   let (moved_at, kept) = steps
      .iter()
      .take(PROLOGUE)
      .enumerate()
      .find_map(|(at, step)| {
         match step.op {
            Op::Move { dst, src } if src == arg => Some((at, dst)),
            _ => None,
         }
      })?;
   if ix.isa.caller_saved() & 1 << kept != 0 {
      return None;
   }
   for step in &steps[moved_at + 1..] {
      if let Some((reg, slot)) = frame_store(step)
         && reg == kept
      {
         return Some(slot);
      }
      if step.writes & 1 << kept != 0 {
         return None;
      }
   }
   None
}
