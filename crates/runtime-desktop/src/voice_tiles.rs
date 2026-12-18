//! Redraws what fills people's call tiles for plugins that ask with a piece of
//! text starting [`SPEC`]: a large rounded picture, their banner behind it,
//! round tile corners and the glow of whoever speaks. The glow is made of
//! markers the scene fills in ([`crate::voice_meters`]), so it fades without
//! redrawing Discord.

use std::{
   cell::Cell,
   collections::HashMap,
   ffi::c_void,
   sync::{
      LazyLock,
      Mutex,
      OnceLock,
   },
};

use phoenix_hook::image::Image;
use phoenix_sigs::locate::voice_row::TilePicture;

use crate::{
   accessories::RenderedAccessory,
   gpui::{
      self,
      RawAnyElement,
      RawDiv,
   },
   members::TILES,
   voice_meters::{
      self,
      Along,
      GLOW_REACH,
      Glow,
      Marker,
      Part,
      Picture,
      Spec,
      Spot,
      cover,
   },
   voice_rows::{
      self,
      ChildFn,
   },
};

/// How a piece's text asks for a tile's look, then `key=value` pairs joined by
/// `&`: `corner` (px), `radius` (percent of the picture), `zoom` (percent),
/// `at` (one of [`Spot::parse`]'s nine), `hide` (`1` leaves the tile's back
/// out), `ring` (`box` or `picture`, what lights up), `c1` and `c2` (its
/// colors, `RRGGBB`), `hover` (`1` draws a line around the tile under the
/// pointer), `deaf` (`1` keeps the light while the account is deafened), and
/// `avatar` and `banner`, paths on Discord's CDN without an extension.
pub const SPEC: &str = "sunbird:call-tile?";

const CDN: &str = "https://cdn.discordapp.com/";
/// The space a glow needs between the picture and the tile's edge.
const GLOW_ROOM: f32 = 15.0;
/// How far a picture that is not in the middle stays from the edge.
const SIDE_ROOM: f32 = 12.0;
/// The smallest picture worth drawing.
const SMALLEST: f32 = 8.0;
/// The width of the line around a hovered tile.
const HOVER: f32 = 2.0;
/// A banner's width over its height until the CDN has told its own.
const BANNER: f32 = 2.5;
/// The shapes a banner may have, width over height.
const SHAPES: std::ops::RangeInclusive<f32> = 1.0..=6.0;
/// How many banners' shapes are kept before they are all forgotten.
const SHAPES_KEPT: usize = 256;

/// Banners' shapes by path, `None` while asked for or when the CDN gave none.
static SHAPE: LazyLock<Mutex<HashMap<String, Option<f32>>>> = LazyLock::new(Mutex::default);

static FOUND: OnceLock<TilePicture> = OnceLock::new();
static ORIG_CONTENT: OnceLock<ChildFn> = OnceLock::new();
static ORIG_SPEAKING: OnceLock<ChildFn> = OnceLock::new();

thread_local! {
   /// The render whose content was last seen on this thread, by its frame, and
   /// the picture it drew.
   static CONTENT: Cell<Option<(usize, Content)>> = const { Cell::new(None) };
}

/// The picture on a tile.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Content {
   picture: Picture,
   /// Whether it was drawn here and not by Discord.
   own:     bool,
}

/// What lights up when someone speaks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Lit {
   Tile,
   Picture,
}

/// How a plugin wants someone's tile.
#[derive(Clone, Debug, PartialEq)]
pub struct Look {
   corner: f32,
   /// The share of the picture's side its corners take, `0.0..=0.5`.
   radius: f32,
   zoom:   f32,
   at:     Spot,
   hide:   bool,
   lit:    Lit,
   glow:   Glow,
   hover:  bool,
   avatar: Option<String>,
   banner: Option<String>,
}

