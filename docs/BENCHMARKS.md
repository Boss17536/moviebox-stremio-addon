# Performance Benchmarks

This document publishes measured results, test conditions, and reproducible scripts for **Rust Media Resolver** (`moviebox-stremio-addon`).

---

## 1. Test Environment

| Parameter | Value |
| :--- | :--- |
| **Version** | `v0.2.3` (`Cargo.toml` release profile: `opt-level = 3`, `lto = "thin"`, `codegen-units = 1`, `strip = true`) |
| **OS / Arch** | Windows 11 (`x86_64`) |
| **Bind Endpoint** | `http://127.0.0.1:7000` (localhost, eliminating external tunnel variance) |
| **Mode** | `ULTRA_FAST_MODE=false`, `DIRECT_LINK_MODE=false` (default full multi-provider mode) |
| **Date Measured** | 2026-12-29 |

---

## 2. Measured Results

### HTTP & Cache Latency

| Endpoint / Scenario | Runs | Min | Median | Max | Payload |
| :--- | :--- | :--- | :--- | :--- | :--- |
| `GET /{SECRET_KEY}/manifest.json` | 20 | 0.78 ms | **0.87 ms** | 1.38 ms | 372 B |
| `GET /{SECRET_KEY}/health` | 20 | 0.78 ms | **1.04 ms** | 32.68 ms | 2,669 B |
| Warm RAM cache hit (`tt1375666` — *Inception*) | 20 | 0.98 ms | **1.10 ms** | 1.53 ms | 1,898 B |
| Warm RAM cache hit (`tt0468569` — *The Dark Knight*) | 10 | 0.97 ms | **1.17 ms** | 2.07 ms | 1,947 B |
| Cold multi-provider lookup (`tt0133093` — *The Matrix*) | 1 | — | **1,341 ms** | — | 1,434 B |
| Cold multi-provider lookup (`tt0468569` — *The Dark Knight*) | 1 | — | **5,240 ms** | — | 1,944 B |

> **Why cold lookups vary:** Cold latency depends on upstream provider response times, your ISP routing, and whether an English 1080p+ match arrives early enough to trigger the `SOFT_GRACE_MS` (`800 ms`) early exit. All cold lookups are hard-capped at `7.0 s` in `ProviderHub`.

### Memory Footprint & Binary Size

| Metric | Measured Value |
| :--- | :--- |
| **Idle Working Set (RAM)** | **24.2 MB** |
| **Active Working Set (after cold lookups + cache warmups)** | **28.8 – 30.4 MB** |
| **Linux `x86_64` musl release archive** | **5.28 MiB** (`5,534,038` B) |
| **Linux `aarch64` musl release archive** | **4.95 MiB** (`5,194,784` B) |
| **macOS `arm64` release archive** | **4.90 MiB** (`5,140,371` B) |
| **macOS `x86_64` release archive** | **5.21 MiB** (`5,463,152` B) |
| **Android `aarch64` release archive** | **5.07 MiB** (`5,316,793` B) |
| **Windows `x86_64` uncompressed `.exe`** | **11.67 MiB** (`12,237,824` B) |

---

## 3. How to Reproduce Locally

Ensure the server is running locally (`addon` or `cargo run --release`), then run the script for your OS.

### Windows (PowerShell)

```powershell
$ProgressPreference = 'SilentlyContinue'
$SECRET_KEY = "YOUR_SECRET_KEY_HERE"
$BASE = "http://127.0.0.1:7000/$SECRET_KEY"

function Measure-Endpoint($Url, $Runs = 20) {
    $times = for ($i = 0; $i -lt $Runs; $i++) {
        $sw = [System.Diagnostics.Stopwatch]::StartNew()
        $resp = Invoke-WebRequest -Uri $Url -UseBasicParsing -TimeoutSec 15
        $sw.Stop()
        $sw.Elapsed.TotalMilliseconds
    }
    $sorted = $times | Sort-Object
    [PSCustomObject]@{
        Endpoint  = $Url.Replace($BASE, "")
        Runs      = $Runs
        Min_ms    = [math]::Round($sorted[0], 2)
        Median_ms = [math]::Round($sorted[[math]::Floor($Runs / 2)], 2)
        Max_ms    = [math]::Round($sorted[-1], 2)
        Status    = $resp.StatusCode
    }
}

Measure-Endpoint "$BASE/manifest.json" 20 | Format-Table -AutoSize
Measure-Endpoint "$BASE/health" 20 | Format-Table -AutoSize
# Prime cache once, then benchmark warm RAM hits
Invoke-WebRequest "$BASE/stream/movie/tt1375666.json" -UseBasicParsing | Out-Null
Measure-Endpoint "$BASE/stream/movie/tt1375666.json" 20 | Format-Table -AutoSize

Get-Process moviebox-stremio-addon | Select-Object Name, @{N='RAM_MB';E={[math]::Round($_.WorkingSet64/1MB, 2)}}
```

### Linux / macOS / Termux (`bash` + `curl`)

```bash
SECRET_KEY="YOUR_SECRET_KEY_HERE"
BASE="http://127.0.0.1:7000/${SECRET_KEY}"

bench() {
  local path="$1"
  local runs="${2:-20}"
  echo "=== ${path} (${runs} runs) ==="
  for i in $(seq 1 "$runs"); do
    curl -s -o /dev/null -w "%{time_total}\n" "${BASE}${path}"
  done | awk '{ms=$1*1000; sum+=ms; if(NR==1||ms<min)min=ms; if(ms>max)max=ms} END {printf "avg=%.2f ms  min=%.2f ms  max=%.2f ms\n", sum/NR, min, max}'
}

bench "/manifest.json" 20
bench "/health" 20
curl -s -o /dev/null "${BASE}/stream/movie/tt1375666.json"
bench "/stream/movie/tt1375666.json" 20
```

### Comparing `ULTRA_FAST_MODE` vs. Default Mode

1. Pick an uncached IMDb ID (for example `tt0816692` or `tt0110912`).
2. Run a single cold request with `ULTRA_FAST_MODE=false` and record elapsed time.
3. Run `addon fast` (sets `ULTRA_FAST_MODE=true`), pick a fresh uncached IMDb ID, and measure again to compare cold fan-out latency.
