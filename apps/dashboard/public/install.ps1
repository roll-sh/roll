# Install the roll CLI (`roll.exe`) on Windows from the GitHub releases of roll-sh/roll:
#
#   irm https://roll.sh/install.ps1 | iex
#
# It picks the build for this CPU (x86_64 or ARM64), checks it against the release's SHA256SUMS,
# and puts `roll.exe` in %LOCALAPPDATA%\Programs\roll (on the user's PATH). For the machine (a
# server, or the local agent as a service: `roll secrets agent --install-service`), run it from an
# administrator's PowerShell with -System, or ROLL_INSTALL_SCOPE=machine:
#
#   & ([scriptblock]::Create((irm https://roll.sh/install.ps1))) -System
#
# That installs into %ProgramFiles%\roll and adds it to the machine's PATH.
#
# "Connect your computer" in the dashboard gives it an install code (rli_…, good once for 15 minutes):
#
#   $env:ROLL_AGENT_CODE="rli_…"; irm https://roll.sh/install.ps1 | iex
#
# roll's agent runs on Linux and macOS, so on Windows it runs in WSL: the code goes to install.sh
# there, in WSL's environment (WSLENV), never on a command line, and install.sh installs roll,
# connects and keeps the agent running as a systemd user service. A per-user Scheduled Task at logon
# keeps that WSL distribution running, so the agent comes back after a restart. With no WSL it says
# how to get it, and installs nothing.
#
# Settings (environment):
#   ROLL_VERSION        a release tag (`cli-v0.2.0`) or version (`0.2.0`); default: the newest cli-v* release
#                       that isn't a prerelease or a draft (a prerelease installs only when named here)
#   ROLL_INSTALL_DIR    where to put roll.exe (default: as above)
#   ROLL_INSTALL_SCOPE  `user` (default) or `machine` (as -System)
#   ROLL_RELEASES       where releases are downloaded from (default: https://github.com/roll-sh/roll/releases)
#   ROLL_RELEASES_API   where the list of releases is read from (default: GitHub's API for roll-sh/roll); with
#                       ROLL_VERSION and a mirror in ROLL_RELEASES, it's read only when this is set
#   ROLL_AGENT_CODE     an install code: connect this computer through WSL, as above
#   ROLL_API_URL        with ROLL_AGENT_CODE: the roll to connect to
#   ROLL_INSTALL_ORIGIN with ROLL_AGENT_CODE: where install.sh is served (default: https://roll.sh)
#   ROLL_VERIFY         auto (default): also check the download's build provenance with
#                       `gh attestation verify` when gh is installed and logged in; attestation:
#                       refuse to install without that check; checksum: SHA256SUMS only
# SHA256SUMS comes from the same release, so it catches a broken download, not a replaced release:
# the attestation, signed by the release workflow and kept by GitHub outside the release, does.
param([switch]$System)