impl Look {
   /// Reads a piece's text, `None` when it asks for no look. Unknown keys and
   /// bad values keep the defaults.
   pub fn parse(text: &str) -> Option<Self> {
      let mut look = Self {
         corner: 12.0,
         radius: 0.05,
         zoom:   1.0,
         at:     Spot::at(Along::Center, Along::Center),
         hide:   false,
         lit:    Lit::Tile,
         glow:   Glow {
            colors: [0xFF23_A55A; 2],
            deaf:   false,
         },
         hover:  false,
         avatar: None,
         banner: None,
      };
      for (key, value) in text
         .strip_prefix(SPEC)?
         .split('&')
         .filter_map(|pair| pair.split_once('='))
      {
         match key {
            "corner" => look.corner = number(value, 0.0, 100.0).unwrap_or(look.corner),
            "radius" => {
               look.radius =
                  number(value, 0.0, 50.0).map_or(look.radius, |percent| percent / 100.0);
            },
            "zoom" => {
               look.zoom = number(value, 10.0, 300.0).map_or(look.zoom, |percent| percent / 100.0);
            },
            "at" => look.at = Spot::parse(value).unwrap_or(look.at),
            "hide" => look.hide = value == "1",
            "ring" => {
               look.lit = if value == "picture" {
                  Lit::Picture
               } else {
                  Lit::Tile
               };
            },
            "c1" => look.glow.colors[0] = color(value).unwrap_or(look.glow.colors[0]),
            "c2" => look.glow.colors[1] = color(value).unwrap_or(look.glow.colors[1]),
            "deaf" => look.glow.deaf = value == "1",
            "hover" => look.hover = value == "1",
            "avatar" => look.avatar = path(value),
            "banner" => look.banner = path(value),
            _ => {},
         }
      }
      Some(look)
   }

   /// What a plugin asked for on `user`'s tile.
   fn of(user: u64) -> Option<Self> {
      Self::among(&TILES.lookup(user)?)
   }

   /// The look among one tile's `items`. The light stays while the account is
   /// deafened when the tile asks for it or when its meters stay too, as
   /// HaloCalls followed VoiceVUMeters' setting.
   pub fn among(items: &[RenderedAccessory]) -> Option<Self> {
      let mut look = items.iter().find_map(|item| Self::parse(&item.text))?;
      look.glow.deaf |= items
         .iter()
         .filter_map(|item| Spec::parse(&item.text))
         .any(|spec| spec.deaf);
      Some(look)
   }

   /// The picture on a tile of `width` by `height`, `None` when it has no room
   /// for one.
   fn picture(&self, width: f32, height: f32) -> Option<Picture> {
      let short = width.min(height);
      let middle = Spot::at(Along::Center, Along::Center);
      let mut inset = if self.at == middle { 0.0 } else { SIDE_ROOM };
      if self.lit == Lit::Picture {
         // What the zoom leaves free around the picture counts as room.
         inset = (1.0 - self.zoom)
            .mul_add(-0.5 * short, GLOW_ROOM)
            .max(inset);
      }
      let side = inset.mul_add(-2.0, short) * self.zoom;
      (side >= SMALLEST).then_some(Picture {
         side,
         radius: side * self.radius,
         pixels: true,
         spot: self.at,
         inset,
      })
   }
}

fn number(value: &str, least: f32, most: f32) -> Option<f32> {
   let value = value.parse::<f32>().ok()?;
   value.is_finite().then(|| value.clamp(least, most))
}

fn color(value: &str) -> Option<u32> {
   let hex = value.len() == 6 && value.bytes().all(|byte| byte.is_ascii_hexdigit());
   hex.then(|| u32::from_str_radix(value, 16).ok())
      .flatten()
      .map(|rgb| 0xFF00_0000 | rgb)
}

/// A path on the CDN that can only name a picture there.
fn path(value: &str) -> Option<String> {
   let plain = value
      .bytes()
      .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'/' | b'_'));
   let rooted = !value.starts_with('/') && !value.contains("//");
   (plain && rooted && !value.is_empty() && value.len() <= 200).then(|| value.to_owned())
}

/// The address of `path`'s picture, at least `px` pixels large where there is
/// a choice. With `moving`, an animated picture (its name starts `a_`) comes
/// as a GIF, a little smaller as every frame is kept decoded.
fn address(path: &str, px: f32, moving: bool) -> String {
   if path.starts_with("embed/") {
      return format!("{CDN}{path}.png");
   }
   let animated = moving && path.rsplit('/').next().is_some_and(|name| name.starts_with("a_"));
   let (kind, px) = if animated { ("gif", px * 0.75) } else { ("png", px) };
   let size = [256u16, 512, 1024]
      .into_iter()
      .find(|&size| f32::from(size) >= px)
      .unwrap_or(1024);
   format!("{CDN}{path}.{kind}?size={size}")
}

