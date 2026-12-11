<#
.SYNOPSIS
Merges upstream Sunbird into this fork, rebuilds phoenix.dll and installs it.

.DESCRIPTION
Keeps the fork's own work (stereo voice and anything else on the branch) together with
sunbird-tools/sunbird main, by a merge so the fork's published history never changes. The new
phoenix.dll is installed for the next Discord start; a running Discord keeps the copy it
already loaded. The old DLL and version.txt are kept as .bak-<stamp> beside them (newest
three; older ones move to _old\).

Sunbird's launcher replaces phoenix.dll on start when auto update is on, or when version.txt
names a build of the other channel than launcher.conf's channel= (a channel switch). So the
script switches auto update off and builds for the channel launcher.conf selects: on the
prerelease channel the build's version ends in -pre.<run>, and version.txt records the
installed build's own version, so the launcher keeps this build on either channel.

.PARAMETER Channel
stable or prerelease. Defaults to launcher.conf's channel=, else stable.

When web\discord.json pins a newer Discord than the one installed, the pinned package is
downloaded, checked and staged the way Sunbird's own updater does it, after the current app
folder is copied to -WorkDir. -Restart then quits Discord, re-applies the local steps in
%LOCALAPPDATA%\HaloCord\post-update.txt while it is closed, and starts it again through the
Sunbird launcher, which swaps the staged Discord in. Nothing opens a console window.

.PARAMETER ToPin
Discord newer than the pin (an update Sunbird's hooks aren't checked against yet) is left alone
unless this is given. With it, the pinned build is staged in the launcher's manual slot, which
the launcher swaps in over the newer one on the next start. The newer app folder is copied to
-WorkDir first.

.PARAMETER StageFrom
A saved Discord app folder to install instead of the pin, for a build newer than Sunbird's pin
once the fork's hooks are checked against it. The current app folder is copied to -WorkDir first,
and a build newer than the pin turns hold_discord_at_pin off in launcher.conf.

.EXAMPLE
.\scripts\halocord-update.ps1 -ToPin -Restart -WorkDir "D:\Agent Work\sunbird-rollback"
.\scripts\halocord-update.ps1 -StageFrom "D:\Agent Work\sunbird-rollback\discord-app-2.0.101368" -Restart
.\scripts\halocord-update.ps1 -Restart   # the whole update: Discord, merge, build, install, restart
.\scripts\halocord-update.ps1            # same, but the change waits for the next Discord start
.\scripts\halocord-update.ps1 -NoRebase  # build and install the branch as it is (no merge)
.\scripts\halocord-update.ps1 -Rollback  # put the newest phoenix.dll backup back
#>
[CmdletBinding()]
param(
   [switch]$NoRebase,
   [switch]$NoInstall,
   [switch]$NoDiscord,
   [switch]$Restart,
   [switch]$DebugShell,
   [switch]$Rollback,
   [switch]$ToPin,
   [string]$StageFrom = "",
   [ValidateSet("", "stable", "prerelease")]
   [string]$Channel = "",
   [string]$Upstream = "upstream",
   [string]$Base = "main",
   [string]$TargetDir = $(if ($env:HALOCORD_TARGET) { $env:HALOCORD_TARGET } else { "" }),
   [string]$WorkDir = $(if ($env:HALOCORD_WORK) { $env:HALOCORD_WORK } else { [IO.Path]::GetTempPath() }),
   [int]$MinFreeGB = 100,
   [string]$Toolchain = "stable-x86_64-pc-windows-msvc"
)
$ErrorActionPreference = "Stop"
$repo = Split-Path -Parent $PSScriptRoot
$install = Join-Path $env:LOCALAPPDATA "Sunbird"
$dll = Join-Path $install "phoenix.dll"
$conf = Join-Path $env:LOCALAPPDATA "DiscordPhoenix\sunbird\launcher.conf"
$app = Join-Path $env:LOCALAPPDATA "DiscordPhoenix\app"
# The client's name follows its channel: Discord.exe up to package 2.0.2, then
# DiscordDevelopment.exe, and DiscordCanary.exe on the canary channel.
$names = "Discord.exe", "DiscordDevelopment.exe", "DiscordCanary.exe"
function Find-Client([string]$dir) {
   foreach ($name in $names) {
      $path = Join-Path $dir $name
      if (Test-Path -LiteralPath $path) { return $path }
   }
   return $null
}
$stamp = Get-Date -Format "yyyyMMdd-HHmm"

