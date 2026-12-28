#!/data/data/com.termux/files/usr/bin/bash
set -euo pipefail

main() {
REPO="${ADDON_REPO:-Boss17536/moviebox-stremio-addon}"
INSTALL_DIR="${ADDON_DIR:-$HOME/moviebox-stremio-addon}"
BIND_ADDR="0.0.0.0"
if [ "${LOCAL_ONLY:-0}" = "1" ]; then
  BIND_ADDR="127.0.0.1"
fi
ENABLE_TUNNEL="1"
if [ "${DISABLE_TUNNEL:-0}" = "1" ]; then
  ENABLE_TUNNEL="0"
fi
ASSET="moviebox-stremio-addon-android-aarch64.tar.gz"
DOWNLOAD_URL="https://github.com/${REPO}/releases/latest/download/${ASSET}"
BOOT_DIR="${HOME}/.termux/boot"
BOOT_SCRIPT="${BOOT_DIR}/moviebox-stremio-addon.sh"
START_SCRIPT="${INSTALL_DIR}/start.sh"
STOP_SCRIPT="${INSTALL_DIR}/stop.sh"
ADDON_SCRIPT="${INSTALL_DIR}/addon.sh"
if [ -d "${PREFIX:-/data/data/com.termux/files/usr}/bin" ]; then
  BIN_DIR="${PREFIX:-/data/data/com.termux/files/usr}/bin"
else
  BIN_DIR="${HOME}/.local/bin"
fi
URL_FILE="${INSTALL_DIR}/current-url.txt"
TUNNEL_LOG="${INSTALL_DIR}/tunnel.log"

echo "[*] Acquiring Termux wake lock..."
termux-wake-lock </dev/null >/dev/null 2>&1 || true

# Install only truly missing packages (no openssl-tool or tmux needed)
MISSING_PKGS=()
command -v curl >/dev/null 2>&1 || MISSING_PKGS+=(curl)
command -v tar >/dev/null 2>&1 || MISSING_PKGS+=(tar)
if [ "${ENABLE_TUNNEL}" = "1" ] && ! command -v cloudflared >/dev/null 2>&1; then
  MISSING_PKGS+=(cloudflared)
fi

if [ "${#MISSING_PKGS[@]}" -gt 0 ]; then
  echo "[*] Installing ${MISSING_PKGS[*]} (one-time)..."
  export DEBIAN_FRONTEND=noninteractive
  if ! apt-get install -y -o Dpkg::Options::="--force-confold" "${MISSING_PKGS[@]}" </dev/null; then
    apt-get update </dev/null || true
    apt-get install -y -o Dpkg::Options::="--force-confold" "${MISSING_PKGS[@]}" </dev/null || echo "[!] Could not install ${MISSING_PKGS[*]}. Continuing..."
  fi
fi

mkdir -p "${INSTALL_DIR}/data"
cd "${INSTALL_DIR}"

echo "[*] Stopping any existing addon instance (keeping active tunnel alive unless NEW_TUNNEL=1)..."
pkill -f "${INSTALL_DIR}/moviebox-stremio-addon" 2>/dev/null || true
if command -v tmux >/dev/null 2>&1; then
  tmux kill-session -t moviebox-addon 2>/dev/null || true
fi
if [ "${ENABLE_TUNNEL}" = "0" ] || [ "${NEW_TUNNEL:-0}" = "1" ]; then
  pkill -f "cloudflared tunnel --no-autoupdate --url http://127.0.0.1:" 2>/dev/null || true
  if command -v tmux >/dev/null 2>&1; then
    tmux kill-session -t moviebox-tunnel 2>/dev/null || true
  fi
fi

echo "[*] Downloading latest Android aarch64 release..."
curl -fSL --connect-timeout 10 --retry 3 --retry-delay 2 "${DOWNLOAD_URL}" -o "${ASSET}"
curl -fSL --connect-timeout 10 --retry 3 --retry-delay 2 "https://github.com/${REPO}/releases/latest/download/SHA256SUMS.txt" -o "SHA256SUMS.txt"

EXPECTED_HASH="$(awk -v f="${ASSET}" '$2 == f || $2 == "*"f {print tolower($1); exit}' SHA256SUMS.txt)"
if [ -z "${EXPECTED_HASH}" ]; then
  rm -f "${ASSET}" SHA256SUMS.txt
  echo "[!] SHA-256 verification failed: ${ASSET} missing from SHA256SUMS.txt. Aborting." >&2
  exit 1
fi
ACTUAL_HASH="$(sha256sum "${ASSET}" | awk '{print tolower($1)}')"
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

if [ -f "${INSTALL_DIR}/.env" ]; then
  echo "[*] Keeping existing .env"
  if [ "${BIND_ADDR}" = "0.0.0.0" ] && grep -qE '^BIND_ADDR=127\.0\.0\.1\s*$' "${INSTALL_DIR}/.env"; then
    sed -i 's/^BIND_ADDR=127\.0\.0\.1$/BIND_ADDR=0.0.0.0/' "${INSTALL_DIR}/.env"
    echo "[*] Updated BIND_ADDR to 0.0.0.0 for Home Wi-Fi / LAN access"
  fi
  SECRET_KEY="$(grep -E '(^|[^A-Za-z0-9_])SECRET_KEY=' "${INSTALL_DIR}/.env" | tail -n1 | sed 's/.*SECRET_KEY=//' | tr -d '\r"'\''')"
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

if [ "${ENABLE_TUNNEL}" = "1" ]; then
  rm -f "${INSTALL_DIR}/.no-tunnel"
else
  echo "disabled" > "${INSTALL_DIR}/.no-tunnel"
fi

# Create reusable background start & stop scripts with auto-restart watchdog
cat > "${START_SCRIPT}" <<EOF
#!/data/data/com.termux/files/usr/bin/bash
INSTALL_DIR="${INSTALL_DIR}"
TUNNEL_LOG="${TUNNEL_LOG}"
URL_FILE="${URL_FILE}"
ENABLE_TUNNEL="${ENABLE_TUNNEL}"
if [ -f "\${INSTALL_DIR}/.no-tunnel" ]; then ENABLE_TUNNEL="0"; fi

termux-wake-lock </dev/null >/dev/null 2>&1 || true
cd "\${INSTALL_DIR}" || exit 1

read_env() {
  grep -E "(^|[^A-Za-z0-9_])\$1=" "\${INSTALL_DIR}/.env" 2>/dev/null | tail -n1 | sed "s/.*\$1=//" | tr -d '\r"'\'' '
}
SECRET_KEY="\$(read_env SECRET_KEY)"
PORT="\$(read_env PORT)"; PORT="\${PORT:-7000}"

# Stop duplicates cleanly
pkill -f "\${INSTALL_DIR}/moviebox-stremio-addon" 2>/dev/null || true
pkill -f "cloudflared tunnel --no-autoupdate --url http://127.0.0.1:\${PORT}" 2>/dev/null || true
if command -v tmux >/dev/null 2>&1; then
  tmux kill-session -t moviebox-addon 2>/dev/null || true
  tmux kill-session -t moviebox-tunnel 2>/dev/null || true
  tmux new-session -d -s moviebox-addon "while true; do cd '\${INSTALL_DIR}' && ./moviebox-stremio-addon >> addon.log 2>&1; sleep 3; done"
else
  nohup bash -c "while true; do cd '\${INSTALL_DIR}' && ./moviebox-stremio-addon >> addon.log 2>&1; sleep 3; done" </dev/null >/dev/null 2>&1 &
fi

rm -f "\${TUNNEL_LOG}"
if [ "\${ENABLE_TUNNEL}" = "1" ] && command -v cloudflared >/dev/null 2>&1; then
  if command -v tmux >/dev/null 2>&1; then
    tmux new-session -d -s moviebox-tunnel "while true; do cloudflared tunnel --no-autoupdate --url http://127.0.0.1:\${PORT} > '\${TUNNEL_LOG}' 2>&1; sleep 5; done"
  else
    nohup bash -c "while true; do cloudflared tunnel --no-autoupdate --url http://127.0.0.1:\${PORT} > '\${TUNNEL_LOG}' 2>&1; sleep 5; done" </dev/null >/dev/null 2>&1 &
  fi
fi

(
  for _ in \$(seq 1 40); do
    if [ -f "\${TUNNEL_LOG}" ]; then
      URL="\$(grep -Eo 'https://[a-z0-9-]+\.trycloudflare\.com' "\${TUNNEL_LOG}" 2>/dev/null | head -n1 || true)"
      if [ -n "\${URL}" ]; then
        echo "\${URL}/\${SECRET_KEY}/manifest.json" > "\${URL_FILE}"
        break
      fi
    fi
    sleep 0.5
  done
) </dev/null >/dev/null 2>&1 &
EOF
chmod +x "${START_SCRIPT}"

cat > "${STOP_SCRIPT}" <<EOF
#!/data/data/com.termux/files/usr/bin/bash
INSTALL_DIR="${INSTALL_DIR}"
PORT="\$(grep -E '(^|[^A-Za-z0-9_])PORT=' "\${INSTALL_DIR}/.env" 2>/dev/null | tail -n1 | sed 's/.*PORT=//' | tr -d '\r"'\'' ')"
PORT="\${PORT:-7000}"
if command -v tmux >/dev/null 2>&1; then
  tmux kill-session -t moviebox-addon 2>/dev/null || true
  tmux kill-session -t moviebox-tunnel 2>/dev/null || true
fi
pkill -f "\${INSTALL_DIR}/moviebox-stremio-addon" 2>/dev/null || true
pkill -f "cloudflared tunnel --no-autoupdate --url http://127.0.0.1:\${PORT}" 2>/dev/null || true
echo "[OK] Stopped MovieBox Stremio Addon and tunnel."
EOF
chmod +x "${STOP_SCRIPT}"

# Create reusable `addon` command (works immediately via Termux $PREFIX/bin/addon)
cat > "${ADDON_SCRIPT}" <<'EOF'
#!/data/data/com.termux/files/usr/bin/bash
INSTALL_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ENV_FILE="${INSTALL_DIR}/.env"
START_SCRIPT="${INSTALL_DIR}/start.sh"
STOP_SCRIPT="${INSTALL_DIR}/stop.sh"
TUNNEL_LOG="${INSTALL_DIR}/tunnel.log"
URL_FILE="${INSTALL_DIR}/current-url.txt"
ADDON_LOG="${INSTALL_DIR}/addon.log"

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
  if command -v ip >/dev/null 2>&1; then
    ip="$(ip -4 route get 1.1.1.1 2>/dev/null | awk '{for(i=1;i<=NF;i++) if($i=="src") {print $(i+1); exit}}')"
  fi
  if [ -z "$ip" ] && command -v ifconfig >/dev/null 2>&1; then
    ip="$(ifconfig wlan0 2>/dev/null | awk '/inet /{print $2; exit}' | sed 's/^addr://')"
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
ENABLE_TUNNEL=1
if [ "${DISABLE_TUNNEL:-0}" = "1" ] || [ -f "${INSTALL_DIR}/.no-tunnel" ] || ! command -v cloudflared >/dev/null 2>&1; then
  ENABLE_TUNNEL=0
fi

is_healthy() {
  curl -fsS --max-time 2 "${HEALTH_URL}" >/dev/null 2>&1
}
tunnel_running() {
  pgrep -f "cloudflared tunnel --no-autoupdate --url http://127.0.0.1:${PORT}" >/dev/null 2>&1
}

tunnel_dns_ready() {
  local host
  host="$(echo "$1" | sed -E 's|^https?://([^/]+).*|\1|')"
  curl -fsS --max-time 4 -H "Accept: application/dns-json" \
    "https://cloudflare-dns.com/dns-query?name=${host}&type=A" 2>/dev/null \
    | grep -q '"Status":0' && curl -fsS --max-time 4 -H "Accept: application/dns-json" \
    "https://cloudflare-dns.com/dns-query?name=${host}&type=A" 2>/dev/null \
    | grep -q '"Answer"'
}

show_summary() {
  local healthy="Not responding (run: addon logs)"
  if is_healthy; then healthy="Running"; fi
  local turl="" tver=0
  if [ "${ENABLE_TUNNEL}" = "1" ] && tunnel_running; then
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
    echo " [BEST] Universal HTTPS URL (Verified OK - Stremio & Nuvio on Phone, TV, PC):"
    echo "   ${turl}${BASE_PREFIX}/manifest.json"
    echo "   (Free Quick Tunnel URL resets on phone restart)"
    echo ""
  elif [ -n "${turl}" ]; then
    echo ""
    echo " [!] Cloudflare Quick Tunnel registered, waiting for trycloudflare.com DNS (~2-5 min):"
    echo "     ${turl}${BASE_PREFIX}/manifest.json"
    echo "     Keep it running (do NOT run addon restart, which resets the DNS timer!)."
    echo "     Check in ~2 min with: addon status   (or use Tailscale Funnel for instant HTTPS)"
    echo ""
  elif [ "${ENABLE_TUNNEL}" = "1" ] && ! tunnel_running; then
    echo " [!] Tunnel is stopped. Run: addon"
  elif [ "${ENABLE_TUNNEL}" = "1" ]; then
    echo " [!] Tunnel URL not ready yet. Check: ${TUNNEL_LOG}"
  fi
  echo " This Phone URL (Stremio/Nuvio) : ${LOCAL_BASE}/manifest.json"
  if [ -n "${lan_ip}" ] && [ "${BIND_ADDR}" = "0.0.0.0" ]; then
    echo " Home Wi-Fi LAN (Nuvio/HTTP)    : http://${lan_ip}:${PORT}${BASE_PREFIX}/manifest.json"
  fi
  echo " Health Check                   : ${HEALTH_URL}"
  echo " Logs                           : ${ADDON_LOG}"
  echo ""
  echo " Commands: addon (start/links) | addon fast | addon restart | addon stop | addon status | addon logs"
  if [ "${PUBLIC_MODE}" != "true" ]; then
    echo " Privacy : Keep your manifest URL private (it contains your SECRET_KEY)."
  fi
  echo "============================================================"
}

do_start() {
  if ! is_healthy || ( [ "${ENABLE_TUNNEL}" = "1" ] && ! tunnel_running ); then
    echo "[*] Starting MovieBox Stremio Addon & HTTPS tunnel..."
    bash "${START_SCRIPT}" </dev/null
    for _ in $(seq 1 16); do
      is_healthy && break
      sleep 0.5
    done
    if [ "${ENABLE_TUNNEL}" = "1" ]; then
      echo "[*] Waiting for Cloudflare HTTPS Tunnel URL (~5s)..."
      for _ in $(seq 1 40); do
        t="$(read_tunnel_url)"
        if [ -n "${t}" ]; then
          echo "${t}${BASE_PREFIX}/manifest.json" > "${URL_FILE}"
          break
        fi
        sleep 0.5
      done
    fi
  fi
  show_summary
}

case "${1:-start}" in
  start) do_start ;;
  restart)
    bash "${STOP_SCRIPT}" </dev/null
    sleep 0.5
    do_start
    ;;
  stop)
    bash "${STOP_SCRIPT}" </dev/null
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
    # Restart only the addon binary so the Cloudflare HTTPS URL stays intact
    pkill -f "${INSTALL_DIR}/moviebox-stremio-addon" 2>/dev/null || true
    sleep 1
    for _ in $(seq 1 12); do
      is_healthy && break
      sleep 0.5
    done
    if ! is_healthy; then
      bash "${START_SCRIPT}" </dev/null
      for _ in $(seq 1 16); do
        is_healthy && break
        sleep 0.5
      done
    fi
    show_summary
    ;;
  logs)
    echo "=== addon.log (${ADDON_LOG}) ==="
    tail -n 40 "${ADDON_LOG}" 2>/dev/null || echo "(empty)"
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
mkdir -p "${BIN_DIR}"
cat > "${BIN_DIR}/addon" <<EOF
#!/data/data/com.termux/files/usr/bin/bash
exec "${ADDON_SCRIPT}" "\$@"
EOF
chmod +x "${BIN_DIR}/addon"

