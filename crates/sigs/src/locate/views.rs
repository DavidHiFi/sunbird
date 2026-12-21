//! Every GPUI view's render closure, by the view's type.
//!
//! GPUI's cached view helper (`gpui-pre/src/view.rs`, the one function
//! asserting "a cached view is entity-backed") takes the view's render closure
//! as a `&mut dyn FnMut(&mut Window, &mut App) -> AnyElement`, its last
//! argument, built in code generic over the cached type `T`. The closure's
//! `call_mut` is where the element comes from: it updates the `Entity<V>` or
//! renders the component in place, and returns the finished `AnyElement`
//! through the return slot.
//!
//! The same generic code hands `type_name::<T>()` to the placeholder GPUI
//! draws in its other branch, in the function calling the helper or in that
//! function's callers. A closure whose `call_mut` updates the entity names
//! `V` a second time through `Entity::update`, which every such closure must
//! agree with.
//!
//! Discord's own entity views mostly reach the helper as an `AnyView`, whose
//! one closure calls the view's `render: fn(out, &AnyView, window, cx)`
//! pointer, so no generic code names them there. `AnyView::from::<V>` stores
//! that pointer with `type_name::<V>()` as `(ptr, len)` right after it, and the
//! pointed-to function updates the entity under the same name; those render
//! functions take and return the element the way a closure's `call_mut` does.

use std::collections::HashMap;

use iced_x86::{
   Decoder,
   DecoderOptions,
   Mnemonic,
   OpKind,
};

use crate::{
   Found,
   index::{
      Func,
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
   },
};

/// What `type_name::<Entity<V>>()` opens with.
const ENTITY: &str = "gpui::app::entity_map::Entity<";

/// How far past the stack pointer at a call its stack arguments reach.
const OUTGOING: isize = 0x100;

/// How long a wrapper around `Entity::update` runs.
const WRAPPER: usize = 0x200;

/// A view's render closure.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct ViewEntry {
   /// `type_name::<V>()` for an entity, like
   /// `discord_desktop::ui::user_panel_view::PanelView`, or the cached
   /// component's own type name.
   pub name:   String,
   /// Whether the closure renders an `Entity<V>` rather than a component.
   pub entity: bool,
   /// The closure's `call_mut`, `fn(out: *mut AnyElement, closure: *mut u8,
   /// window, cx) -> *mut AnyElement`, which writes the element to the return
   /// slot and returns the slot.
   pub render: usize,
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct Views {
   /// The cached view helper taking the render closure.
   pub cached:      usize,
   /// How many calls it has. A closure pushed from memory is in neither
   /// `entries` nor `unnamed`.
   pub calls:       usize,
   /// The placeholder taking `type_name::<T>()` as `(ptr, len)` past the
   /// return slot.
   pub placeholder: usize,
   /// `Entity::update`, taking `type_name::<V>()` as its third and fourth
   /// arguments.
   pub update:      usize,
   /// Named render closures, sorted by name. A type cached from two places has
   /// two.
   pub entries:     Vec<ViewEntry>,
   /// How many entity views' closures update the entity they are built for,
   /// which every one that updates one must.
   pub checked:     usize,
   /// Render closures no single name reaches, or more than one.
   pub unnamed:     Vec<usize>,
}

/// `(callee, string)` for each call in `func` passing a string `(ptr, len)`
/// in registers `ptr` and `len`.
fn named_calls<'a>(
   ix: &'a Index<'_>,
   func: &Func<'_>,
   ptr: Option<Reg>,
   len: Option<Reg>,
) -> Vec<(usize, &'a str)> {
   let (Some(ptr), Some(len)) = (ptr, len) else {
      return Vec::new();
   };
   let mut found = Vec::new();
   flow::walk(ix.isa, &func.steps(), |_, step, regs| {
      let Op::Call(callee) = step.op else {
         return;
      };
      let (Val::Addr(ptr), Val::Imm(len)) = (regs[usize::from(ptr)], regs[usize::from(len)]) else {
         return;
      };
      let text = usize::try_from(len)
         .ok()
         .filter(|len| (1..0x400).contains(len))
         .and_then(|len| ix.image.read(ptr, len))
         .and_then(|bytes| std::str::from_utf8(bytes).ok());
      found.extend(text.map(|text| (callee, text)));
   });
   found
}