/// The banner at `path`'s width over its height. Until a tiny copy of it has
/// come from the CDN, off Discord's thread, this guesses [`BANNER`] and the
/// tiles redraw once it is known.
fn shape(path: &str) -> f32 {
   let Ok(mut shapes) = SHAPE.lock() else {
      return BANNER;
   };
   if let Some(known) = shapes.get(path) {
      return known.unwrap_or(BANNER);
   }
   if shapes.len() >= SHAPES_KEPT {
      shapes.clear();
   }
   shapes.insert(path.to_owned(), None);
   drop(shapes);
   let path = path.to_owned();
   let asked = std::thread::Builder::new()
      .name("sunbird-banner-shape".to_owned())
      .spawn(move || {
         let request = phoenix_runtime::fetch::Request {
            url:              format!("{CDN}{path}.png?size=64"),
            method:           "GET".to_owned(),
            headers:          Vec::new(),
            body:             None,
            follow_redirects: true,
         };
         let found = crate::fetch::send(&request)
            .ok()
            .filter(|answer| (200..300).contains(&answer.status))
            .and_then(|answer| proportions(&answer.body));
         if let Some(found) = found
            && let Ok(mut shapes) = SHAPE.lock()
            && let Some(slot) = shapes.get_mut(&path)
         {
            *slot = Some(found);
            drop(shapes);
            crate::accessories::invalidate_discord_windows();
         }
      });
   if asked.is_err() {
      log::warn!("voice tiles: no thread to learn a banner's shape");
   }
   BANNER
}

/// A PNG or GIF's width over its height, from its header.
fn proportions(bytes: &[u8]) -> Option<f32> {
   let [width, height] = if bytes.starts_with(b"\x89PNG\r\n\x1a\n") && bytes.get(12..16)? == b"IHDR" {
      let word = |at: usize| Some(u32::from_be_bytes(bytes.get(at..at + 4)?.try_into().ok()?));
      [word(16)?, word(20)?]
   } else if bytes.starts_with(b"GIF8") {
      let half = |at: usize| Some(u32::from(u16::from_le_bytes(bytes.get(at..at + 2)?.try_into().ok()?)));
      [half(6)?, half(8)?]
   } else {
      return None;
   };
   #[expect(clippy::cast_precision_loss, reason = "a picture's sides are far below 2^24")]
   let shape = width as f32 / height as f32;
   (height > 0 && SHAPES.contains(&shape)).then_some(shape)
}

/// The size that covers a tile of `width` by `height` with a banner of
/// `shape`, cropping only what spills past it.
fn covering(shape: f32, width: f32, height: f32) -> [f32; 2] {
   let wide = width.max(height * shape);
   [wide, wide / shape]
}

/// Hooks the two calls that fill a tile. Without them tiles keep Discord's
/// picture and speaking border, and take only their corners.
pub fn install(image: &Image<'static>, ix: &crate::located::LazyIndex<'_>) {
   gpui::locate_img(ix);
   match crate::located::TILE_PICTURE.get(ix) {
      Ok(found) => {
         let (content, speaking) = (found.content_site, found.speaking_site);
         let _ = FOUND.set(found);
         voice_rows::hook(
            image,
            "tile content",
            content,
            &ORIG_CONTENT,
            content_detour,
         );
         voice_rows::hook(
            image,
            "speaking border",
            speaking,
            &ORIG_SPEAKING,
            speaking_detour,
         );
      },
      Err(err) => log::warn!("voice tiles: pictures disabled: {err}"),
   }
}

unsafe extern "C" fn content_detour(
   out: *mut c_void,
   div: *mut c_void,
   child: *mut c_void,
   frame: *const u8,
) -> *mut c_void {
   let Some(orig) = ORIG_CONTENT.get().copied() else {
      return out;
   };
   CONTENT.set(None);
   let mut redrawn = None;
   if TILES.active() && !frame.is_null() && !child.is_null() {
      redrawn = std::panic::catch_unwind(|| redraw(child.cast(), frame))
         .ok()
         .flatten();
   }
   let child = redrawn
      .as_mut()
      .map_or(child, |element| std::ptr::from_mut(element).cast());
   // SAFETY: forwards `Div::child`'s own arguments, the child maybe wrapped in
   // an element of ours, which `Div::child` takes over either way.
   unsafe { orig(out, div, child) }
}

