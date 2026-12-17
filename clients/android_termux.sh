#!/data/data/com.termux/files/usr/bin/bash
# Optional automatic background text clipboard sync for Android via Termux + Termux:API.
# For files & images on Android, open the TailClip Web App (PWA) in Chrome -> Add to Home Screen.
set -euo pipefail

HUB_URL="__HUB_URL__"
TOKEN="__TOKEN__"
DEVICE="Android-Termux"

if ! command -v termux-clipboard-get >/dev/null 2>&1; then
    echo "Installing termux-api package..."
    pkg install -y termux-api curl jq
fi

mkdir -p "$HOME/.config/tailclip"
cat > "$HOME/.config/tailclip/agent.sh" <<'AGENT'
#!/data/data/com.termux/files/usr/bin/bash
HUB_URL="__HUB_URL__"
TOKEN="__TOKEN__"
DEVICE="Android-Termux"
LAST=""

# Receiver loop (SSE -> Android clipboard)
(
  while true; do
    curl -sN -H "X-TailClip-Token: $TOKEN" "$HUB_URL/api/events?device=$DEVICE&platform=android" | \
    while IFS= read -r line; do
      if [[ "$line" == data:* ]]; then
        json="${line#data:}"
        kind="$(printf '%s' "$json" | jq -r '.kind // empty' 2>/dev/null || true)"
        dev="$(printf '%s' "$json" | jq -r '.device // empty' 2>/dev/null || true)"
        if [ "$kind" = "text" ] && [ "$dev" != "$DEVICE" ]; then
          txt="$(printf '%s' "$json" | jq -r '.text // empty')"
          [ -n "$txt" ] && printf '%s' "$txt" | termux-clipboard-set
        fi
      fi
    done
    sleep 3
  done
) &

# Sender loop (Android clipboard -> Hub)
while true; do
  CUR="$(termux-clipboard-get 2>/dev/null || true)"
  if [ -n "$CUR" ] && [ "$CUR" != "$LAST" ]; then
    LAST="$CUR"
    jq -nc --arg text "$CUR" --arg device "$DEVICE" '{text:$text, device:$device, platform:"android"}' | \
      curl -fsS -X POST -H "Content-Type: application/json" -H "X-TailClip-Token: $TOKEN" \
           -H "X-TailClip-Device: $DEVICE" -H "X-TailClip-Platform: android" \
           --data-binary @- "$HUB_URL/api/clip" >/dev/null 2>&1 || true
  fi
  sleep 1.2
done
AGENT

sed -i "s|__HUB_URL__|$HUB_URL|g; s|__TOKEN__|$TOKEN|g" "$HOME/.config/tailclip/agent.sh"
chmod +x "$HOME/.config/tailclip/agent.sh"
echo "Installed! Start anytime with:  bash ~/.config/tailclip/agent.sh &"
