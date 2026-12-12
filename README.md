<p align="center">
  <img src="assets/banner.svg" alt="Muse Router — one subscription, every agent, through one local Rust router" width="100%">
</p>

<p align="center">
  <a href="https://github.com/doko89/muse-router-rs/actions/workflows/ci.yml"><img src="https://img.shields.io/github/actions/workflow/status/doko89/muse-router-rs/ci.yml?style=flat-square" alt="CI"></a>
  <img src="https://img.shields.io/badge/Rust-2024_edition-dea584?style=flat-square" alt="Rust 2024 edition">
  <img src="https://img.shields.io/badge/license-MIT-blue?style=flat-square" alt="MIT license">
  <img src="https://img.shields.io/badge/dialects-Anthropic_%7C_Responses_%7C_Chat-8b5cf6?style=flat-square" alt="Three dialects">
</p>

<p align="center">
  <b>Claude Code · Codex · API client generik</b> — satu proses lokal, satu port,<br>
  yang membuat subscription <b>Muse Code</b> bisa dipakai oleh banyak agent sekaligus.
</p>

---

## ✨ Kenapa router ini?

Subscription Muse Code kamu sebenarnya bisa berbicara ke Meta Model API — tapi hanya Muse CLI yang tahu caranya. **Muse Router** menjadi penerjemah lokalnya:

- 🔀 **Tiga dialek, satu jalur** — Anthropic Messages, OpenAI Responses, dan Chat Completions semuanya diterjemahkan ke representasi kanonis, lalu satu panggilan streaming ke upstream Meta.
- 🧭 **Mapping model otomatis** — `claude-*`, `gpt-5*`, termasuk tier `sol`/`terra`/`luna`, diarahkan ke model Muse yang setara. Nama yang kamu kirim tetap muncul di respons.
- 🛠 **Tool-first design** — namespace tools Codex, custom tools (`functions.exec`, `apply_patch`), dan item `additional_tools` ditangani end-to-end; nama tool diproteksi dari penolakan attestation upstream.
- 👁 **Media cerdas** — gambar ke model teks dialihkan otomatis ke model vision; audio/video/file ditolak secara eksplisit, tidak pura-pura diproses.
- 🔐 **Hemat credential** — `apiKey` subscription dimint sekali (cache seumur proses, backoff saat 429), token lokal dijaga constant-time, bind non-loopback wajib token.
- ⚡ **Streaming sejati** — SSE inkremental di ketiga dialek dengan encoder stateful masing-masing.

```text
Claude Code ──┐
Codex ────────┼──►  Muse Router (Rust/Axum)  ──►  Meta Model API (Responses)
API clients ──┘        canonical ⇄ 3 dialek          apiKey subscription
```

## 🚀 Quick start

```bash
git clone https://github.com/doko89/muse-router-rs.git
cd muse-router-rs
cargo build --release

# credential subscription milik router sendiri (chmod 600)
mkdir -p ~/.muse-router
# taruh {"oauthAccessToken":"...","apiKey":"..."} di ~/.muse-router/credential.json

MUSE_ROUTER_TOKEN=rahasia-lokal ./target/release/muse-router
# listening di 127.0.0.1:8787
```

Atau cukup tulis `.env` di working directory (lihat [.env.example](.env.example)):

```dotenv
PORT=8787
MUSE_ROUTER_TOKEN=rahasia-lokal
```

## 🔌 Hubungkan client-mu

**Claude Code**

```bash
export ANTHROPIC_BASE_URL=http://127.0.0.1:8787
export ANTHROPIC_AUTH_TOKEN=rahasia-lokal
export ANTHROPIC_MODEL=claude-sonnet-4-5
export ANTHROPIC_SMALL_FAST_MODEL=claude-haiku-4-5
claude
```

**Codex** (`~/.codex/config.toml`)

```toml
model = "gpt-5.6-sol"
model_provider = "muse-router"

[model_providers.muse-router]
name = "Muse Router"
base_url = "http://127.0.0.1:8787/v1"
wire_api = "responses"
env_key = "MUSE_ROUTER_TOKEN"
```

**curl (Responses)**

```bash
curl http://127.0.0.1:8787/v1/responses \
  -H "Authorization: Bearer rahasia-lokal" -H "content-type: application/json" \
  -d '{"model":"gpt-5.6-sol","input":"Halo, router!"}'
```

