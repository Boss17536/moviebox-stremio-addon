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
ADDON_LOG="${INSTALL_DIR}/addon.log"
ADDON_PID_FILE="${INSTALL_DIR}/addon.pid"
TUNNEL_PID_FILE="${INSTALL_DIR}/tunnel.pid"

echo "[*] Acquiring Termux wake lock..."
termux-wake-lock </dev/null >/dev/null 2>&1 || true

# Install only truly missing packages (include ca-certificates for HTTPS/cloudflared on Termux)
MISSING_PKGS=()
command -v curl >/dev/null 2>&1 || MISSING_PKGS+=(curl)
command -v tar >/dev/null 2>&1 || MISSING_PKGS+=(tar)
if [ ! -f "${PREFIX:-/data/data/com.termux/files/usr}/etc/tls/cert.pem" ] && [ ! -f /etc/ssl/certs/ca-certificates.crt ]; then
  MISSING_PKGS+=(ca-certificates)
fi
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

kill_pid_file() {
  local f="$1"
  if [ -f "${f}" ]; then
    local pid
    pid="$(tr -d ' \r\n' < "${f}" 2>/dev/null || true)"
    if [ -n "${pid}" ] && kill -0 "${pid}" 2>/dev/null; then
      kill "${pid}" 2>/dev/null || true
      sleep 0.3
      kill -9 "${pid}" 2>/dev/null || true
    fi
    rm -f "${f}"
  fi
}

echo "[*] Stopping any existing addon instance (keeping active tunnel alive unless NEW_TUNNEL=1)..."
kill_pid_file "${ADDON_PID_FILE}"
if command -v tmux >/dev/null 2>&1; then
  tmux kill-session -t moviebox-addon 2>/dev/null || true
fi
pkill -x moviebox-stremio-addon 2>/dev/null || true

if [ "${ENABLE_TUNNEL}" = "0" ] || [ "${NEW_TUNNEL:-0}" = "1" ]; then
  kill_pid_file "${TUNNEL_PID_FILE}"
  if command -v tmux >/dev/null 2>&1; then
    tmux kill-session -t moviebox-tunnel 2>/dev/null || true
  fi
  pkill -x cloudflared 2>/dev/null || true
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
  SECRET_KEY="$(grep -E '(^|[^A-Za-z0-9_])SECRET_KEY=' "${INSTALL_DIR}/.env" | tail -n1 | sed 's/.*SECRET_KEY=//' | tr -d '\r"'\'' ')"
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

# Create reusable background start & stop scripts (separate addon vs tunnel, PID-file tracked, no pkill -f self-match)
cat > "${START_SCRIPT}" <<'EOF'
#!/data/data/com.termux/files/usr/bin/bash
INSTALL_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ENV_FILE="${INSTALL_DIR}/.env"
TUNNEL_LOG="${INSTALL_DIR}/tunnel.log"
ADDON_LOG="${INSTALL_DIR}/addon.log"
ADDON_PID_FILE="${INSTALL_DIR}/addon.pid"
TUNNEL_PID_FILE="${INSTALL_DIR}/tunnel.pid"
URL_FILE="${INSTALL_DIR}/current-url.txt"
MODE="${1:-all}"

read_env() {
  grep -E "(^|[^A-Za-z0-9_])$1=" "${ENV_FILE}" 2>/dev/null | tail -n1 | sed "s/.*$1=//" | tr -d '\r"'\'' ' || true
}
pid_alive() {
  local f="$1"
  [ -f "${f}" ] || return 1
  local pid
  pid="$(tr -d ' \r\n' < "${f}" 2>/dev/null || true)"
  [ -n "${pid}" ] && kill -0 "${pid}" 2>/dev/null
}
stop_pid_file() {
  local f="$1"
  if [ -f "${f}" ]; then
    local pid
    pid="$(tr -d ' \r\n' < "${f}" 2>/dev/null || true)"
    if [ -n "${pid}" ] && kill -0 "${pid}" 2>/dev/null; then
      kill "${pid}" 2>/dev/null || true
      sleep 0.2
      kill -9 "${pid}" 2>/dev/null || true
    fi
    rm -f "${f}"
  fi
}

