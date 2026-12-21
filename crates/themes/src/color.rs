//! Canonical sRGB/HSLA color types, CSS color parsing, and WCAG contrast
//! helpers.

/// 8-bit sRGB color with alpha.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Color {
   pub r: u8,
   pub g: u8,
   pub b: u8,
   pub a: u8,
}

/// Hue, saturation, lightness, alpha, each normalized to `0.0..=1.0`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Hsla {
   pub h: f32,
   pub s: f32,
   pub l: f32,
   pub a: f32,
}

/// Clamps to `0.0..=1.0`, treating `NaN` as `0.0`.
#[must_use]
pub const fn clamp01(v: f32) -> f32 {
   if v.is_nan() { 0.0 } else { v.clamp(0.0, 1.0) }
}

fn channel_to_u8(v: f32) -> u8 {
   let scaled = (clamp01(v) * 255.0).round();
   // `scaled` is guaranteed finite in `0.0..=255.0`.
   #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
   {
      scaled as u8
   }
}

impl Color {
   pub const WHITE: Self = Self::rgb(255, 255, 255);
   pub const DARK_INK: Self = Self::rgb(17, 18, 20);
   pub const TRANSPARENT: Self = Self::rgba(0, 0, 0, 0);

   #[must_use]
   pub const fn rgb(r: u8, g: u8, b: u8) -> Self {
      Self { r, g, b, a: 255 }
   }

   #[must_use]
   pub const fn rgba(r: u8, g: u8, b: u8, a: u8) -> Self {
      Self { r, g, b, a }
   }

   /// Packs channels as `0xRRGGBBAA`.
   #[must_use]
   pub const fn to_rgba_u32(self) -> u32 {
      u32::from_be_bytes([self.r, self.g, self.b, self.a])
   }

   /// Unpacks `0xRRGGBBAA`.
   #[must_use]
   pub const fn from_rgba_u32(packed: u32) -> Self {
      let [r, g, b, a] = packed.to_be_bytes();
      Self { r, g, b, a }
   }

   /// Packs channels as `0xAARRGGBB`, the order the mobile bridge carries
   /// colors in.
   #[must_use]
   pub const fn to_argb_u32(self) -> u32 {
      u32::from_be_bytes([self.a, self.r, self.g, self.b])
   }

   /// Unpacks `0xAARRGGBB`.
   #[must_use]
   pub const fn from_argb_u32(packed: u32) -> Self {
      let [a, r, g, b] = packed.to_be_bytes();
      Self { r, g, b, a }
   }

   #[must_use]
   pub const fn with_alpha(self, a: u8) -> Self {
      Self { a, ..self }
   }

   #[must_use]
   pub fn to_hex(self) -> String {
      if self.a == 255 {
         format!("#{:02x}{:02x}{:02x}", self.r, self.g, self.b)
      } else {
         format!("#{:02x}{:02x}{:02x}{:02x}", self.r, self.g, self.b, self.a)
      }
   }

   #[must_use]
   pub fn to_hsla(self) -> Hsla {
      rgb_to_hsla(
         f32::from(self.r) / 255.0,
         f32::from(self.g) / 255.0,
         f32::from(self.b) / 255.0,
         f32::from(self.a) / 255.0,
      )
   }

   #[must_use]
   pub fn from_hsla(hsla: Hsla) -> Self {
      let hue = if hsla.h.is_finite() {
         hsla.h.rem_euclid(1.0)
      } else {
         0.0
      };
      let sat = clamp01(hsla.s);
      let light = clamp01(hsla.l);
      let alpha = clamp01(hsla.a);
      if sat <= 1.0e-6 {
         let gray = channel_to_u8(light);
         return Self::rgba(gray, gray, gray, channel_to_u8(alpha));
      }
      let hi = if light < 0.5 {
         light * (1.0 + sat)
      } else {
         light.mul_add(-sat, light + sat)
      };
      let lo = 2.0f32.mul_add(light, -hi);
      let hue_to_rgb = |mut t: f32| -> f32 {
         if t < 0.0 {
            t += 1.0;
         }
         if t > 1.0 {
            t -= 1.0;
         }
         if t < 1.0 / 6.0 {
            return (hi - lo).mul_add(6.0 * t, lo);
         }
         if t < 0.5 {
            return hi;
         }
         if t < 2.0 / 3.0 {
            return (hi - lo).mul_add((2.0 / 3.0 - t) * 6.0, lo);
         }
         lo
      };
      Self::rgba(
         channel_to_u8(hue_to_rgb(hue + 1.0 / 3.0)),
         channel_to_u8(hue_to_rgb(hue)),
         channel_to_u8(hue_to_rgb(hue - 1.0 / 3.0)),
         channel_to_u8(alpha),
      )
   }