/// A Rust type path like `a::b::Type<..>`, which picks the callee taking type
/// names. Its other strings are type names too, `<impl ..>` spaces and all.
fn type_path(text: &str) -> bool {
   let plain = text.split('<').next().unwrap_or_default();
   plain.contains("::")
      && !plain.contains(' ')
      && plain
         .rsplit("::")
         .next()
         .is_some_and(|last| last.starts_with(|c: char| c.is_ascii_uppercase()))
}

/// The callee most `calls` hand a type path.
fn commonest<'a>(calls: impl IntoIterator<Item = &'a (usize, &'a str)>) -> Option<usize> {
   let mut tally = HashMap::<usize, usize>::new();
   for &(callee, text) in calls {
      if type_path(text) {
         *tally.entry(callee).or_default() += 1;
      }
   }
   tally
      .into_iter()
      .max_by_key(|&(callee, count)| (count, callee))
      .map(|(callee, _)| callee)
}

/// The distinct strings `calls` hand `callee`.
fn passed<'a>(calls: Option<&Vec<(usize, &'a str)>>, callee: usize) -> Vec<&'a str> {
   let mut names = calls
      .into_iter()
      .flatten()
      .filter(|&&(to, _)| to == callee)
      .map(|&(_, text)| text)
      .collect::<Vec<&str>>();
   names.sort_unstable();
   names.dedup();
   names
}

/// A call to the cached view helper and the `call_mut` of the closure it
/// passes.
struct Site<'ix> {
   func: Func<'ix>,
   /// Where the closure's vtable sits past the stack pointer at the call.
   slot: isize,
   call: usize,
}

/// The `&mut dyn FnMut` vtable passed last on the stack at each call to
/// `cached`, `[drop, size, align, call_once, call_mut]`. `call_once` calls
/// `call_mut` on Windows, inlines it on Linux, and is folded into it when the
/// two compile alike.
fn sites<'ix>(ix: &'ix Index<'ix>, cached: usize) -> Vec<Site<'ix>> {
   let width = ix.image.pointer_width;
   let word = |at: usize, slot: usize| ix.image.read_usize(at + slot * width);
   let vtable = |at: usize| {
      let (Some(size), Some(align), Some(once), Some(call)) =
         (word(at, 1), word(at, 2), word(at, 3), word(at, 4))
      else {
         return None;
      };
      (size < 0x1000 && align.is_power_of_two() && ix.image.is_code(once) && ix.image.is_code(call))
         .then_some(call)
   };
   let sp = usize::from(ix.isa.sp());
   let mut calls = ix
      .call_sites(cached)
      .into_iter()
      .filter_map(|site| ix.function(site).map(|func| (func, site)))
      .collect::<Vec<_>>();
   calls.sort_unstable_by_key(|&(func, site)| (func.start, site));
   calls
      .into_iter()
      .filter_map(|(func, site)| {
         let mut stores = HashMap::<isize, Val>::new();
         let mut found = None;
         flow::walk(ix.isa, &func.steps(), |_, step, regs| {
            if step.at == site
               && let Val::Stack(top) = regs[sp]
            {
               found = stores
                  .iter()
                  .filter(|&(&at, _)| (top..top + OUTGOING).contains(&at))
                  .filter_map(|(&at, &val)| {
                     match val {
                        Val::Addr(table) => vtable(table).map(|call| (at - top, call)),
                        _ => None,
                     }
                  })
                  .max_by_key(|&(slot, _)| slot);
            }
            if let Op::Store {
               value: Value::Reg(value),
               base,
               offset,
               size: 8,
            } = step.op
               && let Val::Stack(at) = regs[usize::from(base)]
            {
               stores.insert(at + offset, regs[usize::from(value)]);
            }
            if matches!(step.native, Native::X86(Mnemonic::Push))
               && let Val::Stack(top) = regs[sp]
            {
               let value = pushed(ix, step).map_or(Val::Unknown, |reg| regs[usize::from(reg)]);
               stores.insert(top - 8, value);
            }
         });
         found.map(|(slot, call)| Site { func, slot, call })
      })
      .collect()
}

