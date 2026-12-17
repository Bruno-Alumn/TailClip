#!/bin/sh
# Runs as root when the TailClip package is installed or upgraded. Lets other devices
# on your tailnet (100.64.0.0/10) reach TailClip's port, and nothing else.
RULE='rule family="ipv4" source address="100.64.0.0/10" port port="8788" protocol="tcp" accept'
if command -v firewall-cmd >/dev/null 2>&1 && firewall-cmd --state >/dev/null 2>&1; then
    firewall-cmd --permanent --query-rich-rule="$RULE" >/dev/null 2>&1 || firewall-cmd --permanent --add-rich-rule="$RULE" >/dev/null
    firewall-cmd --query-rich-rule="$RULE" >/dev/null 2>&1 || firewall-cmd --add-rich-rule="$RULE" >/dev/null
fi
if command -v ufw >/dev/null 2>&1 && ufw status 2>/dev/null | grep -q "Status: active"; then
    ufw allow from 100.64.0.0/10 to any port 8788 proto tcp comment TailClip >/dev/null
fi
exit 0
