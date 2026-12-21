use std::{
   cell::{
      Cell,
      RefCell,
   },
   collections::{
      BTreeMap,
      HashMap,
   },
};

use exports::sunbird::plugin::ui_handler::Event;
use sunbird::plugin::{
   commands::{
      Branch,
      Command,
      CommandError,
      CommandOption,
      CommandShape,
      DeclareError,
      Invocation,
      OptionKind,
      OptionValue,
      Outcome,
      Subcommand,
      Suggestion,
      declare_command,
      register,
   },
   json::{
      Kind,
      Value,
   },
   log,
   settings,
   storage,
   types::Place,
   ui::{
      Align,
      Choice,
      Component,
      Mounted,
      Node,
      Space,
      Stack,
      Text,
      TextStyle,
      choose,
      insert_composer,
      open_page,
      toast,
   },
};

/// The command that manages the others, named as in the original.
const MANAGE: &str = "tags";
const STORED: &str = "commands";
const LONGEST_NAME: usize = 32;
/// How much of each text `list` shows.
const LISTED_CHARS: usize = 72;
const SENDS: &str = "Sends your saved text";

#[derive(Clone, Copy, PartialEq, Eq, sunbird_sdk::Tag)]
enum Hook {
   Manage,
}

/// Saved commands and pages take tags from here up, one each and never reused
/// while the plugin runs, since `commands-handler.run` names a command only by
/// its tag.
fn next_tag() -> Option<u32> {
   thread_local! { static NEXT: Cell<u32> = const { Cell::new(16) }; }
   NEXT.with(|next| {
      let tag = next.get();
      next.set(tag.checked_add(1)?);
      Some(tag)
   })
}

/// A saved command's name: lowercase letters, digits, `-` and `_`, and not
/// [`MANAGE`].
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
struct Name(String);

impl Name {
   fn parse(typed: &str) -> Result<Self, String> {
      let name = typed.trim().trim_start_matches('/').to_lowercase();
      if name.is_empty() {
         return Err("Name the command, like greet".to_owned());
      }
      if !name.bytes().all(|byte| {
         byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'-' | b'_')
      }) {
         return Err("Names take lowercase letters, digits, - and _ only".to_owned());
      }
      if name.len() > LONGEST_NAME {
         return Err(format!("Names fit in {LONGEST_NAME} characters"));
      }
      if name == MANAGE {
         return Err(format!("/{MANAGE} is this plugin's own command"));
      }
      Ok(Self(name))
   }
}

/// Every saved command's text, by name.
#[derive(Clone, Default)]
struct Snippets(BTreeMap<Name, String>);

impl Snippets {
   /// None unless `raw` reads whole as names and texts, so a partial read never
   /// gets saved over the rest.
   fn decode(raw: &str) -> Option<Self> {
      let object = Value::parse(raw)?;
      if object.kind() != Kind::Object {
         return None;
      }
      let mut length = 2; // The braces.
      let mut snippets = BTreeMap::new();
      for (key, value) in object.entries() {
         let name = Name::parse(&key).ok().filter(|name| name.0 == key)?;
         // Valid names need no escaping, so each key is its length plus quotes
         // and a colon.
         length += usize::from(!snippets.is_empty()) + key.len() + 3 + value.to_text().len();
         snippets.insert(name, value.text()?);
      }
      // entries() creates one host resource per key and can return a partial
      // list.
      (length == object.to_text().len()).then_some(Self(snippets))
   }

   fn save(&self) -> Result<(), String> {
      let named: BTreeMap<String, &String> = self
         .0
         .iter()
         .map(|(name, text)| (name.0.clone(), text))
         .collect();
      storage::set(STORED, &named.to_json()).map_err(|_| "Could not save your commands".to_owned())
   }
}

/// A saved command's slash command, unregistered when dropped.
struct Registered {
   tag:      u32,
   _command: Command,
}

