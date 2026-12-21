use phoenix_runtime::Decoration;
use plugin_harness::{
   App,
   Event,
   Message,
   scenario,
};
use serde::Serialize;

const TRANSLATE: &str = "https://translate-pa.googleapis.com/v1/translate";
const LANGUAGES: &str = "https://translate-pa.googleapis.com/v1/supportedLanguages";
const KAGI: &str = "https://translate.kagi.com/api/translate";

/// Google's answer to a translation.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Translated {
   translation:     &'static str,
   source_language: &'static str,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Languages {
   source_languages: [Language; 2],
}

#[derive(Serialize)]
struct Language {
   language: &'static str,
   name:     &'static str,
}

fn google(app: &App, translation: &'static str, source_language: &'static str) {
   app.web(TRANSLATE, 200, &Translated {
      translation,
      source_language,
   });
   app.web(LANGUAGES, 200, &Languages {
      source_languages: [
         Language {
            language: "es",
            name:     "Spanish",
         },
         Language {
            language: "en",
            name:     "English",
         },
      ],
   });
}

/// Kagi's answer to a translation.
#[derive(Serialize)]
struct KagiTranslated {
   translation:       &'static str,
   detected_language: Detected,
}

#[derive(Serialize)]
struct Detected {
   iso:   &'static str,
   label: &'static str,
}

fn kagi(app: &App, status: u16) {
   app.setting("service").pick("kagi");
   app.setting("kagiToken").text("synthetic-token");
   app.web(KAGI, status, &KagiTranslated {
      translation:       "hi there",
      detected_language: Detected {
         iso:   "es",
         label: "Español",
      },
   });
}

fn under(app: &App, message: u64) -> Vec<String> {
   app.decorations(Decoration::MessageContent, message)
      .iter()
      .map(|drawn| drawn.text())
      .collect()
}

scenario!(shows_only_on_a_message_with_text, |app| {
   let row = app.action();
   assert!(row.shown_on(&Message::new(900).saying("hola")));
   assert!(!row.shown_on(&Message::new(901)));
});

scenario!(draws_the_translation_under_the_message, |app| {
   google(app, "hello", "es");

   app.action().press(&Message::new(900).saying("hola"));

   assert_eq!(under(app, 900), ["hello (Spanish)"]);
});

scenario!(says_when_the_message_is_in_the_target_language, |app| {
   google(app, "hello", "en");

   app.action().press(&Message::new(900).saying("hello"));

   assert_eq!(under(app, 900), ["Already in English"]);
});

scenario!(says_when_google_fails, |app| {
   app.web(TRANSLATE, 500, &());

   app.action().press(&Message::new(900).saying("hola"));

   assert_eq!(under(app, 900), ["Translation failed: Google answered 500"]);
});

scenario!(says_already_in_a_regional_variant_of_the_target, |app| {
   google(app, "¡hola!", "es-419");
   app.setting("target").text("es");

   app.action().press(&Message::new(900).saying("hola"));

   assert_eq!(under(app, 900), ["Already in Spanish"]);
});

scenario!(translates_new_messages_in_listed_channels, |app| {
   google(app, "hello", "es");
   app.setting("channels").text("5, 6");

   app.gateway(
      Event::MessageCreate,
      &Message::new(900).in_channel(6).saying("hola"),
   );
   app.gateway(
      Event::MessageCreate,
      &Message::new(901).in_channel(7).saying("hola"),
   );

   assert_eq!(under(app, 900), ["hello (Spanish)"]);
   assert_eq!(under(app, 901), Vec::<String>::new());
});

scenario!(stays_quiet_when_a_listed_channel_fails, |app| {
   app.web(TRANSLATE, 500, &());
   app.setting("channels").text("6");

   app.gateway(
      Event::MessageCreate,
      &Message::new(900).in_channel(6).saying("hola"),
   );

   assert_eq!(under(app, 900), Vec::<String>::new());
});

scenario!(translates_through_kagi_with_a_token, |app| {
   kagi(app, 200);

   app.action().press(&Message::new(900).saying("hola"));

   assert_eq!(under(app, 900), ["hi there (Español)"]);
});

scenario!(says_when_kagi_rejects_the_token, |app| {
   kagi(app, 401);

   app.action().press(&Message::new(900).saying("hola"));

   assert_eq!(under(app, 900), [
      "Translation failed: Kagi rejected the session token"
   ]);
});

scenario!(uses_google_once_kagi_runs_out_of_quota, |app| {
   kagi(app, 429);
   google(app, "hello", "es");

   app.action().press(&Message::new(900).saying("hola"));

   assert_eq!(under(app, 900), ["hello (Spanish)"]);
});

scenario!(uses_google_for_kagi_without_a_token, |app| {
   app.setting("service").pick("kagi");
   google(app, "hello", "es");

   app.action().press(&Message::new(900).saying("hola"));

   assert_eq!(under(app, 900), ["hello (Spanish)"]);
});