   /// Shifts HSL lightness by `delta` (positive brightens, negative darkens).
   #[must_use]
   pub fn shift_lightness(self, delta: f32) -> Self {
      let mut hsla = self.to_hsla();
      hsla.l = clamp01(hsla.l + delta);
      Self::from_hsla(hsla)
   }

   /// Mirrors HSL lightness (`l` becomes `1 - l`), keeping hue, saturation
   /// and alpha, so a light theme's white turns near-black and its dark text
   /// turns light.
   #[must_use]
   pub fn flip_lightness(self) -> Self {
      let mut hsla = self.to_hsla();
      hsla.l = clamp01(1.0 - hsla.l);
      Self::from_hsla(hsla)
   }

   /// Linear sRGB blend from `self` toward `other` by `t` in `0.0..=1.0`.
   #[must_use]
   pub fn mix(self, other: Self, t: f32) -> Self {
      let t = clamp01(t);
      let blend = |a: u8, b: u8| -> u8 {
         let af = f32::from(a);
         let bf = f32::from(b);
         channel_to_u8((bf - af).mul_add(t, af) / 255.0)
      };
      Self::rgba(
         blend(self.r, other.r),
         blend(self.g, other.g),
         blend(self.b, other.b),
         blend(self.a, other.a),
      )
   }

   /// WCAG 2.1 relative luminance in `0.0..=1.0`.
   #[must_use]
   pub fn relative_luminance(self) -> f32 {
      let linear = |channel: u8| -> f32 {
         let s = f32::from(channel) / 255.0;
         if s <= 0.03928 {
            s / 12.92
         } else {
            ((s + 0.055) / 1.055).powf(2.4)
         }
      };
      0.2126f32.mul_add(
         linear(self.r),
         0.7152f32.mul_add(linear(self.g), 0.0722 * linear(self.b)),
      )
   }

   /// WCAG 2.1 contrast ratio in `1.0..=21.0`.
   #[must_use]
   pub fn contrast_ratio(self, other: Self) -> f32 {
      let l1 = self.relative_luminance();
      let l2 = other.relative_luminance();
      let (hi, lo) = if l1 >= l2 { (l1, l2) } else { (l2, l1) };
      (hi + 0.05) / (lo + 0.05)
   }

   /// Picks white or dark ink, whichever gives higher WCAG contrast on `self`.
   #[must_use]
   pub fn readable_foreground(self) -> Self {
      if self.contrast_ratio(Self::WHITE) >= self.contrast_ratio(Self::DARK_INK) {
         Self::WHITE
      } else {
         Self::DARK_INK
      }
   }
}

#[must_use]
#[expect(clippy::many_single_char_names, reason = "standard color channels")]
pub fn rgb_to_hsla(r: f32, g: f32, b: f32, a: f32) -> Hsla {
   let (r, g, b, a) = (clamp01(r), clamp01(g), clamp01(b), clamp01(a));
   let (max, min) = (r.max(g).max(b), r.min(g).min(b));
   let delta = max - min;
   let l = f32::midpoint(max, min);
   if delta <= 1.0e-6 {
      return Hsla {
         h: 0.0,
         s: 0.0,
         l,
         a,
      };
   }
   let s = if l > 0.5 {
      delta / (2.0 - max - min)
   } else {
      delta / (max + min)
   };
   let h = if (max - r).abs() <= f32::EPSILON {
      (g - b) / delta + if g < b { 6.0 } else { 0.0 }
   } else if (max - g).abs() <= f32::EPSILON {
      (b - r) / delta + 2.0
   } else {
      (r - g) / delta + 4.0
   };
   Hsla {
      h: (h / 6.0).rem_euclid(1.0),
      s,
      l,
      a,
   }
}

