#!/usr/bin/env bash
set -euo pipefail

REPO="${ADDON_REPO:-Boss17536/moviebox-stremio-addon}"
INSTALL_DIR="${ADDON_DIR:-$HOME/Library/Application Support/moviebox-stremio-addon}"
BIND_ADDR="0.0.0.0"
if [ "${LOCAL_ONLY:-0}" = "1" ]; then
  BIND_ADDR="127.0.0.1"
fi
ENABLE_TUNNEL="1"
if [ "${DISABLE_TUNNEL:-0}" = "1" ]; then
  ENABLE_TUNNEL="0"
fi

ARCH="$(uname -m)"
case "${ARCH}" in
  arm64|aarch64)
    ASSET="moviebox-stremio-addon-macos-arm64.tar.gz"
    CF_ARCH="arm64"
    ;;
  x86_64)
    ASSET="moviebox-stremio-addon-macos-x86_64.tar.gz"
    CF_ARCH="amd64"
    ;;
  *)
    echo "[!] Unsupported macOS architecture: ${ARCH}" >&2
    exit 1
    ;;
esac

DOWNLOAD_URL="https://github.com/${REPO}/releases/latest/download/${ASSET}"
PLIST_LABEL="com.moviebox.stremio-addon"
TUNNEL_PLIST_LABEL="com.moviebox.stremio-tunnel"
LAUNCH_AGENTS_DIR="${HOME}/Library/LaunchAgents"
PLIST_PATH="${LAUNCH_AGENTS_DIR}/${PLIST_LABEL}.plist"
TUNNEL_PLIST_PATH="${LAUNCH_AGENTS_DIR}/${TUNNEL_PLIST_LABEL}.plist"
CLOUDFLARED_BIN="${INSTALL_DIR}/cloudflared"
ADDON_SCRIPT="${INSTALL_DIR}/addon.sh"
BIN_DIR="${HOME}/.local/bin"

for cmd in curl tar shasum; do
  if ! command -v "$cmd" >/dev/null 2>&1; then
    echo "[!] Missing required tool: $cmd" >&2
    exit 1
  fi
done

mkdir -p "${INSTALL_DIR}/data" "${BIN_DIR}"
cd "${INSTALL_DIR}"

# Stop any running LaunchAgents or background processes
if command -v launchctl >/dev/null 2>&1; then
  launchctl unload "${PLIST_PATH}" 2>/dev/null || true
  if [ "${ENABLE_TUNNEL}" = "0" ] || [ "${NEW_TUNNEL:-0}" = "1" ]; then
    launchctl unload "${TUNNEL_PLIST_PATH}" 2>/dev/null || true
  fi
fi
pkill -f "${INSTALL_DIR}/moviebox-stremio-addon" 2>/dev/null || true
if [ "${ENABLE_TUNNEL}" = "0" ] || [ "${NEW_TUNNEL:-0}" = "1" ]; then
  pkill -f "cloudflared tunnel --no-autoupdate --url http://127.0.0.1:" 2>/dev/null || true
fi

echo "[*] Downloading latest macOS (${ARCH}) release from ${DOWNLOAD_URL}..."
curl -fSL --retry 3 --retry-delay 2 "${DOWNLOAD_URL}" -o "${ASSET}"
curl -fSL --retry 3 --retry-delay 2 "https://github.com/${REPO}/releases/latest/download/SHA256SUMS.txt" -o "SHA256SUMS.txt"

EXPECTED_HASH="$(awk -v f="${ASSET}" '$2 == f || $2 == "*"f {print tolower($1); exit}' SHA256SUMS.txt)"
if [ -z "${EXPECTED_HASH}" ]; then
  rm -f "${ASSET}" SHA256SUMS.txt
  echo "[!] SHA-256 verification failed: ${ASSET} missing from SHA256SUMS.txt. Aborting." >&2
  exit 1
