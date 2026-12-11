//! Account row button layouts (`ui.arrange-account-buttons`).
//!
//! A layout gives the order, which buttons to leave out, and whether they
//! stay in one row ahead of Mute or stand in rows of their own above the
//! account card. The drawing is the platform's; the sums are here.

/// The most order or hidden entries a layout takes.
pub const ENTRIES_MOST: usize = 64;
/// The longest entry, in bytes.
pub const ENTRY_MOST: usize = 64;
/// The largest box, in pixels.
pub const SIZE_MOST: u8 = 64;
/// The smallest box, in pixels.
pub const SIZE_LEAST: u8 = 16;
/// The widest gap or padding, in pixels.
pub const GAP_MOST: u8 = 32;

/// A checked layout.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AccountLayout {
   /// Labels, or the start of them, in drawing order.
   pub order:      Vec<String>,
   /// Labels, or the start of them, not to draw.
   pub hidden:     Vec<String>,
   /// Buttons per row, or 0 for one row ahead of Mute.
   pub per_row:    u8,
   /// The rows go above the plugin panels rather than below them.
   pub rows_first: bool,
   /// The box around each icon, in pixels.
   pub size:       u8,
   /// The icon, in pixels.
   pub icon:       u8,
   /// Between buttons and between rows, in pixels.
   pub gap:        u8,
   /// Around the rows, in pixels.
   pub padding:    u8,
   /// Each box's corner radius, in pixels.
   pub radius:     u8,
   /// The ARGB fill behind each button, or none.
   pub fill:       Option<u32>,
}

impl AccountLayout {
   /// Whether every value is in range: entries short, few and free of
   /// control characters, the icon no larger than its box.
   #[must_use]
   pub fn valid(&self) -> bool {
      let entry = |name: &String| name.len() <= ENTRY_MOST && !name.chars().any(char::is_control);
      self.order.len() <= ENTRIES_MOST
         && self.hidden.len() <= ENTRIES_MOST
         && self.order.iter().all(entry)
         && self.hidden.iter().all(entry)
         && (SIZE_LEAST..=SIZE_MOST).contains(&self.size)
         && self.icon >= 8
         && self.icon <= self.size
         && self.gap <= GAP_MOST
         && self.padding <= GAP_MOST
         && self.radius <= self.size / 2
   }

   /// Whether the buttons stand in rows of their own.
   #[must_use]
   pub const fn rows(&self) -> bool {
      self.per_row > 0
   }

   /// The indexes of `labels` in drawing order, without the hidden ones.
   #[must_use]
   pub fn arrange(&self, labels: &[&str]) -> Vec<usize> {
      let mut kept: Vec<(usize, usize)> = labels
         .iter()
         .enumerate()
         .filter(|(_, label)| best(&self.hidden, label).is_none())
         .map(|(at, label)| (best(&self.order, label).unwrap_or(usize::MAX), at))
         .collect();
      // Stable, so unnamed buttons keep the order they were added in.
      kept.sort_by_key(|&(rank, _)| rank);
      kept.into_iter().map(|(_, at)| at).collect()
   }

   /// How many rows `count` buttons take.
   #[must_use]
   pub fn row_count(&self, count: usize) -> usize {
      if self.per_row == 0 || count == 0 {
         return usize::from(count > 0);
      }
      count.div_ceil(usize::from(self.per_row))
   }

   /// How tall `count` buttons stand as rows, in pixels, padding included.
   #[must_use]
   pub fn height(&self, count: usize) -> f32 {
      let rows = self.row_count(count);
      if rows == 0 {
         return 0.0;
      }
      let rows = f32::from(u16::try_from(rows).unwrap_or(u16::MAX));
      rows.mul_add(
         f32::from(self.size),
         (rows - 1.0).mul_add(f32::from(self.gap), 2.0 * f32::from(self.padding)),
      )
   }
}