/// The register an x86 `push` stores, which [`Op`] leaves unread.
fn pushed(ix: &Index<'_>, step: &Step) -> Option<Reg> {
   let code = ix.image.read(step.at, usize::from(step.len))?;
   let insn = Decoder::new(64, code, DecoderOptions::NONE).decode();
   let reg = insn.op0_register();
   (insn.op0_kind() == OpKind::Register && reg.is_gpr64())
      .then(|| Reg::try_from(reg.number()).ok())?
}

/// Where a function stores 8-byte values: a stack slot by its offset from the
/// entry stack pointer, or else a register base and an offset.
type Stores = HashMap<(Option<Reg>, isize), Val>;

fn stores(ix: &Index<'_>, func: &Func<'_>) -> Stores {
   let mut found = Stores::new();
   flow::walk(ix.isa, &func.steps(), |_, step, regs| {
      if let Op::Store {
         value: Value::Reg(value),
         base,
         offset,
         size: 8,
      } = step.op
      {
         let key = match regs[usize::from(base)] {
            Val::Stack(at) => (None, at + offset),
            _ => (Some(base), offset),
         };
         found.insert(key, regs[usize::from(value)]);
      }
   });
   found
}

/// Whether `stores` put `render` in a field and a pointer to `name` in the
/// next, as `AnyView::from` lays out `render` and `type_name`.
fn beside(ix: &Index<'_>, stores: &Stores, render: usize, name: &str) -> bool {
   stores.iter().any(|(&(base, at), &val)| {
      val == Val::Addr(render)
         && matches!(
            stores.get(&(base, at + 8)),
            Some(&Val::Addr(ptr)) if ix.image.read(ptr, name.len()) == Some(name.as_bytes())
         )
   })
}

/// The `AnyView` render functions: each updates one entity type `V` through
/// `update` and has its address stored with `type_name::<V>()` beside it.
fn any_views(ix: &Index<'_>, update: usize) -> Vec<ViewEntry> {
   let mut starts = ix
      .call_sites(update)
      .into_iter()
      .filter_map(|site| ix.function(site))
      .map(|func| func.start)
      .collect::<Vec<usize>>();
   starts.sort_unstable();
   starts.dedup();
   let mut found = Vec::new();
   for start in starts {
      // Cheapest first: a render function has its address taken.
      let takers = ix.loads_of(start..start + 1);
      if takers.is_empty() {
         continue;
      }
      let Ok(func) = ix.func(start) else {
         continue;
      };
      let calls = named_calls(ix, &func, ix.isa.arg(2), ix.isa.arg(3));
      let names = passed(Some(&calls), update)
         .into_iter()
         .filter(|name| type_path(name))
         .collect::<Vec<&str>>();
      let [name] = names[..] else {
         continue;
      };
      let mut builders = takers
         .iter()
         .filter_map(|&(site, _)| ix.function(site))
         .map(|func| func.start)
         .collect::<Vec<usize>>();
      builders.sort_unstable();
      builders.dedup();
      let built = builders.into_iter().any(|builder| {
         ix.func(builder)
            .is_ok_and(|builder| beside(ix, &stores(ix, &builder), start, name))
      });
      if built {
         found.push(ViewEntry {
            name:   name.to_owned(),
            entity: true,
            render: start,
         });
      }
   }
   found
}

