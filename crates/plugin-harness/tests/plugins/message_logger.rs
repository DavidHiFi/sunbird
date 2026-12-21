use phoenix_runtime::Decoration;
use plugin_harness::{
   App,
   Event,
   Message,
   scenario,
};

/// What the logger draws under message `id`, wherever this client takes it.
fn under(app: &App, id: u64) -> Vec<String> {
   [Decoration::MessageContentMarkup, Decoration::MessageContent]
      .into_iter()
      .flat_map(|spot| app.decorations(spot, id))
      .map(|rendered| rendered.text())
      .collect()
}

scenario!(keeps_a_message_a_placeholder_reuses_the_id_of, |app| {
   assert!(app.receive(Event::MessageCreate, &Message::new(900).saying("secret")).is_some());

   let placeholder = Message::new(901).saying("** **").nonce(900).silent();
   assert!(app.receive(Event::MessageCreate, &placeholder).is_none());
   assert!(app.receive(Event::MessageDelete, &Message::new(901)).is_none());
   let _ = app.receive(Event::MessageDelete, &Message::new(900));

   assert!(under(app, 900).iter().any(|text| text.starts_with("Silently deleted")));
   assert!(app.toasts().iter().any(|toast| toast.contains("silent delete")));
});

scenario!(drops_a_placeholder_for_a_message_it_never_saw, |app| {
   // A 2018 snowflake, long before the send.
   let placeholder = Message::new(901).saying("*_~`").nonce(100_000_000_000 << 22).silent();
   assert!(app.receive(Event::MessageCreate, &placeholder).is_none());
});

scenario!(keeps_ordinary_and_switched_off_sends, |app| {
   assert!(app.receive(Event::MessageCreate, &Message::new(900).saying("secret")).is_some());
   // Text after a stale nonce is a real message, not a placeholder.
   let old = Message::new(902).saying("hi").nonce(100_000_000_000 << 22).silent();
   assert!(app.receive(Event::MessageCreate, &old).is_some());

   app.setting("blockSilent").switch(false);
   let placeholder = Message::new(901).saying("** **").nonce(900).silent();
   assert!(app.receive(Event::MessageCreate, &placeholder).is_some());
   let _ = app.receive(Event::MessageDelete, &Message::new(900));
   assert!(under(app, 900).iter().all(|text| !text.starts_with("Silently")));
});