SECRET_KEY="$(read_env SECRET_KEY)"
PORT="$(read_env PORT)"; PORT="${PORT:-7000}"
ENABLE_TUNNEL=1
if [ "${DISABLE_TUNNEL:-0}" = "1" ] || [ -f "${INSTALL_DIR}/.no-tunnel" ] || ! command -v cloudflared >/dev/null 2>&1; then
  ENABLE_TUNNEL=0
fi

termux-wake-lock </dev/null >/dev/null 2>&1 || true
cd "${INSTALL_DIR}" || exit 1

start_addon_proc() {
  stop_pid_file "${ADDON_PID_FILE}"
  if command -v tmux >/dev/null 2>&1 && [ -z "${NO_TMUX:-}" ]; then
    tmux kill-session -t moviebox-addon 2>/dev/null || true
    tmux new-session -d -s moviebox-addon "cd '${INSTALL_DIR}' && echo \$\$ > '${ADDON_PID_FILE}' && while true; do ./moviebox-stremio-addon >> '${ADDON_LOG}' 2>&1; sleep 3; done"
  else
    nohup bash -c "cd '${INSTALL_DIR}' && echo \$\$ > '${ADDON_PID_FILE}' && while true; do ./moviebox-stremio-addon >> '${ADDON_LOG}' 2>&1; sleep 3; done" </dev/null >/dev/null 2>&1 &
  fi
}

start_tunnel_proc() {
  local proto="${1:-default}"
  stop_pid_file "${TUNNEL_PID_FILE}"
  if command -v tmux >/dev/null 2>&1 && [ -z "${NO_TMUX:-}" ]; then
    tmux kill-session -t moviebox-tunnel 2>/dev/null || true
  fi
  rm -f "${TUNNEL_LOG}"
  local cf_args="tunnel --no-autoupdate --url http://127.0.0.1:${PORT}"
  if [ "${proto}" = "http2" ]; then
    cf_args="tunnel --no-autoupdate --edge-ip-version 4 --protocol http2 --url http://127.0.0.1:${PORT}"
  fi
  if command -v tmux >/dev/null 2>&1 && [ -z "${NO_TMUX:-}" ]; then
    tmux new-session -d -s moviebox-tunnel "echo \$\$ > '${TUNNEL_PID_FILE}' && while true; do cloudflared ${cf_args} > '${TUNNEL_LOG}' 2>&1; sleep 5; done"
  else
    nohup bash -c "echo \$\$ > '${TUNNEL_PID_FILE}' && while true; do cloudflared ${cf_args} > '${TUNNEL_LOG}' 2>&1; sleep 5; done" </dev/null >/dev/null 2>&1 &
  fi
}

case "${MODE}" in
  addon)
    start_addon_proc
    ;;
  tunnel)
    if [ "${ENABLE_TUNNEL}" = "1" ]; then
      start_tunnel_proc default
    fi
    ;;
  tunnel-http2)
    if [ "${ENABLE_TUNNEL}" = "1" ]; then
      start_tunnel_proc http2
    fi
    ;;
  all)
    if ! pid_alive "${ADDON_PID_FILE}"; then
      start_addon_proc
    fi
    if [ "${ENABLE_TUNNEL}" = "1" ] && ! pid_alive "${TUNNEL_PID_FILE}"; then
      start_tunnel_proc default
    fi
    ;;
esac
EOF
chmod +x "${START_SCRIPT}"

cat > "${STOP_SCRIPT}" <<'EOF'
#!/data/data/com.termux/files/usr/bin/bash
INSTALL_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ADDON_PID_FILE="${INSTALL_DIR}/addon.pid"
TUNNEL_PID_FILE="${INSTALL_DIR}/tunnel.pid"
MODE="${1:-all}"