function Save-Backup([string]$path) {
   if (-not (Test-Path -LiteralPath $path)) { return }
   Copy-Item -LiteralPath $path "$path.bak-$stamp" -Force
   $dir = Split-Path -Parent $path
   $name = Split-Path -Leaf $path
   $old = @(Get-ChildItem -LiteralPath $dir -Filter "$name.bak-*" | Sort-Object Name -Descending | Select-Object -Skip 3)
   if ($old.Count -gt 0) {
      $keep = Join-Path $dir "_old"
      New-Item -ItemType Directory -Force $keep | Out-Null
      $old | Move-Item -Destination $keep -Force
   }
}

function Set-Dll([string]$from) {
   # A running Discord holds phoenix.dll open; Windows still lets it be renamed.
   if (Test-Path -LiteralPath $dll) {
      $aside = "$dll.old"
      Remove-Item -LiteralPath $aside -Force -ErrorAction SilentlyContinue
      Rename-Item -LiteralPath $dll (Split-Path -Leaf $aside)
   }
   Copy-Item -LiteralPath $from $dll -Force
   Set-Stamp
}

# version.txt tells the launcher which build is installed and so which channel it belongs to
# (a -pre.<run> version is a prerelease). It must match the DLL, or the next start swaps in the
# site's loader for launcher.conf's channel.
function Set-Stamp {
   $bytes = [IO.File]::ReadAllBytes($dll)
   $text = [Text.Encoding]::ASCII.GetString($bytes)
   $found = [regex]::Match($text, 'phoenix-version:([\w.-]+);')
   if (-not $found.Success) { throw "$dll has no phoenix-version marker" }
   $stamp = Join-Path $install "version.txt"
   $version = $found.Groups[1].Value
   if ((Test-Path -LiteralPath $stamp) -and ((Get-Content -LiteralPath $stamp -Raw).Trim() -eq $version)) { return }
   Save-Backup $stamp
   [IO.File]::WriteAllText($stamp, $version, [Text.UTF8Encoding]::new($false))
   Write-Host "version.txt: $version"
}

function Get-Channel {
   if ($Channel) { return $Channel }
   if (Test-Path -LiteralPath $conf) {
      $line = Get-Content -LiteralPath $conf -Encoding utf8 | Where-Object { $_ -match '^\s*channel\s*=' } | Select-Object -Last 1
      if ($line -and ($line -split '=', 2)[1].Trim() -eq "prerelease") { return "prerelease" }
   }
   return "stable"
}

function Set-ConfValue([string]$key, [string]$value) {
   if (-not (Test-Path -LiteralPath $conf)) { return }
   $text = [IO.File]::ReadAllText($conf, [Text.UTF8Encoding]::new($false))
   if ($text -match "(?m)^$key=$value\s*$") { return }
   Save-Backup $conf
   if ($text -match "(?m)^$key=") {
      $text = $text -replace "(?m)^$key=.*$", "$key=$value"
   } else {
      $text = $text.TrimEnd() + "`n$key=$value`n"
   }
   [IO.File]::WriteAllText($conf, $text, [Text.UTF8Encoding]::new($false))
   Write-Host "launcher.conf: $key=$value"
}

function Disable-AutoUpdate { Set-ConfValue "auto_update" "false" }

