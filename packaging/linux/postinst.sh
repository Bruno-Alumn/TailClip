#!/bin/sh
# Runs as root when the TailClip package is installed or upgraded. Lets other devices
# on your tailnet (100.64.0.0/10) reach TailClip's port, and nothing else. After an
# upgrade it also restarts TailClip where that is safe.
RULE='rule family="ipv4" source address="100.64.0.0/10" port port="8788" protocol="tcp" accept'
if command -v firewall-cmd >/dev/null 2>&1 && firewall-cmd --state >/dev/null 2>&1; then
    firewall-cmd --permanent --query-rich-rule="$RULE" >/dev/null 2>&1 || firewall-cmd --permanent --add-rich-rule="$RULE" >/dev/null
    firewall-cmd --query-rich-rule="$RULE" >/dev/null 2>&1 || firewall-cmd --add-rich-rule="$RULE" >/dev/null
fi
# In English: Ubuntu's language packs translate ufw's answer.
if command -v ufw >/dev/null 2>&1 && LANGUAGE=C LC_ALL=C ufw status 2>/dev/null | grep -q "Status: active"; then
    ufw allow from 100.64.0.0/10 to any port 8788 proto tcp comment TailClip >/dev/null
fi

# Installed by the app itself (install-update.sh): it restarts itself when all is done. Doing it
# here would end the package tool's connection to it halfway through.
updater=$(cat /run/tailclip-update 2>/dev/null)
[ -z "$updater" ] || ! kill -0 "$updater" 2>/dev/null || exit 0

# An upgrade leaves the old version running until the next login. Restarted is only the
# user service that "Open at login" sets up, and only if it runs the file just replaced
# and nothing else: a browser that TailClip opened is part of the service and would be
# closed with it. A copy started any other way is left alone; nothing here could start it
# again in the user's session.
for dir in /run/user/*; do
    [ -S "$dir/systemd/private" ] && user=$(id -nu "${dir##*/}" 2>/dev/null) || continue
    ctl() { timeout 10 runuser -u "$user" -- env XDG_RUNTIME_DIR="$dir" systemctl --user "$@" 2>/dev/null; }
    pid=$(ctl show --property=MainPID --value tailclip.service)
    group=$(ctl show --property=ControlGroup --value tailclip.service)
    [ "${pid:-0}" != 0 ] && [ -n "$group" ] || continue
    [ "$(readlink "/proc/$pid/exe")" = "/usr/bin/tailclip-app (deleted)" ] || continue
    [ "$(cat "/sys/fs/cgroup$group/cgroup.procs" 2>/dev/null)" = "$pid" ] || continue
    ctl --no-block try-restart tailclip.service
done
exit 0