/// Parses a leading finite number and its trailing unit slice.
pub(crate) fn parse_number(s: &str) -> Option<(f32, &str)> {
   let end = s
      .char_indices()
      .find(|&(i, c)| !(c.is_ascii_digit() || c == '.' || (i == 0 && matches!(c, '+' | '-'))))
      .map_or(s.len(), |(i, _)| i);
   let v: f32 = s[..end].parse().ok()?;
   v.is_finite().then_some((v, &s[end..]))
}

fn color_args(text: &str) -> Option<Vec<(f32, &str)>> {
   let open = text.find('(')?;
   let close = text.rfind(')')?;
   if close <= open {
      return None;
   }
   let inner = &text[open + 1..close];
   let args = inner
      .split([' ', ',', '/', '\t', '\n', '\r', '\x0C'])
      .filter(|t| !t.is_empty())
      .map(parse_number)
      .collect::<Option<Vec<_>>>()?;
   (3..=4).contains(&args.len()).then_some(args)
}

fn alpha_arg(args: &[(f32, &str)]) -> f32 {
   args
      .get(3)
      .map_or(1.0, |&(v, unit)| if unit == "%" { v / 100.0 } else { v })
}

fn named_css_color(name: &str) -> Option<Color> {
   let rgb = match name {
      "black" => (0x00, 0x00, 0x00),
      "silver" => (0xC0, 0xC0, 0xC0),
      "gray" | "grey" => (0x80, 0x80, 0x80),
      "white" => (0xFF, 0xFF, 0xFF),
      "maroon" => (0x80, 0x00, 0x00),
      "red" => (0xFF, 0x00, 0x00),
      "purple" => (0x80, 0x00, 0x80),
      "fuchsia" | "magenta" => (0xFF, 0x00, 0xFF),
      "green" => (0x00, 0x80, 0x00),
      "lime" => (0x00, 0xFF, 0x00),
      "olive" => (0x80, 0x80, 0x00),
      "yellow" => (0xFF, 0xFF, 0x00),
      "navy" => (0x00, 0x00, 0x80),
      "blue" => (0x00, 0x00, 0xFF),
      "teal" => (0x00, 0x80, 0x80),
      "aqua" | "cyan" => (0x00, 0xFF, 0xFF),
      "orange" => (0xFF, 0xA5, 0x00),
      "rebeccapurple" => (0x66, 0x33, 0x99),
      "pink" => (0xFF, 0xC0, 0xCB),
      "gold" => (0xFF, 0xD7, 0x00),
      "coral" => (0xFF, 0x7F, 0x50),
      "crimson" => (0xDC, 0x14, 0x3C),
      "indigo" => (0x4B, 0x00, 0x82),
      "violet" => (0xEE, 0x82, 0xEE),
      "brown" => (0xA5, 0x2A, 0x2A),
      "darkgray" | "darkgrey" => (0xA9, 0xA9, 0xA9),
      "lightgray" | "lightgrey" => (0xD3, 0xD3, 0xD3),
      "dimgray" | "dimgrey" => (0x69, 0x69, 0x69),
      "slategray" | "slategrey" => (0x70, 0x80, 0x90),
      "cornflowerblue" => (0x64, 0x95, 0xED),
      "dodgerblue" => (0x1E, 0x90, 0xFF),
      "deepskyblue" => (0x00, 0xBF, 0xFF),
      "royalblue" => (0x41, 0x69, 0xE1),
      "tomato" => (0xFF, 0x63, 0x47),
      "orchid" => (0xDA, 0x70, 0xD6),
      "plum" => (0xDD, 0xA0, 0xDD),
      "salmon" => (0xFA, 0x80, 0x72),
      "turquoise" => (0x40, 0xE0, 0xD0),
      "lavender" => (0xE6, 0xE6, 0xFA),
      "ivory" => (0xFF, 0xFF, 0xF0),
      "beige" => (0xF5, 0xF5, 0xDC),
      "khaki" => (0xF0, 0xE6, 0x8C),
      "tan" => (0xD2, 0xB4, 0x8C),
      "wheat" => (0xF5, 0xDE, 0xB3),
      _ => return None,
   };
   Some(Color::rgb(rgb.0, rgb.1, rgb.2))
}