/// Registered commands are kept to the saved ones by [`add`] and [`remove`]
/// alone. A saved one is missing from `registered` only when its name was
/// taken at start.
#[derive(Default)]
struct State {
   snippets:   Snippets,
   registered: HashMap<Name, Registered>,
   _manage:    Option<Command>,
   /// The open page and its root's tag.
   page:       Option<(u32, Mounted)>,
}

thread_local! {
   static STATE: RefCell<State> = RefCell::new(State::default());
}

fn enlist(name: &Name) -> Result<Registered, String> {
   let tag = next_tag().ok_or("No more commands fit until Message Tags restarts")?;
   let command = register(tag, &name.0, SENDS, None).map_err(|err| {
      match err {
         CommandError::Taken => format!("/{} is taken by Discord or another plugin", name.0),
         CommandError::NotOnThisPlatform => "Commands are not available here".to_owned(),
      }
   })?;
   Ok(Registered {
      tag,
      _command: command,
   })
}

/// Saves `text` as `name`'s and registers `/name` when it is not yet, giving
/// back the text it replaced.
fn add(name: Name, text: String) -> Result<Option<String>, String> {
   let fresh = if STATE.with_borrow(|state| state.registered.contains_key(&name)) {
      None
   } else {
      Some(enlist(&name)?)
   };
   STATE.with_borrow_mut(|state| {
      let old = state.snippets.0.insert(name.clone(), text.clone());
      if old.as_ref() != Some(&text)
         && let Err(why) = state.snippets.save()
      {
         match old {
            Some(old) => state.snippets.0.insert(name, old),
            None => state.snippets.0.remove(&name),
         };
         return Err(why);
      }
      if let Some(fresh) = fresh {
         state.registered.insert(name, fresh);
      }
      Ok(old)
   })
}

fn remove(name: &Name) -> Result<(), String> {
   STATE.with_borrow_mut(|state| {
      let text = state.snippets.0.remove(name).ok_or_else(|| missing(name))?;
      if let Err(why) = state.snippets.save() {
         state.snippets.0.insert(name.clone(), text);
         return Err(why);
      }
      state.registered.remove(name);
      Ok(())
   })
}

fn missing(name: &Name) -> String {
   format!("No tag is named /{}", name.0)
}

fn create(name: Name, message: &str) -> String {
   // As in the original, a typed \n starts a new line.
   let text = message.replace("\\n", "\n");
   if text.trim().is_empty() {
      return "Give the command some text to send".to_owned();
   }
   let shown = name.0.clone();
   match add(name, text) {
      Ok(Some(_)) => format!("Replaced the text of /{shown}"),
      Ok(None) => format!("Created /{shown}"),
      Err(why) => why,
   }
}

/// The start of `text` on one line.
fn start(text: &str) -> String {
   let line = text.replace(['\n', '\r'], " ");
   match line.char_indices().nth(LISTED_CHARS) {
      Some((at, _)) => format!("{}...", &line[..at]),
      None => line,
   }
}

fn list() -> Outcome {
   let rows: Vec<(String, String)> = STATE.with_borrow(|state| {
      state
         .snippets
         .0
         .iter()
         .map(|(name, text)| {
            let label = if state.registered.contains_key(name) {
               format!("/{}", name.0)
            } else {
               format!("/{} (name taken, not available)", name.0)
            };
            (label, start(text))
         })
         .collect()
   });
   if rows.is_empty() {
      return Outcome::Reply(format!("No tags yet. Add one with /{MANAGE} create"));
   }
   show("Message Tags", &rows).unwrap_or_else(|| {
      let lines = rows.iter().map(|(label, text)| format!("{label}: {text}"));
      Outcome::Reply(lines.collect::<Vec<_>>().join("\n"))
   })
}

fn preview(name: &Name) -> Outcome {
   let Some(text) = STATE.with_borrow(|state| state.snippets.0.get(name).cloned()) else {
      return Outcome::Reply(missing(name));
   };
   show(&format!("/{}", name.0), &[(String::new(), text.clone())]).unwrap_or(Outcome::Reply(text))
}

