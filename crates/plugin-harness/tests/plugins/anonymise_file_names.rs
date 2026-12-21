use plugin_harness::scenario;

scenario!(gives_an_upload_ten_random_characters, |app| {
   let names = app.upload(&["holiday-in-rome.png"]);

   let [name] = &names[..] else {
      panic!("one file went up as {names:?}");
   };
   let stem = name.strip_suffix(".png").expect("the extension stays");
   assert_eq!(stem.len(), 10);
   assert!(stem.bytes().all(|byte| byte.is_ascii_alphanumeric()));
});

scenario!(gives_every_upload_the_set_name, |app| {
   app.setting("method").pick("consistent");
   app.setting("prefix").text("up_");

   assert_eq!(app.upload(&["holiday-in-rome.png", "notes.txt"]), [
      "up_image.png",
      "up_image.txt"
   ]);
});

scenario!(keeps_the_random_name_between_1_and_32_long, |app| {
   let length = || app.upload(&["notes"]).concat().len();

   app.setting("randomisedLength").number(4.0);
   assert_eq!(length(), 4);

   app.setting("randomisedLength").number(0.0);
   assert_eq!(length(), 1);

   app.setting("randomisedLength").number(100.0);
   assert_eq!(length(), 32);
});

scenario!(keeps_a_tar_ending_whole, |app| {
   app.setting("method").pick("consistent");

   assert_eq!(app.upload(&["backup.TAR.gz"]), ["image.TAR.gz"]);
});

scenario!(drops_an_ending_that_is_no_file_type, |app| {
   app.setting("method").pick("consistent");

   assert_eq!(
      app.upload(&["README", ".bashrc", "notes.my-ext", "a.abcdefghijklmnopq"]),
      ["image"; 4]
   );
});

scenario!(strips_characters_an_upload_key_cannot_hold, |app| {
   app.setting("method").pick("consistent");
   app.setting("prefix").text("my/pre fix.");
   app.setting("consistent").text("holiday photo!");
   assert_eq!(app.upload(&["a.png"]), ["myprefixholidayphoto.png"]);

   app.setting("prefix").text("");
   app.setting("consistent").text("!!!");
   assert_eq!(app.upload(&["a.png"]), ["image.png"]);
});

scenario!(names_files_by_a_time_that_never_repeats, |app| {
   app.setting("method").pick("timestamp");

   let names = app.upload(&["a.png", "b.png"]);

   let times = names
      .iter()
      .map(|name| {
         name
            .strip_suffix(".png")
            .and_then(|stem| stem.parse::<u64>().ok())
            .unwrap_or_else(|| panic!("{name} is a time and the extension"))
      })
      .collect::<Vec<u64>>();
   assert!(times[0] < times[1], "{names:?}");
});
