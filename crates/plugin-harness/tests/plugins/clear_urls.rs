use plugin_harness::{
   Event,
   Message,
   scenario,
};

scenario!(strips_trackers_every_site_uses, |app| {
   assert_eq!(
      app.send("https://example.com/post?utm_source=mail&id=3")
         .as_deref(),
      Some("https://example.com/post?id=3")
   );
});

scenario!(strips_a_share_id_only_where_it_tracks, |app| {
   assert_eq!(
      app.send("https://x.com/sunbird/status/1?s=20&t=abc")
         .as_deref(),
      Some("https://x.com/sunbird/status/1")
   );
   assert_eq!(
      app.send("https://youtu.be/abc?t=42&si=xyz").as_deref(),
      Some("https://youtu.be/abc?t=42")
   );
});

scenario!(keeps_a_link_with_nothing_to_strip, |app| {
   assert_eq!(
      app.send("see https://example.com/post?id=3").as_deref(),
      Some("see https://example.com/post?id=3")
   );
});

scenario!(strips_trackers_from_a_message_someone_else_sent, |app| {
   let message = Message::new(900).saying("https://example.com/post?utm_source=mail&id=3");

   let shown = app
      .receive(Event::MessageCreate, &message)
      .expect("Discord takes the message");

   assert_eq!(shown.content(), "https://example.com/post?id=3");
});

scenario!(strips_every_parameter_from_a_post_on_x, |app| {
   assert_eq!(
      app.send("https://x.com/sunbird/status/1?brand_new_tracker=1")
         .as_deref(),
      Some("https://x.com/sunbird/status/1")
   );
});

scenario!(strips_amazon_trackers_on_a_country_domain, |app| {
   assert_eq!(
      app.send("https://www.amazon.co.uk/dp/B01?tag=abc&keywords=lamp&linkCode=x")
         .as_deref(),
      Some("https://www.amazon.co.uk/dp/B01?keywords=lamp")
   );
});

scenario!(keeps_the_punctuation_around_a_link, |app| {
   assert_eq!(
      app.send("read https://example.com/a?id=1&fbclid=2, then **https://example.com/b?gclid=3**.")
         .as_deref(),
      Some("read https://example.com/a?id=1, then **https://example.com/b**.")
   );
});

scenario!(strips_an_escaped_tracker_and_keeps_the_fragment, |app| {
   assert_eq!(
      app.send("https://example.com/a?utm%5Fsource=x&si=1#part")
         .as_deref(),
      Some("https://example.com/a?si=1#part")
   );
});

scenario!(strips_trackers_from_an_edited_message, |app| {
   let message = Message::new(900).saying("https://example.com/post?gclid=3&id=3");

   let shown = app
      .receive(Event::MessageUpdate, &message)
      .expect("Discord takes the message");

   assert_eq!(shown.content(), "https://example.com/post?id=3");
});

scenario!(cuts_the_ref_segment_off_an_amazon_link, |app| {
   assert_eq!(
      app.send("https://www.amazon.de/dp/B000000000/ref=sr_1_1?keywords=cable&qid=7")
         .as_deref(),
      Some("https://www.amazon.de/dp/B000000000?keywords=cable")
   );
});

scenario!(strips_a_tracker_from_a_link_in_parentheses, |app| {
   assert_eq!(
      app.send("(https://en.wikipedia.org/wiki/Rust_(language)?utm_source=x)")
         .as_deref(),
      Some("(https://en.wikipedia.org/wiki/Rust_(language))")
   );
});
