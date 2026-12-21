use phoenix_runtime::CommandOutcome;
use plugin_harness::scenario;

scenario!(sends_a_saved_tag_from_its_own_command, |app| {
   drop(app.command("tags", "create greet hello there"));

   assert_eq!(
      app.command("greet", ""),
      CommandOutcome::Send("hello there".to_owned())
   );
   assert_eq!(app.toasts(), ["Created /greet"]);
});

scenario!(starts_a_new_line_at_a_typed_backslash_n, |app| {
   drop(app.command("tags", r"create sig Thanks\nBilgi"));

   assert_eq!(
      app.command("sig", ""),
      CommandOutcome::Send("Thanks\nBilgi".to_owned())
   );
});

scenario!(keeps_its_tags_after_a_restart, |app| {
   drop(app.command("tags", "create greet hello there"));

   app.restart();

   assert_eq!(
      app.command("greet", ""),
      CommandOutcome::Send("hello there".to_owned())
   );
});

scenario!(replaces_a_tags_text_when_created_again, |app| {
   drop(app.command("tags", "create greet hello"));
   drop(app.command("tags", "create GREET bye"));

   assert_eq!(
      app.command("greet", ""),
      CommandOutcome::Send("bye".to_owned())
   );
   assert_eq!(app.toasts(), [
      "Created /greet",
      "Replaced the text of /greet"
   ]);
});

scenario!(deletes_a_tag_and_says_when_none_is_left, |app| {
   drop(app.command("tags", "create greet hello"));
   drop(app.command("tags", "delete greet"));
   drop(app.command("tags", "delete greet"));
   drop(app.command("tags", "list"));

   assert_eq!(app.toasts(), [
      "Created /greet",
      "Deleted /greet",
      "No tag is named /greet",
      "No tags yet. Add one with /tags create",
   ]);
});

scenario!(refuses_a_name_or_text_it_cannot_save, |app| {
   drop(app.command("tags", "create hi! hello"));
   drop(app.command("tags", "create tags hello"));
   drop(app.command("tags", r"create greet \n"));

   assert_eq!(app.toasts(), [
      "Names take lowercase letters, digits, - and _ only",
      "/tags is this plugin's own command",
      "Give the command some text to send",
   ]);
});

scenario!(lists_each_tag_with_the_start_of_its_text, |app| {
   let long = "word ".repeat(20);
   drop(app.command("tags", &format!(r"create long {long}")));
   drop(app.command("tags", r"create greet hello\nthere"));

   drop(app.command("tags", "list"));

   let page = app.page();
   assert_eq!(page.title(), "Message Tags");
   assert_eq!(page.texts(), [
      "/greet",
      "hello there",
      "/long",
      &format!("{}...", &long[..72]),
   ]);
});

scenario!(previews_a_tag_without_sending_it, |app| {
   drop(app.command("tags", "create greet hello there"));

   assert_eq!(
      app.command("tags", "preview greet"),
      CommandOutcome::Nothing
   );

   let page = app.page();
   assert_eq!(page.title(), "/greet");
   assert_eq!(page.texts(), ["hello there"]);
});