/// Parses `#rgb`, `#rgba`, `#rrggbb`, `#rrggbbaa`, `rgb[a]()`, `hsl[a]()`,
/// `oklch()`, `color-mix(in hsl, ...)`, `transparent`, common CSS named
/// colors, and bare channel triplets.
///
/// Bare triplets (`37, 172, 232`) are the `BetterDiscord` convention for
/// vars later spliced into `rgba(var(--accent), 0.5)`; accent vars are
/// also picked directly, so they must parse as colors themselves.
#[must_use]
pub fn parse_css_color(raw: &str) -> Option<Color> {
   parse_css_color_inner(raw, 0)
}

/// Maximum `color-mix` nesting accepted while parsing one value. Imported
/// themes are untrusted input: without a budget, thousands of nested mixes
/// inside the 1 MiB import cap exhaust the stack (each level also keeps a
/// lowercase copy alive).
const MAX_COLOR_NEST: usize = 8;

fn parse_css_color_inner(raw: &str, depth: usize) -> Option<Color> {
   let lower = raw.trim().to_ascii_lowercase();
   if lower == "transparent" {
      return Some(Color::TRANSPARENT);
   }
   if let Some(named) = named_css_color(&lower) {
      return Some(named);
   }
   if let Some(hex) = lower.strip_prefix('#') {
      let expanded: String = match hex.len() {
         3 => {
            hex.chars()
               .flat_map(|c| [c, c])
               .chain("ff".chars())
               .collect()
         },
         4 => hex.chars().flat_map(|c| [c, c]).collect(),
         6 => format!("{hex}ff"),
         8 => hex.to_owned(),
         _ => return None,
      };
      let [r, g, b, a] = u32::from_str_radix(&expanded, 16).ok()?.to_be_bytes();
      return Some(Color::rgba(r, g, b, a));
   }
   // Bare triplet, see the note above: exactly three unitless integers.
   if lower.contains(',') {
      let parts: Vec<&str> = lower.split(',').map(str::trim).collect();
      if parts.len() == 3 {
         let channels: Option<Vec<u8>> = parts
            .iter()
            .map(|part| {
               let (v, unit) = parse_number(part)?;
               (unit.is_empty() && v.fract() == 0.0 && (0.0..=255.0).contains(&v))
                  .then(|| channel_to_u8(v / 255.0))
            })
            .collect();
         if let Some(channels) = channels {
            return Some(Color::rgb(channels[0], channels[1], channels[2]));
         }
      }
   }
   if lower.starts_with("rgb(") || lower.starts_with("rgba(") {
      let args = color_args(&lower)?;
      let ch = |i: usize| -> u8 {
         let (v, unit) = args[i];
         if unit == "%" {
            channel_to_u8(v / 100.0)
         } else {
            channel_to_u8(v / 255.0)
         }
      };
      return Some(Color::rgba(
         ch(0),
         ch(1),
         ch(2),
         channel_to_u8(alpha_arg(&args)),
      ));
   }
   if lower.starts_with("hsl(") || lower.starts_with("hsla(") {
      let args = color_args(&lower)?;
      let (hue, unit) = args[0];
      let turns = match unit {
         "turn" => hue,
         "grad" => hue / 400.0,
         "rad" => hue / std::f32::consts::TAU,
         "" | "deg" => hue / 360.0,
         _ => return None,
      };
      let hsla = Hsla {
         h: turns.rem_euclid(1.0),
         s: clamp01(args[1].0 / 100.0),
         l: clamp01(args[2].0 / 100.0),
         a: clamp01(alpha_arg(&args)),
      };
      return Some(Color::from_hsla(hsla));
   }
   if lower.starts_with("oklch(") {
      return parse_oklch(&lower);
   }
   if lower.starts_with("color-mix(") {
      return color_mix_hsl(&lower, depth);
   }
   None
}

