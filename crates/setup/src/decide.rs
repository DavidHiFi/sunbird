//! Which Discord folder and install folder Install, Repair and Uninstall use.
//! Nothing here reads or writes a file.

use std::path::{
   Path,
   PathBuf,
};

/// Discord Stable, PTB, Canary, or a folder the person picked.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Channel {
   Stable,
   Ptb,
   Canary,
   Folder,
}

impl Channel {
   /// `stable`, `ptb`, `canary`, or `folder`.
   pub fn parse(name: &str) -> Option<Self> {
      match name.trim().to_ascii_lowercase().as_str() {
         "stable" => Some(Self::Stable),
         "ptb" => Some(Self::Ptb),
         "canary" => Some(Self::Canary),
         "folder" | "custom" => Some(Self::Folder),
         _ => None,
      }
   }

   pub fn label(self) -> &'static str {
      match self {
         Self::Stable => "Stable",
         Self::Ptb => "PTB",
         Self::Canary => "Canary",
         Self::Folder => "Folder",
      }
   }

   pub fn key(self) -> &'static str {
      match self {
         Self::Stable => "stable",
         Self::Ptb => "ptb",
         Self::Canary => "canary",
         Self::Folder => "folder",
      }
   }
}

/// The three things the window can do.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Verb {
   Install,
   Repair,
   Uninstall,
}

impl Verb {
   pub fn parse(name: &str) -> Option<Self> {
      match name.trim().to_ascii_lowercase().as_str() {
         "install" => Some(Self::Install),
         "repair" => Some(Self::Repair),
         "uninstall" => Some(Self::Uninstall),
         _ => None,
      }
   }

   pub fn key(self) -> &'static str {
      match self {
         Self::Install => "install",
         Self::Repair => "repair",
         Self::Uninstall => "uninstall",
      }
   }
}

/// What applying a choice does to the install folder.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Effect {
   /// Write the setup record for the first time, or replace it.
   Write,
   /// The record or its marker file is missing or out of date. Write them again.
   Restore,
   /// The record already matches. Leave the same bytes in place.
   Already,
   /// Delete only the setup's own files. Leave Discord where it is.
   Remove,
}

impl Effect {
   pub fn key(self) -> &'static str {
      match self {
         Self::Write => "write",
         Self::Restore => "restore",
         Self::Already => "already",
         Self::Remove => "remove",
      }
   }
}

/// What is already in the install folder. The disk layer fills this in.
#[derive(Clone, Debug, Default)]
pub struct Look {
   pub installed:       bool,
   pub payload_ok:      bool,
   pub recorded_channel: Option<Channel>,
   pub recorded_discord: Option<PathBuf>,
   pub recorded_install: Option<PathBuf>,
   /// The folder is a Discord install, or its name is one of Discord's.
   pub install_is_discord: bool,
}

/// The folders and the effect a button settled on.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Choice {
   pub verb:        Verb,
   pub channel:     Channel,
   pub discord_dir: PathBuf,
   pub install_dir: PathBuf,
   pub effect:      Effect,
}

impl Choice {
   /// One line for a dry run. Paths are the ones the button would use.
   pub fn describe(&self) -> String {
      format!(
         "{} {} discord={} install={} {}",
         self.verb.key(),
         self.channel.key(),
         self.discord_dir.display(),
         self.install_dir.display(),
         self.effect.key(),
      )
   }
}

/// `%LOCALAPPDATA%\HaloCord` when nobody has picked a folder yet.
pub fn default_install(local: &Path) -> PathBuf {
   local.join("HaloCord")
}

/// Stable, PTB and Canary live under `local`. A picked folder is required for
/// `Channel::Folder`.
pub fn discord_folder(channel: Channel, local: &Path, custom: Option<&Path>) -> Result<PathBuf, String> {
   match channel {
      Channel::Stable => Ok(local.join("Discord")),
      Channel::Ptb => Ok(local.join("DiscordPTB")),
      Channel::Canary => Ok(local.join("DiscordCanary")),
      Channel::Folder => custom
         .filter(|path| !path.as_os_str().is_empty())
         .map(Path::to_path_buf)
         .ok_or_else(|| "Pick a Discord folder.".to_owned()),
   }
}

/// The folder they typed, else the one remembered from last time, else the default.
pub fn install_folder(chosen: Option<&Path>, remembered: Option<&Path>, local: &Path) -> PathBuf {
   let usable = |path: &Path| !path.as_os_str().is_empty();
   chosen
      .filter(|path| usable(path))
      .or_else(|| remembered.filter(|path| usable(path)))
      .map(Path::to_path_buf)
      .unwrap_or_else(|| default_install(local))
}

fn folded(path: &Path) -> Vec<String> {
   path.components()
      .map(|part| part.as_os_str().to_string_lossy().to_ascii_lowercase())
      .collect()
}

pub fn same_dir(a: &Path, b: &Path) -> bool {
   folded(a) == folded(b)
}

fn ancestor(parent: &Path, child: &Path) -> bool {
   let parent = folded(parent);
   let child = folded(child);
   child.len() > parent.len() && child.starts_with(&parent)
}

fn reserved_name(path: &Path) -> bool {
   matches!(
      path.file_name()
         .and_then(|name| name.to_str())
         .map(|name| name.to_ascii_lowercase())
         .as_deref(),
      Some("discord" | "discordptb" | "discordcanary" | "discorddevelopment" | "discordphoenix")
   )
}

