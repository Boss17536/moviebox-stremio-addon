# Contributing to Rust Media Resolver

Thank you for your interest in contributing to **Rust Media Resolver** (`moviebox-stremio-addon`)! Whether you're fixing a bug, improving caching or proxy throughput, adding a provider, or polishing documentation, your help is welcome.

---

## 1. Getting Started

### Prerequisites

- **Rust toolchain** (Edition 2021, stable `rustc` & `cargo`): install via [rustup.rs](https://rustup.rs/)
- **Git**

### Fork, Clone & Test

```bash
# 1. Fork the repository on GitHub, then clone your fork
git clone https://github.com/<your-username>/moviebox-stremio-addon.git
cd moviebox-stremio-addon

# 2. Create a local .env from the template (never commit .env!)
cp .env.example .env

# 3. Run the full test suite
cargo test --all-targets

# 4. Run locally in release mode
cargo run --release
```

> **Windows note:** If you use the GNU toolchain (`stable-x86_64-pc-windows-gnu`), ensure MinGW `gcc` is on your `PATH` before running `cargo test --all-targets`.

---

## 2. Project Structure

- `src/server.rs` — Axum HTTP routes, middleware, auth, and log redaction
- `src/cache.rs` — Lock-free `DashMap` + SQLite WAL persistence and request coalescing
- `src/providers/` — Modular stream/subtitle providers, `ProviderHub` orchestration, and `ranking.rs`
- `src/proxy.rs` — Range ring-buffer proxy and zero-copy HLS/DASH rewriters
- `src/security.rs` — HMAC-SHA256 token signing and SSRF validation
- `tests/integration_tests.rs` — End-to-end integration and security tests
- `scripts/` — One-command installers for Windows, macOS, Linux, and Termux

See [`docs/ARCHITECTURE.md`](docs/ARCHITECTURE.md) for a full technical walkthrough.

---

## 3. Guidelines & Standards

- **Format & Lint**: Run `cargo fmt --check` and `cargo clippy --all-targets` before opening a pull request.
- **Test Locally First**: All tests (`cargo test --all-targets`) must pass with zero warnings. Add unit or integration tests in `tests/integration_tests.rs` for new behavior or bug fixes.
- **Security Rules**:
  - Never commit `.env`, personal `SECRET_KEY` values, or API keys.
  - Every new outbound playback or subtitle URL **must** pass `validate_playback_url` (SSRF guard).
  - Never log unredacted `SECRET_KEY` or signed proxy tokens.
- **Provider Contributions**:
  - Respect timeouts, circuit breakers, and `DIRECT_LINK_MODE` (skip providers requiring custom `Referer`/`Origin`/`Cookie` headers when direct-link mode is enabled).
  - Avoid providers that inject telemetry, require unsafe JS `eval`/VM execution, or return decoy/honeypot streams.

---

## 4. Submitting a Pull Request

1. Create a descriptive branch from `main` (e.g., `feat/provider-xyz`, `fix/hls-seek-bug`, `perf/cache-eviction`).
2. Keep commits focused and clear.
3. Open a Pull Request against `main` describing:
   - **What changed** and **why**
   - **How you tested it** (include `cargo test --all-targets` output or benchmark results if applicable)
   - Any related issue numbers (e.g., `Fixes #123`).

---

## 5. Issue Labels

We organize issues with the following labels to help contributors jump in quickly:

| Label | Meaning |
| :--- | :--- |
| `good first issue` | Beginner-friendly tasks with clear scope |
| `help wanted` | Community PRs are especially welcome |
| `bug` | Something isn't working as expected |
| `feature request` | Proposals for new capabilities or customization options |
| `performance` | Latency, caching, concurrency, or memory optimizations |
| `rust` | Rust codebase, dependencies, or toolchain work |
| `documentation` | README, architecture docs, benchmarks, or guides |