kill_tree() {
  local f="$1"
  if [ -f "${f}" ]; then
    local pid
    pid="$(tr -d ' \r\n' < "${f}" 2>/dev/null || true)"
    if [ -n "${pid}" ] && kill -0 "${pid}" 2>/dev/null; then
      # Kill child processes spawned by the watchdog shell, then the watchdog itself
      if command -v pkill >/dev/null 2>&1; then
        pkill -P "${pid}" 2>/dev/null || true
      fi
      kill "${pid}" 2>/dev/null || true
      sleep 0.2
      kill -9 "${pid}" 2>/dev/null || true
    fi
    rm -f "${f}"
  fi
}

if [ "${MODE}" = "all" ] || [ "${MODE}" = "addon" ]; then
  if command -v tmux >/dev/null 2>&1 && [ -z "${NO_TMUX:-}" ]; then
    tmux kill-session -t moviebox-addon 2>/dev/null || true
  fi
  kill_tree "${ADDON_PID_FILE}"
  if command -v pkill >/dev/null 2>&1 && [ -z "${ADDON_TEST_MODE:-}" ]; then
    pkill -x moviebox-stremio-addon 2>/dev/null || true
  fi
fi

if [ "${MODE}" = "all" ] || [ "${MODE}" = "tunnel" ]; then
  if command -v tmux >/dev/null 2>&1 && [ -z "${NO_TMUX:-}" ]; then
    tmux kill-session -t moviebox-tunnel 2>/dev/null || true
  fi
  kill_tree "${TUNNEL_PID_FILE}"
  if command -v pkill >/dev/null 2>&1 && [ -z "${ADDON_TEST_MODE:-}" ]; then
    pkill -x cloudflared 2>/dev/null || true
  fi
fi

if [ "${MODE}" = "all" ]; then
  echo "[OK] Stopped MovieBox Stremio Addon and tunnel."