## 🗺️ Mapping model

| Kamu mengirim | Upstream menerima |
| --- | --- |
| `claude-opus-*` / `gpt-*-sol` | `muse-wonder-1.0` |
| `claude-sonnet-*` / `gpt-*-terra` / `gpt-5*` | `muse-spark-1.3-contributor` |
| `claude-haiku-*` / `gpt-*-luna` / `small` / `fast` | `muse-ember-1.1` |
| `muse-*` (semua dialek) | diteruskan apa adanya |

Nama `assetgen-*` (model gambar, bukan chat) selalu ditolak di endpoint chat.

## 📡 Endpoint

| Method & path | Fungsi |
| --- | --- |
| `POST /v1/messages` · `POST /anthropic/v1/messages` | Anthropic Messages |
| `GET /anthropic/v1/models` · `GET /anthropic/v1/models/{id}` | Model bentuk Anthropic |
| `POST /v1/messages/count_tokens` | Estimasi kasar token input |
| `POST /v1/responses` | OpenAI Responses |
| `POST /v1/chat/completions` | Chat Completions |
| `GET /v1/models` | Katalog model (bentuk OpenAI) |
| `GET /healthz` · `GET /readyz` | Liveness · kesiapan credential |

Di luar MVP dan ditolak eksplisit: `GET /v1/responses/{id}`, `previous_response_id`, serta stored responses.

## ⚙️ Konfigurasi

Flag CLI menang atas env proses, menang atas `.env`, menang atas config file, menang atas default.

| Flag | Env | Default |
| --- | --- | --- |
| `--bind` | `MUSE_ROUTER_BIND` / `PORT` (`.env`) | `127.0.0.1:8787` |
| `--config` | — | `~/.muse-router/config.toml`, else `./config.toml` |
| `--credential-file` | — | `~/.muse-router/credential.json` |
| `--local-token` | `MUSE_ROUTER_TOKEN` | kosong (hanya loopback) |
| `--api-key` | `MUSE_ROUTER_API_KEY` | — |
| `--upstream-base-url` | `MUSE_ROUTER_UPSTREAM_BASE_URL` | `https://api.meta.ai/v1` |

Contoh config lengkap ada di [config/config.example.toml](config/config.example.toml). Bind non-loopback **wajib** token lokal — router menolak start tanpanya.

## 🧱 Arsitektur

Workspace empat crate dengan dependensi satu arah: `domain → application → adapters → server`.

| Crate | Isi |
| --- | --- |
| `crates/domain` | Tipe kanonis, `CanonicalEvent`, error, port `ModelProvider`/`CredentialProvider` |
| `crates/application` | Alias model, katalog kapabilitas, tool-name map, media policy, effort clamp, use case `RouteCompletion` |
| `crates/adapters` | Tiga dialek (parse + render + SSE encoder), validasi media, Meta client/payload, credential + mint, config TOML |
| `crates/server` | Axum routes, auth token, CLI, health checks |

Detail kontrak per dialek dan keputusan desainnya ada di [docs/TECH_STACK.md](docs/TECH_STACK.md).

## 🛡️ Keamanan

- Credential file dibaca dari disk lokal router sendiri (`0600` disarankan); repo ini **tidak** membawa credential apa pun — cek `.gitignore`.
- Token lokal dibandingkan constant-time; header `Authorization` dan `x-api-key` sama-sama diterima.
- URL gambar privat/loopback ditolak (upstream tidak bisa menjangkau localhost); gambar inline divalidasi sniff magic bytes dan batas ukuran.
- Error upstream disanitasi sebelum dirender per dialek — body mentah dari Meta tidak diteruskan ke client.

## 🧪 Pengembangan

```bash
cargo test --workspace          # unit + integration (mock upstream wiremock)
cargo clippy --workspace --all-targets
cargo fmt --all
```

Integration test menjalankan router in-process melawan mock upstream untuk ketiga dialek, stream maupun non-stream. CI menjalankan format check, clippy `-D warnings`, dan seluruh test suite.

## 📄 Lisensi

MIT — lihat [LICENSE](LICENSE). Dibuat sebagai router lokal pribadi untuk subscription Muse Code; pastikan penggunaanmu sesuai ketentuan layanan yang berlaku.
