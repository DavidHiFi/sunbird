//! The drag behind a page's slider and two-thumb range sections.
//!
//! Discord's mouse-move locator is x86-only, so a thumb follows the OS pointer
//! between frames the way a floating panel does. A page is rebuilt from its
//! spec every frame, so the value under the pointer also has to override that
//! spec until the button comes up, or the thumb would snap back to whatever
//! the plugin last set and fight the hand holding it.

use std::{
   sync::{
      Arc,
      Mutex,
      MutexGuard,
      PoisonError,
   },
   time::{
      Duration,
      Instant,
   },
};

/// How long a released thumb keeps the value it was dropped at before the
/// page's own spec takes over again. The plugin hears the last value on a
/// worker thread and redraws from it, which lands a frame or two later, and
/// without this grace the thumb flicks back to the old value in between.
const SETTLE: Duration = Duration::from_millis(400);

/// Which end of a range a drag holds. A plain slider holds [`Thumb::Low`].
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Thumb {
   Low,
   High,
}

/// Takes the pair a drag moved to, in the track's own units. A plain slider
/// gets its value twice.
pub type OnSlide = Arc<dyn Fn(f32, f32) + Send + Sync>;

/// Where a track's thumbs are drawn, as fractions from 0 to 1, and the values
/// they stand for. A thumb a drag leaves alone reports its value rather than
/// its fraction read back, since a value off the step (54 on a track stepping
/// by 10) draws at a fraction that snaps to another one.
#[derive(Clone, Copy, PartialEq)]
pub struct Held {
   pub at:     (f32, f32),
   pub values: (f32, f32),
}

impl Held {
   /// The thumbs at `values`, which are held inside the scale's bounds and
   /// drawn where they fall on it.
   pub fn at(scale: Scale, values: (f32, f32)) -> Self {
      let inside = |value: f32| value.clamp(scale.min, scale.max);
      let values = (inside(values.0), inside(values.1));
      Self {
         at: (scale.to_fraction(values.0), scale.to_fraction(values.1)),
         values,
      }
   }

   /// Where a drag of `thumb` to `fraction` puts the pair. The moved thumb
   /// snaps to the step, and where that would carry it past the other one it
   /// stops on that one, at its value. A plain slider moves both.
   fn slid(self, scale: Scale, thumb: Thumb, range: bool, fraction: f32) -> Self {
      let value = scale.to_value(fraction.clamp(0.0, 1.0));
      let at = scale.to_fraction(value);
      // A collapsed pair shows one thumb, and only the press on top of the
      // two is heard, so whichever end it is widens the pair either way.
      let thumb = if range && self.values.0 >= self.values.1 {
         if value > self.values.1 {
            Thumb::High
         } else {
            Thumb::Low
         }
      } else {
         thumb
      };
      match (thumb, range) {
         (_, false) => {
            Self {
               at:     (at, at),
               values: (value, value),
            }
         },
         (Thumb::Low, true) if value > self.values.1 => {
            Self {
               at:     (self.at.1, self.at.1),
               values: (self.values.1, self.values.1),
            }
         },
         (Thumb::Low, true) => {
            Self {
               at:     (at, self.at.1),
               values: (value, self.values.1),
            }
         },
         (Thumb::High, true) if value < self.values.0 => {
            Self {
               at:     (self.at.0, self.at.0),
               values: (self.values.0, self.values.0),
            }
         },
         (Thumb::High, true) => {
            Self {
               at:     (self.at.0, at),
               values: (self.values.0, value),
            }
         },
      }
   }
}

/// A track's own units, which the drag knows nothing of: it draws and drags
/// in fractions from 0 to 1, and a track maps those to the values a plugin
/// asked for.
#[derive(Clone, Copy)]
pub struct Scale {
   pub min:  f32,
   pub max:  f32,
   /// Zero leaves a value unsnapped.
   pub step: f32,
}

impl Scale {
   /// The scale a caller asked for, or None for one no track could draw:
   /// bounds that are not finite or run backwards, or a span and step that
   /// [`phoenix_runtime::steps_fit`] refuses, the same check a
   /// wasm range is held to.
   pub fn checked(min: f32, max: f32, step: f32) -> Option<Self> {
      let drawn =
         min.is_finite() && max.is_finite() && step.is_finite() && min < max && step >= 0.0;
      (drawn && phoenix_runtime::steps_fit(min, max, step)).then_some(Self { min, max, step })
   }

   /// What the track spans, never zero: bounds a float cannot tell apart
   /// would divide by zero however far apart they were written.
   fn span(self) -> f64 {
      let span = f64::from(self.max) - f64::from(self.min);
      if span == 0.0 { 1.0 } else { span }
   }