fi
ACTUAL_HASH="$(shasum -a 256 "${ASSET}" | awk '{print tolower($1)}')"
rm -f SHA256SUMS.txt
if [ "${ACTUAL_HASH}" != "${EXPECTED_HASH}" ]; then
  rm -f "${ASSET}"
  echo "[!] SHA-256 mismatch! Expected ${EXPECTED_HASH}, got ${ACTUAL_HASH}. Deleted archive and aborted." >&2
  exit 1
fi
echo "[OK] SHA-256 verified: ${ACTUAL_HASH}"

tar -xzf "${ASSET}"
rm -f "${ASSET}"
chmod +x "${INSTALL_DIR}/moviebox-stremio-addon"
xattr -d com.apple.quarantine "${INSTALL_DIR}/moviebox-stremio-addon" 2>/dev/null || true

if [ -f "${INSTALL_DIR}/.env" ]; then
  echo "[*] Keeping existing ${INSTALL_DIR}/.env"
  if [ "${BIND_ADDR}" = "0.0.0.0" ] && grep -qE '^BIND_ADDR=127\.0\.0\.1\s*$' "${INSTALL_DIR}/.env"; then
    sed -i '' 's/^BIND_ADDR=127\.0\.0\.1$/BIND_ADDR=0.0.0.0/' "${INSTALL_DIR}/.env"
    echo "[*] Updated BIND_ADDR to 0.0.0.0 for Home Wi-Fi / LAN access"
  fi
else
  if command -v openssl >/dev/null 2>&1; then
    SECRET_KEY="$(openssl rand -hex 32)"
  else
    SECRET_KEY="$(od -An -tx1 -N32 /dev/urandom | tr -d ' \n')"
  fi
  cat > "${INSTALL_DIR}/.env" <<EOF
SECRET_KEY=${SECRET_KEY}
BIND_ADDR=${BIND_ADDR}
PORT=7000
DIRECT_LINK_MODE=false
ULTRA_FAST_MODE=false
SQLITE_PATH=./data/moviebox_addon.db
RUST_LOG=info
EOF
  chmod 600 "${INSTALL_DIR}/.env"
  echo "[*] Created ${INSTALL_DIR}/.env with a new 64-char SECRET_KEY"
fi

# Download cloudflared for automatic HTTPS tunnel if enabled
CF_CMD=""
if [ "${ENABLE_TUNNEL}" = "1" ]; then
  rm -f "${INSTALL_DIR}/.no-tunnel"
  if [ -x "${CLOUDFLARED_BIN}" ] && [ "${UPDATE_TUNNEL:-0}" != "1" ]; then
    CF_CMD="${CLOUDFLARED_BIN}"
  elif command -v cloudflared >/dev/null 2>&1; then
    CF_CMD="$(command -v cloudflared)"
  else
    CF_URL="https://github.com/cloudflare/cloudflared/releases/latest/download/cloudflared-darwin-${CF_ARCH}.tgz"
    echo "[*] Downloading Cloudflare Tunnel (cloudflared-darwin-${CF_ARCH}) for universal HTTPS access..."
    if curl -fSL --retry 3 --retry-delay 2 "${CF_URL}" -o "cloudflared.tgz"; then
      tar -xzf "cloudflared.tgz"
      rm -f "cloudflared.tgz"
      chmod +x "${CLOUDFLARED_BIN}"
      xattr -d com.apple.quarantine "${CLOUDFLARED_BIN}" 2>/dev/null || true
      CF_CMD="${CLOUDFLARED_BIN}"
    else
      rm -f "cloudflared.tgz"
      echo "[!] Could not download cloudflared. Continuing with local/LAN URLs only."
    fi
  fi
else
  echo "disabled" > "${INSTALL_DIR}/.no-tunnel"
fi

INSTALL_LAUNCHD="${INSTALL_LAUNCHD:-}"
if [ -z "${INSTALL_LAUNCHD}" ] && [ -t 0 ]; then
  read -r -p "Install LaunchAgent to auto-start on macOS login? [Y/n] " reply
  case "${reply:-Y}" in
    [Yy]*) INSTALL_LAUNCHD="yes" ;;
    *)     INSTALL_LAUNCHD="no" ;;
  esac