/// The tile content that takes the place of Discord's picture at `child`, which
/// goes into it unseen. `None`, with `child` untouched, for cameras and tiles
/// no plugin has a picture for.
fn redraw(child: *mut RawAnyElement, frame: *const u8) -> Option<RawAnyElement> {
   let found = FOUND.get()?;
   // SAFETY: `frame` is the tile render's own frame, live during its call, and
   // the locator decoded what it keeps in these slots.
   let (camera, height, context) = unsafe {
      (
         frame.add(found.camera).read(),
         frame.add(found.height).cast::<f32>().read_unaligned(),
         frame
            .add(found.context)
            .cast::<*const *mut c_void>()
            .read_unaligned(),
      )
   };
   if camera != 0 {
      return None;
   }
   let width = voice_rows::tile_width(frame)?;
   let note = |picture, own| {
      CONTENT.set(Some((frame.addr(), Content { picture, own })));
   };
   note(discords(width), false);
   let sized = |px: f32| (16.0..10_000.0).contains(&px);
   if !sized(width) || !sized(height) || context.is_null() || !context.is_aligned() {
      return None;
   }
   let user = voice_rows::participant(frame, false)?;
   let look = Look::of(user)?;
   let picture = look.picture(width, height)?;
   // SAFETY: the slot holds the render's `&mut Context`, whose first word is
   // its `&mut App`, as the locator saw it read.
   let app = unsafe { context.read() };
   let layer = gpui::with_app(app, || layer(&look, user, picture, width, height))?;
   // Nothing below fails once Discord's picture has moved.
   let mut unseen = gpui::raw_div()?;
   hide(&mut unseen);
   // SAFETY: `child` is the element the hooked call passes by address. It moves
   // into `unseen`, or stays where it is and is passed on.
   let mut native = unsafe { child.read_unaligned() };
   if !gpui::push_any(&mut unseen, &mut native) {
      return None;
   }
   let element = gpui::div_any(gpui::push_div(layer, unseen));
   note(picture, true);
   element
}

/// The picture Discord draws in the middle of a tile `width` wide.
fn discords(width: f32) -> Picture {
   let side = if width >= voice_rows::LARGE_TILE {
      80.0
   } else {
      40.0
   };
   Picture {
      side,
      radius: side / 2.0,
      pixels: false,
      spot: Spot::at(Along::Center, Along::Center),
      inset: 0.0,
   }
}

/// The banner, the glow and the picture, over the whole tile.
fn layer(look: &Look, user: u64, picture: Picture, width: f32, height: f32) -> Option<RawDiv> {
   let (row, col) = (Along::Center, Along::Center);
   let mut layer = cover(gpui::v_stack(0.0)?, row, col, |_| {});
   if let Some(banner) = &look.banner {
      // Its own shape, so it fills the tile as CSS's `cover` would, centred.
      let [wide, tall] = covering(shape(banner), width, height);
      let mut back = block([wide, tall])?;
      let source = address(banner, wide, true);
      let _ = gpui::push_any(&mut back, &mut gpui::image_any(&source, wide, tall, 0.0)?);
      let holder = cover(gpui::v_stack(0.0)?, row, col, |s| {
         s.set(s.at.overflow_x, OVERFLOW_HIDDEN);
         s.set(s.at.overflow_y, OVERFLOW_HIDDEN);
         s.lengths(&s.at.corner_radii, gpui::gpui_px(look.corner));
      });
      layer = gpui::push_div(layer, gpui::push_div(holder, back));
   }
   let mut square = block([picture.side; 2])?;
   if look.lit == Lit::Picture
      && let Some(slot) = glow_slot(look, user)
   {
      for reach in (1..=GLOW_REACH).rev() {
         let past = f32::from(reach);
         let glow = marker(slot, Part::Glow(reach), -past, picture.radius + past)?;
         square = gpui::push_div(square, glow);
      }
   }
   let source = address(look.avatar.as_ref()?, picture.side, false);
   let mut image = gpui::image_any(&source, picture.side, picture.side, picture.radius)?;
   let _ = gpui::push_any(&mut square, &mut image);
   let Spot { row, col } = picture.spot;
   let holder = cover(gpui::v_stack(0.0)?, row, col, |s| {
      s.lengths(&s.at.padding, gpui::gpui_px(picture.inset));
   });
   Some(gpui::push_div(layer, gpui::push_div(holder, square)))
}

