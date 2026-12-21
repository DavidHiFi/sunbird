# Desktop Phoenix dev loop on Windows, the nushell twin of `dev.ps1 -Desktop`: build the loader
# and injector, copy plugins to Phoenix's home, restart Discord through the injector, and talk to
# the debug shell. `nu scripts/dev.nu help` lists the commands.

const SHELL = "http://127.0.0.1:4242"

def root [] { $env.FILE_PWD | path dirname }
def target [] { $env.CARGO_TARGET_DIR? | default (root | path join target) }

# Whether `dir` holds Phoenix's executable. Electron Discord shares its names but keeps its media
# engine under modules, and Squirrel's stub sits beside Update.exe.
def is-phoenix [dir: string] {
   let marked = ($dir | path join discord_media.exe | path exists) or ($dir | path join discord-packaging.json | path exists)
   $marked and not ($dir | path join Update.exe | path exists)
}

# The Discord Phoenix the injector starts, picked as it does: SUNBIRD_DISCORD, else the install the
# launcher saved, else the official installer's, else the newest build of a Discord Stable, PTB or
# Canary install. A channel install keeps its data, and with it Sunbird's home, in <channel>\phoenix.
def phoenix [] {
   let local = $env.LOCALAPPDATA
   let saved = $local | path join Sunbird discord.txt
   let dirs = if ($env.SUNBIRD_DISCORD? | default "") != "" {
      [$env.SUNBIRD_DISCORD]
   } else {
      let found = if ($saved | path exists) { [(open --raw $saved | str trim)] } else { [] }
      $found | append ([DiscordPhoenix Discord DiscordPTB DiscordCanary] | each {|d| $local | path join $d })
   }
   for dir in ($dirs | where {|d| $d != "" }) {
      mut app = [($dir | path join app) $dir] | where {|d| is-phoenix $d } | get -o 0
      if $app == null and ($dir | path join Update.exe | path exists) {
         $app = ls $dir
         | where {|e| $e.type == dir and ($e.name | path basename) =~ '^phoenix-\d+(\.\d+){1,3}$' and (is-phoenix $e.name) }
         | sort-by {|e| $e.name | path basename | str substring 8.. | split row . | each { fill -a r -c 0 -w 10 } | str join . }
         | reverse
         | get -o 0.name
      }
      if $app == null { continue }
      let root = $app | path dirname
      let channel = ($app | path basename | str starts-with phoenix-) and ($root | path join Update.exe | path exists)
      return {
         app: $app
         home: (if $channel { $root | path join phoenix sunbird } else { $local | path join DiscordPhoenix sunbird })
         # Any build of a channel install, so a Discord still running an older build stops too, and
         # Electron Discord beside it keeps running.
         under: (if $channel { $root | path join phoenix- } else { $"($app)\\" })
         # The channel install rather than its build, so the injector starts the newest. None for the
         # official install, which injectors from before --discord start anyway.
         discord: (if $channel { $root } else if $app != ($local | path join DiscordPhoenix app) { $app })
      }
   }
   error make {msg: "no Discord Phoenix install found, set SUNBIRD_DISCORD to the folder it is installed in"}
}

def home [] { phoenix | get home }

def esbuild [] {
   let found = [
      ($env.ESBUILD? | default "")
      ($env.APPDATA | path join npm node_modules wrangler node_modules @esbuild win32-x64 esbuild.exe)
      ($env.APPDATA | path join npm node_modules esbuild esbuild.exe)
      (which esbuild | get -o 0.path | default "")
   ] | where {|p| $p != "" and ($p | path exists) }
   if ($found | is-empty) { error make {msg: "esbuild not found, set $env.ESBUILD"} }
   $found | first
}

# Desktop's shell is always on and wants the per-start token it writes beside its plugins.
def headers [] {
   let file = home | path join debug-shell-token
   if ($file | path exists) { {X-Sunbird-Token: (open --raw $file | str trim)} } else { {} }
}

def matching [filter?: string] {
   if $filter == null { "" } else { $"?match=($filter | url encode)" }
}

def stop-phoenix [phoenix: record] {
   # Regular Discord shares these names, so only kill the ones running from this install.
   ps -l
   | where name in [Discord.exe DiscordDevelopment.exe DiscordCanary.exe DiscordPTB.exe] and ($it.command | str contains -i $phoenix.under)
   | each {|p| kill -f $p.pid }
   | ignore
   sleep 500ms
}

def launch [profile: string] {
   let phoenix = phoenix
   stop-phoenix $phoenix
   let out = target | path join $profile
   let discord = if $phoenix.discord == null { [] } else { [--discord $phoenix.discord] }
   # The debug shell otherwise waits for DevTools to open, and the commands below need it.
   with-env {SUNBIRD_DEVTOOLS: "1"} {
      ^($out | path join phoenix-inject.exe) ...$discord ($out | path join phoenix.dll)
   }
}

