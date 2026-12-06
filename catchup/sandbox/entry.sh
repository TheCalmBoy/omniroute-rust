#!/bin/sh
set -eu

# In-container end of the unix-socket bridge to the host's OmniRoute.
# The container has --network none, so 127.0.0.1:20128 exists only inside it.
if [ -S /run/or.sock ]; then
  socat TCP-LISTEN:20128,bind=127.0.0.1,fork,reuseaddr UNIX-CONNECT:/run/or.sock &
  # wait for the listener
  i=0
  while [ $i -lt 50 ]; do
    if socat -u /dev/null TCP:127.0.0.1:20128 2>/dev/null; then break; fi
    i=$((i+1)); sleep 0.1
  done
fi

# Pi must be able to WRITE its config dir (auth.json + .lock), so point HOME at
# the writable tmpfs and seed the baked config there. (Read-only /home/node fails
# with EROFS.) DPSK_KEY comes from the environment via -e DPSK_KEY.
if [ -d /home/agent ] && [ -w /home/agent ]; then
  export HOME=/home/agent
  mkdir -p "$HOME/.pi/agent"
  # Bake the REAL key into models.json (Pi doesn't expand "$DPSK_KEY" in the file).
  if [ -f /opt/pi_seed/models.json ] && [ -n "${DPSK_KEY:-}" ]; then
    sed "s|\$DPSK_KEY|${DPSK_KEY}|g" /opt/pi_seed/models.json > "$HOME/.pi/agent/models.json"
  fi
  if [ -f /opt/pi_seed/settings.json ] && [ ! -f "$HOME/.pi/agent/settings.json" ]; then
    cp /opt/pi_seed/settings.json "$HOME/.pi/agent/settings.json"
  fi
fi

# Pi is mounted read-only from the host (no network to npm install).
# Write a tiny launcher into the PERSISTENT tmpfs (/home/agent, not /tmp which
# is cleared before exec) and put it on PATH.
PI_JS=/opt/pi_modules/@earendil-works/pi-coding-agent/dist/bundle/cli.js
if [ ! -x /usr/local/bin/pi ] && [ -f "$PI_JS" ]; then
  if [ -d /home/agent ] && [ -w /home/agent ]; then PI_BIN=/home/agent/pi; else PI_BIN=/tmp/pi; fi
  printf '#!/bin/sh\nexec node %s "$@"\n' "$PI_JS" > "$PI_BIN"
  chmod +x "$PI_BIN"
  export PATH="$(dirname "$PI_BIN"):$PATH"
fi

# Model is chosen by PI_MODEL (default SUB). It MUST live before "$@" so a
# prompt passed as a positional arg can never shadow it, and it must not be
# hardcoded — a hardcoded --model here silently overrode every caller's choice.
PI_MODEL="${PI_MODEL:-SUB}"
PI_THINK="${PI_THINK:-high}"

exec pi --print --no-session --approve \
  --provider omniroute --model "$PI_MODEL" --thinking "$PI_THINK" \
  "$@"