   #[expect(
      clippy::cast_possible_truncation,
      reason = "a fraction clamped between 0 and 1"
   )]
   pub fn to_fraction(self, value: f32) -> f32 {
      // In f64 as `to_value` is: on -16777216 to 1, f32 draws 0 where 1 is.
      let min = f64::from(self.min);
      ((f64::from(value) - min) / self.span()).clamp(0.0, 1.0) as f32
   }

   #[expect(
      clippy::cast_possible_truncation,
      reason = "clamped between two f32 bounds, which the narrowing cannot round past"
   )]
   pub fn to_value(self, fraction: f32) -> f32 {
      // `(1 - at) * min + at * max` in f64, which lands on both ends exactly:
      // through a span no float holds, -16777216 to 1 or -f32::MAX to 1, the
      // top of the track would report the value beside its bound or 0.
      let (min, max) = (f64::from(self.min), f64::from(self.max));
      let (low, high) = (min.min(max), max.max(min));
      let at = f64::from(fraction.clamp(0.0, 1.0));
      let value = f64::mul_add(1.0 - at, min, at * max);
      let value = if self.step > 0.0 {
         let step = f64::from(self.step);
         f64::mul_add(((value - min) / step).round(), step, min)
      } else {
         value
      };
      value.clamp(low, high) as f32
   }

   /// Its own numbers, compared rather than measured.
   pub const fn bits(self) -> [u32; 3] {
      [self.min.to_bits(), self.max.to_bits(), self.step.to_bits()]
   }

   /// What a track drawn from this scale is, for [`Shape`] to tell it from
   /// another track in the same place.
   pub const fn shape(self, range: bool) -> Shape {
      Shape {
         scale: self.bits(),
         range,
      }
   }
}

/// Which track a drag holds, past the place it sits in: the same scale and
/// thumb count is the same control, anything else is another control in that
/// place. A scale is only compared here, so it is kept as its own bits.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Shape {
   /// `min`, `max` and `step`.
   pub scale: [u32; 3],
   /// Two thumbs rather than one.
   pub range: bool,
}

/// A thumb a frame drew, which its press listener names as a modal action.
#[derive(Clone)]
pub struct Grab {
   pub page:     u64,
   pub section:  usize,
   /// The node that drew it inside a wasm plugin's tree, which is one
   /// section however many tracks it holds. Zero for a section of its own.
   pub node:     u32,
   pub thumb:    Thumb,
   /// Which track it was pressed on, so a redraw that puts another one in
   /// this place neither draws from this drag nor hears it.
   pub shape:    Shape,
   /// How many pixels the track spans, so pointer travel maps to 0 to 1.
   pub span:     f32,
   pub scale:    Scale,
   /// The pair as drawn when it was pressed, which a press during the settle
   /// after a drag takes from that drag rather than from the spec.
   pub held:     Held,
   pub on_slide: OnSlide,
}

struct Slide {
   grab: Grab,
   /// Pointer x when the press landed.
   from: f32,
   /// Where the thumbs are now.
   held:  Held,
   /// What the plugin was last told, so a still hand says nothing.
   sent: (f32, f32),
   /// When the button came up, after which the value holds for [`SETTLE`].
   done: Option<Instant>,
   /// Whether the last frame drew the track this holds.
   drawn: bool,
}

static SLIDE: Mutex<Option<Slide>> = Mutex::new(None);

fn slide() -> MutexGuard<'static, Option<Slide>> {
   SLIDE.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Starts a drag from the thumb its press listener saw.
pub fn start(grab: Grab) {
   let Some(pointer) = phoenix_ui_desktop::pointer() else {
      return;
   };
   let held = grab.held;
   *slide() = Some(Slide {
      grab,
      from: pointer.x,
      held,
      sent: held.values,
      done: None,
      drawn: true,
   });
   // A press on a thumb reached the card under it as well, which would drag
   // the whole floating panel along with the thumb.
   crate::floating_panels::cancel_drag();
   // Nothing else repaints while the pointer sits on a page, so the first
   // frame of the drag has to be asked for here.
   crate::modal::refresh_overlays();
}

/// What the track at `page`, `section` and `node` is drawn with while a hand
/// holds one of its thumbs, or just after letting go, in place of the
/// plugin's own values.
pub fn live(page: u64, section: usize, node: u32, shape: Shape) -> Option<Held> {
   let mut held = slide();
   let slide = held.as_mut().filter(|slide| {
      slide.grab.page == page && slide.grab.section == section && slide.grab.node == node
   })?;
   if slide.grab.shape != shape {
      // Another track in this place: the hand holds a thumb that is gone, so
      // the drag ends instead of drawing its pair into a track without it.
      *held = None;
      return None;
   }
   // Drawn again, so `step` keeps it for another frame.
   slide.drawn = true;
   let (at, done) = (slide.held, slide.done);
   drop(held);
   done.is_none_or(|done| done.elapsed() < SETTLE).then_some(at)
}