fi

TUNNEL_LOG="${INSTALL_DIR}/tunnel.log"
rm -f "${TUNNEL_LOG}"

if [ "${INSTALL_LAUNCHD}" = "yes" ]; then
  mkdir -p "${LAUNCH_AGENTS_DIR}"
  cat > "${PLIST_PATH}" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key>
  <string>${PLIST_LABEL}</string>
  <key>ProgramArguments</key>
  <array>
    <string>${INSTALL_DIR}/moviebox-stremio-addon</string>
  </array>
  <key>WorkingDirectory</key>
  <string>${INSTALL_DIR}</string>
  <key>RunAtLoad</key>
  <true/>
  <key>KeepAlive</key>
  <true/>
  <key>StandardOutPath</key>
  <string>${INSTALL_DIR}/addon.log</string>
  <key>StandardErrorPath</key>
  <string>${INSTALL_DIR}/addon.err.log</string>
</dict>
</plist>
EOF
  if [ -n "${CF_CMD}" ]; then
    cat > "${TUNNEL_PLIST_PATH}" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key>
  <string>${TUNNEL_PLIST_LABEL}</string>
  <key>ProgramArguments</key>
  <array>
    <string>${CF_CMD}</string>
    <string>tunnel</string>
    <string>--no-autoupdate</string>
    <string>--url</string>
    <string>http://127.0.0.1:7000</string>
    <string>--logfile</string>
    <string>${TUNNEL_LOG}</string>
  </array>
  <key>WorkingDirectory</key>
  <string>${INSTALL_DIR}</string>
  <key>RunAtLoad</key>
  <true/>
  <key>KeepAlive</key>
  <true/>
  <key>StandardOutPath</key>
  <string>${INSTALL_DIR}/tunnel.out.log</string>
  <key>StandardErrorPath</key>
  <string>${INSTALL_DIR}/tunnel.err.log</string>
</dict>
</plist>
EOF
  fi
fi

# Create reusable `addon` command
cat > "${ADDON_SCRIPT}" <<'EOF'
#!/usr/bin/env bash
INSTALL_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ENV_FILE="${INSTALL_DIR}/.env"
PLIST_PATH="${HOME}/Library/LaunchAgents/com.moviebox.stremio-addon.plist"
TUNNEL_PLIST_PATH="${HOME}/Library/LaunchAgents/com.moviebox.stremio-tunnel.plist"
TUNNEL_LOG="${INSTALL_DIR}/tunnel.log"
ADDON_LOG="${INSTALL_DIR}/addon.log"
URL_FILE="${INSTALL_DIR}/current-url.txt"

read_env() {
  grep -E "(^|[^A-Za-z0-9_])$1=" "${ENV_FILE}" 2>/dev/null | tail -n1 | sed "s/.*$1=//" | tr -d '\r"'\'' ' || true
}
set_env() {
  local key="$1" val="$2" tmp="${ENV_FILE}.tmp"
  if [ ! -f "${ENV_FILE}" ]; then
    printf '%s=%s\n' "${key}" "${val}" > "${ENV_FILE}"
    chmod 600 "${ENV_FILE}" 2>/dev/null || true
    return
  fi
  awk -v k="${key}" -v v="${val}" '
    BEGIN { found=0 }
    {
      line=$0; sub(/\r$/, "", line)
      if (match(line, "^" k "=")) { print k "=" v; found=1 }
      else { print $0 }
    }
    END { if (!found) print k "=" v }
  ' "${ENV_FILE}" > "${tmp}" && mv "${tmp}" "${ENV_FILE}"
  chmod 600 "${ENV_FILE}" 2>/dev/null || true
}
is_true() {
  case "$(echo "${1:-}" | tr '[:upper:]' '[:lower:]')" in
    1|true|yes|on) return 0 ;;
    *) return 1 ;;
  esac
}
detect_lan_ip() {
  local ip=""
  ip="$(ipconfig getifaddr en0 2>/dev/null || true)"
  if [ -z "$ip" ]; then
    ip="$(ipconfig getifaddr en1 2>/dev/null || true)"
  fi
  echo "$ip"
}
read_tunnel_url() {
  if [ -f "${TUNNEL_LOG}" ]; then
    grep -Eo 'https://[a-z0-9-]+\.trycloudflare\.com' "${TUNNEL_LOG}" 2>/dev/null | head -n1 || true
  fi
}