/// Parses `oklch(<light> <chroma> <hue> [/ <alpha>]?)`.
fn parse_oklch(text: &str) -> Option<Color> {
   let args = color_args(text)?;
   if args.len() < 3
      || !matches!(args[0].1, "" | "%")
      || !args[1].1.is_empty()
      || args[1].0 < 0.0
   {
      return None;
   }
   let (hue, unit) = args[2];
   let turns = match unit {
      "turn" => hue,
      "grad" => hue / 400.0,
      "rad" => hue / std::f32::consts::TAU,
      "" | "deg" => hue / 360.0,
      _ => return None,
   };
   let light = if args[0].1 == "%" {
      args[0].0 / 100.0
   } else {
      args[0].0
   };
   Some(oklch_to_color(
      clamp01(light),
      args[1].0,
      turns,
      clamp01(alpha_arg(&args)),
   ))
}

/// Converts OKLCH to sRGB, clamping out-of-gamut channels (full CSS gamut
/// mapping is out of scope for theme variables).
fn oklch_to_color(light: f32, chroma: f32, turns: f32, alpha: f32) -> Color {
   let angle = turns * std::f32::consts::TAU;
   let (sin, cos) = angle.sin_cos();
   let chroma_a = chroma * cos;
   let chroma_b = chroma * sin;
   let cone_l = chroma_a.mul_add(0.396_337_8, chroma_b.mul_add(0.215_803_8, light));
   let cone_m = chroma_a.mul_add(-0.105_561_3, chroma_b.mul_add(-0.063_854_17, light));
   let cone_s = chroma_a.mul_add(-0.089_484_18, chroma_b.mul_add(-1.291_485_5, light));
   let (cone_l, cone_m, cone_s) = (
      cone_l * cone_l * cone_l,
      cone_m * cone_m * cone_m,
      cone_s * cone_s * cone_s,
   );
   let linear = [
      cone_l.mul_add(
         4.076_741_7,
         cone_m.mul_add(-3.307_711_6, cone_s * 0.230_969_94),
      ),
      cone_l.mul_add(
         -1.268_438,
         cone_m.mul_add(2.609_757_5, cone_s * -0.341_319_4),
      ),
      cone_l.mul_add(
         -0.004_196_086,
         cone_m.mul_add(-0.703_418_6, cone_s * 1.707_614_7),
      ),
   ];
   let encode = |value: f32| {
      if value <= 0.003_130_8 {
         12.92 * value
      } else {
         1.055f32.mul_add(value.powf(1.0 / 2.4), -0.055)
      }
   };
   Color::rgba(
      channel_to_u8(encode(linear[0])),
      channel_to_u8(encode(linear[1])),
      channel_to_u8(encode(linear[2])),
      channel_to_u8(alpha),
   )
}

/// Splits on commas outside parentheses.
fn split_top_level_commas(text: &str) -> Vec<&str> {
   let mut parts = Vec::new();
   let mut depth = 0usize;
   let mut start = 0usize;
   for (i, c) in text.char_indices() {
      match c {
         '(' => depth += 1,
         ')' => depth = depth.saturating_sub(1),
         ',' if depth == 0 => {
            parts.push(text[start..i].trim());
            start = i + 1;
         },
         _ => {},
      }
   }
   parts.push(text[start..].trim());
   parts
}

