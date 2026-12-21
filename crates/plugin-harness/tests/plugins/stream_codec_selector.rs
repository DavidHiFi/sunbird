use phoenix_runtime::codecs::{
   Codec,
   select,
};
use plugin_harness::scenario;

const fn codec(name: &'static str, kind: &'static str, priority: u32) -> Codec<'static> {
   Codec {
      name,
      kind,
      encode: None,
      decode: None,
      priority,
   }
}

const OFFER: [Codec<'static>; 4] = [
   codec("H264", "video", 1),
   Codec {
      encode: Some(false),
      decode: Some(true),
      ..codec("VP8", "video", 2)
   },
   codec("AV1", "video", 3),
   codec("opus", "audio", 4),
];

scenario!(selects_encoders_and_restores_settings, |app| {
   assert!(select(&OFFER).is_none());
   app.setting("videoCodec").pick("AV1");
   let forced = select(&OFFER).unwrap();
   assert_eq!((forced[0].index, forced[0].encode), (0, Some(false)));
   assert_eq!(forced[1].index, 1);
   app.setting("fallbackVideoCodec").pick("H264");
   app.setting("audioCodec").pick("opus");
   app.setting("forceCodec").switch(false);
   let selected = select(&OFFER).unwrap();
   let order = selected.iter().map(|pick| pick.index).collect::<Vec<_>>();
   assert_eq!(order, [2, 1, 0, 3]);
   assert_eq!(selected[3].priority, 1000);
   app.restart();
   assert_eq!(select(&OFFER).unwrap(), selected);
   app.setting("videoCodec").pick("auto");
   app.setting("audioCodec").pick("auto");
   assert!(select(&OFFER).is_none());
});

fn picks(offer: &[Codec<'_>]) -> Vec<(usize, u32, Option<bool>)> {
   select(offer)
      .unwrap()
      .into_iter()
      .map(|pick| (pick.index, pick.priority, pick.encode))
      .collect()
}

scenario!(
   sends_the_fallback_when_discord_lacks_the_preferred_codec,
   |app| {
      app.setting("videoCodec").pick("H265");
      app.setting("fallbackVideoCodec").pick("H264");

      assert_eq!(picks(&OFFER), [
         (0, 1000, None),
         (1, 2, Some(false)),
         (2, 3, Some(false)),
         (3, 4, None),
      ]);
   }
);

scenario!(
   sends_g722_and_stops_encoding_opus_without_touching_video,
   |app| {
      app.setting("audioCodec").pick("G722");
      let offer = [
         codec("opus", "audio", 1),
         codec("VP9", "video", 2),
         codec("G722", "audio", 3),
      ];

      assert_eq!(picks(&offer), [
         (0, 1, Some(false)),
         (1, 2, None),
         (2, 1000, None),
      ]);
   }
);