const OVERFLOW_HIDDEN: u8 = 2;

/// An element of `size` pixels that does not give way.
fn block([width, height]: [f32; 2]) -> Option<RawDiv> {
   let mut block = gpui::raw_div()?;
   gpui::style_div(&mut block, |s| {
      s.float(s.at.flex_shrink, 0.0);
      s.length(s.at.size[0], gpui::gpui_px(width));
      s.length(s.at.size[1], gpui::gpui_px(height));
   });
   Some(block)
}

/// A marker over its parent, `inset` pixels in from its edges.
fn marker(slot: u16, part: Part, inset: f32, radius: f32) -> Option<RawDiv> {
   let mut marker = gpui::raw_div()?;
   gpui::style_div(&mut marker, |s| {
      s.set(s.at.position, gpui::POSITION_ABSOLUTE);
      s.lengths(&s.at.inset, gpui::gpui_px(inset));
      s.lengths(&s.at.corner_radii, gpui::gpui_px(radius));
      s.solid_background(
         Marker {
            slot,
            part,
            tile: true,
         }
         .color(),
      );
   });
   Some(marker)
}

/// The number `user`'s light goes by, when it can be drawn.
fn glow_slot(look: &Look, user: u64) -> Option<u16> {
   voice_rows::meters()
      .then(|| voice_meters::glow_slot(user, look.glow))
      .flatten()
}

/// Takes an element out of sight and out of its parent's layout.
fn hide(div: &mut RawDiv) {
   const DISPLAY_NONE: u8 = 3;
   gpui::style_div(div, |s| {
      s.set(s.at.display, DISPLAY_NONE);
      s.set(s.at.position, gpui::POSITION_ABSOLUTE);
      s.set(s.at.overflow_x, OVERFLOW_HIDDEN);
      s.set(s.at.overflow_y, OVERFLOW_HIDDEN);
      s.lengths(&s.at.max_size, gpui::gpui_px(0.0));
      s.float(s.at.opacity, 0.0);
   });
}

unsafe extern "C" fn speaking_detour(
   out: *mut c_void,
   div: *mut c_void,
   child: *mut c_void,
   frame: *const u8,
) -> *mut c_void {
   let Some(orig) = ORIG_SPEAKING.get().copied() else {
      return out;
   };
   let mut unseen = None;
   if TILES.active() && !frame.is_null() && !child.is_null() {
      unseen = std::panic::catch_unwind(|| {
         if !replaced(frame) {
            return None;
         }
         let mut unseen = gpui::raw_div()?;
         hide(&mut unseen);
         // SAFETY: as in `redraw`.
         let mut native = unsafe { child.cast::<RawAnyElement>().read_unaligned() };
         gpui::push_any(&mut unseen, &mut native)
            .then(|| gpui::div_any(unseen))
            .flatten()
      })
      .ok()
      .flatten();
   }
   let child = unseen
      .as_mut()
      .map_or(child, |element| std::ptr::from_mut(element).cast());
   // SAFETY: as in `content_detour`.
   unsafe { orig(out, div, child) }
}

/// Whether the tile drawn at `frame` shows who speaks in a way of ours, so
/// Discord's border goes.
fn replaced(frame: *const u8) -> bool {
   let Some(user) = voice_rows::participant(frame, false) else {
      return false;
   };
   let Some(look) = Look::of(user) else {
      return false;
   };
   if !look.glow.deaf && voice_meters::deafened() {
      return true;
   }
   let drawn = look.lit == Lit::Tile || content(frame).is_some_and(|content| content.own);
   drawn && glow_slot(&look, user).is_some()
}

fn content(frame: *const u8) -> Option<Content> {
   CONTENT
      .get()
      .filter(|&(at, _)| at == frame.addr())
      .map(|(_, content)| content)
}

/// The picture on the tile drawn at `frame`, `None` on cameras.
pub fn picture(frame: *const u8) -> Option<Picture> {
   content(frame).map(|content| content.picture)
}

/// Whether `text` asks for a look, which no tile shows as text.
pub fn is_look(text: &str) -> bool {
   text.starts_with(SPEC)
}