SECRET_KEY="$(read_env SECRET_KEY)"
PORT="$(read_env PORT)"; PORT="${PORT:-7000}"
BIND_ADDR="$(read_env BIND_ADDR)"; BIND_ADDR="${BIND_ADDR:-0.0.0.0}"
PUBLIC_MODE_RAW="$(read_env PUBLIC_MODE)"
DIRECT_MODE_RAW="$(read_env DIRECT_LINK_MODE)"
ULTRA_FAST_RAW="$(read_env ULTRA_FAST_MODE)"
PUBLIC_MODE=false; is_true "${PUBLIC_MODE_RAW}" && PUBLIC_MODE=true
DIRECT_MODE=false; is_true "${DIRECT_MODE_RAW}" && DIRECT_MODE=true
if [ "${PUBLIC_MODE}" = "true" ]; then DIRECT_MODE=true; fi
ULTRA_FAST=false; is_true "${ULTRA_FAST_RAW}" && ULTRA_FAST=true
BASE_PREFIX="/${SECRET_KEY}"
if [ "${PUBLIC_MODE}" = "true" ]; then BASE_PREFIX=""; fi
HEALTH_URL="http://127.0.0.1:${PORT}${BASE_PREFIX}/health"
LOCAL_BASE="http://127.0.0.1:${PORT}${BASE_PREFIX}"

CF_CMD=""
if [ "${DISABLE_TUNNEL:-0}" != "1" ] && [ ! -f "${INSTALL_DIR}/.no-tunnel" ]; then
  if [ -x "${INSTALL_DIR}/cloudflared" ]; then
    CF_CMD="${INSTALL_DIR}/cloudflared"
  elif command -v cloudflared >/dev/null 2>&1; then
    CF_CMD="$(command -v cloudflared)"
  fi
fi

is_healthy() {
  curl -fsS --max-time 2 "${HEALTH_URL}" >/dev/null 2>&1
}
tunnel_running() {
  pgrep -f "cloudflared tunnel --no-autoupdate --url http://127.0.0.1:${PORT}" >/dev/null 2>&1
}

stop_all() {
  if command -v launchctl >/dev/null 2>&1; then
    [ -f "${PLIST_PATH}" ] && launchctl unload "${PLIST_PATH}" 2>/dev/null || true
    [ -f "${TUNNEL_PLIST_PATH}" ] && launchctl unload "${TUNNEL_PLIST_PATH}" 2>/dev/null || true
  fi
  pkill -f "${INSTALL_DIR}/moviebox-stremio-addon" 2>/dev/null || true
  pkill -f "cloudflared tunnel --no-autoupdate --url http://127.0.0.1:${PORT}" 2>/dev/null || true
}

tunnel_dns_ready() {
  local host
  host="$(echo "$1" | sed -E 's|^https?://([^/]+).*|\1|')"
  local resp
  resp="$(curl -fsS --max-time 4 -H "Accept: application/dns-json" \
    "https://cloudflare-dns.com/dns-query?name=${host}&type=A" 2>/dev/null || true)"
  echo "${resp}" | grep -q '"Status":0' && echo "${resp}" | grep -q '"Answer"'
}

