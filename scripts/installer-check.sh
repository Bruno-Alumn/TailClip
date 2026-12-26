#!/bin/sh
# Runs the installers of the hub's Mac and Windows agents, and the Linux packages' scripts, as
# far as they go without the system's own services: in a made-up home, with stand-ins for curl,
# launchctl, runuser and the firewalls. Changes nothing on this computer. The Windows part
# needs pwsh, and is skipped without it.
set -eu
root=$(cd "$(dirname "$0")/.." && pwd)
work=$(mktemp -d); trap 'rm -rf "$work"' EXIT
die() { echo "installer-check: $*" >&2; exit 1; }

# Mac: a home with a space and an accent.
home="$work/José Smith"
mkdir -p "$home" "$work/bin"
printf '#!/bin/sh\n' >"$work/bin/launchctl"
cat >"$work/bin/curl" <<'C'
#!/bin/sh
while [ "$1" != -o ]; do shift; done
[ ! -e "$WORK/offline" ] || { echo half >"$2"; exit 18; }
cp "$AGENT" "$2"
C
chmod 755 "$work/bin/launchctl" "$work/bin/curl"
agent="$root/clients/macos_agent.py"
installed="$home/.local/share/tailclip-agent/macos_agent.py"
sed 's|__HUB_URL__|http://hub.test:8787|; s|__TOKEN__|abc|' "$root/clients/install_macos.sh" >"$work/install.sh"
install_mac() { HOME="$home" WORK="$work" AGENT="$agent" PATH="$work/bin:$PATH" bash "$work/install.sh" >/dev/null; }
install_mac || die "install_macos.sh ended with $?"
cmp "$agent" "$installed" || die "the Mac agent isn't installed as it is"
python3 - "$home" <<'P' || die "the login item doesn't start the Mac agent"
import json, plistlib, sys
home = sys.argv[1]
with open(home + "/Library/LaunchAgents/com.tailclip.agent.plist", "rb") as f:
    assert plistlib.load(f)["ProgramArguments"][1] == home + "/.local/share/tailclip-agent/macos_agent.py"
with open(home + "/.config/tailclip/config.json") as f:
    assert json.load(f) == {"url": "http://hub.test:8787", "token": "abc"}
P
touch "$work/offline"
! install_mac || die "a download that broke off counts as installed"
cmp "$agent" "$installed" || die "a download that broke off replaced the Mac agent"
echo "Mac installer: ok"

# Linux: the port is opened whatever language the firewall answers in, stays open during an
# upgrade, and is closed when TailClip is removed.
printf '#!/bin/sh\nexit 1\n' >"$work/bin/firewall-cmd"
# As root, postinst would restart the TailClip of whoever is signed in.
printf '#!/bin/sh\nexit 1\n' >"$work/bin/runuser"
cat >"$work/bin/ufw" <<'U'
#!/bin/sh
case "$1" in
status) [ "${LANGUAGE:-}" = C ] && echo "Status: active" || echo "État : actif" ;;
allow) touch "$WORK/open" ;;
delete) rm -f "$WORK/open" ;;
esac
U
chmod 755 "$work/bin/ufw" "$work/bin/firewall-cmd" "$work/bin/runuser"
package() { s=$1; shift; WORK="$work" LANGUAGE=fr LANG=fr_FR.UTF-8 PATH="$work/bin:$PATH" sh "$root/packaging/linux/$s.sh" "$@"; }
package postinst configure
[ -e "$work/open" ] || die "the package doesn't open its port where ufw answers in French"
package postrm upgrade 9.9.9
[ -e "$work/open" ] || die "an upgrade closes the port"
package postrm remove
[ ! -e "$work/open" ] || die "removing the package leaves its port open"
echo "Linux package scripts: ok"

# Windows: the script that starts the agent at login names the agent's file, whatever the user
# is called. Windows reads such a script as UTF-16 if it starts with that mark.
command -v pwsh >/dev/null 2>&1 || { echo "Windows installer: skipped, pwsh isn't installed"; exit 0; }
cat >"$work/check.ps1" <<'P'
param($Installer, $VbsPath)
$ErrorActionPreference = 'Stop'
$lines = [regex]::Match((Get-Content -Raw $Installer), '(?ms)^@"\r?\n.*?^"@ \| Set-Content[^\r\n]*').Value
if (-not $lines) { throw 'install_windows.ps1 has no launcher any more' }
foreach ($user in 'John Smith', "Jos$([char]0xE9)", "$([char]0x738B)") {
    $AgentScript = "C:\Users\$user\AppData\Local\TailClip\windows_agent.ps1"
    Invoke-Expression $lines
    $b = [IO.File]::ReadAllBytes($VbsPath)
    $as = if ($b[0] -eq 0xFF -and $b[1] -eq 0xFE) { [Text.Encoding]::Unicode } else { [Text.Encoding]::ASCII }
    if (-not $as.GetString($b).Contains($AgentScript)) { throw "the launcher doesn't name $AgentScript" }
}
P
pwsh -NoProfile -File "$work/check.ps1" "$root/clients/install_windows.ps1" "$work/launch.vbs" || die "install_windows.ps1 writes a launcher that can't work"
echo "Windows installer: ok"
