#!/usr/bin/env bash
set -euo pipefail

HUB_URL="__HUB_URL__"
TOKEN="__TOKEN__"
APP_DIR="$HOME/.local/share/tailclip-agent"
CFG_DIR="$HOME/.config/tailclip"
PLIST="$HOME/Library/LaunchAgents/com.tailclip.agent.plist"

mkdir -p "$APP_DIR" "$CFG_DIR" "$HOME/Library/LaunchAgents" "$HOME/Downloads/TailClip"

cat > "$CFG_DIR/config.json" <<EOF
{"url": "$HUB_URL", "token": "$TOKEN"}
EOF
chmod 600 "$CFG_DIR/config.json"

curl -fsSL -H "X-TailClip-Token: $TOKEN" "$HUB_URL/install/macos_agent.py" -o "$APP_DIR/macos_agent.py.new"
# Only a whole download takes the place of an agent that is there already.
mv "$APP_DIR/macos_agent.py.new" "$APP_DIR/macos_agent.py"
chmod +x "$APP_DIR/macos_agent.py"

PY="$(command -v python3)"
cat > "$PLIST" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key><string>com.tailclip.agent</string>
  <key>ProgramArguments</key>
  <array>
    <string>$PY</string>
    <string>$APP_DIR/macos_agent.py</string>
  </array>
  <key>RunAtLoad</key><true/>
  <key>KeepAlive</key><true/>
  <key>StandardOutPath</key><string>/tmp/tailclip-agent.log</string>
  <key>StandardErrorPath</key><string>/tmp/tailclip-agent.log</string>
</dict>
</plist>
EOF

launchctl unload "$PLIST" 2>/dev/null || true
launchctl load -w "$PLIST"

echo "TailClip is running on this Mac. It starts at login and updates itself from the hub."
echo "  Hub:       $HUB_URL"
echo "  Downloads: ~/Downloads/TailClip"
echo "  Log:       /tmp/tailclip-agent.log"