/// Gives the tile at `div` its corners, and on a person's tile the line around
/// speakers and the one under the pointer.
///
/// # Safety
///
/// `div` is the live `Div` its builder call just returned.
pub unsafe fn dress(div: *mut c_void, look: &Look, user: u64, stream: bool) {
   // SAFETY: the caller's live `Div`.
   if let Some(styled) = unsafe { gpui::styled(div.cast()) } {
      // SAFETY: as above, and nothing else runs on this render's elements.
      unsafe {
         gpui::restyle_base(styled, |s| {
            s.lengths(&s.at.corner_radii, gpui::gpui_px(look.corner));
            if look.hide {
               s.solid_background([0.0; 4]);
            } else {
               s.set(s.at.overflow_x, OVERFLOW_HIDDEN);
               s.set(s.at.overflow_y, OVERFLOW_HIDDEN);
            }
         });
      }
   }
   if stream {
      return;
   }
   if look.lit == Lit::Tile
      && let Some(ring) =
         glow_slot(look, user).and_then(|slot| marker(slot, Part::Ring, 0.0, look.corner))
   {
      voice_rows::add(div, ring);
   }
   if look.hover {
      // Two colors take two elements: the top left corner's and the bottom
      // right one's.
      for (name, sides, argb) in [
         ("a", [0, 3], look.glow.colors[0]),
         ("b", [1, 2], look.glow.colors[1]),
      ] {
         if let Some(line) = hover_line(&format!("sunbird-tile-{name}-{user}"), sides, argb, look) {
            voice_rows::add(div, line);
         }
      }
   }
}

/// A line along two of a tile's sides while the pointer is over it.
fn hover_line(id: &str, sides: [usize; 2], argb: u32, look: &Look) -> Option<RawDiv> {
   let mut line = gpui::raw_div()?;
   gpui::style_div(&mut line, |s| {
      s.set(s.at.position, gpui::POSITION_ABSOLUTE);
      s.lengths(&s.at.inset, gpui::gpui_px(0.0));
      s.lengths(&s.at.corner_radii, gpui::gpui_px(look.corner));
      s.lengths(
         &sides.map(|side| s.at.border_widths[side]),
         gpui::gpui_px(HOVER),
      );
      s.hsla(s.at.border_color, [0.0; 4]);
   });
   gpui::hover_style(&mut line, id, |s| {
      s.hsla(s.at.border_color, gpui::argb_to_hsla(argb));
   })
   .then_some(line)
}

#[cfg(test)]
mod tests {
   use super::*;

   fn asks(keys: &str) -> Look {
      Look::parse(&format!("{SPEC}{keys}")).unwrap()
   }

   fn close(a: f32, b: f32) -> bool {
      (a - b).abs() < 0.01
   }

   #[test]
   fn the_meters_keep_the_light_while_deafened() {
      let item = |text: String| {
         RenderedAccessory {
            text,
            ..RenderedAccessory::default()
         }
      };
      let look = item(format!("{SPEC}corner=16"));
      let alone = Look::among(&[look.clone()]).unwrap();
      assert!(!alone.glow.deaf);
      let meters = item(format!("{}deaf=1", voice_meters::SPEC));
      assert!(Look::among(&[look.clone(), meters]).unwrap().glow.deaf);
      let quiet = item(format!("{}deaf=0", voice_meters::SPEC));
      assert!(!Look::among(&[look, quiet]).unwrap().glow.deaf);
      assert!(Look::among(&[]).is_none());
   }

   #[test]
   fn a_look_reads_back() {
      let look = asks(
         "corner=16&radius=12&zoom=90&at=top-left&hide=1&ring=picture&c1=89B4FA&c2=CBA6F7&hover=1&\
          deaf=1&avatar=avatars/1/a_b2&banner=banners/1/c3",
      );
      assert!(close(look.corner, 16.0) && close(look.radius, 0.12) && close(look.zoom, 0.9));
      assert_eq!(look.at, Spot::at(Along::Start, Along::Start));
      assert!(look.hide && look.hover && look.glow.deaf && look.lit == Lit::Picture);
      assert_eq!(look.glow.colors, [0xFF89_B4FA, 0xFFCB_A6F7]);
      assert_eq!(look.avatar.as_deref(), Some("avatars/1/a_b2"));
      assert_eq!(look.banner.as_deref(), Some("banners/1/c3"));
   }

   #[test]
   fn bad_values_keep_the_defaults() {
      assert_eq!(
         asks("corner=x&radius=NaN&zoom=&at=no&c1=12&c2=+12345&later=1"),
         asks("")
      );
      assert!(close(asks("radius=90").radius, 0.5));
      assert_eq!(Look::parse("sunbird:voice-meter?corner=1"), None);
      assert_eq!(Look::parse("hello"), None);
   }