show_summary() {
  local healthy="Not responding (run: addon logs)"
  if is_healthy; then healthy="Running"; fi
  local turl="" tver=0
  if [ -n "${CF_CMD}" ] && tunnel_running; then
    turl="$(read_tunnel_url)"
    if [ -n "${turl}" ] && tunnel_dns_ready "${turl}"; then
      if curl -fsS --max-time 4 "${turl}${BASE_PREFIX}/health" >/dev/null 2>&1 \
        || curl -fsS --doh-url https://cloudflare-dns.com/dns-query --max-time 4 "${turl}${BASE_PREFIX}/health" >/dev/null 2>&1; then
        tver=1
      fi
    fi
  fi
  local lan_ip
  lan_ip="$(detect_lan_ip)"
  echo ""
  echo "============================================================"
  echo " MovieBox Stremio Addon: ${healthy} (${BIND_ADDR}:${PORT})"
  echo " Mode: ULTRA_FAST_MODE=${ULTRA_FAST} | DIRECT_LINK_MODE=${DIRECT_MODE} | PUBLIC_MODE=${PUBLIC_MODE}"
  if [ -n "${turl}" ] && [ "${tver}" = "1" ]; then
    echo ""
    echo " [BEST] Universal HTTPS URL (Verified OK - Stremio & Nuvio on Mac, Phone, TV):"
    echo "   ${turl}${BASE_PREFIX}/manifest.json"
    echo "   (Free Quick Tunnel URL resets on reboot)"
    echo ""
  elif [ -n "${turl}" ]; then
    echo ""
    echo " [!] Cloudflare Quick Tunnel registered, waiting for trycloudflare.com DNS (~2-5 min):"
    echo "     ${turl}${BASE_PREFIX}/manifest.json"
    echo "     Keep it running (do NOT run addon restart, which resets the DNS timer!)."
    echo "     Check in ~2 min with: addon status   (or use Tailscale Funnel for instant HTTPS)"
    echo ""
  elif [ -n "${CF_CMD}" ] && ! tunnel_running; then
    echo " [!] Tunnel is stopped. Run: addon"
  elif [ -n "${CF_CMD}" ]; then
    echo " [!] Tunnel URL not ready yet. Check: ${TUNNEL_LOG}"
  fi
  echo " This Mac URL (Stremio/Nuvio) : ${LOCAL_BASE}/manifest.json"
  if [ -n "${lan_ip}" ] && [ "${BIND_ADDR}" = "0.0.0.0" ]; then
    echo " Home Wi-Fi LAN (Nuvio/HTTP)  : http://${lan_ip}:${PORT}${BASE_PREFIX}/manifest.json"
  fi
  echo " Health Check                 : ${HEALTH_URL}"
  echo " Logs                         : ${ADDON_LOG}"
  echo ""
  echo " Commands: addon (start/links) | addon fast | addon restart | addon stop | addon status | addon logs"
  if [ "${PUBLIC_MODE}" != "true" ]; then
    echo " Privacy : Keep your manifest URL private (it contains your SECRET_KEY)."
  fi
  echo "============================================================"
}

do_start() {
  if ! is_healthy; then
    echo "[*] Starting MovieBox Stremio Addon..."
    if [ -f "${PLIST_PATH}" ] && command -v launchctl >/dev/null 2>&1; then
      launchctl load -w "${PLIST_PATH}" 2>/dev/null || true
    else
      cd "${INSTALL_DIR}" && nohup "${INSTALL_DIR}/moviebox-stremio-addon" >> "${ADDON_LOG}" 2>&1 &
    fi
    for _ in $(seq 1 16); do
      is_healthy && break
      sleep 0.5
    done
  fi
  if [ -n "${CF_CMD}" ] && ! tunnel_running; then
    rm -f "${TUNNEL_LOG}"
    echo "[*] Starting Cloudflare HTTPS Tunnel (takes ~5 seconds)..."
    if [ -f "${TUNNEL_PLIST_PATH}" ] && command -v launchctl >/dev/null 2>&1; then
      launchctl load -w "${TUNNEL_PLIST_PATH}" 2>/dev/null || true
    else
      nohup "${CF_CMD}" tunnel --no-autoupdate --url "http://127.0.0.1:${PORT}" > "${TUNNEL_LOG}" 2>&1 &
    fi
    for _ in $(seq 1 40); do
      t="$(read_tunnel_url)"
      if [ -n "${t}" ]; then
        echo "${t}${BASE_PREFIX}/manifest.json" > "${URL_FILE}"
        break
      fi
      sleep 0.5
    done
  fi
  show_summary
}

