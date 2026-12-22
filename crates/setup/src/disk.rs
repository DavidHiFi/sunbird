//! Writes and removes the setup's own files. Discord's folder is only named
//! in the record. It is never created, changed or deleted.

use std::{
   fs,
   path::{
      Path,
      PathBuf,
   },
};

use crate::decide::{
   Channel,
   Choice,
   Effect,
   Look,
   Verb,
   decide,
   install_folder,
};

/// The record of the last successful install in the install folder.
pub const RECORD: &str = "halocord-setup.txt";
/// The marker Repair puts back when it is missing.
pub const PAYLOAD: &str = "HaloCord.txt";

/// Last install folder, channel and Discord folder. Kept outside the install
/// folder so uninstalling does not forget them.
fn memory_path(local: &Path) -> PathBuf {
   local.join("HaloCordSetup").join("last-folder.txt")
}

#[derive(Clone, Debug, Default)]
pub struct Memory {
   pub install: Option<PathBuf>,
   pub channel: Option<Channel>,
   pub discord: Option<PathBuf>,
}

struct Record {
   channel: Channel,
   discord: PathBuf,
   install: PathBuf,
}

fn one_line(path: &Path) -> Result<String, String> {
   let text = path.to_string_lossy();
   if text.contains('\n') || text.contains('\r') {
      return Err("The folder path cannot contain a line break.".into());
   }
   Ok(text.into_owned())
}

fn record_text(channel: Channel, discord: &Path, install: &Path) -> Result<String, String> {
   Ok(format!(
      "channel={}\ndiscord={}\ninstall={}\n",
      channel.key(),
      one_line(discord)?,
      one_line(install)?,
   ))
}

fn payload_text(record: &str) -> String {
   format!("HaloCord\n{record}")
}

fn parse_pairs(text: &str) -> Vec<(String, String)> {
   text.lines()
      .filter_map(|line| {
         let (key, value) = line.split_once('=')?;
         Some((key.trim().to_ascii_lowercase(), value.trim().to_owned()))
      })
      .collect()
}

fn parse_record(text: &str) -> Result<Record, String> {
   let pairs = parse_pairs(text);
   let value = |key: &str| {
      pairs
         .iter()
         .find(|(name, _)| name == key)
         .map(|(_, value)| value.clone())
   };
   let channel = value("channel")
      .and_then(|name| Channel::parse(&name))
      .ok_or_else(|| "The setup record has no Discord version.".to_owned())?;
   let discord = value("discord")
      .filter(|path| !path.is_empty())
      .map(PathBuf::from)
      .ok_or_else(|| "The setup record has no Discord folder.".to_owned())?;
   let install = value("install")
      .filter(|path| !path.is_empty())
      .map(PathBuf::from)
      .ok_or_else(|| "The setup record has no install folder.".to_owned())?;
   Ok(Record { channel, discord, install })
}

/// What the install folder holds right now.
pub fn inspect(install_dir: &Path) -> Look {
   let Some(text) = fs::read_to_string(install_dir.join(RECORD)).ok() else {
      return Look { install_is_discord: looks_like_discord(install_dir), ..Look::default() };
   };
   let parsed = parse_record(&text);
   let expected = parsed.as_ref().ok().and_then(|record| {
      record_text(record.channel, &record.discord, &record.install)
         .ok()
         .map(|body| payload_text(&body))
   });
   let payload_ok = expected.is_some_and(|body| {
      fs::read_to_string(install_dir.join(PAYLOAD)).is_ok_and(|have| have == body)
   });
   let (recorded_channel, recorded_discord, recorded_install) = match parsed {
      Ok(record) => (Some(record.channel), Some(record.discord), Some(record.install)),
      Err(_) => (None, None, None),
   };
   Look {
      installed: true,
      payload_ok,
      recorded_channel,
      recorded_discord,
      recorded_install,
      install_is_discord: looks_like_discord(install_dir),
   }
}

fn looks_like_discord(path: &Path) -> bool {
   const EXES: [&str; 5] = [
      "Discord.exe",
      "DiscordPTB.exe",
      "DiscordCanary.exe",
      "DiscordDevelopment.exe",
      "Update.exe",
   ];
   EXES.iter().any(|name| path.join(name).is_file())
}

pub fn read_memory(local: &Path) -> Memory {
   let Ok(text) = fs::read_to_string(memory_path(local)) else {
      return Memory::default();
   };
   let pairs = parse_pairs(&text);
   let value = |key: &str| {
      pairs
         .iter()
         .find(|(name, _)| name == key)
         .map(|(_, value)| value.clone())
         .filter(|value| !value.is_empty())
   };
   Memory {
      install: value("install").map(PathBuf::from),
      channel: value("channel").as_deref().and_then(Channel::parse),
      discord: value("discord").map(PathBuf::from),
   }
}

