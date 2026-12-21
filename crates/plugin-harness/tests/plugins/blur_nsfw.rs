use plugin_harness::{
   Change,
   Event,
   Message,
   scenario,
};

fn post(channel: u64) -> Message {
   Message::new(900)
      .in_channel(channel)
      .file("photo.png")
      .file("clip.mp4")
      .file("notes.txt")
}

scenario!(spoilers_media_in_an_age_restricted_channel, |app| {
   app.change(Change::AgeRestricted { channel: 500 });

   let shown = app
      .receive(Event::MessageCreate, &post(500))
      .expect("Discord takes the message");

   assert_eq!(shown.spoilered(), ["photo.png", "clip.mp4"]);
});

scenario!(leaves_other_channels_alone, |app| {
   app.change(Change::AgeRestricted { channel: 500 });

   let shown = app
      .receive(Event::MessageCreate, &post(501))
      .expect("Discord takes the message");

   assert_eq!(shown.spoilered(), [""; 0]);
});

scenario!(leaves_the_kinds_that_are_switched_off, |app| {
   app.change(Change::AgeRestricted { channel: 500 });
   app.setting("blurVideos").switch(false);

   let shown = app
      .receive(Event::MessageCreate, &post(500))
      .expect("Discord takes the message");

   assert_eq!(shown.spoilered(), ["photo.png"]);
});

scenario!(spoilers_gifs_unless_switched_off, |app| {
   app.change(Change::AgeRestricted { channel: 500 });
   let message = post(500).file("party.gif");

   let blurred = app
      .receive(Event::MessageCreate, &message)
      .expect("Discord takes the message");
   assert_eq!(blurred.spoilered(), ["photo.png", "clip.mp4", "party.gif"]);

   app.setting("blurGifs").switch(false);
   let shown = app
      .receive(Event::MessageCreate, &message)
      .expect("Discord takes the message");
   assert_eq!(shown.spoilered(), ["photo.png", "clip.mp4"]);
});

scenario!(leaves_images_with_blur_images_off, |app| {
   app.change(Change::AgeRestricted { channel: 500 });
   app.setting("blurImages").switch(false);

   let shown = app
      .receive(Event::MessageCreate, &post(500))
      .expect("Discord takes the message");

   assert_eq!(shown.spoilered(), ["clip.mp4"]);
});

scenario!(leaves_the_accounts_own_media_when_set_to, |app| {
   app.change(Change::AgeRestricted { channel: 500 });
   app.setting("ignoreOwnMessages").switch(true);

   let own = app
      .receive(Event::MessageCreate, &post(500).by(app.me()))
      .expect("Discord takes the message");
   let theirs = app
      .receive(Event::MessageCreate, &post(500))
      .expect("Discord takes the message");

   assert_eq!(own.spoilered(), [""; 0]);
   assert_eq!(theirs.spoilered(), ["photo.png", "clip.mp4"]);
});

scenario!(hides_a_video_link_behind_a_spoiler, |app| {
   const LINK: &str = "https://example.com/clip.mp4";
   app.change(Change::AgeRestricted { channel: 500 });
   let message = Message::new(900)
      .in_channel(500)
      .saying(&format!("look {LINK}"))
      .video(LINK, "clip");

   let shown = app
      .receive(Event::MessageCreate, &message)
      .expect("Discord takes the message");

   assert_eq!(shown.content(), format!("look || {LINK} ||"));
});

scenario!(spoilers_media_in_an_edited_message, |app| {
   app.change(Change::AgeRestricted { channel: 500 });

   let shown = app
      .receive(Event::MessageUpdate, &post(500))
      .expect("Discord takes the message");

   assert_eq!(shown.spoilered(), ["photo.png", "clip.mp4"]);
});