fn text_node(value: &str, style: TextStyle) -> Option<Node> {
   Node::create(
      0,
      &Component::Text(Text {
         value: value.to_owned(),
         style,
         color: None,
      }),
   )
   .ok()
}

/// A page of `rows`, each a label over its text, since a toast is gone before
/// a list or a long text can be read.
fn show(title: &str, rows: &[(String, String)]) -> Option<Outcome> {
   let tag = next_tag()?;
   let root = Node::create(
      tag,
      &Component::Column(Stack {
         gap:   Space::Md,
         align: Align::Stretch,
         wrap:  false,
      }),
   )
   .ok()?;
   for (label, text) in rows {
      if !label.is_empty() {
         root.insert(&text_node(label, TextStyle::Label)?, None);
      }
      root.insert(&text_node(text, TextStyle::Body)?, None);
   }
   let page = open_page(title, &root).ok()?;
   STATE.with_borrow_mut(|state| state.page = Some((tag, page)));
   Some(Outcome::None)
}

fn shape() -> CommandShape {
   let name = |description: &str, autocomplete| {
      CommandOption {
         name: "name".to_owned(),
         description: description.to_owned(),
         kind: OptionKind::Text,
         required: true,
         max_length: u32::try_from(LONGEST_NAME).ok(),
         autocomplete,
         ..Default::default()
      }
   };
   let leaf = |name: &str, description: &str, options| {
      Branch::Subcommand(Subcommand {
         name: name.to_owned(),
         description: description.to_owned(),
         options,
      })
   };
   CommandShape::Subcommands(vec![
      leaf("create", "Saves text as a command of its own", vec![
         name("The command's name, like greet", false),
         CommandOption {
            name: "message".to_owned(),
            description: "What it sends. \\n starts a new line".to_owned(),
            kind: OptionKind::Text,
            required: true,
            ..Default::default()
         },
      ]),
      leaf("list", "Lists your commands", Vec::new()),
      leaf("delete", "Deletes one of your commands", vec![name(
         "The command to delete",
         true,
      )]),
      leaf(
         "preview",
         "Shows a command's text without sending it",
         vec![name("The command to show", true)],
      ),
   ])
}

fn text_of<'a>(invocation: &'a Invocation, option: &str) -> Option<&'a str> {
   invocation.arguments.iter().find_map(|argument| {
      match &argument.value {
         OptionValue::Text(text) if argument.name == option => Some(text.as_str()),
         _ => None,
      }
   })
}

/// Lets the user pick a tag and types its text in the message box, where it
/// can still be changed before sending.
async fn pick() {
   let tags: Vec<(String, String)> = STATE.with_borrow(|state| {
      state
         .snippets
         .0
         .iter()
         .map(|(name, text)| (name.0.clone(), text.clone()))
         .collect()
   });
   if tags.is_empty() {
      toast(&format!("No tags yet. Add one with /{MANAGE} create"));
      return;
   }
   let rows = tags
      .iter()
      .map(|(name, _)| {
         Choice {
            label:  format!("/{name}"),
            icon:   None,
            danger: false,
         }
      })
      .collect();
   let Some(index) = choose(Some("Message Tags".to_owned()), None, rows).await else {
      return;
   };
   let Some((_, text)) = usize::try_from(index)
      .ok()
      .and_then(|index| tags.get(index))
   else {
      return;
   };
   if let Err(err) = insert_composer(text) {
      toast(&format!("Could not type the tag: {}", err.name()));
   }
}

/// The shortcut that lists the tags and types the one picked, which the user
/// can change on the plugin's page. Desktop only.
const PICK: &str = "pick";

fn define_pick_shortcut() {
   settings::define_shortcuts(&[settings::Shortcut {
      key:         PICK.to_owned(),
      title:       "Type a tag".to_owned(),
      description: Some(
         "Lists your tags and types the one you pick into the message box".to_owned(),
      ),
      default:     settings::Keys {
         key:   "t".to_owned(),
         ctrl:  true,
         shift: true,
         alt:   false,
      },
   }]);
}