/// Evaluates `color-mix(in hsl, <color> [<pct>]?, <color> [<pct>]?)` with
/// literal color operands. Other interpolation spaces are rejected.
fn color_mix_hsl(text: &str, depth: usize) -> Option<Color> {
   if depth >= MAX_COLOR_NEST {
      return None;
   }
   let inner = &text[text.find('(')? + 1..text.rfind(')')?];
   let parts = split_top_level_commas(inner);
   let prelude: Vec<&str> = parts[0]
      .split([' ', '\t', '\n', '\r', '\x0C'])
      .filter(|word| !word.is_empty())
      .collect();
   if parts.len() != 3 || prelude != ["in", "hsl"] {
      return None;
   }
   let (first, first_pct) = color_mix_operand(parts[1], depth)?;
   let (second, second_pct) = color_mix_operand(parts[2], depth)?;
   if first_pct.is_some_and(|pct| !(0.0..=100.0).contains(&pct))
      || second_pct.is_some_and(|pct| !(0.0..=100.0).contains(&pct))
   {
      return None;
   }
   let (p1, p2) = match (first_pct, second_pct) {
      (Some(a), Some(b)) => (a, b),
      (Some(a), None) => (a, 100.0 - a),
      (None, Some(b)) => (100.0 - b, b),
      (None, None) => (50.0, 50.0),
   };
   let sum = p1 + p2;
   if sum <= 0.0 {
      return None;
   }
   let alpha_mult = if sum < 100.0 { sum / 100.0 } else { 1.0 };
   let w2 = p2 / sum;
   let c1 = first.to_hsla();
   let c2 = second.to_hsla();
   // Saturation and lightness interpolate alpha-premultiplied (CSS Color 4
   // 13.5); hue does not, and exact 180-degree differences keep their sign
   // (13.6.1 adjusts only differences strictly beyond 180).
   let (s1, s2) = (c1.s * c1.a, c2.s * c2.a);
   let (l1, l2) = (c1.l * c1.a, c2.l * c2.a);
   let hue = if c1.s <= 1.0e-6 {
      c2.h
   } else if c2.s <= 1.0e-6 {
      c1.h
   } else {
      let diff = c2.h - c1.h;
      let delta = if diff > 0.5 {
         diff - 1.0
      } else if diff < -0.5 {
         diff + 1.0
      } else {
         diff
      };
      f32::mul_add(delta, w2, c1.h).rem_euclid(1.0)
   };
   let lerp = |a: f32, b: f32| (b - a).mul_add(w2, a);
   let alpha = lerp(c1.a, c2.a);
   let (sat, light) = if alpha > 1.0e-6 {
      (lerp(s1, s2) / alpha, lerp(l1, l2) / alpha)
   } else {
      (0.0, 0.0)
   };
   Some(Color::from_hsla(Hsla {
      h: hue,
      s: clamp01(sat),
      l: clamp01(light),
      a: clamp01(alpha * alpha_mult),
   }))
}

/// One `color-mix` operand: a literal color and its optional percentage.
fn color_mix_operand(part: &str, depth: usize) -> Option<(Color, Option<f32>)> {
   // A percentage suffix commits to that split: retrying the whole operand
   // after a failed head re-evaluates nested mixes exponentially.
   if let Some((head, tail)) = part.rsplit_once(char::is_whitespace)
      && let Some((pct, "%")) = parse_number(tail.trim())
   {
      return parse_css_color_inner(head.trim(), depth + 1).map(|color| (color, Some(pct)));
   }
   parse_css_color_inner(part, depth + 1).map(|color| (color, None))
}

#[cfg(test)]
mod tests {
   use super::Color;

   #[test]
   fn flip_lightness_turns_white_dark_and_keeps_alpha() {
      let flipped = Color::rgba(255, 255, 255, 128).flip_lightness();
      assert_eq!(flipped, Color::rgba(0, 0, 0, 128));
      let ink = Color::rgb(17, 18, 20).flip_lightness();
      assert!(ink.relative_luminance() > 0.8);
   }

   #[test]
   fn flip_lightness_keeps_hue() {
      let pale_blue = Color::rgb(220, 230, 250);
      let flipped = pale_blue.flip_lightness();
      assert!(flipped.b > flipped.r, "still bluer than red: {flipped:?}");
      assert!(flipped.relative_luminance() < 0.05);
   }
}
