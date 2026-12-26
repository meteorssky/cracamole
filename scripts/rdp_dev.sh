#!/usr/bin/env bash
# Fast RDP dev loop: run only the xrdp fixture on a remote Docker host, tunnel it to
# localhost:13389 and run the locally built cracamole-web against it (no 40-minute image build).
#   scripts/rdp_dev.sh root@10.0.20.130 [playwright args]
set -euo pipefail
export MSYS2_ENV_CONV_EXCL=CRACAMOLE_E2E_REMOTE_DIR MSYS_NO_PATHCONV=1
HOST=${1:?usage: rdp_dev.sh user@docker-host [playwright args]}; shift || true
ROOT=$(cd "$(dirname "$0")/.." && pwd); cd "$ROOT"
DIR=/opt/cracamole-rdp-dev
# Registered before anything is created, so a failure at any later step still cleans up.
WEB= TUNNEL= DATA=
cleanup() {
  local result=$?
  trap - EXIT
  [ -z "$WEB" ] || kill "$WEB" 2>/dev/null || true
  [ -z "$TUNNEL" ] || kill "$TUNNEL" 2>/dev/null || true
  ssh "$HOST" "docker rm -f cracamole-rdp-dev >/dev/null 2>&1" || true
  ssh "$HOST" "rm -rf $DIR" || true
  if [ -f "$DATA/web.log" ]; then
    echo "--- web log tail ---"
    tail -20 "$DATA/web.log" || true
  fi
  exit "$result"
}
trap cleanup EXIT
ssh "$HOST" "rm -rf $DIR && mkdir -p $DIR/tests/e2e"
tar -C tests/e2e -c rdp.Dockerfile rdp.sh | ssh "$HOST" "tar -x --no-same-owner -C $DIR/tests/e2e"
ssh "$HOST" "cd $DIR/tests/e2e && docker build -q -f rdp.Dockerfile -t cracamole-rdp-dev . >/dev/null && docker rm -f cracamole-rdp-dev >/dev/null 2>&1; docker run -d --name cracamole-rdp-dev -p 127.0.0.1:13389:3389 cracamole-rdp-dev >/dev/null"
ssh -o ExitOnForwardFailure=yes -N -L 13389:127.0.0.1:13389 "$HOST" & TUNNEL=$!
export CARGO_INCREMENTAL=0
# Ask cargo where it put the binary (target-dir may be configured elsewhere).
MESSAGES=$(cargo build -p cracamole-web --message-format=json-render-diagnostics)
APP=$(printf '%s\n' "$MESSAGES" | node -e 'let exe; require("node:readline").createInterface({ input: process.stdin }).on("line", (line) => { let m; try { m = JSON.parse(line); } catch { return; } if (m.reason === "compiler-artifact" && m.target.name === "cracamole-web" && m.target.kind.includes("bin") && m.executable) exe = m.executable; }).on("close", () => { if (!exe) { console.error("cargo did not report the cracamole-web executable"); process.exit(1); } process.stdout.write(process.platform === "win32" ? exe.replace(/\\/g, "/") : exe); });')
DATA=$(mktemp -d)
CRACAMOLE_ADMIN_PASSWORD=fixture-admin-password-2026 CRACAMOLE_HTTP_BIND=127.0.0.1:18081 CRACAMOLE_DATA_DIR="$DATA" \
  LOG_LEVEL=debug "$APP" > "$DATA/web.log" 2>&1 & WEB=$!
sleep 3
cd tests/e2e
CRACAMOLE_URL=http://127.0.0.1:18081/ CRACAMOLE_RDP_HOST=127.0.0.1 CRACAMOLE_RDP_PORT=13389 CRACAMOLE_E2E_SSH="$HOST" \
  CRACAMOLE_E2E_RDP_CONTAINER=cracamole-rdp-dev npx playwright test -g "rdp:" "$@"