case "${1:-start}" in
  start) do_start ;;
  restart)
    stop_all
    sleep 0.5
    do_start
    ;;
  stop)
    stop_all
    echo "[OK] Stopped MovieBox Stremio Addon and managed tunnel."
    ;;
  status|url)
    show_summary
    ;;
  fast)
    if [ "${ULTRA_FAST}" = "true" ]; then
      ULTRA_FAST=false
      set_env ULTRA_FAST_MODE false
      echo "[*] ULTRA_FAST_MODE -> false -- OFF (all active providers)"
    else
      ULTRA_FAST=true
      set_env ULTRA_FAST_MODE true
      echo "[*] ULTRA_FAST_MODE -> true -- ON (VidRock + Vidora Prism + MovySX only)"
    fi
    # Restart only the addon server so the Cloudflare HTTPS URL stays intact
    if [ -f "${PLIST_PATH}" ] && command -v launchctl >/dev/null 2>&1; then
      launchctl unload "${PLIST_PATH}" 2>/dev/null || true
      sleep 0.4
      launchctl load -w "${PLIST_PATH}" 2>/dev/null || true
    else
      pkill -f "${INSTALL_DIR}/moviebox-stremio-addon" 2>/dev/null || true
      sleep 0.5
      cd "${INSTALL_DIR}" && nohup "${INSTALL_DIR}/moviebox-stremio-addon" >> "${ADDON_LOG}" 2>&1 &
    fi
    for _ in $(seq 1 16); do
      is_healthy && break
      sleep 0.5
    done
    show_summary
    ;;
  logs)
    tail -n 40 "${ADDON_LOG}" 2>/dev/null || echo "(empty)"
    if [ -s "${INSTALL_DIR}/addon.err.log" ]; then
      echo "=== addon.err.log ==="
      tail -n 30 "${INSTALL_DIR}/addon.err.log"
    fi
    if [ -s "${TUNNEL_LOG}" ]; then
      echo "=== tunnel.log (${TUNNEL_LOG}) ==="
      tail -n 20 "${TUNNEL_LOG}"
    fi
    ;;
  *)
    echo "Usage: addon [start|fast|restart|stop|status|url|logs]"
    exit 1
    ;;
esac
EOF
chmod +x "${ADDON_SCRIPT}"
ln -sf "${ADDON_SCRIPT}" "${BIN_DIR}/addon"

PATH_HINT=0
case ":${PATH}:" in
  *":${BIN_DIR}:"*) ;;
  *)
    PATH_HINT=1
    for rc in "${HOME}/.zshrc" "${HOME}/.bash_profile"; do
      if ! grep -q '# moviebox-addon-path' "${rc}" 2>/dev/null; then
        printf '\n# moviebox-addon-path\nexport PATH="$HOME/.local/bin:$PATH"\n' >> "${rc}"
      fi
    done
    ;;
esac

bash "${ADDON_SCRIPT}" start
echo ""
echo " [TIP] Anytime the server stops or you need your links again, just type:  addon"
if [ "${PATH_HINT}" = "1" ]; then
  echo "       (Open a new terminal or run: export PATH=\"\$HOME/.local/bin:\$PATH\")"
fi
echo "       Remove auto-start: launchctl unload '${PLIST_PATH}' '${TUNNEL_PLIST_PATH}' 2>/dev/null; rm -f '${PLIST_PATH}' '${TUNNEL_PLIST_PATH}'"
echo "       Re-run this script anytime to update to the latest version."