#[expect(clippy::too_many_lines, reason = "one walk over the view caches")]
pub fn views(ix: &Index<'_>) -> Found<Views> {
   let cached = ix
      .literal(b"a cached view is entity-backed")
      .one("cached view helper")?;
   let mut sites = sites(ix, cached.start);
   // Every call passes the closure in the same argument.
   let mut slots = HashMap::<isize, usize>::new();
   for site in &sites {
      *slots.entry(site.slot).or_default() += 1;
   }
   let (&slot, _) = slots
      .iter()
      .max_by_key(|&(&slot, &count)| (count, slot))
      .ok_or_else(|| format!("no render closure passed to {cached:?}"))?;
   sites.retain(|site| site.slot == slot);

   // The placeholder's name, from the function calling the helper or else its
   // callers, where the generic code calling it was inlined.
   let named = |func: &Func<'_>| named_calls(ix, func, ix.isa.slot_arg(0), ix.isa.slot_arg(1));
   let mut own = HashMap::<usize, Vec<(usize, &str)>>::new();
   let mut outer = HashMap::<usize, Vec<(usize, &str)>>::new();
   for site in &sites {
      own.entry(site.func.start)
         .or_insert_with(|| named(&site.func));
      outer
         .entry(site.func.start)
         .or_insert_with(|| site.func.callers().iter().flat_map(named).collect());
   }
   let placeholder = commonest(own.values().chain(outer.values()).flatten())
      .ok_or("no type name passed near the closures")?;

   // The entity update, in the closure or in a short wrapper it calls (all of
   // them on Linux).
   let mut updates = HashMap::<usize, Vec<(usize, &str)>>::new();
   let named_update = |func: &Func<'_>| named_calls(ix, func, ix.isa.arg(2), ix.isa.arg(3));
   for site in &sites {
      updates.entry(site.call).or_insert_with(|| {
         let Ok(func) = ix.func(site.call) else {
            return Vec::new();
         };
         let own = named_update(&func);
         if !own.is_empty() {
            return own;
         }
         func
            .calls()
            .into_iter()
            .filter_map(|callee| ix.func(callee).ok())
            .filter(|callee| callee.size() < WRAPPER)
            .flat_map(|callee| named_update(&callee))
            .collect()
      });
   }
   let update =
      commonest(updates.values().flatten()).ok_or("no type name updated in the closures")?;

   let (mut entries, mut unnamed, mut checked) = (Vec::new(), Vec::new(), 0);
   for site in &sites {
      let mut built = passed(own.get(&site.func.start), placeholder);
      if built.is_empty() {
         built = passed(outer.get(&site.func.start), placeholder);
      }
      let [built] = built[..] else {
         unnamed.push(site.call);
         continue;
      };
      let view = built
         .strip_prefix(ENTITY)
         .and_then(|inner| inner.strip_suffix('>'));
      // A component renders in place and may update entities of its own.
      if let Some(view) = view
         && let updated = passed(updates.get(&site.call), update)
         && !updated.is_empty()
      {
         if !updated.contains(&view) {
            return Err(format!(
               "render closure {:#x} is built for {view} but updates {updated:?}",
               site.call
            ));
         }
         checked += 1;
      }
      entries.push(ViewEntry {
         name:   view.unwrap_or(built).to_owned(),
         entity: view.is_some(),
         render: site.call,
      });
   }
   // Identical closures fold into one function: hooking it would patch every
   // type it renders, so it names none of them.
   let any = any_views(ix, update);
   checked += any.len();
   entries.extend(any);
   entries.sort_unstable_by(|a, b| a.render.cmp(&b.render).then(a.name.cmp(&b.name)));
   entries.dedup_by(|a, b| a.render == b.render && a.name == b.name);
   let mut folded = entries
      .windows(2)
      .filter(|pair| pair[0].render == pair[1].render)
      .map(|pair| pair[0].render)
      .collect::<Vec<usize>>();
   folded.dedup();
   entries.retain(|entry| !folded.contains(&entry.render));
   unnamed.extend(folded);
   entries.sort_unstable_by(|a, b| a.name.cmp(&b.name).then(a.render.cmp(&b.render)));
   Ok(Views {
      cached: cached.start,
      calls: ix.call_sites(cached.start).len(),
      placeholder,
      update,
      entries,
      checked,
      unnamed,
   })
}

#[cfg(test)]
mod tests {
   use std::borrow::Cow;

   use phoenix_hook::image::{
      DataHits,
      Format,
      FunctionStarts,
      Image,
      Segment,
   };

   use super::any_views;
   use crate::index::{
      Index,
      Isa,
   };

   const TEXT: usize = 0x1_0000;
   const DATA: usize = 0x2_0000;
   const UPDATE: usize = TEXT;
   const RENDER: usize = TEXT + 0x10;
   const BUILD: usize = TEXT + 0x40;
   const DECOY: usize = TEXT + 0x80;
   const DECOY_BUILD: usize = TEXT + 0xC0;
   const NAME: &str = "discord_desktop::ui::user_panel_view::PanelView";
   const OTHER: usize = DATA + 0x40;
   const OTHER_NAME: &str = "discord_desktop::ui::other::Other";

