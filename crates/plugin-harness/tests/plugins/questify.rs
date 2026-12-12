use plugin_harness::{
   App,
   Banner,
   Read,
   scenario,
};
use serde::{
   Deserialize,
   Serialize,
};

/// What the client gets for its quests, as far as the plugin reads it.
#[derive(Serialize, Deserialize)]
struct Quests {
   quests: Vec<Quest>,
}

#[derive(Clone, Serialize, Deserialize)]
struct Quest {
   id:          String,
   config:      Config,
   user_status: Status,
}

#[derive(Clone, Serialize, Deserialize)]
struct Config {
   messages:       QuestName,
   rewards_config: Rewards,
}

#[derive(Clone, Serialize, Deserialize)]
struct QuestName {
   quest_name: String,
}

#[derive(Clone, Serialize, Deserialize)]
struct Rewards {
   rewards: Vec<Reward>,
}

#[derive(Clone, Serialize, Deserialize)]
struct Reward {
   messages: RewardName,
}

#[derive(Clone, Serialize, Deserialize)]
struct RewardName {
   name: String,
}

#[derive(Clone, Default, Serialize, Deserialize)]
struct Status {
   completed_at: Option<String>,
   claimed_at:   Option<String>,
}

const DONE: &str = "2026-01-02T03:04:05+00:00";

fn quest(id: &str, name: &str, reward: &str) -> Quest {
   Quest {
      id:          id.to_owned(),
      config:      Config {
         messages:       QuestName {
            quest_name: name.to_owned(),
         },
         rewards_config: Rewards {
            rewards: vec![Reward {
               messages: RewardName {
                  name: reward.to_owned(),
               },
            }],
         },
      },
      user_status: Status::default(),
   }
}

/// The ids of the quests the client is left with.
fn load(app: &App, quests: &[Quest]) -> Vec<String> {
   let answer = Quests {
      quests: quests.to_vec(),
   };
   app.reads::<Quests>(Read::Quests, &answer)
      .quests
      .into_iter()
      .map(|quest| quest.id)
      .collect()
}

scenario!(announces_a_quest_that_is_new_since_the_last_look, |app| {
   let first = quest("1", "Play Chess", "Chess Decoration");
   let second = quest("2", "Watch a Trailer", "700 Orbs");

   load(app, std::slice::from_ref(&first));
   assert_eq!(app.banners(), []);

   load(app, &[first, second]);
   assert_eq!(app.banners(), [Banner {
      title: "New quest".to_owned(),
      body:  "Watch a Trailer: 700 Orbs".to_owned(),
   }]);
});

scenario!(announces_a_quest_once_it_is_ready_to_claim, |app| {
   let mut chess = quest("1", "Play Chess", "Chess Decoration");
   load(app, std::slice::from_ref(&chess));

   chess.user_status.completed_at = Some(DONE.to_owned());
   load(app, std::slice::from_ref(&chess));
   load(app, &[chess]);

   assert_eq!(app.banners(), [Banner {
      title: "Quest ready to claim".to_owned(),
      body:  "Play Chess: Chess Decoration".to_owned(),
   }]);
});

scenario!(leaves_claimed_quests_off_the_page_when_set_to, |app| {
   let open = quest("1", "Play Chess", "Chess Decoration");
   let mut claimed = quest("2", "Watch a Trailer", "700 Orbs");
   claimed.user_status.claimed_at = Some(DONE.to_owned());
   let both = [open, claimed];
   assert_eq!(load(app, &both), ["1", "2"]);

   app.setting("hide").pick("claimed");

   assert_eq!(load(app, &both), ["1"]);
});

scenario!(leaves_finished_quests_off_the_page_when_set_to, |app| {
   let open = quest("1", "Play Chess", "Chess Decoration");
   let mut finished = quest("2", "Watch a Trailer", "700 Orbs");
   finished.user_status.completed_at = Some(DONE.to_owned());

   app.setting("hide").pick("completed");

   assert_eq!(load(app, &[open, finished]), ["1"]);
});

scenario!(ignored_quests_are_hidden_and_not_announced, |app| {
   let chess = quest("1", "Play Chess", "Chess Decoration");
   load(app, std::slice::from_ref(&chess));

   app.setting("ignoredQuestIDs").text("2");

   assert_eq!(
      load(app, &[chess, quest("2", "Watch a Trailer", "700 Orbs")]),
      ["1"]
   );
   assert_eq!(app.banners(), []);
});

scenario!(new_quest_notice_can_be_turned_off, |app| {
   load(app, &[quest("1", "Play Chess", "Chess Decoration")]);

   app.setting("notifyNew").switch(false);

   load(app, &[
      quest("1", "Play Chess", "Chess Decoration"),
      quest("2", "Watch a Trailer", "700 Orbs"),
   ]);

   assert_eq!(app.banners(), []);
});

scenario!(ready_notice_can_be_turned_off, |app| {
   let mut chess = quest("1", "Play Chess", "Chess Decoration");
   load(app, std::slice::from_ref(&chess));

   app.setting("notifyReady").switch(false);

   chess.user_status.completed_at = Some(DONE.to_owned());
   load(app, &[chess]);

   assert_eq!(app.banners(), []);
});

scenario!(muting_stops_every_banner, |app| {
   load(app, &[quest("1", "Play Chess", "Chess Decoration")]);

   app.setting("mute").switch(true);

   load(app, &[
      quest("1", "Play Chess", "Chess Decoration"),
      quest("2", "Watch a Trailer", "700 Orbs"),
   ]);

   assert_eq!(app.banners(), []);
});