pub fn write_memory(local: &Path, memory: &Memory) -> Result<(), String> {
   let mut text = String::new();
   if let Some(install) = &memory.install {
      text.push_str(&format!("install={}\n", one_line(install)?));
   }
   if let Some(channel) = memory.channel {
      text.push_str(&format!("channel={}\n", channel.key()));
   }
   if let Some(discord) = &memory.discord {
      text.push_str(&format!("discord={}\n", one_line(discord)?));
   }
   let path = memory_path(local);
   if let Some(parent) = path.parent() {
      fs::create_dir_all(parent).map_err(|err| format!("Couldn't remember the folder ({err})."))?;
   }
   fs::write(&path, text).map_err(|err| format!("Couldn't remember the folder ({err})."))
}

fn write_install(choice: &Choice) -> Result<(), String> {
   let record = record_text(choice.channel, &choice.discord_dir, &choice.install_dir)?;
   fs::create_dir_all(&choice.install_dir)
      .map_err(|err| format!("Couldn't create the install folder ({err})."))?;
   fs::write(choice.install_dir.join(RECORD), &record)
      .map_err(|err| format!("Couldn't write the setup record ({err})."))?;
   fs::write(choice.install_dir.join(PAYLOAD), payload_text(&record))
      .map_err(|err| format!("Couldn't write HaloCord's marker ({err})."))?;
   Ok(())
}

fn remove_owned(dir: &Path) -> Result<(), String> {
   for name in [RECORD, PAYLOAD] {
      let path = dir.join(name);
      match fs::remove_file(&path) {
         Ok(()) => {},
         Err(err) if err.kind() == std::io::ErrorKind::NotFound => {},
         Err(err) => return Err(format!("Couldn't remove {} ({err}).", path.display())),
      }
   }
   // Only an empty folder goes. Anything else, including Discord, stays.
   if fs::read_dir(dir).ok().is_some_and(|mut entries| entries.next().is_none()) {
      let _ = fs::remove_dir(dir);
   }
   Ok(())
}

fn message(choice: &Choice) -> String {
   let install = choice.install_dir.display();
   let discord = choice.discord_dir.display();
   let version = choice.channel.label();
   match choice.effect {
      Effect::Write => format!("Installed HaloCord for {version} in {install}. Discord folder is {discord}."),
      Effect::Restore => format!("Repaired HaloCord in {install} for {version}. Discord folder is {discord}."),
      Effect::Already => {
         format!("HaloCord in {install} is already in place for {version}. Discord folder is {discord}.")
      },
      Effect::Remove => {
         format!("Removed HaloCord from {install}. Discord in {discord} was left as it is.")
      },
   }
}

/// Carry out a choice that `decide` already accepted.
pub fn apply(choice: &Choice, local: &Path) -> Result<String, String> {
   match choice.effect {
      Effect::Write | Effect::Restore | Effect::Already => {
         write_install(choice)?;
         write_memory(local, &Memory {
            install: Some(choice.install_dir.clone()),
            channel: Some(choice.channel),
            discord: Some(choice.discord_dir.clone()),
         })?;
      },
      Effect::Remove => remove_owned(&choice.install_dir)?,
   }
   Ok(message(choice))
}

/// Look at the install folder, decide, then do it. Does not open a window
/// and does not start Discord.
pub fn perform(
   verb: Verb,
   channel: Channel,
   custom_discord: Option<&Path>,
   chosen_install: Option<&Path>,
   local: &Path,
) -> Result<String, String> {
   let memory = read_memory(local);
   let install_dir = install_folder(chosen_install, memory.install.as_deref(), local);
   let mut look = inspect(&install_dir);
   look.install_is_discord |= looks_like_discord(&install_dir);
   let choice = decide(
      verb,
      channel,
      custom_discord,
      Some(&install_dir),
      memory.install.as_deref(),
      local,
      &look,
   )?;
   apply(&choice, local)
}

/// The same decision as `perform`, without writing.
pub fn plan(
   verb: Verb,
   channel: Channel,
   custom_discord: Option<&Path>,
   chosen_install: Option<&Path>,
   local: &Path,
) -> Result<Choice, String> {
   let memory = read_memory(local);
   let install_dir = install_folder(chosen_install, memory.install.as_deref(), local);
   let mut look = inspect(&install_dir);
   look.install_is_discord |= looks_like_discord(&install_dir);
   decide(
      verb,
      channel,
      custom_discord,
      Some(&install_dir),
      memory.install.as_deref(),
      local,
      &look,
   )
}

#[cfg(test)]
mod tests {
   use super::{
      PAYLOAD,
      RECORD,
      inspect,
      perform,
      plan,
      read_memory,
   };
   use crate::decide::{
      Channel,
      Effect,
      Verb,
   };
   use std::{
      fs,
      path::PathBuf,
      sync::atomic::{
         AtomicU64,
         Ordering,
      },
      time::{
         SystemTime,
         UNIX_EPOCH,
      },
   };

   static TICK: AtomicU64 = AtomicU64::new(0);

   fn scratch(name: &str) -> PathBuf {
      let n = TICK.fetch_add(1, Ordering::Relaxed);
      let nanos = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
      let dir = std::env::temp_dir().join(format!("halocord-setup-{name}-{nanos}-{n}"));
      let _ = fs::remove_dir_all(&dir);
      fs::create_dir_all(&dir).unwrap();
      dir
   }