   /// `rip`-relative displacement from the instruction ending at `end`.
   fn rel(end: usize, target: usize) -> [u8; 4] {
      i32::try_from(target.cast_signed() - end.cast_signed())
         .unwrap()
         .to_le_bytes()
   }

   fn put(text: &mut [u8], at: usize, code: &[u8]) {
      text[at - TEXT..at - TEXT + code.len()].copy_from_slice(code);
   }

   /// `lea reg, [name]; push len; pop r9; call update; mov rax, rcx; ret`,
   /// the way a Win64 `any_view::render::<V>` updates its entity.
   fn render(text: &mut [u8], at: usize, name: usize, len: u8) {
      let mut code = vec![0x4C, 0x8D, 0x05];
      code.extend(rel(at + 7, name));
      code.extend([0x6A, len, 0x41, 0x59, 0xE8]);
      code.extend(rel(at + 16, UPDATE));
      code.extend([0x48, 0x89, 0xC8, 0xC3]);
      put(text, at, &code);
   }

   /// `lea rax, [render]; mov [rsp+0x58], rax; lea rax, [name];
   /// mov [rsp+next], rax; ret`.
   fn build(text: &mut [u8], at: usize, render: usize, name: usize, next: u8) {
      let mut code = vec![0x48, 0x8D, 0x05];
      code.extend(rel(at + 7, render));
      code.extend([0x48, 0x89, 0x44, 0x24, 0x58, 0x48, 0x8D, 0x05]);
      code.extend(rel(at + 19, name));
      code.extend([0x48, 0x89, 0x44, 0x24, next, 0xC3]);
      put(text, at, &code);
   }

   fn image() -> Image<'static> {
      let mut text = vec![0xCCu8; 0x100];
      put(&mut text, UPDATE, &[0xC3]);
      render(&mut text, RENDER, DATA, u8::try_from(NAME.len()).unwrap());
      build(&mut text, BUILD, RENDER, DATA, 0x60);
      // Updates a type and has its address taken, but no name sits beside it.
      render(&mut text, DECOY, OTHER, u8::try_from(OTHER_NAME.len()).unwrap());
      build(&mut text, DECOY_BUILD, DECOY, OTHER, 0x70);

      let mut data = vec![0u8; 0x100];
      data[..NAME.len()].copy_from_slice(NAME.as_bytes());
      data[0x40..0x40 + OTHER_NAME.len()].copy_from_slice(OTHER_NAME.as_bytes());
      // `LC_FUNCTION_STARTS` deltas, counted from just before `TEXT` since a
      // zero delta ends the list.
      let text_from = TEXT - 1;
      let deltas = DATA + 0x80;
      let mut previous = text_from;
      for (at, start) in [UPDATE, RENDER, BUILD, DECOY, DECOY_BUILD].into_iter().enumerate() {
         data[0x80 + at] = u8::try_from(start - previous).unwrap();
         previous = start;
      }
      Image {
         path:            "test".to_owned(),
         format:          Format::Pe,
         build_id:        None,
         guard_dispatch:  None,
         segments:        vec![
            Segment {
               addr:       TEXT,
               bytes:      Cow::Owned(text),
               executable: true,
               writable:   false,
            },
            Segment {
               addr:       DATA,
               bytes:      Cow::Owned(data),
               executable: false,
               writable:   false,
            },
         ],
         eh_frame_hdr:    None,
         arm_exidx:       None,
         pdata:           None,
         pointer_width:   8,
         function_starts: Some(FunctionStarts::new(deltas, 0x10, text_from)),
         data_hits:       DataHits::default(),
      }
   }

   #[test]
   fn an_any_view_render_is_named_by_the_type_stored_beside_it() {
      let image = Box::leak(Box::new(image()));
      let ix = Index::new(image, Isa::X86_64 { win64: true });
      let found = any_views(&ix, UPDATE);
      assert_eq!(found.len(), 1, "{found:?}");
      assert_eq!(found[0].name, NAME);
      assert_eq!(found[0].render, RENDER);
      assert!(found[0].entity);
   }
}