# Stages a saved Discord app folder (such as one Save-AppCopy made) in the launcher's manual slot,
# which the launcher swaps in on the next start whatever its version. A build newer than the pin
# also turns "Keep Discord on Sunbird's build" off, or the Updater would hold it back again.
function Save-StagedApp([string]$from) {
   $exe = Find-Client $from
   if (-not $exe) { throw "$from has no Discord program" }
   $version = (Get-Item -LiteralPath $exe).VersionInfo.FileVersion
   $staging = Join-Path $env:LOCALAPPDATA "Sunbird\discord"
   $ready = Join-Path $staging "manual"
   $size = (Get-ChildItem -LiteralPath $from -Recurse -File | Measure-Object Length -Sum).Sum
   $drive = [IO.DriveInfo]::new([IO.Path]::GetPathRoot($staging))
   if ($drive.AvailableFreeSpace - $size -lt 20GB) { throw "$($drive.Name) is too full to stage Discord $version." }
   New-Item -ItemType Directory -Force $staging | Out-Null
   Remove-Item -LiteralPath $ready -Recurse -Force -ErrorAction SilentlyContinue
   Copy-Item -LiteralPath $from $ready -Recurse -Force
   [IO.File]::WriteAllText((Join-Path $staging "manual.label"), "Discord $version", [Text.UTF8Encoding]::new($false))
   $pins = Get-Content -LiteralPath (Join-Path $repo "web\discord.json") -Raw | ConvertFrom-Json
   if ([version]$version -gt [version]$pins.distros.'windows-x86_64'.version) {
      Set-ConfValue "hold_discord_at_pin" "false"
   }
   Write-Host "Staged Discord $version from $from; the next start installs it."
}

# Local steps to re-apply after an update (shortcut icons, plugin choices). One command per
# line in post-update.txt: a program path, then its arguments. Blank lines and # comments are
# skipped. Each runs with no window and must finish within two minutes.
function Invoke-PostUpdate {
   $list = Join-Path $env:LOCALAPPDATA "HaloCord\post-update.txt"
   if (-not (Test-Path -LiteralPath $list)) { return }
   foreach ($line in Get-Content -LiteralPath $list -Encoding utf8) {
      $line = $line.Trim()
      if (-not $line -or $line.StartsWith("#")) { continue }
      $parts = @([regex]::Matches($line, '"([^"]*)"|(\S+)') |
         ForEach-Object { if ($_.Groups[1].Success) { $_.Groups[1].Value } else { $_.Groups[2].Value } })
      $info = [Diagnostics.ProcessStartInfo]::new($parts[0])
      foreach ($arg in @($parts | Select-Object -Skip 1)) { $info.ArgumentList.Add($arg) }
      $info.UseShellExecute = $false
      $info.CreateNoWindow = $true
      $info.RedirectStandardOutput = $true
      $info.RedirectStandardError = $true
      $proc = [Diagnostics.Process]::Start($info)
      $out = $proc.StandardOutput.ReadToEndAsync()
      $err = $proc.StandardError.ReadToEndAsync()
      if (-not $proc.WaitForExit(120000)) {
         $proc.Kill($true)
         Write-Warning "post-update: timed out: $line"
         continue
      }
      $text = ($out.Result + $err.Result).Trim()
      Write-Host "post-update: $line -> exit $($proc.ExitCode)$(if ($text) { ": $text" })"
   }
}

