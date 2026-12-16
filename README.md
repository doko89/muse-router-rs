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
  <b>Claude Code · Codex · generic API clients</b> — one local process, one port,<br>
  that makes a <b>Muse Code</b> subscription usable by many agents at once.
</p>

---

## ✨ Why this router?

Your Muse Code subscription can actually talk to the Meta Model API — but only Muse CLI knows how. **Muse Router** is its local translator:

- 🔀 **Three dialects, one path** — Anthropic Messages, OpenAI Responses, and Chat Completions are all translated into one canonical form, then a single streaming call to the Meta upstream.
- 🧭 **Automatic model mapping** — `claude-*`, `gpt-5*`, including the `sol`/`terra`/`luna` tiers, are routed to their Muse equivalents. The name you sent is what gets echoed back.
- 🛠 **Tool-first design** — Codex namespace tools, custom tools (`functions.exec`, `apply_patch`), and `additional_tools` items are handled end-to-end; tool names are protected from upstream attestation rejections.
- 👁 **Smart media policy** — every catalogued model (spark, wonder, and ember) accepts images; images sent to an unknown text-only `muse-*` name reject on the latest turn (historical ones become placeholders), and audio/video/files are rejected explicitly instead of being silently faked.
- 🔐 **Frugal with credentials** — the subscription `apiKey` is minted once (cached for the process lifetime, backoff on 429), the local token is checked in constant time, and non-loopback binds require a token.
- ⚡ **True streaming** — incremental SSE in all three dialects, each with its own stateful encoder.

```text
Claude Code ──┐
Codex ────────┼──►  Muse Router (Rust/Axum)  ──►  Meta Model API (Responses)
API clients ──┘        canonical ⇄ 3 dialects       subscription apiKey
```

## 🚀 Quick start

```bash
git clone https://github.com/doko89/muse-router-rs.git
cd muse-router-rs
cargo build --release

# device-code login: prints a URL + code to approve in any browser, then
# mints the subscription key into ~/.muse-router/credential.json (mode 0600):
./target/release/muse-router login
# (already have a Muse CLI auth file?  muse-router login --from-muse-auth)

MUSE_ROUTER_TOKEN=local-secret ./target/release/muse-router
# listening on 127.0.0.1:8787
```

Or just put a `.env` in the working directory (see [.env.example](.env.example)):

```dotenv
PORT=8787
MUSE_ROUTER_TOKEN=local-secret
```

## 🔌 Connect your client

**Claude Code**

```bash
export ANTHROPIC_BASE_URL=http://127.0.0.1:8787
export ANTHROPIC_AUTH_TOKEN=local-secret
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
  -H "Authorization: Bearer local-secret" -H "content-type: application/json" \
  -d '{"model":"gpt-5.6-sol","input":"Hello, router!"}'
```

## 🗺️ Model mapping

| You send | Upstream receives |
| --- | --- |
| `claude-opus-*` / `gpt-*-sol` | `muse-wonder-1.0` |
| `claude-sonnet-*` / `gpt-*-terra` / `gpt-5*` | `muse-spark-1.3-contributor` |
| `claude-haiku-*` / `gpt-*-luna` / `small` / `fast` | `muse-ember-1.1` |
| `muse-*` (any dialect) | passed through unchanged |

`assetgen-*` names (image models, not chat) are always rejected on chat endpoints.

### Model capabilities

Context window and output limits from the provider catalog. Neither the OpenAI nor the Anthropic models contract exposes these fields, so the models endpoints return identity fields only — clients rely on their own catalogs or manual config (for example Codex's `model_context_window`).

| Models | Context window | Max output | Vision | Max effort |
| --- | ---: | ---: | :---: | :--- |
| `muse-spark-1.1` · `1.2` · `1.2-contributor` | 1,048,576 | 131,072 | yes | `xhigh` |
| `muse-spark-1.3` · `1.3-contributor` | 1,048,576 | 131,072 | yes | `max` |
| `muse-wonder-1.0` · `1.0-contributor` | 1,048,576 | 131,072 | yes | `max` |
| `muse-ember-1.0` · `1.1` | not published | not published | yes | `xhigh` |

The router clamps `max_tokens` requests above 131,072 down to 131,072 for spark/wonder models instead of failing.

## 📡 Endpoints

| Method & path | Purpose |
| --- | --- |
| `POST /v1/messages` · `POST /anthropic/v1/messages` | Anthropic Messages |
| `GET /anthropic/v1/models` · `GET /anthropic/v1/models/{id}` | Anthropic-shaped model list/lookup |
| `POST /v1/messages/count_tokens` | Rough input-token estimate |
| `POST /v1/responses` | OpenAI Responses |
| `POST /v1/chat/completions` | Chat Completions |
| `GET /v1/models` | Model catalog (OpenAI shape) |
| `GET /healthz` · `GET /readyz` | Liveness · credential readiness |

Explicitly out of scope and rejected: `GET /v1/responses/{id}`, `previous_response_id`, and stored responses.

## ⚙️ Configuration

Precedence: CLI flag > process env > `.env` > config file > default.

| Flag | Env | Default |
| --- | --- | --- |
| `--bind` | `MUSE_ROUTER_BIND` / `PORT` (in `.env`) | `127.0.0.1:8787` |
| `--config` | — | `~/.muse-router/config.toml`, else `./config.toml` |
| `--credential-file` | — | `~/.muse-router/credential.json` |
| `--local-token` | `MUSE_ROUTER_TOKEN` | empty (loopback only) |
| `--api-key` | `MUSE_ROUTER_API_KEY` | — |
| `--upstream-base-url` | `MUSE_ROUTER_UPSTREAM_BASE_URL` | `https://api.meta.ai/v1` |

A full example config lives in [config/config.example.toml](config/config.example.toml). Non-loopback binds **require** a local token — the router refuses to start without one.

## 🧱 Architecture

A four-crate workspace with one-way dependencies: `domain → application → adapters → server`.

| Crate | Contents |
| --- | --- |
| `crates/domain` | Canonical types, `CanonicalEvent`, errors, `ModelProvider`/`CredentialProvider` ports |
| `crates/application` | Model aliases, capability catalog, tool-name map, media policy, effort clamp, `RouteCompletion` use case |
| `crates/adapters` | Three dialects (parse + render + SSE encoders), media validation, Meta client/payload, credential + mint, TOML config |
| `crates/server` | Axum routes, token auth, CLI, health checks |

Per-dialect contracts and design decisions now live only in code and tests.

## 🛡️ Security

- Credentials are read from the router's own local file (`0600` recommended); this repo carries **no credentials at all** — see `.gitignore`.
- The local token is compared in constant time; both `Authorization` and `x-api-key` headers are accepted.
- Private/loopback image URLs are rejected (the upstream cannot reach your localhost); inline images are magic-byte sniffed and size-bounded.
- Upstream errors are sanitized before being rendered per dialect — raw Meta response bodies are never forwarded to clients.

## 🧪 Development

```bash
cargo test --workspace          # unit + integration (wiremock upstream)
cargo clippy --workspace --all-targets
cargo fmt --all
```

Integration tests run the router in-process against a mock upstream for all three dialects, streaming and non-streaming. CI runs a format check, clippy with `-D warnings`, and the full test suite.

## 📄 License

MIT — see [LICENSE](LICENSE). Built as a personal local router for a Muse Code subscription; make sure your use complies with the applicable terms of service.