/// Whether a thumb is being dragged right now, which a floating panel asks
/// before it starts a drag of its own.
pub fn sliding() -> bool {
   let held = slide();
   let found = held.as_ref().is_some_and(|slide| slide.done.is_none());
   drop(held);
   found
}

/// Whether a drag or its settle is live, which keeps frames coming.
pub fn held() -> bool {
   slide().is_some()
}

/// Advances a drag from the pointer and reports whether it or its settle is
/// still live, so the frame asks for the next one: the frame after the settle
/// expires draws the page's own values again. Runs before the page is built,
/// so this frame already draws where the pointer is.
pub fn step() -> bool {
   let mut guard = slide();
   let Some(live) = guard.as_mut() else {
      return false;
   };
   // The value a released thumb keeps is only worth drawing for a moment.
   if let Some(done) = live.done {
      let settled = done.elapsed() >= SETTLE;
      if settled {
         *guard = None;
      }
      return !settled;
   }
   // The section this drag holds is gone: a page draws every section it has,
   // so a frame that drew no track for it dropped the one the hand was on,
   // and the drag would otherwise report to whatever takes that place.
   if !live.drawn {
      *guard = None;
      return false;
   }
   live.drawn = false;
   // A pointer that answers nothing finishes the drag on the value the thumb
   // last held: on Linux the reader goes quiet while the pointer is outside
   // Discord's window, and a system with no reader never starts a drag. The
   // value is not recomputed, since every step reads the grab's own start and
   // a missing pointer would snap the thumb back to it.
   let Some(pointer) = phoenix_ui_desktop::pointer() else {
      live.done = Some(Instant::now());
      let (report, at) = (Arc::clone(&live.grab.on_slide), live.held.values);
      live.sent = at;
      drop(guard);
      crate::modal::page_work(move || report(at.0, at.1));
      return true;
   };
   let moved = (pointer.x - live.from) / live.grab.span.max(1.0);
   let grab = &live.grab;
   let start = match grab.thumb {
      Thumb::Low => grab.held.at.0,
      Thumb::High => grab.held.at.1,
   };
   // The ends hold each other apart rather than crossing, since the readout
   // beside them reads low to high. A press that has not moved keeps what it
   // grabbed, which may sit off the step.
   if moved != 0.0 || live.held != grab.held {
      live.held = grab
         .held
         .slid(grab.scale, grab.thumb, grab.shape.range, start + moved);
   }
   // A released thumb reports once more even if it did not move on this
   // step, so a plugin that only watches the end of a drag sees where it
   // landed.
   let up = !pointer.primary_down;
   if up {
      live.done = Some(Instant::now());
   }
   if live.held.values != live.sent || up {
      live.sent = live.held.values;
      let (report, at) = (Arc::clone(&live.grab.on_slide), live.held.values);
      drop(guard);
      crate::modal::page_work(move || report(at.0, at.1));
   }
   true
}

#[cfg(test)]
mod tests {
   use super::{
      Held,
      Scale,
      Thumb,
   };

   /// The thumb a drag leaves alone reports the value it holds, not that
   /// value snapped to the step, and the one it moves stops at it. A press
   /// during the settle starts from what the drag before it reported, and an
   /// end past the scale is held at it.
   #[test]
   fn a_range_reports_its_untouched_end_as_held() {
      let scale = Scale::checked(0.0, 100.0, 10.0).expect("0 to 100 by 10");
      let given = Held::at(scale, (20.0, 54.0));
      assert_eq!(
         given.slid(scale, Thumb::Low, true, 0.3).values,
         (30.0, 54.0)
      );
      assert_eq!(
         given.slid(scale, Thumb::High, true, 0.8).values,
         (20.0, 80.0)
      );
      // Pushed against a high end of 56, the low one would snap to 60.
      let pushed = Held::at(scale, (20.0, 56.0)).slid(scale, Thumb::Low, true, 0.56);
      assert_eq!(
         pushed.values,
         (56.0, 56.0),
         "a low end pushed into the high one stops on it"
      );
      assert_eq!(
         pushed.slid(scale, Thumb::High, true, 0.8).values,
         (56.0, 80.0)
      );
      let past = Held::at(scale, (20.0, 1000.0));
      assert_eq!(
         past.slid(scale, Thumb::Low, true, 0.3).values,
         (30.0, 100.0)
      );
      // Collapsed at either bound, the pressed end widens the pair.
      let bottom = Held::at(scale, (0.0, 0.0));
      assert_eq!(
         bottom.slid(scale, Thumb::Low, true, 0.3).values,
         (0.0, 30.0)
      );
      let top = Held::at(scale, (100.0, 100.0));
      assert_eq!(
         top.slid(scale, Thumb::High, true, 0.3).values,
         (30.0, 100.0)
      );
   }