# Stages the Discord build web/discord.json pins, as Sunbird's own Updater does: the package is
# Discord's, checked against the pinned size and SHA-256, and its files/ unpacked into
# %LOCALAPPDATA%\Sunbird\discord\<version>. The launcher swaps it into Discord's folder on the
# next start. Returns the staged folder, or $null when Discord already runs the pin.
function Save-DiscordPin {
   $pins = Get-Content -LiteralPath (Join-Path $repo "web\discord.json") -Raw | ConvertFrom-Json
   $distro = $pins.distros.'windows-x86_64'
   $exe = Find-Client $app
   $have = if ($exe) { (Get-Item -LiteralPath $exe).VersionInfo.FileVersion } else { "" }
   $newer = $have -and ([version]$have -gt [version]$distro.version)
   if ($have -and ([version]$have -eq [version]$distro.version)) {
      Write-Host "Discord $have already runs the pinned build $($distro.version)."
      return $null
   }
   if ($newer -and -not $ToPin) {
      Write-Warning "Discord $have is newer than the pinned build $($distro.version); pass -ToPin to go back to it."
      return $null
   }
   if ($distro.url -notmatch '^https://[a-z0-9.]+\.discordapp\.net/.*/win/x64/') { throw "discord.json has an unexpected URL" }
   $staging = Join-Path $env:LOCALAPPDATA "Sunbird\discord"
   # The launcher never swaps an older build over a newer one, except from its manual slot.
   $ready = Join-Path $staging $(if ($newer) { "manual" } else { $distro.version })
   if (Find-Client $ready) { return $ready }
   Assert-Room $WorkDir ($distro.size * 4)
   $package = Join-Path $WorkDir "discord-$($distro.version).distro"
   $partial = Join-Path $staging "$($distro.version).partial"
   if (-not ((Test-Path -LiteralPath $package) -and (Get-Item -LiteralPath $package).Length -eq $distro.size)) {
      Write-Host "Downloading Discord $($distro.version) ($([math]::Round($distro.size / 1MB)) MB)"
      curl.exe --fail --silent --show-error --location --retry 3 --output $package $distro.url
      if ($LASTEXITCODE -ne 0) { throw "Discord's package didn't download (curl exit $LASTEXITCODE)" }
   }
   if ((Get-Item -LiteralPath $package).Length -ne $distro.size) { throw "Discord's package has the wrong size" }
   $hash = (Get-FileHash -LiteralPath $package -Algorithm SHA256).Hash
   if ($hash -ne $distro.sha256) { throw "Discord's package doesn't match the pinned SHA-256" }
   Remove-Item -LiteralPath $partial -Recurse -Force -ErrorAction SilentlyContinue
   $stream = [IO.File]::OpenRead($package)
   try {
      $brotli = [IO.Compression.BrotliStream]::new($stream, [IO.Compression.CompressionMode]::Decompress)
      $tar = [Formats.Tar.TarReader]::new($brotli)
      while ($null -ne ($entry = $tar.GetNextEntry())) {
         if ($entry.EntryType -notin "RegularFile", "V7RegularFile") { continue }
         $name = $entry.Name -replace '\\', '/'
         if (-not $name.StartsWith("files/")) { continue }
         $rel = $name.Substring(6)
         if (-not $rel -or ($rel.Split('/') | Where-Object { $_ -in "", ".", ".." })) { continue }
         $dest = Join-Path $partial ($rel -replace '/', '\')
         New-Item -ItemType Directory -Force (Split-Path -Parent $dest) | Out-Null
         $entry.ExtractToFile($dest, $true)
      }
   } finally {
      $stream.Dispose()
   }
   if (-not (Find-Client $partial)) { throw "The package had no Discord program" }
   Remove-Item -LiteralPath $ready -Recurse -Force -ErrorAction SilentlyContinue
   Rename-Item -LiteralPath $partial (Split-Path -Leaf $ready)
   if ($newer) {
      [IO.File]::WriteAllText((Join-Path $staging "manual.label"), "Discord $($distro.version) (pinned)", [Text.UTF8Encoding]::new($false))
   }
   Remove-Item -LiteralPath $package -Force
   Write-Host "Staged Discord $($distro.version); the next start installs it."
   return $ready
}

function Assert-Room([string]$dir, [long]$bytes) {
   $drive = [IO.DriveInfo]::new([IO.Path]::GetPathRoot([IO.Path]::GetFullPath($dir)))
   if ($drive.AvailableFreeSpace - $bytes -lt $MinFreeGB * 1GB) {
      throw "$($drive.Name) would drop under $MinFreeGB GB free; free some space or pass -WorkDir."
   }
}

# Copies Discord's current app folder to -WorkDir before a new Discord is swapped in, so
# -Rollback-style recovery is a folder copy back (see the note in notes\).
function Save-AppCopy {
   $version = (Get-Item -LiteralPath (Find-Client $app)).VersionInfo.FileVersion
   $dest = Join-Path $WorkDir "discord-app-$version"
   if (Find-Client $dest) { return $dest }
   $size = (Get-ChildItem -LiteralPath $app -Recurse -File | Measure-Object Length -Sum).Sum
   Assert-Room $WorkDir $size
   Copy-Item -LiteralPath $app $dest -Recurse -Force
   Write-Host "Copied Discord $version ($([math]::Round($size / 1MB)) MB) to $dest"
   return $dest
}

# Sunbird's own restart: quit Discord, then start the launcher, which swaps in a staged
# Discord and injects the installed phoenix.dll. The local steps run while Discord is closed
# so it cannot write plugins.json over them.
function Restart-Discord {
   $running = @(Get-Process -ErrorAction SilentlyContinue |
      Where-Object { $_.Path -and $_.Path.StartsWith("$app\", [StringComparison]::OrdinalIgnoreCase) })
   foreach ($proc in $running) { $proc.Kill($true) }
   foreach ($proc in $running) { [void]$proc.WaitForExit(15000) }
   Invoke-PostUpdate
   # Explorer starts the launcher, so Discord gets the user's own environment and not this
   # shell's. The debug shell switch therefore lives in the user's environment.
   if ($DebugShell -and [Environment]::GetEnvironmentVariable("SUNBIRD_DEVTOOLS", "User") -ne "1") {
      [Environment]::SetEnvironmentVariable("SUNBIRD_DEVTOOLS", "1", "User")
   }
   Start-Process explorer.exe -ArgumentList "`"$(Join-Path $install 'sunbird.exe')`""
   Write-Host "Restarted Discord through the Sunbird launcher."
}

if ($Rollback) {
   $last = Get-ChildItem -LiteralPath $install -Filter "phoenix.dll.bak-*" | Sort-Object Name -Descending | Select-Object -First 1
   if (-not $last) { throw "No phoenix.dll backup in $install" }
   Set-Dll $last.FullName
   Write-Host "Restored $($last.Name). Takes effect on the next Discord start."
   exit 0
}

Push-Location $repo
try {
   New-Item -ItemType Directory -Force $WorkDir | Out-Null
   if ($StageFrom) {
      [void](Save-AppCopy)
      Save-StagedApp $StageFrom
   } elseif (-not $NoDiscord -and (Save-DiscordPin)) { [void](Save-AppCopy) }

   if (-not $NoRebase) {
      if (git status --porcelain --untracked-files=no) { throw "The working tree has changes; commit or stash them first." }
      git fetch $Upstream $Base
      if ($LASTEXITCODE -ne 0) { throw "git fetch $Upstream failed" }
      git merge --no-edit "$Upstream/$Base"
      if ($LASTEXITCODE -ne 0) {
         git merge --abort
         throw "The merge of $Upstream/$Base hit a conflict and was undone. Resolve it by hand."
      }
   }

   $env:RUSTFLAGS = "-C target-feature=+crt-static"
   # The build's version carries its channel (crates/runtime/build.rs): a prerelease build ends
   # in -pre.<run>, so the launcher on the prerelease channel keeps it.
   if ((Get-Channel) -eq "prerelease") {
      if (-not $env:SUNBIRD_PRERELEASE) { $env:SUNBIRD_PRERELEASE = Get-Date -Format "yyMMddHHmm" }
   } else {
      Remove-Item Env:SUNBIRD_PRERELEASE -ErrorAction SilentlyContinue
   }
   # sunhook-sys builds ShadowHook with clang-cl.
   $llvm = "C:\Program Files\LLVM\bin"
   if (-not (Get-Command clang-cl -ErrorAction SilentlyContinue) -and (Test-Path -LiteralPath $llvm)) {
      $env:PATH = "$llvm;$env:PATH"
   }
   if ($TargetDir) { $env:CARGO_TARGET_DIR = $TargetDir }
   $target = if ($env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR } else { Join-Path $repo "target" }
   $build = @("cargo", "+$Toolchain", "build", "--release", "-p", "phoenix-loader")
   $gate = "H:\System Configuration\agent-tools\LoadGate\heavy.py"
   if (Test-Path -LiteralPath $gate) {
      python $gate run --reason "halocord-update: release phoenix.dll" --wait 3000 --priority below -- @build
   } else {
      & $build[0] $build[1..($build.Count - 1)]
   }
   if ($LASTEXITCODE -eq 75) { throw "The load gate had no free slot, so nothing was built. Run it again later." }
   if ($LASTEXITCODE -ne 0) { throw "The build failed (exit $LASTEXITCODE)." }
   $built = Join-Path $target "release\phoenix.dll"
   if (-not (Test-Path -LiteralPath $built)) { throw "No phoenix.dll at $built" }

   if (-not $NoInstall) {
      Save-Backup $dll
      Set-Dll $built
      Disable-AutoUpdate
      $head = git rev-parse --short HEAD
      Write-Host "Installed phoenix.dll from $head."
      if ($Restart) {
         Restart-Discord
      } else {
         Write-Host "It takes effect on the next Discord start."
         Invoke-PostUpdate
      }
   }
} finally {
   Pop-Location
}