   #[test]
   fn install_remembers_the_folder_and_leaves_discord_alone() {
      let root = scratch("install");
      let local = root.join("local");
      let discord = local.join("Discord");
      fs::create_dir_all(&discord).unwrap();
      fs::write(discord.join("Discord.exe"), "keep").unwrap();
      let install = root.join("chosen");
      let message = perform(Verb::Install, Channel::Stable, None, Some(&install), &local).unwrap();
      assert!(message.contains("Stable"), "{message}");
      assert!(install.join(RECORD).is_file());
      assert!(install.join(PAYLOAD).is_file());
      assert_eq!(fs::read(discord.join("Discord.exe")).unwrap(), b"keep");
      let memory = read_memory(&local);
      assert_eq!(memory.install.as_deref(), Some(install.as_path()));
      assert_eq!(memory.channel, Some(Channel::Stable));
      let _ = fs::remove_dir_all(&root);
   }

   #[test]
   fn a_later_run_uses_the_remembered_folder() {
      let root = scratch("memory");
      let local = root.join("local");
      let install = root.join("remembered");
      perform(Verb::Install, Channel::Ptb, None, Some(&install), &local).unwrap();
      let choice = plan(Verb::Repair, Channel::Ptb, None, None, &local).unwrap();
      assert_eq!(choice.install_dir, install);
      assert_eq!(choice.discord_dir, local.join("DiscordPTB"));
      assert_eq!(choice.effect, Effect::Already);
      let _ = fs::remove_dir_all(&root);
   }

   #[test]
   fn repair_puts_a_missing_marker_back_and_uninstall_keeps_everything_else() {
      let root = scratch("repair");
      let local = root.join("local");
      let discord = local.join("DiscordCanary");
      fs::create_dir_all(&discord).unwrap();
      fs::write(discord.join("DiscordCanary.exe"), "client").unwrap();
      let install = root.join("app");
      fs::create_dir_all(&install).unwrap();
      fs::write(install.join("keep.txt"), "mine").unwrap();
      perform(Verb::Install, Channel::Canary, None, Some(&install), &local).unwrap();
      fs::remove_file(install.join(PAYLOAD)).unwrap();
      assert!(!inspect(&install).payload_ok);
      let repaired = perform(Verb::Repair, Channel::Canary, None, Some(&install), &local).unwrap();
      assert!(repaired.contains("Repaired"), "{repaired}");
      assert!(install.join(PAYLOAD).is_file());
      assert_eq!(fs::read(discord.join("DiscordCanary.exe")).unwrap(), b"client");

      let removed = perform(Verb::Uninstall, Channel::Canary, None, Some(&install), &local).unwrap();
      assert!(removed.contains("left as it is"), "{removed}");
      assert!(!install.join(RECORD).exists());
      assert!(!install.join(PAYLOAD).exists());
      assert_eq!(fs::read_to_string(install.join("keep.txt")).unwrap(), "mine");
      assert!(install.is_dir());
      assert_eq!(fs::read(discord.join("DiscordCanary.exe")).unwrap(), b"client");
      assert!(read_memory(&local).install.is_some(), "uninstall keeps the last folder");
      let _ = fs::remove_dir_all(&root);
   }

   #[test]
   fn repair_switches_to_the_version_they_picked() {
      let root = scratch("switch");
      let local = root.join("local");
      let install = root.join("app");
      perform(Verb::Install, Channel::Stable, None, Some(&install), &local).unwrap();
      let choice = plan(Verb::Repair, Channel::Folder, Some(&root.join("portable")), Some(&install), &local)
         .unwrap();
      assert_eq!(choice.effect, Effect::Restore);
      assert_eq!(choice.discord_dir, root.join("portable"));
      let _ = fs::remove_dir_all(&root);
   }

   #[test]
   fn a_plan_does_not_create_the_install_folder() {
      let root = scratch("plan");
      let local = root.join("local");
      let install = root.join("not-yet");
      let choice = plan(Verb::Install, Channel::Stable, None, Some(&install), &local).unwrap();
      assert_eq!(choice.effect, Effect::Write);
      assert!(!install.exists());
      assert!(plan(Verb::Uninstall, Channel::Stable, None, Some(&install), &local).is_err());
      assert!(!install.exists());
      let _ = fs::remove_dir_all(&root);
   }

   #[test]
   fn install_refuses_a_folder_that_holds_discord() {
      let root = scratch("guard");
      let local = root.join("local");
      let install = root.join("custom");
      fs::create_dir_all(&install).unwrap();
      fs::write(install.join("Discord.exe"), "nope").unwrap();
      let err = perform(Verb::Install, Channel::Stable, None, Some(&install), &local).unwrap_err();
      assert!(err.contains("Discord"), "{err}");
      assert!(install.join("Discord.exe").is_file());
      assert!(!install.join(RECORD).exists());
      let _ = fs::remove_dir_all(&root);
   }
}
