use std::cell::RefCell;

use sunbird::plugin::tweaks::{
   Held,
   take,
};

#[derive(Clone, Copy, sunbird_sdk::Choice)]
enum Video {
   #[choice(value = "auto", label = "Auto (Discord default)")]
   Auto,
   #[choice(value = "AV1", label = "AV1")]
   Av1,
   #[choice(value = "H265", label = "HEVC (H.265)")]
   H265,
   #[choice(value = "H264", label = "H.264 (AVC)")]
   H264,
   #[choice(value = "VP9", label = "VP9")]
   Vp9,
   #[choice(value = "VP8", label = "VP8")]
   Vp8,
}

#[derive(Clone, Copy, sunbird_sdk::Choice)]
enum Fallback {
   #[choice(value = "none", label = "None")]
   None,
   #[choice(value = "AV1", label = "AV1")]
   Av1,
   #[choice(value = "H265", label = "HEVC (H.265)")]
   H265,
   #[choice(value = "H264", label = "H.264 (AVC)")]
   H264,
   #[choice(value = "VP9", label = "VP9")]
   Vp9,
   #[choice(value = "VP8", label = "VP8")]
   Vp8,
}

#[derive(Clone, Copy, sunbird_sdk::Choice)]
enum Audio {
   #[choice(value = "auto", label = "Auto (Discord default)")]
   Auto,
   #[choice(value = "opus", label = "Opus")]
   Opus,
   #[choice(value = "G722", label = "G.722")]
   G722,
}

#[derive(sunbird_sdk::Settings)]
struct Options {
   #[setting(key = "videoCodec", title = "Preferred video codec", default = Video::Auto)]
   video:    Video,
   #[setting(key = "fallbackVideoCodec", title = "Fallback video codec", default = Fallback::None)]
   fallback: Fallback,
   #[setting(key = "audioCodec", title = "Preferred audio codec", default = Audio::Auto)]
   audio:    Audio,
   #[setting(
      key = "forceCodec",
      title = "Force preferred codecs",
      description = "Limit outgoing codecs to your choices when available. Keep receive-only \
                     codecs.",
      default = true
   )]
   force:    bool,
}

thread_local! {
   static HELD: RefCell<Option<Held>> = const { RefCell::new(None) };
}

impl Options {
   fn apply(self) -> Result<(), String> {
      let name = sunbird_sdk::stream_codecs(
         self.video.as_str(),
         self.fallback.as_str(),
         self.audio.as_str(),
         self.force,
      );
      let held = take(&name)
         .map_err(|err| format!("Stream codec selection unavailable: {}", err.name()))?;
      HELD.set(Some(held));
      Ok(())
   }
}

struct StreamCodecSelector;

#[sunbird_sdk::plugin(
   platform: "desktop",
   settings: Options,
   grants: [],
   description: "Choose preferred video and audio codecs and a fallback video codec for streams",
   version: "1.1.2",
   author: "xx8008",
   enabled: false,
)]
impl Plugin for StreamCodecSelector {
   async fn init() -> Result<(), String> {
      Options::load().apply()
   }

   async fn setting_changed(_key: OptionsKey, options: Options) {
      if let Err(error) = options.apply() {
         HELD.set(None);
         sunbird::plugin::log::write(sunbird::plugin::log::Level::Warn, &error);
      }
   }
}