struct MessageTags;

#[sunbird_sdk::plugin(
   grants: [],
   description: "Saves text as tags that /name sends or a shortcut types, managed with /tags",
   version: "0.1.0",
   author: "Bilgi, based on Vencord's MessageTags by V and Luny",
)]
impl Plugin for MessageTags {
   async fn init() -> Result<(), String> {
      let snippets = match storage::get(STORED) {
         None => Snippets::default(),
         Some(raw) => {
            Snippets::decode(&raw)
               .ok_or("Cannot read all saved commands. They were kept as they are")?
         },
      };
      let manage = declare_command(
         Hook::Manage.into(),
         MANAGE,
         "Manages your custom commands",
         None,
         &shape(),
      )
      .inspect_err(|err| {
         let why = match err {
            DeclareError::NotOnThisPlatform => "not on this platform",
            DeclareError::Taken => "taken",
            DeclareError::InvalidParameter(why) => why,
         };
         log::write(
            log::Level::Warn,
            &format!("/{MANAGE} is unavailable ({why})"),
         );
      })
      .ok();
      define_pick_shortcut();
      STATE.with_borrow_mut(|state| {
         state.snippets = snippets.clone();
         state._manage = manage;
      });
      for (name, text) in snippets.0 {
         let shown = name.0.clone();
         if let Err(why) = add(name, text) {
            log::write(log::Level::Warn, &format!("/{shown} is unavailable: {why}"));
         }
      }
      Ok(())
   }

   async fn command(tag: u32, _args: String, _place: Place) -> Outcome {
      STATE
         .with_borrow(|state| {
            let (name, _) = state
               .registered
               .iter()
               .find(|(_, registered)| registered.tag == tag)?;
            state.snippets.0.get(name).cloned()
         })
         .map_or(Outcome::None, Outcome::Send)
   }

   async fn invoked(tag: u32, invocation: Invocation, _place: Place) -> Outcome {
      if Hook::try_from(tag) != Ok(Hook::Manage) {
         return Outcome::None;
      }
      let name = text_of(&invocation, "name").map(Name::parse);
      let reply = match (invocation.path.first().map(String::as_str), name) {
         (Some("list"), _) => return list(),
         (_, Some(Err(why))) => why,
         (Some("create"), Some(Ok(name))) => {
            create(name, text_of(&invocation, "message").unwrap_or_default())
         },
         (Some("delete"), Some(Ok(name))) => {
            match remove(&name) {
               Ok(()) => format!("Deleted /{}", name.0),
               Err(why) => why,
            }
         },
         (Some("preview"), Some(Ok(name))) => return preview(&name),
         _ => return Outcome::None,
      };
      Outcome::Reply(reply)
   }

   /// Saved names for `delete` and `preview`, those starting with what was
   /// typed first.
   async fn option_suggestions(
      _tag: u32,
      _invocation: Invocation,
      _option: String,
      typed: String,
      _place: Place,
   ) -> Vec<Suggestion> {
      let typed = typed.trim().trim_start_matches('/').to_lowercase();
      STATE.with_borrow(|state| {
         let (starting, containing) = state
            .snippets
            .0
            .keys()
            .filter(|name| name.0.contains(&typed))
            .partition::<Vec<_>, _>(|name| name.0.starts_with(&typed));
         starting
            .into_iter()
            .chain(containing)
            .take(25)
            .map(|name| {
               Suggestion {
                  label: format!("/{}", name.0),
                  value: name.0.clone(),
               }
            })
            .collect()
      })
   }

   async fn setting_pressed(key: String) {
      if key == PICK {
         pick().await;
      }
   }

   async fn ui_event(tag: u32, event: Event, _place: Place) {
      if matches!(event, Event::Dismissed) {
         STATE.with_borrow_mut(|state| {
            if state.page.as_ref().is_some_and(|(open, _)| *open == tag) {
               state.page = None;
            }
         });
      }
   }
}