   #[test]
   fn only_the_cdns_pictures_are_fetched() {
      for bad in [
         "",
         "/avatars/1/a",
         "//evil/a",
         "avatars//a",
         "../a",
         "avatars/1/a.png",
         "a?size=1",
         "a@b",
         "a:b",
      ] {
         assert_eq!(path(bad), None, "{bad}");
      }
      assert!(path(&"a".repeat(300)).is_none());
      assert_eq!(
         address("avatars/1/a", 270.0, false),
         "https://cdn.discordapp.com/avatars/1/a.png?size=512"
      );
      assert_eq!(
         address("banners/1/a", 4000.0, true),
         "https://cdn.discordapp.com/banners/1/a.png?size=1024"
      );
      assert_eq!(
         address("embed/avatars/3", 270.0, false),
         "https://cdn.discordapp.com/embed/avatars/3.png"
      );
   }

   #[test]
   fn an_animated_banner_comes_as_a_gif() {
      assert_eq!(
         address("banners/1/a_9ad5", 557.0, true),
         "https://cdn.discordapp.com/banners/1/a_9ad5.gif?size=512"
      );
      assert_eq!(
         address("banners/1/a_9ad5", 1600.0, true),
         "https://cdn.discordapp.com/banners/1/a_9ad5.gif?size=1024"
      );
      assert_eq!(
         address("avatars/1/a_b2", 80.0, false),
         "https://cdn.discordapp.com/avatars/1/a_b2.png?size=256"
      );
      assert_eq!(
         address("banners/a_1/b", 557.0, true),
         "https://cdn.discordapp.com/banners/a_1/b.png?size=1024"
      );
   }

   #[test]
   fn a_banner_header_gives_its_shape() {
      let mut png = b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR".to_vec();
      png.extend(64u32.to_be_bytes());
      png.extend(31u32.to_be_bytes());
      assert!(close(proportions(&png).unwrap(), 64.0 / 31.0));
      let mut gif = b"GIF89a".to_vec();
      gif.extend(750u16.to_le_bytes());
      gif.extend(370u16.to_le_bytes());
      assert!(close(proportions(&gif).unwrap(), 750.0 / 370.0));
      let mut tall = b"GIF89a".to_vec();
      tall.extend(10u16.to_le_bytes());
      tall.extend(0u16.to_le_bytes());
      assert_eq!(proportions(&tall), None);
      assert_eq!(proportions(b"<html>"), None);
      assert_eq!(proportions(&png[..20]), None);
   }

   #[test]
   fn a_banner_covers_its_tile() {
      // The owner's tile and banner: wider than the tile, cropped at the sides.
      let [wide, tall] = covering(750.0 / 370.0, 493.0, 275.0);
      assert!(wide >= 493.0 && close(tall, 275.0) && close(wide / tall, 750.0 / 370.0));
      // A narrow tile crops the top and bottom instead.
      let [wide, tall] = covering(2.5, 200.0, 40.0);
      assert!(close(wide, 200.0) && close(tall, 80.0));
   }

   #[test]
   fn a_picture_fills_its_tile() {
      let whole = asks("ring=box").picture(400.0, 300.0).unwrap();
      assert!(close(whole.side, 300.0) && close(whole.inset, 0.0));
      assert!(close(whole.radius, 15.0) && whole.pixels);
      let corner = asks("at=bottom-right").picture(400.0, 300.0).unwrap();
      assert!(close(corner.side, 276.0) && close(corner.inset, 12.0));
   }

   #[test]
   fn a_glow_has_room() {
      for zoom in [50, 90, 100, 120] {
         let look = asks(&format!("ring=picture&zoom={zoom}"));
         for short in [120.0f32, 300.0] {
            let picture = look.picture(500.0, short).unwrap();
            let free = (short - picture.side) / 2.0;
            assert!(zoom > 100 || free >= 14.0, "{zoom} {short} {free}");
         }
      }
      assert_eq!(asks("ring=picture").picture(30.0, 30.0), None);
   }

   #[test]
   fn discords_picture_follows_the_tiles_width() {
      assert!(close(discords(124.0).side, 80.0) && close(discords(123.0).side, 40.0));
   }
}
