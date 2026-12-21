use std::time::Duration;

use plugin_harness::{
   Api,
   Message,
   scenario,
};

fn react(emoji: &str, burst: bool) -> Api {
   Api::React {
      channel: 500,
      message: 900,
      emoji: emoji.to_owned(),
      burst,
   }
}

scenario!(adds_a_series_one_reaction_at_a_time, |app| {
   app.setting("series").text("Doom: 🔥💀");
   app.reply(react("🔥", false), 204);
   app.reply(react("💀", false), 204);

   app.action()
      .press_row(0, &Message::new(900).in_channel(500));
   // The plugin spaces its reactions 400 ms apart.
   app.elapse(Duration::from_millis(600));

   assert_eq!(app.requests(), [react("🔥", false), react("💀", false)]);
   assert_eq!(app.toasts(), [""; 0]);
});

scenario!(
   sends_super_reactions_for_a_line_starting_with_a_bang,
   |app| {
      app.setting("series").text("!Doom: 🔥");
      app.reply(react("🔥", true), 204);

      app.action()
         .press_row(0, &Message::new(900).in_channel(500));

      assert_eq!(app.requests(), [react("🔥", true)]);
   }
);

scenario!(stops_at_the_reaction_discord_refuses, |app| {
   app.setting("series").text("Doom: 🔥💀");
   app.reply(react("🔥", false), 403);

   app.action()
      .press_row(0, &Message::new(900).in_channel(500));

   assert_eq!(app.requests(), [react("🔥", false)]);
   assert_eq!(app.toasts(), ["Stopped at 1 of 2: HTTP 403"]);
});

scenario!(spells_a_word_with_a_lookalike_for_a_repeat, |app| {
   app.setting("series").text("");
   app.setting("words").text("boo");
   for emoji in ["\u{1F1E7}", "\u{1F1F4}", "\u{1F17E}\u{FE0F}"] {
      app.reply(react(emoji, false), 204);
   }

   app.action()
      .press_row(0, &Message::new(900).in_channel(500));
   app.elapse(Duration::from_millis(1000));

   assert_eq!(app.requests(), [
      react("\u{1F1E7}", false),
      react("\u{1F1F4}", false),
      react("\u{1F17E}\u{FE0F}", false),
   ]);
});

scenario!(skips_a_word_it_runs_out_of_letters_for, |app| {
   app.setting("series").text("");
   app.setting("words").text("ZZZ, W");
   app.reply(react("\u{1F1FC}", false), 204);

   app.action()
      .press_row(0, &Message::new(900).in_channel(500));

   assert_eq!(app.requests(), [react("\u{1F1FC}", false)]);
});

scenario!(reacts_with_a_servers_emoji_once_each, |app| {
   app.setting("series")
      .text("<:blob:123456> 🔥 <a:dance:654321> 🔥");
   app.reply(react("blob:123456", false), 204);
   app.reply(react("🔥", false), 204);
   app.reply(react("dance:654321", false), 204);

   app.action()
      .press_row(0, &Message::new(900).in_channel(500));
   app.elapse(Duration::from_millis(1500));

   assert_eq!(app.requests(), [
      react("blob:123456", false),
      react("🔥", false),
      react("dance:654321", false),
   ]);
});

scenario!(tries_again_once_after_a_rate_limit, |app| {
   app.setting("series").text("Doom: 🔥");
   app.reply(react("🔥", false), 429);

   app.action()
      .press_row(0, &Message::new(900).in_channel(500));
   // Discord's 429 here names no wait, so the plugin waits a second.
   app.elapse(Duration::from_millis(1200));

   assert_eq!(app.requests(), [react("🔥", false), react("🔥", false)]);
   assert_eq!(app.toasts(), ["Stopped at 1 of 1: HTTP 429"]);
});

scenario!(waits_for_one_series_before_another_on_a_message, |app| {
   app.setting("series").text("Doom: 🔥💀");
   app.reply(react("🔥", false), 204);
   app.reply(react("💀", false), 204);
   let message = Message::new(900).in_channel(500);

   app.action().press_row(0, &message);
   app.action().press_row(0, &message);
   app.elapse(Duration::from_millis(600));

   assert_eq!(app.requests(), [react("🔥", false), react("💀", false)]);
   assert_eq!(app.toasts(), ["Still reacting to this message"]);
});

scenario!(stops_at_twenty_reactions_and_says_so, |app| {
   let letters = ('A'..='U')
      .map(|letter| char::from_u32(0x1F1E6 + u32::from(letter) - u32::from('A')))
      .map(|flag| flag.expect("a regional indicator").to_string())
      .collect::<Vec<String>>();
   app.setting("series").text(&letters.join(" "));
   for letter in &letters {
      app.reply(react(letter, false), 204);
   }

   app.action()
      .press_row(0, &Message::new(900).in_channel(500));
   app.elapse(Duration::from_secs(10));

   let sent = letters[..20]
      .iter()
      .map(|letter| react(letter, false))
      .collect::<Vec<Api>>();
   assert_eq!(app.requests(), sent);
   assert_eq!(app.toasts(), ["Only the first 20 fit on a message"]);
});

scenario!(picks_a_series_from_a_list_on_phones, |app| {
   app.setting("series").text("Doom: 🔥\nSad: 😭");
   app.reply(react("😭", false), 204);

   app.pick(1);
   app.action().press(&Message::new(900).in_channel(500));

   assert_eq!(app.requests(), [react("😭", false)]);
});