fi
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
TUNNEL_PID_FILE="${INSTALL_DIR}/tunnel.pid"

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
is_lan_ip() {
  local ip="${1:-}"
  case "$ip" in
    192.168.*|10.*|172.1[6-9].*|172.2[0-9].*|172.3[0-1].*)
      echo "$ip" | grep -Eq '^[0-9]{1,3}(\.[0-9]{1,3}){3}$'
      ;;
    *) return 1 ;;
  esac
}
detect_lan_ip() {
  local ip=""
  # 1. Termux:API (works even on strict Android 11-16 when Termux:API is installed)
  if command -v termux-wifi-connectioninfo >/dev/null 2>&1; then
    ip="$(termux-wifi-connectioninfo 2>/dev/null | sed -n 's/.*"ip"[[:space:]]*:[[:space:]]*"\([0-9.]*\)".*/\1/p' | head -n1 || true)"
    is_lan_ip "$ip" && { echo "$ip"; return 0; }
  fi
  # 2. iproute2 / Android /system/bin/ip
  local ip_bin=""
  for cand in "$(command -v ip 2>/dev/null || true)" /system/bin/ip; do
    [ -n "$cand" ] && [ -x "$cand" ] && { ip_bin="$cand"; break; }
  done
  if [ -n "$ip_bin" ]; then
    ip="$("$ip_bin" -4 route get 1.1.1.1 2>/dev/null | awk '{for(i=1;i<=NF;i++) if($i=="src") {print $(i+1); exit}}' || true)"
    is_lan_ip "$ip" && { echo "$ip"; return 0; }
    for iface in wlan0 wlan1 swlan0 eth0; do
      ip="$("$ip_bin" -4 addr show "$iface" 2>/dev/null | awk '/inet /{print $2; exit}' | cut -d/ -f1 || true)"
      is_lan_ip "$ip" && { echo "$ip"; return 0; }
    done
    ip="$("$ip_bin" -4 addr show 2>/dev/null | awk '/inet /{print $2}' | cut -d/ -f1 | grep -E '^(192\.168\.|10\.|172\.(1[6-9]|2[0-9]|3[0-1])\.)' | head -n1 || true)"
    is_lan_ip "$ip" && { echo "$ip"; return 0; }
  fi
  # 3. ifconfig (net-tools / busybox / toybox)
  local ifc_bin=""
  for cand in "$(command -v ifconfig 2>/dev/null || true)" /system/bin/ifconfig; do
    [ -n "$cand" ] && [ -x "$cand" ] && { ifc_bin="$cand"; break; }
  done
  if [ -n "$ifc_bin" ]; then
    for iface in wlan0 wlan1 swlan0 eth0; do
      ip="$("$ifc_bin" "$iface" 2>/dev/null | awk '/inet /{print $2; exit}' | sed 's/^addr://' || true)"
      is_lan_ip "$ip" && { echo "$ip"; return 0; }
    done
    ip="$("$ifc_bin" 2>/dev/null | awk '/inet /{print $2}' | sed 's/^addr://' | grep -E '^(192\.168\.|10\.|172\.(1[6-9]|2[0-9]|3[0-1])\.)' | head -n1 || true)"
    is_lan_ip "$ip" && { echo "$ip"; return 0; }
  fi
  # 4. Android system properties (legacy Wi-Fi DHCP property)
  if command -v getprop >/dev/null 2>&1; then
    ip="$(getprop dhcp.wlan0.ipaddress 2>/dev/null | tr -d '\r ' || true)"
    is_lan_ip "$ip" && { echo "$ip"; return 0; }
  fi
  # 5. hostname -I
  if command -v hostname >/dev/null 2>&1; then
    ip="$(hostname -I 2>/dev/null | tr ' ' '\n' | grep -E '^(192\.168\.|10\.|172\.(1[6-9]|2[0-9]|3[0-1])\.)' | head -n1 || true)"
    is_lan_ip "$ip" && { echo "$ip"; return 0; }
  fi
  # 6. UDP getsockname() via python3/python/node if already installed (bypasses Android netlink blocks)
  for py in python3 python; do
    if command -v "$py" >/dev/null 2>&1; then
      ip="$("$py" -c "import socket; s=socket.socket(socket.AF_INET,socket.SOCK_DGRAM); s.connect(('1.1.1.1',80)); print(s.getsockname()[0]); s.close()" 2>/dev/null || true)"
      is_lan_ip "$ip" && { echo "$ip"; return 0; }
    fi
  done
  if command -v node >/dev/null 2>&1; then
    ip="$(node -e "const os=require('os'); for (const list of Object.values(os.networkInterfaces())) for (const a of list||[]) if (a.family==='IPv4'&&!a.internal&&/^(192\.168\.|10\.|172\.(1[6-9]|2[0-9]|3[0-1])\.)/.test(a.address)) {console.log(a.address); process.exit(0)}" 2>/dev/null || true)"
    is_lan_ip "$ip" && { echo "$ip"; return 0; }
  fi
  return 0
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
pid_alive() {
  local f="$1"
  [ -f "${f}" ] || return 1
  local pid
  pid="$(tr -d ' \r\n' < "${f}" 2>/dev/null || true)"
  [ -n "${pid}" ] && kill -0 "${pid}" 2>/dev/null
}
tunnel_running() {
  if pid_alive "${TUNNEL_PID_FILE}"; then
    return 0
  fi
  command -v pgrep >/dev/null 2>&1 && pgrep -x cloudflared >/dev/null 2>&1
}

tunnel_dns_ready() {
  local host resp
  host="$(echo "$1" | sed -E 's|^https?://([^/]+).*|\1|')"
  resp="$(curl -fsS --max-time 3 -H "Accept: application/dns-json" \
    "https://cloudflare-dns.com/dns-query?name=${host}&type=A" 2>/dev/null || true)"
  echo "${resp}" | grep -q '"Status":0' && echo "${resp}" | grep -q '"Answer"'
}

wait_for_tunnel_url() {
  local max_ticks="$1"
  local url=""
  for _ in $(seq 1 "${max_ticks}"); do
    url="$(read_tunnel_url)"
    if [ -n "${url}" ]; then
      echo "${url}"
      return 0
    fi
    sleep 0.5
  done
  return 1
}

show_summary() {
  local healthy="Not responding (run: addon logs)"
  if is_healthy; then healthy="Running"; fi
  local turl="" tver=0
  if [ "${ENABLE_TUNNEL}" = "1" ] && tunnel_running; then
    turl="$(read_tunnel_url)"
    if [ -n "${turl}" ] && tunnel_dns_ready "${turl}"; then
      if curl -fsS --max-time 3 "${turl}${BASE_PREFIX}/health" >/dev/null 2>&1 \
        || curl -fsS --doh-url https://cloudflare-dns.com/dns-query --max-time 3 "${turl}${BASE_PREFIX}/health" >/dev/null 2>&1; then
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
  if ! is_healthy && [ -s "${ADDON_LOG}" ]; then
    echo " [!] Last addon.log lines:"
    tail -n 5 "${ADDON_LOG}" | sed 's/^/     /'
  fi
  if [ -n "${turl}" ]; then
    echo ""
    echo " [BEST] Universal HTTPS URL (Stremio & Nuvio on Phone, TV, PC):"
    echo "   ${turl}${BASE_PREFIX}/manifest.json"
    if [ "${tver}" = "1" ]; then
      echo "   (Live HTTPS verified; resets on phone restart)"
    else
      echo "   (If it fails to load, wait ~1-3 min for Cloudflare DNS; check: addon status)"
    fi
    echo ""
  elif [ "${ENABLE_TUNNEL}" = "1" ] && ! command -v cloudflared >/dev/null 2>&1; then
    echo " [!] cloudflared is not installed. Run: pkg install -y cloudflared"
  elif [ "${ENABLE_TUNNEL}" = "1" ] && ! tunnel_running; then
    echo " [!] Tunnel is stopped. Run: addon"
  elif [ "${ENABLE_TUNNEL}" = "1" ]; then
    echo " [!] Tunnel URL not ready yet. Check: ${TUNNEL_LOG}"
    if [ -s "${TUNNEL_LOG}" ]; then
      echo "     Last tunnel.log lines:"
      tail -n 5 "${TUNNEL_LOG}" | sed 's/^/     /'
    fi
  fi
  echo " This Phone URL (Stremio/Nuvio) : ${LOCAL_BASE}/manifest.json"
  if [ "${BIND_ADDR}" = "0.0.0.0" ]; then
    if [ -n "${lan_ip}" ]; then
      echo " Home Wi-Fi LAN (Same Wi-Fi)    : http://${lan_ip}:${PORT}${BASE_PREFIX}/manifest.json"
      echo "                                  (Use on same Wi-Fi in Nuvio/HTTP clients; use HTTPS link above for Stremio TV/Web)"
    else
      echo " Home Wi-Fi LAN (Same Wi-Fi)    : http://<PHONE-WIFI-IP>:${PORT}${BASE_PREFIX}/manifest.json"
      echo "                                  (Connect to Wi-Fi; find IP in Settings -> Wi-Fi -> network details)"
    fi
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
  if ! is_healthy; then
    echo "[*] Starting MovieBox Stremio Addon..."
    bash "${START_SCRIPT}" addon </dev/null
    for _ in $(seq 1 16); do
      is_healthy && break
      sleep 0.5
    done
  fi
  if [ "${ENABLE_TUNNEL}" = "1" ]; then
    local existing_url=""
    if tunnel_running; then
      existing_url="$(read_tunnel_url)"
    fi
    if [ -z "${existing_url}" ]; then
      if ! tunnel_running; then
        echo "[*] Starting Cloudflare HTTPS Tunnel..."
        bash "${START_SCRIPT}" tunnel </dev/null
      fi
      echo "[*] Waiting for Cloudflare HTTPS Tunnel URL (~5s)..."
      if t="$(wait_for_tunnel_url 24)"; then
        echo "${t}${BASE_PREFIX}/manifest.json" > "${URL_FILE}"
      else
        # Mobile carriers / 5G often drop UDP 7844 (QUIC); retry once over IPv4 + HTTP/2
        echo "[*] Retrying Cloudflare Tunnel over IPv4 + HTTP/2 (mobile/5G friendly)..."
        bash "${STOP_SCRIPT}" tunnel </dev/null
        sleep 0.3
        bash "${START_SCRIPT}" tunnel-http2 </dev/null
        if t="$(wait_for_tunnel_url 24)"; then
          echo "${t}${BASE_PREFIX}/manifest.json" > "${URL_FILE}"
        fi
      fi
    fi
  fi
  show_summary
}

case "${1:-start}" in
  start) do_start ;;
  restart)
    bash "${STOP_SCRIPT}" all </dev/null
    sleep 0.5
    do_start
    ;;
  stop)
    bash "${STOP_SCRIPT}" all </dev/null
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
    # Restart ONLY the addon server so the Cloudflare HTTPS URL stays intact
    bash "${STOP_SCRIPT}" addon </dev/null
    sleep 0.3
    bash "${START_SCRIPT}" addon </dev/null
    for _ in $(seq 1 16); do
      is_healthy && break
      sleep 0.5
    done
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
exec "${START_SCRIPT}" all
EOF
  chmod +x "${BOOT_SCRIPT}"
  echo "[OK] Auto-start script saved for Termux:Boot at ${BOOT_SCRIPT}"
