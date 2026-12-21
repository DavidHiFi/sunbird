use phoenix_runtime::CommandOutcome;
use plugin_harness::{
   App,
   Message,
   scenario,
};

const GIF: &str = "https://cdn.discordapp.com/attachments/900/1/party-time.gif";

/// Names the GIF attached to a message through the plugin's naming page.
fn name(app: &App, name: &str) {
   app.action()
      .press(&Message::new(900).file("party-time.gif"));
   let page = app.page();
   page.type_text(0, name);
   page.press(0);
}

scenario!(shows_only_on_a_message_with_a_gif, |app| {
   let row = app.action();
   assert!(row.shown_on(&Message::new(900).file("party-time.gif")));
   assert!(!row.shown_on(&Message::new(901).file("notes.txt")));
});

scenario!(sends_a_named_gif_for_its_name_in_colons, |app| {
   name(app, "jolly");

   assert_eq!(
      app.send("look :jolly:").as_deref(),
      Some(format!("look {GIF}").as_str())
   );
   assert_eq!(app.send("look :other:").as_deref(), Some("look :other:"));
});

scenario!(sends_a_named_gif_from_its_command, |app| {
   name(app, "jolly");

   assert_eq!(
      app.command("namedgif", "jolly"),
      CommandOutcome::Send(GIF.to_owned())
   );
});

scenario!(says_when_no_gif_has_the_name, |app| {
   assert_eq!(app.command("namedgif", "jolly"), CommandOutcome::Nothing);
   assert_eq!(app.toasts(), ["No GIF named :jolly:. /gifs lists yours"]);
});

scenario!(remembers_a_named_gif_after_a_restart, |app| {
   name(app, "jolly");
   app.restart();

   assert_eq!(app.send(":jolly:").as_deref(), Some(GIF));
});

scenario!(saves_the_name_it_suggests_from_the_link, |app| {
   app.action()
      .press(&Message::new(900).file("party-time.gif"));
   app.page().press(0);

   assert_eq!(app.toasts(), ["Saved as :party-time:"]);
   assert_eq!(app.send(":party-time:").as_deref(), Some(GIF));
});

scenario!(says_why_a_name_cannot_be_saved, |app| {
   name(app, "jolly");
   app.action().press(&Message::new(901).file("other.gif"));
   let page = app.page();

   page.type_text(0, "jolly bells");
   page.press(0);
   assert_eq!(app.page().texts(), ["Use letters, digits, _ and - only"]);

   page.type_text(0, ":JOLLY:");
   page.press(0);
   assert_eq!(app.page().texts(), [":jolly: is taken"]);

   assert_eq!(app.toasts(), ["Saved as :jolly:"]);
   assert_eq!(app.send(":jolly:").as_deref(), Some(GIF));
});

scenario!(renames_a_gif_that_has_a_name, |app| {
   name(app, "jolly");
   app.action()
      .press(&Message::new(900).file("party-time.gif"));
   let page = app.page();
   assert_eq!(page.title(), "Rename GIF");

   page.type_text(0, "merry");
   page.press(0);

   assert_eq!(app.send(":jolly:").as_deref(), Some(":jolly:"));
   assert_eq!(app.send(":merry:").as_deref(), Some(GIF));
});

scenario!(spaces_a_name_out_and_leaves_custom_emojis, |app| {
   name(app, "jolly");

   assert_eq!(
      app.send("<:jolly:123> hi:JOLLY:there").as_deref(),
      Some(format!("<:jolly:123> hi {GIF} there").as_str())
   );
});

scenario!(sends_names_as_typed_with_the_switch_off, |app| {
   name(app, "jolly");
   app.setting("replace").switch(false);

   assert_eq!(app.send(":jolly:").as_deref(), Some(":jolly:"));
   assert_eq!(
      app.command("namedgif", "jolly"),
      CommandOutcome::Send(GIF.to_owned())
   );
});

scenario!(forgets_a_gif_deleted_from_the_library, |app| {
   name(app, "jolly");
   assert_eq!(app.command("gifs", ""), CommandOutcome::Nothing);
   assert_eq!(app.page().texts(), [":jolly:"]);

   app.page().press(3);

   assert_eq!(app.page().texts(), [
      "No GIFs yet. Right-click a message with a GIF and pick Name This GIF"
   ]);
   assert_eq!(app.send(":jolly:").as_deref(), Some(":jolly:"));
});