/// The entry of `entries` that names `label`: the same text, ignoring case,
/// first, else the longest entry it starts with. An empty entry names nothing.
fn best(entries: &[String], label: &str) -> Option<usize> {
   let label = label.trim().to_lowercase();
   let entries: Vec<String> = entries
      .iter()
      .map(|entry| entry.trim().to_lowercase())
      .collect();
   entries
      .iter()
      .position(|entry| !entry.is_empty() && *entry == label)
      .or_else(|| {
         entries
            .iter()
            .enumerate()
            .filter(|(_, entry)| !entry.is_empty() && label.starts_with(entry.as_str()))
            .max_by_key(|(at, entry)| (entry.len(), std::cmp::Reverse(*at)))
            .map(|(at, _)| at)
      })
}

#[cfg(test)]
mod tests {
   use super::*;

   fn layout(order: &[&str], hidden: &[&str], per_row: u8) -> AccountLayout {
      AccountLayout {
         order: order.iter().map(|s| (*s).to_owned()).collect(),
         hidden: hidden.iter().map(|s| (*s).to_owned()).collect(),
         per_row,
         rows_first: false,
         size: 40,
         icon: 20,
         gap: 11,
         padding: 8,
         radius: 8,
         fill: None,
      }
   }

   #[test]
   fn named_buttons_go_in_order_and_the_rest_follow() {
      let layout = layout(&["Lyrics Status", "Random Voice", "Game Activity"], &[], 0);
      let labels = [
         "Solo",
         "Random Voice",
         "Game Activity",
         "Other",
         "Lyrics Status",
      ];
      assert_eq!(layout.arrange(&labels), vec![4, 1, 2, 0, 3]);
   }

   #[test]
   fn case_and_spaces_do_not_matter() {
      let layout = layout(&["  random voice "], &[], 0);
      assert_eq!(layout.arrange(&["Other", "Random Voice"]), vec![1, 0]);
   }

   #[test]
   fn a_label_that_changes_with_its_state_still_matches_its_start() {
      let layout = layout(&["Stereo Guard", "Stereo"], &[], 0);
      // "Stereo Guard: on" matches the longer entry, not the shorter one.
      assert_eq!(layout.arrange(&["Stereo: off", "Stereo Guard: on"]), vec![
         1, 0
      ]);
   }

   #[test]
   fn hidden_buttons_are_left_out() {
      let layout = layout(&["A", "B"], &["b"], 0);
      assert_eq!(layout.arrange(&["B", "C", "A"]), vec![2, 1]);
   }

   #[test]
   fn empty_entries_name_nothing() {
      let layout = layout(&["", "B"], &[""], 0);
      assert_eq!(layout.arrange(&["A", "B"]), vec![1, 0]);
   }

   #[test]
   fn rows_split_by_the_count_per_row() {
      let rows = layout(&[], &[], 4);
      assert_eq!(rows.row_count(0), 0);
      assert_eq!(rows.row_count(4), 1);
      assert_eq!(rows.row_count(9), 3);
      assert_eq!(layout(&[], &[], 0).row_count(9), 1);
   }

   #[test]
   fn height_counts_boxes_gaps_and_padding() {
      let rows = layout(&[], &[], 4);
      assert!((rows.height(0)).abs() < f32::EPSILON);
      // One row: 8 + 40 + 8.
      assert!((rows.height(3) - 56.0).abs() < f32::EPSILON);
      // Two rows: 8 + 40 + 11 + 40 + 8.
      assert!((rows.height(5) - 107.0).abs() < f32::EPSILON);
   }

   #[test]
   fn out_of_range_layouts_are_refused() {
      assert!(layout(&["A"], &[], 4).valid());
      let mut bad = layout(&[], &[], 4);
      bad.icon = 41;
      assert!(!bad.valid());
      let mut bad = layout(&[], &[], 4);
      bad.size = 8;
      assert!(!bad.valid());
      let mut bad = layout(&[], &[], 4);
      bad.radius = 21;
      assert!(!bad.valid());
      let mut bad = layout(&["a\nb"], &[], 4);
      assert!(!bad.valid());
      bad.order = vec!["x".repeat(ENTRY_MOST + 1)];
      assert!(!bad.valid());
      bad.order = vec!["x".to_owned(); ENTRIES_MOST + 1];
      assert!(!bad.valid());
   }
}