fi

# Add aliases + interactive auto-start on Termux launch (idempotent; opt out via ~/.no-autostart or $INSTALL_DIR/.no-autostart)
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

if [ "${NO_AUTOSTART:-0}" != "1" ] && ! grep -q '# moviebox-stremio-addon autostart' "${BASHRC}" 2>/dev/null; then
  cat >> "${BASHRC}" <<EOF

# moviebox-stremio-addon autostart
if [ -z "\${MOVIEBOX_AUTOSTARTED:-}" ] && [ -z "\${TMUX:-}" ] && [ -x "${ADDON_SCRIPT}" ] && [ ! -f "${INSTALL_DIR}/.no-autostart" ]; then
  case "\$-" in
    *i*)
      export MOVIEBOX_AUTOSTARTED=1
      "${ADDON_SCRIPT}" start
      ;;
  esac
fi
EOF
  echo "[OK] Enabled auto-start when opening Termux (disable: touch ${INSTALL_DIR}/.no-autostart)"
fi

# Ensure login shells also source ~/.bashrc
BASH_PROFILE="${HOME}/.bash_profile"
if [ ! -f "${BASH_PROFILE}" ] || ! grep -q '\.bashrc' "${BASH_PROFILE}" 2>/dev/null; then
  cat >> "${BASH_PROFILE}" <<'EOF'

# Source ~/.bashrc for interactive login shells
[ -f "$HOME/.bashrc" ] && . "$HOME/.bashrc"
EOF
fi

bash "${ADDON_SCRIPT}" start
echo ""
echo " [TIP] Now whenever you open Termux, the server auto-starts and prints your links!"
echo "       Or type 'addon' anytime (disable auto-start: touch ${INSTALL_DIR}/.no-autostart)."
echo "       Termux:Boot : Install free 'Termux:Boot' from F-Droid & open it once to auto-start on reboot."
echo "       Stay Alive  : Android Settings -> Apps -> Termux -> Battery -> Unrestricted"
}

main "$@"