def build [profile: string] {
   let tools = target | path dirname | path join wintools
   # Git's MinGW dlltool writes raw-dylib import libraries its ld cannot link, so take dlltool
   # from the toolchain, with the `as` it runs from its own directory.
   if not ($tools | path join as.exe | path exists) {
      mkdir $tools
      let sysroot = ^rustup run stable-x86_64-pc-windows-gnu rustc --print sysroot | str trim
      cp ($sysroot | path join lib rustlib x86_64-pc-windows-gnu bin self-contained dlltool.exe) $tools
      cp (which as | get 0.path) $tools
   }
   mut path = $env.PATH | prepend $tools
   # Git's gcc builds QuickJS and SQLite. Newer Git for Windows keeps gcc's libiconv and
   # libwinpthread only beside cc1, so gcc.exe fails to start (0xc0000135) without that folder.
   let mingw = 'C:\Program Files\Git\mingw64'
   if (which gcc | is-empty) and ($mingw | path join bin gcc.exe | path exists) {
      $path = $path | append ($mingw | path join bin)
      let cc1 = $mingw | path join libexec gcc x86_64-w64-mingw32
      if ($cc1 | path exists) { $path = $path | append (ls $cc1 | where type == dir | get name) }
   }
   # A running Phoenix maps the DLL, so cargo can't replace it, but Windows lets a mapped file
   # be renamed.
   let dll = target | path join $profile phoenix.dll
   if ($dll | path exists) {
      rm -f $"($dll).old"
      try { mv -f $dll $"($dll).old" }
   }

   print $"Building phoenix-loader and phoenix-inject \(windows, profile=($profile))..."
   with-env {PATH: $path, CARGO_TARGET_DIR: (target)} {
      ^cargo +stable-x86_64-pc-windows-gnu build -p phoenix-loader -p phoenix-inject --profile $profile
   }
}

# The bundler runs esbuild, and wasm-opt for wasm plugins, which may sit in the build folder.
def --wrapped bundle [...args: string] {
   let bin = target | path dirname | path join bin
   let path = if ($bin | path exists) { $env.PATH | prepend $bin } else { $env.PATH }
   with-env {ESBUILD: (esbuild), PATH: $path} { ^node web/tools/bundle-plugins.ts ...$args }
}

def copy-plugins [] {
   bundle
   let dir = home | path join plugins
   mkdir $dir
   open web/plugins/index.json
   | where name != example
   | each {|p| glob $"web/plugins/($p.name).{js,wasm}" | each {|f| cp -f $f $dir } }
   | ignore
}

# Build dev-fast, copy plugins and restart Desktop Phoenix.
def main [
   --release      # build the release profile
   --skip-build   # only rebundle and copy plugins
   --no-launch    # leave Discord running
] {
   cd (root)
   let profile = if $release { "release" } else { "dev-fast" }
   if not $skip_build { build $profile }
   copy-plugins
   if not $no_launch { launch $profile }
}

# Restart Desktop Phoenix with the last build.
def "main launch" [--release] {
   launch (if $release { "release" } else { "dev-fast" })
}

# Print the runtime's console.
def "main logs" [] { http get -r -H (headers) $"($SHELL)/logs" }

# Patch health as reported by the runtime.
def "main health" [] { http get -H (headers) $"($SHELL)/health" }

# Run JavaScript in the runtime.
def "main eval" [js: string] { http post -r -H (headers) -t text/plain $"($SHELL)/eval" $js }

# Gateway events, Discord API requests and native hook hits.
def "main events" [filter?: string] { http get -H (headers) $"($SHELL)/events(matching $filter)" }

# Empty the debug shell's ring buffers before a repro.
def "main clear" [] { http post -H (headers) $"($SHELL)/clear" "" }

# Bundle one plugin and reload it in the running Phoenix.
def "main hot-reload" [plugin: string] {
   cd (root)
   let rust = $"plugins/($plugin)/Cargo.toml" | path exists
   if not $rust and not ($"plugins/($plugin)/src/index.ts" | path exists) {
      error make {msg: $"no plugin named ($plugin)"}
   }
   let tmp = $nu.temp-dir | path join phoenix-hot
   let file = $tmp | path join (if $rust { $"($plugin).wasm" } else { $"($plugin).js" })
   bundle --out $tmp $plugin
   let type = if $rust { "application/wasm" } else { "text/javascript; charset=utf-8" }
   let resp = http put -H (headers) -t $type $"($SHELL)/plugins/($plugin)" (open --raw $file)
   rm -f $file
   print $"Hot-reloaded ($plugin): ($resp | to json -r)"
}

# Delete launcher.conf so the first-launch modal shows again.
def "main reset" [] {
   let conf = home | path join launcher.conf
   rm -f $conf
   print $"Removed ($conf)"
}

# Host unit tests for the codec, desktop UI and wire crates.
def "main test" [] {
   cd (root)
   with-env {CARGO_TARGET_DIR: (target)} {
      ^cargo +stable-x86_64-pc-windows-gnu test -p phoenix-ui-mobile -p phoenix-ui-desktop -p phoenix-wire
   }
}
