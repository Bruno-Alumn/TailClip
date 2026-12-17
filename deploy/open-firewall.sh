#!/usr/bin/env bash
set -euo pipefail

firewall-cmd --permanent --add-rich-rule='rule family="ipv4" source address="100.64.0.0/10" port port="8787" protocol="tcp" accept'
firewall-cmd --reload

echo "Port 8787/tcp is now open to Tailscale (100.64.0.0/10)."