/// Settle one button. `chosen_install` is what the box says right now.
/// `remembered` is the last install folder. Neither has to exist yet.
pub fn decide(
   verb: Verb,
   channel: Channel,
   custom_discord: Option<&Path>,
   chosen_install: Option<&Path>,
   remembered: Option<&Path>,
   local: &Path,
   look: &Look,
) -> Result<Choice, String> {
   let discord_dir = discord_folder(channel, local, custom_discord)?;
   let install_dir = install_folder(chosen_install, remembered, local);
   if install_dir.as_os_str().is_empty() {
      return Err("Pick an install folder.".into());
   }
   if look.install_is_discord
      || reserved_name(&install_dir)
      || same_dir(&install_dir, &discord_dir)
      || ancestor(&install_dir, &discord_dir)
   {
      return Err(
         "That install folder is Discord, or it holds Discord. Pick a different folder.".into(),
      );
   }
   let effect = match verb {
      Verb::Install => Effect::Write,
      Verb::Repair | Verb::Uninstall if !look.installed => {
         return Err("Nothing is installed in that folder.".into());
      },
      Verb::Uninstall => Effect::Remove,
      Verb::Repair => {
         let same = look.payload_ok
            && look.recorded_channel == Some(channel)
            && look
               .recorded_discord
               .as_deref()
               .is_some_and(|path| same_dir(path, &discord_dir))
            && look
               .recorded_install
               .as_deref()
               .is_some_and(|path| same_dir(path, &install_dir));
         if same { Effect::Already } else { Effect::Restore }
      },
   };
   Ok(Choice { verb, channel, discord_dir, install_dir, effect })
}

#[cfg(test)]
mod tests {
   use super::{
      Channel,
      Effect,
      Look,
      Verb,
      decide,
      default_install,
      discord_folder,
      install_folder,
      same_dir,
   };
   use std::path::Path;

   fn local() -> &'static Path {
      Path::new(r"C:\Users\owner\AppData\Local")
   }

   fn look() -> Look {
      Look::default()
   }

   #[test]
   fn stable_ptb_and_canary_have_their_own_folders() {
      let root = local();
      assert_eq!(discord_folder(Channel::Stable, root, None).unwrap(), root.join("Discord"));
      assert_eq!(discord_folder(Channel::Ptb, root, None).unwrap(), root.join("DiscordPTB"));
      assert_eq!(
         discord_folder(Channel::Canary, root, None).unwrap(),
         root.join("DiscordCanary")
      );
   }

   #[test]
   fn a_picked_folder_is_required_and_used() {
      let root = local();
      assert!(discord_folder(Channel::Folder, root, None).is_err());
      assert!(discord_folder(Channel::Folder, root, Some(Path::new(""))).is_err());
      let picked = Path::new(r"D:\Games\MyDiscord");
      assert_eq!(discord_folder(Channel::Folder, root, Some(picked)).unwrap(), picked);
   }

   #[test]
   fn the_install_folder_falls_back_to_the_remembered_one() {
      let root = local();
      let chosen = Path::new(r"D:\HaloCord");
      let remembered = Path::new(r"E:\Last");
      assert_eq!(install_folder(Some(chosen), Some(remembered), root), chosen);
      assert_eq!(install_folder(None, Some(remembered), root), remembered);
      assert_eq!(install_folder(Some(Path::new("")), Some(remembered), root), remembered);
      assert_eq!(install_folder(None, None, root), default_install(root));
   }

   #[test]
   fn install_repair_and_uninstall_pick_their_effects() {
      let root = local();
      let install = default_install(root);
      let fresh = decide(Verb::Install, Channel::Stable, None, Some(&install), None, root, &look()).unwrap();
      assert_eq!(fresh.effect, Effect::Write);
      assert_eq!(fresh.discord_dir, root.join("Discord"));

      let mut damaged = look();
      damaged.installed = true;
      let repair = decide(Verb::Repair, Channel::Canary, None, Some(&install), None, root, &damaged).unwrap();
      assert_eq!(repair.effect, Effect::Restore);
      assert_eq!(repair.discord_dir, root.join("DiscordCanary"));

      let mut whole = damaged.clone();
      whole.payload_ok = true;
      whole.recorded_channel = Some(Channel::Canary);
      whole.recorded_discord = Some(root.join("DiscordCanary"));
      whole.recorded_install = Some(install.clone());
      let again = decide(Verb::Repair, Channel::Canary, None, Some(&install), None, root, &whole).unwrap();
      assert_eq!(again.effect, Effect::Already);

      let remove = decide(Verb::Uninstall, Channel::Ptb, None, Some(&install), None, root, &damaged).unwrap();
      assert_eq!(remove.effect, Effect::Remove);
      assert_eq!(remove.discord_dir, root.join("DiscordPTB"));
   }

   #[test]
   fn repair_and_uninstall_refuse_an_empty_folder() {
      let root = local();
      let install = default_install(root);
      assert!(decide(Verb::Repair, Channel::Stable, None, Some(&install), None, root, &look()).is_err());
      assert!(decide(Verb::Uninstall, Channel::Stable, None, Some(&install), None, root, &look()).is_err());
   }

   #[test]
   fn the_install_folder_cannot_be_discord() {
      let root = local();
      let discord = root.join("Discord");
      let err = decide(Verb::Install, Channel::Stable, None, Some(&discord), None, root, &look()).unwrap_err();
      assert!(err.contains("Discord"), "{err}");

      let mut named = look();
      named.install_is_discord = true;
      let other = root.join("HaloCord");
      assert!(decide(Verb::Install, Channel::Ptb, None, Some(&other), None, root, &named).is_err());
   }

   #[test]
   fn the_same_folder_ignores_case_and_a_trailing_slash() {
      assert!(same_dir(Path::new(r"C:\Discord"), Path::new(r"c:\discord")));
      assert!(same_dir(Path::new(r"C:\Discord"), Path::new(r"C:\Discord\")));
   }
}