# Automatically set up Termux:Boot script so it starts on every phone reboot
if [ "${NO_BOOT:-0}" != "1" ]; then
  mkdir -p "${BOOT_DIR}"
  cat > "${BOOT_SCRIPT}" <<EOF
#!/data/data/com.termux/files/usr/bin/bash
termux-wake-lock </dev/null >/dev/null 2>&1 || true
sleep 5
exec "${START_SCRIPT}"
EOF
  chmod +x "${BOOT_SCRIPT}"
  echo "[OK] Auto-start script saved for Termux:Boot at ${BOOT_SCRIPT}"
fi

# Add convenient shell helpers to ~/.bashrc (idempotent)
BASHRC="${HOME}/.bashrc"
if ! grep -q '# moviebox-stremio-addon helpers' "${BASHRC}" 2>/dev/null; then
  cat >> "${BASHRC}" <<EOF

# moviebox-stremio-addon helpers
alias mbstart='${ADDON_SCRIPT} start'
alias mbstop='${ADDON_SCRIPT} stop'
alias mburl='${ADDON_SCRIPT} url'
alias mblog='${ADDON_SCRIPT} logs'
EOF
fi

bash "${ADDON_SCRIPT}" start
echo ""
echo " [TIP] Anytime the server stops or you need your links again, just type:  addon"
echo "       Termux:Boot : Install free 'Termux:Boot' from F-Droid & open it once to auto-start on reboot."
echo "       Stay Alive  : Android Settings -> Apps -> Termux -> Battery -> Unrestricted"
}

main "$@"