   /// A scale the checks accept has to report inside its own bounds: a span
   /// that rounds up to the whole float range overflows at the top of the
   /// track, and the plugin's handler would hear an infinity for the value
   /// under the thumb.
   #[test]
   fn a_checked_scale_reports_inside_its_bounds() {
      let wide = Scale::checked(f32::from_bits(0x73C0_0000), f32::MAX, 0.0).unwrap();
      assert_eq!(wide.to_value(1.0).to_bits(), f32::MAX.to_bits());
      assert!(wide.to_value(0.5).is_finite());
      assert_eq!(wide.to_value(0.0).to_bits(), 0x73C0_0000);
      let stepped = Scale::checked(0.0, 100.0, 10.0).unwrap();
      assert_eq!((stepped.to_value(0.0), stepped.to_value(1.0)), (0.0, 100.0));
      // A span of 16777217, which no f32 holds: in f32 the top of this track
      // rounds down a whole step and reports the value beside the bound.
      let lost = Scale::checked(-16_777_216.0, 1.0, 1.0).unwrap();
      assert_eq!((lost.to_value(0.0), lost.to_value(1.0)), (-16_777_216.0, 1.0));
      assert_eq!(lost.to_value(lost.to_fraction(0.0)).to_bits(), 0.0_f32.to_bits());
      // Ends whose span no float holds, so only a lerp that lands on them
      // reports the top of the track as the top of the scale.
      let far = Scale::checked(-f32::MAX, 1.0, 0.0).unwrap();
      assert_eq!((far.to_value(0.0), far.to_value(1.0)), (-f32::MAX, 1.0));
   }

   /// A step the span is not a whole number of would snap the top of the
   /// track below `max`, so it is refused, while one that divides it, a free
   /// track and a step written inexactly in a float stand.
   #[test]
   fn a_step_that_does_not_divide_the_span_is_refused() {
      assert!(Scale::checked(0.0, 7.0, 3.0).is_none());
      assert!(Scale::checked(0.0, 1.0, 5.0).is_none());
      assert!(Scale::checked(0.0, 9.0, 3.0).is_some());
      // A count off a whole step by a tenth, which a slack growing with the
      // count alone would let through.
      assert!(Scale::checked(0.0, 2_000_001.0, 10.0).is_none());
      assert!(Scale::checked(0.0, 2_000_000.0, 10.0).is_some());
      assert!(Scale::checked(0.0, 7.0, 0.0).is_some());
      let tenths = Scale::checked(0.0, 1.0, 0.1).expect("0.1 divides 1");
      assert_eq!(tenths.to_value(1.0).to_bits(), 1.0_f32.to_bits());
      // Its last step rounds a hair past 0, which the track clamps.
      let below = Scale::checked(-1.0, 0.0, 0.1).expect("0.1 divides -1 to 0");
      assert_eq!(below.to_value(1.0).to_bits(), 0.0_f32.to_bits());
   }

   /// Where a drag draws a thumb has to report the value that put it there,
   /// or the thumb moves without the value under it changing, and the right
   /// end of a track reports its `max`.
   #[test]
   fn a_drawn_thumb_reports_the_value_it_was_drawn_from() {
      let scale = |min: f32, max: f32, step: f32| {
         Scale::checked(min, max, step).expect("a scale a page can draw")
      };
      for scale in [
         scale(0.0, 100.0, 1.0),
         scale(50.0, 200.0, 25.0),
         scale(-1.0, 1.0, 0.25),
         scale(0.0, 9.0, 3.0),
         scale(0.0, 100.0, 0.0),
      ] {
         assert_eq!(scale.to_value(1.0).to_bits(), scale.max.to_bits());
         for tick in 0..=40u8 {
            let fraction = f32::from(tick) / 40.0;
            let drawn = scale.to_fraction(scale.to_value(fraction));
            assert!(
               (scale.to_value(drawn) - scale.to_value(fraction)).abs() < 1.0e-4,
               "{fraction} drawn at {drawn}, which reports {}",
               scale.to_value(drawn)
            );
         }
      }
   }
}