$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
# Windows PowerShell 5.1 may still default to TLS 1.0.
[Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12

$Repo = 'roll-sh/roll'
$Releases = if ($env:ROLL_RELEASES) { $env:ROLL_RELEASES.TrimEnd('/') } else { "https://github.com/$Repo/releases" }
$Api = if ($env:ROLL_RELEASES_API) { $env:ROLL_RELEASES_API.TrimEnd('/') } else { "https://api.github.com/repos/$Repo/releases" }

function Say($msg) { [Console]::Error.WriteLine("roll: $msg") }
function Die($msg) { Say $msg; exit 1 }

if ($env:ROLL_AGENT_CODE) {
    $code = $env:ROLL_AGENT_CODE.Trim()
    if (-not $code.StartsWith('rli_')) { Die 'ROLL_AGENT_CODE isn''t an install code (rli_...)' }
    if (-not (Get-Command wsl.exe -ErrorAction SilentlyContinue)) {
        Die 'roll''s agent runs on Linux and macOS; on Windows it runs in WSL. Install WSL (wsl --install, then restart) and run this command again'
    }
    & wsl.exe -e true *> $null
    if ($LASTEXITCODE -ne 0) { Die 'WSL has no Linux distribution yet: run  wsl --install  (then restart) and run this command again' }
    $origin = if ($env:ROLL_INSTALL_ORIGIN) { $env:ROLL_INSTALL_ORIGIN.TrimEnd('/') } else { 'https://roll.sh' }
    $env:ROLL_AGENT_CODE = $code
    $env:ROLL_INSTALL_SH = "$origin/install.sh"
    $share = @('ROLL_AGENT_CODE/u', 'ROLL_INSTALL_SH/u')
    if ($env:ROLL_API_URL) { $share += 'ROLL_API_URL/u' }
    $env:WSLENV = (@($env:WSLENV) + $share | Where-Object { $_ }) -join ':'
    Say 'roll''s agent runs in WSL on Windows: installing roll there and connecting it'
    & wsl.exe -e sh -c '(curl -fsSL "$ROLL_INSTALL_SH" || wget -qO- "$ROLL_INSTALL_SH") | sh'
    $ok = $LASTEXITCODE -eq 0
    Remove-Item Env:ROLL_AGENT_CODE -ErrorAction SilentlyContinue
    if (-not $ok) {
        Die 'it didn''t finish in WSL (above). If the background service failed, turn systemd on in WSL (/etc/wsl.conf: [boot] then systemd=true; then wsl --shutdown) and run this command again with a fresh code'
    }
    # WSL stops a distribution nothing uses: a task at logon keeps this one (and its agent) running.
    $distro = (& wsl.exe -e sh -c 'printf %s "$WSL_DISTRO_NAME"')
    $task = 'roll agent (WSL)'
    try {
        $action = New-ScheduledTaskAction -Execute 'conhost.exe' -Argument "--headless wsl.exe -d `"$distro`" -e sh -c `"exec sleep infinity`""
        $trigger = New-ScheduledTaskTrigger -AtLogOn -User "$env:USERDOMAIN\$env:USERNAME"
        $settings = New-ScheduledTaskSettingsSet -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries -ExecutionTimeLimit ([TimeSpan]::Zero)
        Register-ScheduledTask -TaskName $task -Action $action -Trigger $trigger -Settings $settings -Force | Out-Null
        Start-ScheduledTask -TaskName $task
        Say "the Scheduled Task '$task' keeps $distro running from logon (remove it: Unregister-ScheduledTask '$task')"
    } catch {
        Say "couldn't add a logon task ($_): the agent runs while WSL does; after a restart, open a WSL terminal to bring it back"
    }
    return
}

$verify = if ($env:ROLL_VERIFY) { $env:ROLL_VERIFY } else { 'auto' }
if ($verify -notin @('auto', 'attestation', 'checksum')) { Die "ROLL_VERIFY is auto, attestation or checksum, not $verify" }
$github = $Releases -eq "https://github.com/$Repo/releases"

$machine = $System -or ($env:ROLL_INSTALL_SCOPE -eq 'machine')
if ($machine) {
    $admin = ([Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()).IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
    if (-not $admin) { Die 'installing for the machine (-System) needs an administrator''s PowerShell' }
}
$Dir = if ($env:ROLL_INSTALL_DIR) { $env:ROLL_INSTALL_DIR } elseif ($machine) { Join-Path $env:ProgramFiles 'roll' } else { Join-Path $env:LOCALAPPDATA 'Programs\roll' }

# The OS's CPU, not this PowerShell's (an x64 PowerShell on ARM64 says AMD64).
$cpu = $null
try { $cpu = [string][System.Runtime.InteropServices.RuntimeInformation]::OSArchitecture } catch { }
if (-not $cpu) { $cpu = if ($env:PROCESSOR_ARCHITEW6432) { $env:PROCESSOR_ARCHITEW6432 } else { $env:PROCESSOR_ARCHITECTURE } }
$arch = switch -regex ($cpu) {
    '^(X64|AMD64)$' { 'x86_64' }
    '^(Arm64|ARM64)$' { 'aarch64' }
    default { Die "no build for $cpu yet: build it from source (cargo install --git https://github.com/$Repo roll-cli)" }
}
$target = "$arch-pc-windows-msvc"

$tag = $env:ROLL_VERSION
if ($tag -and -not $tag.StartsWith('cli-v')) { $tag = if ($tag.StartsWith('v')) { "cli-$tag" } else { "cli-v$tag" } }
# The release list, newest first. `foreach`, not the pipeline: Windows PowerShell 5.1 passes a JSON
# array down a pipeline as one object.
if (-not $tag) {
    try { $list = Invoke-RestMethod -UseBasicParsing "${Api}?per_page=50" } catch { Die "couldn't list the releases of ${Repo}: $_" }
    foreach ($r in $list) {
        if ($r.tag_name -like 'cli-v*' -and $r.draft -eq $false -and $r.prerelease -eq $false) { $tag = $r.tag_name; break }
    }
    if (-not $tag) { Die "no cli-v* release of $Repo yet that isn't a prerelease (name one with ROLL_VERSION)" }
} elseif ($env:ROLL_RELEASES_API -or $github) {
    # Named: it installs whatever it is, saying so when it's a prerelease (best effort: a list that
    # can't be read says nothing).
    try { $list = Invoke-RestMethod -UseBasicParsing "${Api}?per_page=50" } catch { $list = @() }
    foreach ($r in $list) {
        if ($r.tag_name -eq $tag) {
            if ($r.prerelease -eq $true) { Say "$tag is a prerelease; installing it because ROLL_VERSION names it" }
            break
        }
    }
}

$tmp = Join-Path ([IO.Path]::GetTempPath()) ("roll-" + [Guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Path $tmp | Out-Null
try {
    $asset = "roll-$target.zip"
    Say "installing $tag for $target into $Dir"
    try { Invoke-WebRequest -UseBasicParsing "$Releases/download/$tag/$asset" -OutFile (Join-Path $tmp $asset) } catch { Die "couldn't download $asset of ${tag}: $_" }
    try { Invoke-WebRequest -UseBasicParsing "$Releases/download/$tag/SHA256SUMS" -OutFile (Join-Path $tmp 'SHA256SUMS') } catch { Die "couldn't download the checksums of ${tag}: $_" }

    $want = $null
    foreach ($line in Get-Content (Join-Path $tmp 'SHA256SUMS')) {
        $f = $line -split '\s+', 2
        if ($f.Count -eq 2 -and ($f[1] -eq $asset -or $f[1] -eq "*$asset")) { $want = $f[0].ToLowerInvariant() }
    }
    if (-not $want) { Die "SHA256SUMS of $tag doesn't list $asset" }
    $have = (Get-FileHash -Algorithm SHA256 (Join-Path $tmp $asset)).Hash.ToLowerInvariant()
    if ($have -ne $want) { Die "$asset doesn't match its checksum (got $have, want $want): not installing it" }
    # Build provenance: made by release-cli.yml in roll-sh/roll. A mirror serves the same bytes:
    # under auto it's checked by checksum only.
    if ($verify -eq 'attestation' -or ($verify -eq 'auto' -and $github)) {
        $gh = Get-Command gh -ErrorAction SilentlyContinue
        $loggedIn = $false
        if ($gh) { & gh auth status *> $null; $loggedIn = $LASTEXITCODE -eq 0 }
        if ($loggedIn) {
            # From this very tag (an older genuine build under a newer tag fails), on GitHub's runners.
            & gh attestation verify (Join-Path $tmp $asset) --repo $Repo --signer-workflow "$Repo/.github/workflows/release-cli.yml" --source-ref "refs/tags/$tag" --deny-self-hosted-runners *> $null
            if ($LASTEXITCODE -ne 0) { Die "$asset has no build provenance from $Repo's release workflow at $tag (gh attestation verify failed): not installing it" }
            Say "checked against SHA256SUMS and the build provenance of $Repo's release workflow"
        } elseif ($verify -eq 'attestation') {
            Die "ROLL_VERIFY=attestation needs gh, logged in (gh auth login), to check $asset's build provenance"
        } else {
            Say "checked against SHA256SUMS only: with gh logged in, this script also checks build provenance (or run gh attestation verify <file> --repo $Repo on the zip)"
        }
    } elseif ($verify -ne 'attestation') {
        Say "checked against SHA256SUMS only (build provenance not checked: ROLL_VERIFY=$verify, from $Releases)"
    }

    Expand-Archive -Path (Join-Path $tmp $asset) -DestinationPath (Join-Path $tmp 'out')
    $new = Join-Path $tmp 'out\roll.exe'
    if (-not (Test-Path $new)) { Die "$asset has no roll.exe" }

    New-Item -ItemType Directory -Force -Path $Dir | Out-Null
    $exe = Join-Path $Dir 'roll.exe'
    # A running roll.exe (the local agent's service) can't be overwritten, but it can be renamed:
    # it keeps running the old one until it restarts.
    if (Test-Path $exe) {
        $old = "$exe.old"
        Remove-Item -Force $old -ErrorAction SilentlyContinue
        Move-Item -Force $exe $old
    }
    Move-Item -Force $new $exe
    Remove-Item -Force "$exe.old" -ErrorAction SilentlyContinue
    Say "installed $(& $exe --version)"
} finally {
    Remove-Item -Recurse -Force $tmp -ErrorAction SilentlyContinue
}

$scope = if ($machine) { 'Machine' } else { 'User' }
$path = [string][Environment]::GetEnvironmentVariable('Path', $scope)
if (-not (($path -split ';') -contains $Dir)) {
    [Environment]::SetEnvironmentVariable('Path', (@($path.TrimEnd(';'), $Dir) -join ';').TrimStart(';'), $scope)
    $env:Path = "$env:Path;$Dir"
    Say "added $Dir to the $($scope.ToLower())'s PATH (new terminals have it)"
}
Say 'next: roll login https://your-roll'
