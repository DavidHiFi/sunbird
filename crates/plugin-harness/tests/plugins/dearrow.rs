use plugin_harness::{
   App,
   Event,
   Message,
   scenario,
};
use serde::Serialize;

const BRANDING: &str = "https://sponsor.ajay.app/api/branding";
const VIDEO: &str = "https://www.youtube.com/watch?v=dQw4w9WgXcQ";

/// DeArrow's answer for a video, as far as the plugin reads it.
#[derive(Serialize)]
struct Branding<'titles> {
   titles:     &'titles [Title],
   thumbnails: [(); 0],
}

#[derive(Serialize)]
struct Title {
   title:    &'static str,
   original: bool,
   votes:    i64,
   locked:   bool,
}

fn crowd(app: &App, titles: &[Title]) {
   app.web(BRANDING, 200, &Branding {
      titles,
      thumbnails: [],
   });
}

fn crowd_says(app: &App, title: &'static str, votes: i64) {
   crowd(app, &[Title {
      title,
      original: false,
      votes,
      locked: false,
   }]);
}

fn titles_after(app: &App, event: Event, message: &Message) -> Vec<String> {
   let taken = app
      .receive(event, message)
      .expect("Discord takes the message");
   app.edited()
      .unwrap_or(taken)
      .titles()
      .into_iter()
      .map(str::to_owned)
      .collect()
}

fn titles(app: &App) -> Vec<String> {
   let message = Message::new(900).video(VIDEO, "YOU WON'T BELIEVE THIS");
   titles_after(app, Event::MessageCreate, &message)
}

scenario!(retitles_a_video_with_the_crowds_title, |app| {
   crowd_says(app, "A Song From 1987", 12);

   assert_eq!(titles(app), ["A Song From 1987"]);
});

scenario!(keeps_the_title_when_the_crowd_voted_it_down, |app| {
   crowd_says(app, "A Song From 1987", -3);

   assert_eq!(titles(app), ["YOU WON'T BELIEVE THIS"]);
});

scenario!(keeps_the_title_when_switched_off, |app| {
   crowd_says(app, "A Song From 1987", 12);
   app.setting("titles").switch(false);

   assert_eq!(titles(app), ["YOU WON'T BELIEVE THIS"]);
});

scenario!(trusts_a_locked_title_the_crowd_voted_down, |app| {
   crowd(app, &[Title {
      title:    "A Song From 1987",
      original: false,
      votes:    -3,
      locked:   true,
   }]);

   assert_eq!(titles(app), ["A Song From 1987"]);
});

scenario!(passes_over_the_original_title_to_the_next, |app| {
   crowd(app, &[
      Title {
         title:    "YOU WON'T BELIEVE THIS",
         original: true,
         votes:    40,
         locked:   false,
      },
      Title {
         title:    "A Song From 1987",
         original: false,
         votes:    0,
         locked:   false,
      },
   ]);

   assert_eq!(titles(app), ["A Song From 1987"]);
});

scenario!(drops_the_arrow_dearrow_puts_before_a_word, |app| {
   crowd_says(app, ">Never Gonna Give You Up", 5);

   assert_eq!(titles(app), ["Never Gonna Give You Up"]);
});

scenario!(retitles_short_links_and_shorts, |app| {
   crowd_says(app, "A Song From 1987", 12);
   let message = Message::new(900)
      .video("https://youtu.be/dQw4w9WgXcQ?t=5", "CLICK")
      .video("https://youtube.com/shorts/dQw4w9WgXcQ", "WOW");

   assert_eq!(titles_after(app, Event::MessageCreate, &message), [
      "A Song From 1987",
      "A Song From 1987"
   ]);
});

scenario!(retitles_a_video_in_an_edited_message, |app| {
   crowd_says(app, "A Song From 1987", 12);
   let message = Message::new(900).video(VIDEO, "YOU WON'T BELIEVE THIS");

   assert_eq!(titles_after(app, Event::MessageUpdate, &message), [
      "A Song From 1987"
   ]);
});

scenario!(keeps_the_spacing_and_letters_around_an_arrow, |app| {
   crowd_says(app, "Café tips: Give >You more", 5);

   assert_eq!(titles(app), ["Café tips: Give You more"]);
});
