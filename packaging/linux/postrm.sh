#!/bin/sh
# Runs as root when the TailClip package is removed: closes the port postinst opened.
# Debian's tools run this during an upgrade too, where the port stays open.
case "${1:-}" in upgrade | failed-upgrade | abort-* | disappear) exit 0 ;; esac
RULE='rule family="ipv4" source address="100.64.0.0/10" port port="8788" protocol="tcp" accept'
if command -v firewall-cmd >/dev/null 2>&1 && firewall-cmd --state >/dev/null 2>&1; then
    firewall-cmd --permanent --remove-rich-rule="$RULE" >/dev/null 2>&1
    firewall-cmd --remove-rich-rule="$RULE" >/dev/null 2>&1
fi
if command -v ufw >/dev/null 2>&1; then
    ufw delete allow from 100.64.0.0/10 to any port 8788 proto tcp >/dev/null 2>&1
fi
exit 0
