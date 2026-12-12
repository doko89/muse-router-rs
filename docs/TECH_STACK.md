# Muse Router — Tech Stack & Arsitektur

Status: terimplementasi (MVP) sebagai workspace Rust empat crate. Tanggal: 2026-12-12.
Router berjalan standalone: ia membaca credential dari file miliknya sendiri
(`~/.muse-router/credential.json`) atau env `MUSE_ROUTER_API_KEY`, dan tidak
menjalankan atau bergantung pada `omp` saat runtime.
Dokumen pendamping: [oh-my-pi-muse-code-login.md](oh-my-pi-muse-code-login.md)
— bukti bahwa subscription Muse Code bisa dipakai di luar Muse CLI.

## Tujuan

Satu router lokal (satu proses, satu port) yang membuat Muse Code plan bisa
dipakai oleh banyak client/agent, bukan hanya Muse CLI:

- Claude Code (Claude CLI) — berbicara Anthropic Messages API.
- Codex (OpenAI Codex CLI) — berbicara OpenAI Responses API.
- Agent/tool lain — umumnya OpenAI Chat Completions API, sebagian Responses.

Router menerjemahkan ketiga dialek itu ke satu representasi kanonis internal,
lalu memanggil upstream satu-satunya: Meta Model API
(`https://api.meta.ai/v1`, OpenAI Responses) memakai `apiKey` subscription
yang di-mint dari login device-code Meta. Router tidak pernah memanggil
Anthropic/OpenAI asli dan tidak menyimpan histori percakapan.

## Keputusan ringkas

| Area | Keputusan |
| --- | --- |
| Bahasa/toolchain | Rust edition 2024, workspace Cargo multi-crate |
| Arsitektur | Clean Architecture (hexagonal): domain → application → adapters → server (composition root) |
| Web framework | Axum 0.8 di atas Tokio |
| HTTP client upstream | Reqwest dengan rustls, streaming SSE manual (`bytes` + `futures-util`) |
| Serialisasi | Serde + serde_json; DTO per dialek ditulis sendiri, tanpa SDK provider |
| Error | `thiserror` di domain/application/adapters; `anyhow` hanya di binari |
| Config & CLI | `clap` (derive) untuk flag/env, file TOML untuk config persisten |
| Secret | crate `secrecy` (`SecretString`); token lokal dibandingkan constant-time (`subtle`) |
| Observability | `tracing` + `tracing-subscriber` (filter via env, format teks/JSON) |
| Testing | `cargo test` + `insta` (golden fixture terjemahan) + `wiremock` (mock upstream Meta) + `proptest` (round-trip nama tool) |
| Persistensi | Tidak ada database di MVP. Credential dibaca dari file; state hanya di memori |
| Media | Gambar JPEG/PNG/GIF/WebP diteruskan utuh hanya ke model vision (inline base64/data URI atau URL http/https publik; `file_id` asing ditolak). Turn terbaru ke model teks saja dialihkan otomatis ke model vision default (spark contributor) dengan nama model client tetap di-echo; history lama ke model teks saja diganti placeholder. Audio, video, file/dokumen, dan format gambar lain ditolak eksplisit karena tidak ada di katalog upstream mana pun |

Versi crate di tabel library sudah diverifikasi ke crates.io pada
2026-12-12. Nama feature flags (`rustls-tls`, `stream`, `derive`, dst.)
wajib dikonfirmasi ulang saat scaffolding dengan `cargo add`, karena
flag dapat berubah antar-versi mayor.

## Upstream: fakta yang mengikat desain

Dari eksplorasi omp (dokumen pendamping), kontrak upstream Muse Code plan:

- Endpoint model: `POST https://api.meta.ai/v1/responses` (OpenAI Responses
  API), header `Authorization: Bearer <apiKey>` dan `x-api-version: 1.0.0`.
- `apiKey` subscription (48 karakter) di-mint sekali dari
  `oauthAccessToken` melalui `POST https://api.meta.ai/muse-code/key`;
  endpoint mint agresif di-rate-limit (429), jadi key dipakai ulang, tidak
  di-mint per request. Tidak ada refresh token.
- Hanya `tool_choice: "auto"` yang diterima; `"none"`, `"required"`, dan
  named choice ditolak 400.
- Tool `custom` ditolak 400; semua tool harus function tool.
- Function tool dengan nama persis `bash`, `shell`, `web_search`,
  `web_fetch`, `apply_patch`, `read_file`, `update_plan` memicu 403
  `client_attestation_denied` pada subscription key. Semua tool router
  wajib di-prefix `_` saat dikirim ke upstream, lalu nama asli dipulihkan
  pada respons.
- Nama tool maksimum 64 karakter.
- Katalog model live bersifat otoritatif dan berubah; jangan hard-code
  daftar model di kode. Model chat yang teramati: keluarga
  `muse-spark-1.1/1.2/1.3` (+contributor), `muse-wonder-1.0`
  (+contributor), `muse-ember-1.0/1.1`. Model ember tidak menerima gambar.
  `assetgen-*` bukan model chat percakapan dan ditolak router.
- Kuota adalah meter subscription bersama (window 5 jam + weekly) dengan
  Muse CLI; router tidak menggandakan kuota, ia hanya meneruskannya.
- Stored responses opt-in (setting `storeResponses`); default upstream
  diperlakukan router sebagai tidak menyimpan apa pun.

Konsekuensi desain: inbound Responses adalah dialek yang paling dekat
dengan upstream, Chat Completions dan Messages adalah terjemahan penuh,
dan tidak ada jalur yang bisa lolos dari kebijakan nama tool dan
`tool_choice` di atas.

## Client dan permukaan endpoint

Router menyajikan satu `base_url` untuk semua client. Bind default
loopback-only (`127.0.0.1:8787`); bind non-loopback wajib memakai token
lokal (lihat bagian keamanan).

| Client | Dialek | Endpoint router | Cara client dikonfigurasi |
| --- | --- | --- | --- |
| Claude Code 2.1.x | Anthropic Messages | `POST /v1/messages` | `ANTHROPIC_BASE_URL`, `ANTHROPIC_AUTH_TOKEN`, `ANTHROPIC_MODEL`, `ANTHROPIC_SMALL_FAST_MODEL` |
| Codex CLI 0.169.x | OpenAI Responses | `POST /v1/responses` | `model_providers.<id>` di `~/.codex/config.toml` dengan `wire_api = "responses"`, `env_key` |
| Agent generik (OpenAI-compatible) | Chat Completions | `POST /v1/chat/completions` | `OPENAI_BASE_URL`, `OPENAI_API_KEY` |
| Agent generik (Responses) | OpenAI Responses | `POST /v1/responses` | sama seperti Codex |

Endpoint router di MVP:

| Method & path | Fungsi |
| --- | --- |
| `POST /v1/responses` | OpenAI Responses → upstream Responses (terjemahan tipis) |
| `POST /v1/chat/completions` | Chat Completions → kanonis → upstream |
| `POST /v1/messages` | Anthropic Messages → kanonis → upstream |
| `GET /v1/models` | Daftar model (bentuk OpenAI) untuk client generik dan pengecekan |
| `GET /healthz` | Liveness proses (tanpa auth, tanpa upstream) |
| `GET /readyz` | Kesiapan: credential terbaca dan `apiKey` ada (tanpa memanggil upstream) |

Di luar MVP (ditolak eksplisit per dialek dengan error yang benar, bukan
diteruskan diam-diam): `GET /v1/responses/{id}` (butuh stored responses),
`POST /v1/messages/count_tokens` pada fase 1–2 (estimator dialek
Anthropic menyusul di fase 3, lihat kontrak pelengkap), WebSocket
Responses, dan `previous_response_id` (butuh penyimpanan sesi;
router stateless).

### Contoh konfigurasi client

Claude Code (gateway pattern Anthropic):

```bash
export ANTHROPIC_BASE_URL=http://127.0.0.1:8787
export ANTHROPIC_AUTH_TOKEN=muse-router-local-token   # token lokal router
export ANTHROPIC_MODEL=muse-spark-1.3-contributor
export ANTHROPIC_SMALL_FAST_MODEL=muse-ember-1.1        # model kecil/background
claude -p "halo"
```

Env opsional lain yang terbukti ada di binari Claude Code 2.1.326:
`ANTHROPIC_DEFAULT_SONNET_MODEL`, `ANTHROPIC_DEFAULT_HAIKU_MODEL`,
`ANTHROPIC_DEFAULT_OPUS_MODEL`. Router juga memetakan nama model
`claude-*` yang tidak dikenal ke model default sebagai jaring pengaman,
tetapi konfigurasi eksplisit di sisi client adalah jalur utama.

Codex (`~/.codex/config.toml`; bentuk field `env_key` dan `wire_api`
terverifikasi dari `ModelProviderInfo` pada binari codex-cli 0.169.0, dan
provider serupa sudah dipakai di mesin ini):

```toml
model = "muse-spark-1.3-contributor"
model_provider = "muse-router"

[model_providers.muse-router]
name = "Muse Router"
base_url = "http://127.0.0.1:8787/v1"
wire_api = "responses"
env_key = "MUSE_ROUTER_TOKEN"

# shell: export MUSE_ROUTER_TOKEN=muse-router-local-token
```

Client generik OpenAI-compatible cukup memakai
`OPENAI_BASE_URL=http://127.0.0.1:8787/v1` dan API key sama dengan token
lokal router; yang berbasis Responses memakai endpoint yang sama seperti
Codex.

### Auth sisi client

- Anthropic: header `x-api-key` dan/atau `Authorization: Bearer`.
- OpenAI (Chat/Responses): `Authorization: Bearer`.
- Router menerima keduanya pada semua endpoint bila token lokal
  dikonfigurasi, dibandingkan constant-time. Bila token lokal kosong,
  router hanya boleh bind loopback; menolak start pada bind publik tanpa
  token.
- Token klien tidak diteruskan ke upstream. Upstream selalu memakai
  `apiKey` subscription dari credential store router sendiri.

## Arsitektur clean (hexagonal)

Empat crate. Ketergantungan selalu mengarah ke dalam; domain tidak tahu
tentang HTTP, JSON wire format, atau filesystem.

```text
crates/
  domain/        IR kanonis, value object, port (trait), error domain
  application/   use case RouteCompletion, kebijakan model & nama tool
  adapters/      DTO+konverter 3 dialek, SSE encoder, client Meta,
                 credential store, config file
  server/        binari: Axum bootstrap, middleware, clap, tracing,
                 composition root (wiring semua adapter)

  client ──HTTP──> server ──> adapters(inbound)
                                  │  DTO ──> CompletionRequest (domain)
                                  v
                             application  (alias, tool policy,
                                  │        collect/stream)
                                  v
                             adapters(meta client) ──HTTPS──> api.meta.ai
                                  │  CanonicalStreamEvent
                                  v
                             adapters(inbound) ──> SSE per dialek ──> client
```

Aturan dependensi:

- `domain` hanya bergantung pada `serde` dan `thiserror`. Tanpa Tokio,
  tanpa Reqwest, tanpa Axum.
- `application` hanya bergantung pada `domain`. Ia memegang port:
  `ModelProvider` (upstream), `CredentialProvider`, dan memakai
  `async fn` di trait (stabil sejak Rust 1.75; tidak perlu `async-trait`).
- `adapters` bergantung pada `domain` + `application` (implementasi port)
  dan pada Axum/Reqwest/serde_json untuk bentuk wire.
- `server` bergantung pada semuanya dan satu-satunya tempat membaca env
  proses, membuka socket, dan memasang tracing.
- Konverter dialek → kanonis dan kanonis → dialek tinggal di `adapters`;
  kebijakan yang berlaku lintas dialek (prefix nama tool, resolusi alias
  model, penolakan `tool_choice` terlarang) tinggal di `application`
  sebagai pure function atas tipe domain, mudah diuji tanpa HTTP.

Layout modul di dalam crate (target, bukan kode yang sudah ditulis):

```text
domain/src/
  lib.rs            ekspor publik crate
  model.rs          ModelId, Effort, Usage, StopReason
  request.rs        CompletionRequest, Message, ContentPart, ToolDef,
                    ToolChoice, ToolResultInput
  stream.rs         CanonicalEvent (stream), CompletionResponse (agregat)
  error.rs          DomainError (thiserror)
  ports.rs          trait ModelProvider, CredentialProvider
application/src/
  lib.rs
  route_completion.rs  use case: resolve alias, terapkan tool policy,
                       panggil provider, collect bila !stream
  tool_names.rs        bangun peta nama asli <-> nama upstream (prefix _,
                       cap 64 char dengan suffix hash pendek)
  model_alias.rs       resolusi nama client -> ModelId; tolak assetgen-*
  media_policy.rs      kapabilitas vision per model + kebijakan posisi
                       (turn terbaru vs history), clamp detail gambar
adapters/src/
  lib.rs
  inbound/
    anthropic.rs       DTO Messages + konverter dua arah + SSE encoder
    responses.rs       DTO Responses + konverter dua arah + SSE encoder
    chat.rs            DTO Chat Completions + konverter dua arah + SSE
    media.rs           normalisasi media per dialek + validasi isi
                       (base64 ketat, batas ukuran, sniff magic bytes,
                       URL) -> Image / UnsupportedMedia kanonis
    error_render.rs    satu DomainError -> badan error per dialek
  meta/
    client.rs          Reqwest client: POST /responses stream, parse SSE
                       Responses upstream menjadi CanonicalEvent
    payload.rs         CompletionRequest -> JSON Responses upstream
                       (input items, tools function, reasoning effort,
                       input_image + output tool result berurutan)
  credential/
    file.rs            baca ~/.muse-router/credential.json (+ env apiKey)
    mint.rs            mint api_key dari oauthAccessToken bila kosong;
                       cache + backoff 429 (5 menit)
  config.rs            struktur TOML + resolusi path credential
server/src/
  main.rs              clap, tracing init, bangun router Axum, serve
  auth.rs              middleware token lokal (constant-time)
  routes.rs            registrasi endpoint ke handler adapters
```

Trait dengan satu implementasi produksi tetap dibenarkan di sini hanya
untuk `ModelProvider` dan `CredentialProvider`, karena keduanya butuh
fake/mock untuk test tanpa jaringan. Abstraksi lain yang hanya dipakai
sekali tidak dibuat; fungsi biasa saja.

### Jalur data per request

1. Handler inbound mem-parse JSON dialek asalnya menjadi DTO serde,
   lalu mengonversinya ke `CompletionRequest` (domain). Kegagalan parse
   dan validasi dikembalikan sebagai error dalam bentuk dialek yang sama.
2. Application menjalankan use case `RouteCompletion`: resolusi alias
   model, pembangunan peta nama tool, pemeriksaan `tool_choice` dan
   kapabilitas gambar, lalu memanggil port `ModelProvider`.
3. Adapter Meta membangun payload Responses upstream (semua tool sebagai
   function dengan nama berprefix `_`, tanpa `tool_choice` kecuali
   strategi none-via-tanpa-tools) dan membuka stream SSE ke
   `api.meta.ai/v1/responses`.
4. Event SSE upstream diterjemahkan menjadi `CanonicalEvent`. Bila client
   meminta stream, event diteruskan ke encoder dialek asal secara
   incremental (tanpa buffering penuh). Bila tidak, application
   mengagregasi stream menjadi satu `CompletionResponse` lalu encoder
   merendernya sekaligus.
5. Nama tool pada setiap tool call dipulihkan dari peta nama dibangun
   pada langkah 2 sebelum sampai ke client.

Satu jalur internal berbasis stream untuk request stream dan non-stream
adalah keputusan sadar: hanya ada satu parser Responses upstream, dan
perilaku tool-calling/usage konsisten. Harga yang dibayar adalah CPU
untuk agregasi pada request non-stream, yang tidak signifikan pada skala
router lokal.

## Kontrak routing model

Model adalah kontrak pertama yang harus benar: nama yang dikirim client
tidak selalu nama upstream. Claude Code mengirim nama `claude-*`, Codex
mengirim nama apa pun yang dikonfigurasi di sisi client (di mesin ini
sudah ada `muse-code/muse-spark-1.3-contributor`), dan client generik
mengirim nama OpenAI. Router menyelesaikan nama itu secara deterministik
sebelum request dibuat.

### Katalog router (sumber kebenaran sisi router)

Upstream `/v1/models` Meta tidak membawa kapabilitas (dikonfirmasi rules
omp: katalog capability-less, model tak dikenal bersifat opt-in), jadi
router memelihara katalog statisnya sendiri di config TOML. Katalog ini
diturunkan dari katalog live omp (`omp models muse-code --json`,
terverifikasi 2026-12-12) dan wajib diperbarui manual saat model
upstream berubah. Isinya minimal kapabilitas yang memengaruhi routing:

| Model upstream | Context | Max out | Input gambar | Effort yang diterima |
| --- | --- | --- | --- | --- |
| `muse-spark-1.1` | 1M | 131K | ya | minimal, low, medium, high, xhigh |
| `muse-spark-1.2` | 1M | 131K | ya | minimal, low, medium, high, xhigh |
| `muse-spark-1.2-contributor` | 1M | 131K | ya | minimal, low, medium, high, xhigh |
| `muse-spark-1.3` | 1M | 131K | ya | minimal, low, medium, high, xhigh, max |
| `muse-spark-1.3-contributor` | 1M | 131K | ya | minimal, low, medium, high, xhigh, max |
| `muse-wonder-1.0` | 1M | 131K | ya | minimal, low, medium, high, xhigh, max |
| `muse-wonder-1.0-contributor` | 1M | 131K | ya | minimal, low, medium, high, xhigh, max |
| `muse-ember-1.0` | - | - | tidak | minimal, low, medium, high, xhigh |
| `muse-ember-1.1` | - | - | tidak | minimal, low, medium, high, xhigh |

`assetgen-nano-1.0` dan `assetgen-pro-1.0` ada di katalog live tetapi
bukan model percakapan; router menolaknya untuk semua endpoint chat
dengan error dialek yang benar. Baris seed omp `muse-wonder-full-1.0`
(+contributor) tidak muncul di katalog live yang teramati, jadi tidak
router daftarkan sampai benar-benar muncul di katalog live.

### Urutan resolusi nama (per request, murni di application)

1. Normalisasi: buang prefix provider bila ada (`muse-code/`, `meta/`,
   `openai/`), trim, lowercase untuk pencocokan nama upstream.
2. Jika nama cocok dengan model di katalog router, pakai apa adanya.
3. Jika nama ada di tabel alias eksplisit config (`[model_aliases]`),
   pakai targetnya. Contoh bawaan yang disarankan:
   `claude-sonnet-*` → `default_model`,
   `claude-opus-*` → `muse-wonder-1.0` (opsional, konfigurasi),
   `claude-haiku-*` → `muse-ember-1.1`,
   `gpt-5*` → `default_model`, `o4-*` → `default_model`.
   Pencocokan alias memakai glob sederhana (`*` di akhir) agar tidak
   perlu regex.
4. Nama `muse-*` yang tidak ada di katalog: teruskan sebagai-is
   (upstream yang memutuskan; katalog live memang berubah), tetapi
   kapabilitas dianggap konservatif (tanpa gambar, effort maks `xhigh`)
   sampai nama itu ditambahkan ke katalog router.
5. Nama asing lain yang tidak cocok di langkah 2–4 (mis. `gpt-4o` tanpa
   alias): tolak dengan error dialek (`model_not_found` ala Anthropic,
   404 ala OpenAI). Penolakan eksplisit lebih benar daripada meneruskan
   nama yang pasti gagal di upstream — dan memaksa konfigurasi client
   atau alias diperbaiki secara sadar.
6. `assetgen-*`: selalu tolak untuk endpoint chat.

Model yang sama juga menentukan identitas yang dikembalikan ke client:
respons selalu menggemakan nama model yang diminta client bila ia nama
upstream langsung, atau nama alias-asli client (mis. `claude-sonnet-…`)
bila client memakai alias Anthropic — client agent memvalidasi echo
model terhadap yang ia minta. Id upstream tidak pernah bocor kecuali
client memang meminta nama upstream sejak awal.

### Pemeriksaan kapabilitas sebelum request

- Konten gambar mengikuti kebijakan posisi di bagian kontrak media:
  gambar pada turn user/tool-result terbaru ke model tanpa vision
  mengalihkan request ke model vision default sebelum upstream (nama
  model client tetap di-echo); gambar yang sama di pesan history lama
  diganti placeholder teks deterministik pada posisi yang sama agar
  percakapan tidak rusak hanya karena ganti model.
- `max_output_tokens` melebihi maksimum katalog: clamp ke maksimum
  model (131072 untuk spark/wonder), bukan error — aggregator agent
  sering meminta nilai besar.
- Estimasi konteks tidak dilakukan di MVP; overflow context adalah
  error upstream yang diterjemahkan apa adanya per dialek.

### Default dan config

```toml
# ~/.muse-router/config.toml
default_model = "muse-spark-1.3-contributor"
small_fast_model = "muse-ember-1.1"   # dipakai bila client mengirim model "small/fast" khusus

[model_aliases]
"claude-haiku-*" = "muse-ember-1.1"
"claude-sonnet-*" = "muse-spark-1.3-contributor"
"claude-opus-*" = "muse-wonder-1.0"
"gpt-5*" = "muse-spark-1.3-contributor"
```

Jalur utama tetap konfigurasi sisi client (contoh di bagian client);
tabel alias router adalah jaring pengaman untuk client yang tidak bisa
diatur atau yang masih membawa nama defaultnya.

## Kontrak tool call

Tool call adalah kontrak kedua yang paling mudah rusak diam-diam. Tiga
dialek punya bentuk berbeda, dan upstream menambah dua kekhususan:
nama wajib berprefix `_` dan maksimum 64 karakter (lihat bagian
upstream). Router menangani keduanya di satu tempat.

### Bentuk per dialek

| Aspek | Anthropic Messages | OpenAI Responses | Chat Completions | Upstream (Meta Responses) |
| --- | --- | --- | --- | --- |
| Definisi tool | `{name, description, input_schema}` | `{type:"function", name, description, parameters, strict?}` | `{type:"function", function:{name, description, parameters}}` | function tool, nama berprefix `_` |
| Panggilan model | content block `tool_use`: `{id:"toolu_…", name, input:<objek>}` | output item `function_call`: `{id, call_id, name, arguments:<string JSON>}` | `tool_calls[]`: `{id, type:"function", function:{name, arguments:<string>}}` | sama seperti Responses, nama berprefix |
| Hasil (dari client, turn berikut) | block `tool_result`: `{tool_use_id, content}` pada role user | input item `function_call_output`: `{call_id, output}` | message role `tool`: `{tool_call_id, content}` | `function_call_output` dengan `call_id` yang sama |
| Streaming | `content_block_start(tool_use)` + `content_block_delta(input_json_delta)` | `response.function_call_arguments.delta` | delta `tool_calls[].function.arguments` per index | event Responses standar |
| Stop reason | `tool_use` | status item `completed` dengan output function_call | `finish_reason:"tool_calls"` | infer dari adanya function_call |

Nama event SSE upstream yang wajib ditangani adapter Meta adalah event
Responses standar yang juga ditangani omp: `response.output_item.added`,
`response.content_part.added`, `response.output_text.delta`,
`response.function_call_arguments.delta`, dan
`response.completed` (membawa usage). Event tak dikenal diabaikan, bukan
mematikan stream.

### Peta nama tool (application, per request)

- Setiap nama asli `n` dikirim ke upstream sebagai `_<n>`. Ini
  menghindari daftar nama terlarang attestation sekaligus membuat
  namespace upstream tidak bertabrakan dengan nama internal Meta.
- Bila hasil prefix melebihi 64 karakter, nama upstream dipotong dan
  diberi suffix hash pendek deterministik (mis. 8 hex dari hash nama
  asli). Panjang akhir ≤ 64.
- Peta `nama_upstream -> nama_asli` disimpan per request di application
  dan dipakai untuk memulihkan nama pada setiap `ToolCallStart`. Lookup
  hanya pada peta itu — bukan menebak dengan membuang `_` pertama —
  sehingga tool asli bernama `_foo` ( upstream `__foo`) tetap pulih
  menjadi `_foo`, dan nama hasil potongan+hash pulih persis.
- Kolisi setelah pemotongan tidak mungkin terjadi diam-diam: peta
  dibangun sebelum request, dan bila dua nama asli menghasilkan nama
  upstream yang sama, request ditolak dengan error validasi (daftar
  tool seperti itu memang ambigu untuk client mana pun).
- `call_id`/`id` tool call diteruskan apa adanya dari upstream;
  router tidak mengarang id baru untuk Responses/Chat. Untuk Anthropic,
  id upstream dipakai sebagai `tool_use.id` (diawali apa pun dari
  upstream; Claude Code memperlakukan id sebagai opaque selama
  `tool_result.tool_use_id` di turn berikut cocok).

### Perjalanan satu tool call (contoh lintas dialek)

```text
Claude Code:  tools=[{name:"Bash", input_schema:{...}}]
  kanonis:    ToolDef{name:"Bash", schema:{...}}
  upstream:   tools=[{type:"function", name:"_Bash", parameters:{...}}]
  upstream:   function_call{name:"_Bash", arguments:"{...}", call_id:"call_…"}
  kanonis:    ToolCallStart{name:"Bash", id:"call_…"}
Claude Code:  content_block tool_use{name:"Bash", id:"call_…", input:{...}}

Codex:        function_call_output{call_id:"call_…", output:"…"}
  kanonis:    ToolResult{call_id:"call_…", content:"…"}
  upstream:   function_call_output{call_id:"call_…", output:"…"}
```

Aturan turunan yang wajib dipegang semua konverter:

- `arguments` selalu string JSON di sisi OpenAI/upstream dan selalu
  objek di sisi Anthropic. Konversi adalah parse/serialize JSON; bila
  arguments upstream bukan objek JSON valid, Anthropic menerima
  `{}` hanya bila stringnya kosong, selain itu error stream dialek
  (jangan mengarang input). Streaming Anthropic mengirim delta string
  mentah sebagai `input_json_delta` tanpa mem-parse per delta.
- Hasil tool dinormalisasi kanonis sebagai daftar part berurutan.
  Hasil berupa gambar didukung untuk model vision dan dikirim ke
  upstream sebagai array `input_text`/`input_image` yang urutannya
  sama, bukan string; detailnya ada di bagian kontrak media. Media
  tool selain gambar yang terdaftar ditolak eksplisit.
- `strict: true` pada tool Responses/Chat bersifat deklaratif di sisi
  router: schema diteruskan apa adanya; validasi skema oleh upstream
  tidak diasumsikan.
- Tool di luar function tidak punya satu nasib: custom tool satu
  string (khususnya `apply_patch` Codex) dijembatani menjadi function
  tool upstream dan dipulihkan kembali menjadi custom tool call;
  built-in server tool (`web_search`, `computer`, dan sejenisnya)
  dicabut dari definisi dengan peringatan terstruktur, bukan menolak
  seluruh request. Rinciannya di bagian kontrak pelengkap.

## Kontrak reasoning effort

Effort adalah kontrak ketiga: ketiga dialek mengekspresikannya dengan
cara yang tidak setara, dan model upstream tidak semuanya menerima
tingkat tertinggi. Router memetakan semuanya ke satu enum kanonis
`Effort { Off, Minimal, Low, Medium, High, XHigh, Max }` lalu
menurunkan kembali per model dengan clamp yang eksplisit — tidak pernah
mengirim nilai yang tidak didukung model terpilih.

### Bentuk per dialek (inbound)

| Dialek | Field client | Nilai |
| --- | --- | --- |
| OpenAI Responses | `reasoning.effort` | `minimal` … `xhigh` (dan `max` khusus keluarga Spark 1.3/Wonder); `reasoning.summary` diteruskan bila ada |
| Chat Completions | `reasoning_effort` | `minimal`, `low`, `medium`, `high`, `xhigh` |
| Anthropic Messages | `thinking.type` + `thinking.budget_tokens` | `enabled` dengan budget token angka; `disabled`; (ekstensi baru `adaptive` bila client mengirimnya diperlakukan sebagai enabled tanpa budget) |

### Pemetaan inbound ke kanonis

- Responses/Chat: string diteruskan ke enum apa adanya
  (`none`/absen → `Off` untuk Responses bila `reasoning.effort:"none"`;
  absen → `Off` = tidak dikirim, upstream memakai default-nya sendiri).
- Anthropic `thinking: {type:"enabled", budget_tokens:N}` dipetakan
  dengan bucket yang tetap dan terdokumentasi di satu fungsi:

| `budget_tokens` | Effort kanonis |
| --- | --- |
| < 1024 | `Low` |
| 1024 – 8191 | `Medium` |
| 8192 – 32767 | `High` |
| ≥ 32768 | `XHigh` |

Pemetaan budget→effort bersifat aproksimasi yang disengaja; anggaran
token persis Anthropic tidak punya padanan di Responses. `thinking`
absen atau `disabled` → `Off`. `budget_tokens` yang tidak valid
(≤ 0 atau bukan angka) → error validasi dialek Anthropic, bukan
ditebak.

### Pemetaan kanonis ke upstream (per model)

Wire upstream adalah `reasoning: {effort: "<tingkat>"}` — daftar tingkat
stabil yang dipakai omp untuk Responses: `minimal`, `low`, `medium`,
`high`, `xhigh`, `max` (tidak pernah `none` di wire; effort mati berarti
field dihilangkan).

- `Off` → field `reasoning` dihilangkan dari payload upstream.
- Tingkat yang didukung model terpilih (dari katalog router) dikirim
  apa adanya.
- `Max` pada model yang hanya sampai `xhigh` (spark 1.1/1.2, ember):
  di-clamp ke `xhigh` dan dicatat di log terstruktur (tanpa isi prompt).
  Clamp lebih aman untuk agent daripada error, karena client seperti
  Claude Code mengaktifkan thinking mengikuti model yang ia kira ia
  pakai.
- Model tak dikenal (`muse-*` di luar katalog): maksimum konservatif
  `xhigh`.
- `reasoning.summary` dari client Responses diteruskan apa adanya
  bila upstream menerimanya; router tidak mengarang summary.

### Thinking di respons (outbound)

Keluarga Spark/Wonder adalah model reasoning: respons upstream dapat
membawa item reasoning. Router memetakannya sebagai berikut:

- Ke Anthropic: sebagai content block `thinking` dengan
  `thinking_delta` saat streaming dan blok utuh saat non-stream.
  `signature` diisi string kosong hanya bila client adalah Claude Code
  yang me-replay blok thinking di turn berikut apa adanya; replay dari
  history diperlakukan sebagai teks biasa ke `input` Responses
  (signature tidak diterjemahkan — risiko diketahui, lihat bagian
  risiko). Bila model tidak mengirim konten reasoning, tidak ada blok
  thinking yang dibuat — router tidak mengarangnya dari `budget_tokens`.
- Ke Chat Completions: tidak ada tempat standar untuk reasoning text;
  delta reasoning dibuang (hanya memengaruhi latensi), tidak pernah
  dicampur ke `content`.
- Ke Responses: diteruskan sebagai item `reasoning` pada output,
  sejajar dengan upstream.

### `tool_choice` dan `parallel_tool_calls`

Mengikuti perilaku omp pada provider ini (bukan menebak):

- Client `tool_choice: "none"` → router tidak mengirim tools sama
  sekali ke upstream untuk request itu (emulasi `none` yang benar
  secara semantik), dan tetap menerima tool_choice apa pun di config
  client.
- `required` atau named function choice → upstream hanya menerima
  `"auto"`; router menghilangkan field tersebut (perilaku `auto`) dan
  mencatat peringatan terstruktur. Ini penurunan semantik yang
  disengaja dan didokumentasikan, bukan bug diam-diam: agent tetap
  berjalan, model bebas memilih tool.
- `parallel_tool_calls: false` dari client OpenAI tidak dapat
  dipaksakan lewat Responses upstream secara andal; router menerima
  field-nya, tidak meneruskannya, dan mencatatnya. (Bila kelak
  upstream mendukungnya, titik perubahannya hanya di payload builder.)
- Anthropic `tool_choice: {type:"any"}` setara `required` → diperlakukan
  sama seperti di atas; `{type:"tool", name}` setara named;
  `{type:"none"}` setara none; `{type:"auto"}` diteruskan sebagai auto
  (field dihilangkan, karena upstream menolak bentuk lain).

## Kontrak routing media

Media adalah kontrak keempat, dan yang paling sering gagal diam-diam
karena terjemahan dialek terlihat sepele: bentuk gambar di tiap API
berbeda, referensinya bisa URL/base64/file-id, dan upstream hanya
menerima sebagian. Aturan router: media tidak pernah dibuang diam-diam
dan tidak pernah diteruskan dalam bentuk yang upstream pasti tolak
karena salah namespace. Setiap media berakhir sebagai salah satu dari:
terkirim utuh ke upstream, diganti placeholder eksplisit (hanya kasus
history lama di bawah), atau menolak request sebelum upstream dengan
error dialek yang menyebut sebabnya.

### Kemampuan upstream yang menjadi batas

Katalog live omp (`omp models muse-code --json`, 2026-12-12) menyatakan
input tiap model hanya `text` atau `text+image`:

- Model vision: `muse-spark-1.1`, `1.2`, `1.2-contributor`, `1.3`,
  `1.3-contributor`, `muse-wonder-1.0`, `+contributor`.
- Model teks saja: `muse-ember-1.0`, `muse-ember-1.1`, `assetgen-*`
  (assetgen sudah ditolak untuk chat pada bagian model).
- Tidak ada model katalog yang menerima audio, video, atau file/
  dokumen sebagai input. Maka di MVP audio, video, file, dan dokumen
  selalu ditolak eksplisit — itu perilaku routing yang benar hari ini,
  bukan kekurangan yang disembunyikan. Mendukungnya kelak berarti
  menambah kapabilitas katalog dan jalur payload, bukan melonggarkan
  validasi.

Format gambar yang diterima router di semua dialek dibatasi pada
JPEG, PNG, GIF, dan WebP (daftar yang sama dengan media type gambar
Anthropic). Format lain (HEIC/HEIF, AVIF, BMP, TIFF, SVG) ditolak
sebelum upstream: router tidak mentranskode, tidak me-resize, dan
tidak mengekstrak frame; byte diteruskan apa adanya untuk format yang
terdaftar.

### Bentuk kanonis media

```text
Image {
  source: DataUrl { media_type, data_base64 } | Url { url },
  detail: Auto | Low | High | Original,
}
UnsupportedMedia { kind: File|Audio|Video|OtherImageFormat, ... }
```

Hanya dua posisi pesan yang boleh membawa media masuk: pesan `user`
dan hasil tool (`ToolResult`). Media pada role `system`/`developer`
atau pada pesan `assistant` hasil replay ditolak dengan error
validasi dialek; model tidak pernah menghasilkan gambar lewat jalur
chat ini, jadi history sah tidak memuatnya.

### Pemetaan inbound per dialek

| Dialek | Bentuk masuk | Normalisasi router |
| --- | --- | --- |
| Anthropic | blok `image` dengan `source` base64 (`media_type`+`data`), url, atau file | base64/url menjadi `Image`; source `file` ditolak karena `file_id` Anthropic tidak berlaku di namespace Meta. Blok `document` (base64/url/file/text source) menjadi `UnsupportedMedia` dan ditolak |
| OpenAI Responses | content `input_image` (`image_url` atau `file_id`, `detail`) | `image_url` data URI diurai menjadi `DataUrl`; URL https/http menjadi `Url`; `detail` dipertahankan. `file_id` (namespace OpenAI Files) ditolak. `input_file` dan `input_audio` menjadi `UnsupportedMedia` dan ditolak |
| Chat Completions | part `image_url` (`url`, `detail` low/high/auto) | data URI diurai seperti Responses; `detail:"original"` bukan nilai Chat yang sah dan tidak diterima sebagai kanonis dari dialek ini. Part `file` dan `input_audio` ditolak |

Data URI wajib persis berbentuk
`data:<media-type>;base64,<data>`; parameter data URI lain dan
base64 tanpa prefix URI dari dialek yang tidak menyediakan field
data terpisah ditolak. URL gambar diteruskan sebagai referensi —
router tidak mengunduhnya (upstream yang mengambil), jadi tidak ada
permukaan SSRF dari proses router, tidak ada file temporer, dan
ukuran URL dibatasi panjangnya oleh batas body request.

Untuk tool result:

- Anthropic `tool_result.content` bertipe blok yang berisi `text`
  dan/atau `image` dipertahankan urutannya sebagai part kanonis.
- Responses `function_call_output.output` bertipe string atau array
  `input_text`/`input_image` yang berurutan dipertahankan apa adanya
  secara kanonis. Array yang berisi `input_file` ditolak.
- Chat Completions: message `tool` hanya membawa teks. Gambar yang
  menyertai hasil tool pada pola client Chat dikirim sebagai pesan
  `user` berikutnya; router memperlakukannya sebagai pesan user biasa
  apa adanya dan tidak mengarang pasangan ke `tool_call_id` tertentu.
  Model tetap melihat gambar itu pada urutan yang sama.

### Validasi isi (sebelum payload upstream dibangun)

Berlaku untuk media inline (base64/data URI), dalam urutan ini:

1. Decode base64 secara ketat (alfabet dan padding kanonis; whitespace
   tidak ditoleransi di input, hasil re-encode router selalu kanonis).
   Kegagalan decode adalah error validasi dialek.
2. Batas ukuran hasil decode: default 10 MiB per gambar dan 12 MiB
   total semua media inline per request (dapat diatur di config;
   tetap di dalam batas body 16 MiB). Batas dihitung dari panjang
   string base64 sebelum decode penuh agar input raksasa ditolak
   murah.
3. Sniff magic bytes hasil decode dan cocokkan dengan media type yang
   dideklarasikan client: JPEG (`FF D8 FF`), PNG (signature 8 byte),
   GIF (`GIF87a`/`GIF89a`), WebP (`RIFF…WEBP`). Ketidakcocokan
   ditolak; deklarasi client saja tidak dipercaya.
4. MIME di luar daftar terdaftar ditolak pada langkah ini meskipun
   base64-nya valid.

Untuk media URL: skema hanya `http`/`https`, host wajib ada, userinfo
 (`user:pass@host`) ditolak, dan literal IP loopback/private/
link-local (`127.0.0.0/8`, `10.0.0.0/8`, `172.16.0.0/12`,
`192.168.0.0/16`, `169.254.0.0/16`, `::1`, `fc00::/7`, `fe80::/10`)
ditolak dengan pesan agar client mengirim data URI — upstream Meta
memang tidak bisa menjangkau alamat lokal mesin pengguna. Hostname
tidak di-resolve oleh router karena router tidak pernah mengunduh
URL itu.

### Kebijakan kapabilitas dan posisi

Setelah model terpilih (bagian kontrak model) dan media ternormalisasi,
application menerapkan satu kebijakan yang sama untuk semua dialek:

| Posisi media | Model vision | Model teks saja / tak dikenal (konservatif) |
| --- | --- | --- |
| Turn terbaru: pesan user terakhir, atau batch tool result terakhir yang menutup request | kirim utuh | dialihkan otomatis ke model vision default (config `default_model` bila vision, else `muse-spark-1.3-contributor`) sebelum upstream; nama model client tetap di-echo; model tidak boleh berpura-pura melihat gambar yang tidak diterimanya |
| History lama: pesan user/tool result yang sudah diikuti respons assistant | kirim utuh | ganti tepat satu placeholder teks `[image omitted: model does not support vision]` pada posisi yang sama; urutan dan jumlah part lain tidak berubah |

Definisi "turn terbaru" adalah mekanis: media yang berada pada pesan
terakhir yang dapat memuat media dalam `messages`/`input`, atau dalam
batch tool result terakhir yang berurutan di ujung request. Sisanya
diperlakukan sebagai history. Pola ini mengikuti perilaku omp
terhadap history non-vision, dengan satu pengetatan tambahan: lampiran
baru tidak pernah diganti placeholder secara diam-diam.

`UnsupportedMedia` (file, dokumen, audio, video, format gambar di luar
daftar) selalu menolak request pada posisi mana pun, termasuk history,
karena bentuknya memang belum didukung dalam format apa pun. Pesan
errornya menyarankan alternatif yang didukung (muat sebagai gambar
JPEG/PNG/GIF/WebP, atau sebagai teks) tanpa meneruskan byte apa pun.

### Detail resolusi gambar

Kanonis menyimpan `detail` per gambar (default `Auto`).

- Anthropic dan Chat tidak membawa konsep detail yang setara untuk
  semua nilai; gambar dari dialek itu masuk sebagai `Auto`, dengan
  `Low`/`High` dari Chat dipertahankan.
- Upstream menerima `low`/`high`/`auto`/`original`. Katalog Meta
  tidak mengiklankan dukungan `original`, jadi router menurunkan
  `Original` ke `Auto` (pelonggaran yang sama seperti omp) dan
  mencatatnya di log terstruktur tanpa URL maupun data gambar.
- Tidak ada resize/transkode di MVP, jadi detail adalah satu-satunya
  kontrol fidelitas yang diteruskan.

### Payload upstream dan urutan

- Gambar user menjadi content `input_image` pada message yang sama,
  urutannya dipertahankan persis terhadap part teks di sekitarnya;
  router tidak mengelompokkan semua gambar ke akhir pesan.
- Base64 kanonis selalu dikirim sebagai data URI pada `image_url`
  (`data:<media_type>;base64,<data>`); URL dikirim apa adanya pada
  `image_url`. `file_id` tidak pernah dikirim router ke upstream
  karena router tidak memiliki jalur upload Files API di MVP.
- Hasil tool yang berisi gambar menjadi `function_call_output` dengan
  `output` berupa array `input_text`/`input_image` berurutan (bukan
  string), mengikuti encoding Responses yang dipakai omp. Hasil tool
  tanpa gambar tetap string. Bila hasil tool hanya gambar, array
  tetap dipakai; teks `(see attached image)` tidak dikarang.
- Pada model teks saja, gambar history lama pada hasil tool menjadi
  placeholder teks yang digabung ke output string hasil tool tersebut.
- Media yang sama yang muncul berulang (history yang dikirim ulang
  client setiap turn) dikirim ulang inline apa adanya; MVP tidak
  melakukan deduplikasi atau penyimpanan konten per-hash, karena
  wire Responses tidak menyediakan referensi gambar internal yang
  bisa dipakai router untuk itu.

### Media keluaran model

Model chat katalog adalah model teks/reasoning/tool-call. Router MVP
tidak menyediakan endpoint generasi gambar (termasuk untuk
`assetgen-*`) dan tidak menerima parameter generasi media pada
request chat. Bila upstream mengembalikan item media yang tidak
dikenal di tengah stream, adapter Meta mengabaikannya hanya pada
jalur Responses yang bisa meneruskannya sebagai item mentah; pada
jalur Anthropic/Chat yang tidak punya representasi setia, stream
diakhiri dengan error dialek. Perilaku ini sengaja lebih memilih
error eksplisit daripada menghilangkan output secara diam-diam.

## Kontrak pelengkap: field asing, parameter generasi, dan lifecycle stream

Kontrak model, tool call, reasoning effort, dan media adalah empat
kontrak utama. Audit terhadap client asli menemukan permukaan berikut
yang belum tercantum di mana pun dan sama-sama bisa merusak routing
bila dibiarkan implisit. Bagian ini menutupinya dengan satu prinsip
yang berlaku untuk semuanya:

> Field atau header asing tidak mematikan request secara default.
> Setiap field mendapat disposisi eksplisit — diteruskan,
> dikonversi, dicabut dengan peringatan, atau menolak request — dan
> disposisinya hanya boleh berupa salah satu dari empat itu, dipilih
> berdasarkan apakah semantik client yang bergantung padanya dapat
> dipenuhi upstream. Tidak ada field yang hilang diam-diam.

DTO serde di `adapters` oleh karena itu tidak memakai
`deny_unknown_fields` global. Unknown field diabaikan setelah
disposisinya dicatat; unknown field pada content block ditangani
per jenis blok (media mengikuti kontrak media, item non-media
Responses mengikuti varian `Raw`, blok tak dikenal pada Anthropic/
Chat ditolak dengan error validasi dialek yang menyebut tipenya).

### Parameter generasi di luar effort

Kanonis menambah `GenerationParams` opsional (selalu `Option` agar
absen tetap berarti "default upstream", bukan karangan router):

| Field client | Sumber dialek | Disposisi |
| --- | --- | --- |
| `temperature` | Anthropic (0–1), OpenAI (0–2) | validasi menurut rentang dialek asal (di luar rentang = 400 dialek, bukan clamp diam-diam), lalu diteruskan ke upstream |
| `top_p` | Anthropic, OpenAI | validasi 0–1, diteruskan |
| `top_k` | hanya Anthropic | dicabut + peringatan; Responses upstream tidak punya padanan |
| `stop_sequences` (Anthropic) / `stop` (Chat string/array/null) | Anthropic, Chat | dikumpulkan ke `stop: Vec<String>` kanonis, lalu dicabut + peringatan karena Responses upstream tidak menerima `stop`; router tidak pernah memotong teks keluaran sendiri untuk meniru stop di tengah stream (akan merusak tool JSON yang sedang mengalir) |
| `frequency_penalty`, `presence_penalty`, `logit_bias`, `seed` | OpenAI | dicabut + peringatan; ketiganya preferensi generasi, bukan kontrak keluaran |
| `logprobs` / `top_logprobs` | OpenAI | **tolak** dengan `unsupported_parameter` dialek bila client memintanya; logprobs adalah kontrak keluaran yang tidak bisa dipenuhi router, jadi menelan permintaan itu akan menghasilkan respons yang terlihat valid tetapi kehilangan field yang diminta |
| `service_tier` | Responses | dicabut; tier router selalu subscription key-nya sendiri |
| `modalities` berisi audio/gambar, `audio` (Chat) | OpenAI | **tolak** bila meminta modalitas keluaran non-teks; `modalities:["text"]` diterima dan tidak diteruskan |

Urutan parameter tidak netral terhadap field asing yang membawa
kewajiban khusus, jadi disposisi di atas diterapkan sebelum payload
upstream dibangun, di application, dan nama field yang dicabut/ditolak
tercatat di log terstruktur (nilai `metadata`/`user_id` tidak pernah
dicatat).

### `max_tokens` per dialek

- Anthropic: `max_tokens` wajib (request tanpa field ini ditolak oleh
  DTO sebagai error Anthropic), diteruskan sebagai
  `max_output_tokens` dan di-clamp ke maksimum katalog model terpilih.
- Chat: `max_completion_tokens` bila ada menang atas `max_tokens`;
  keduanya absen berarti tidak dikirim (default upstream).
- Responses: `max_output_tokens` opsional, perilaku sama.
- Nilai nol atau negatif ditolak validasi dialek; nilai raksasa
  di-clamp (bukan ditolak) mengikuti kebijakan di bagian model.

### Structured output dan verbosity

| Sumber | Kanonis | Disposisi |
| --- | --- | --- |
| Chat `response_format: {type:"json_object"}` / `{type:"json_schema", json_schema:{name,schema,strict}}` | `JsonObject` / `JsonSchema{name,schema,strict}` | diteruskan sebagai `text.format` Responses upstream secara verbatim bentuk; **forward-or-fail** — bila upstream menolak skema, errornya diteruskan sebagai error dialek asal. Router tidak pernah membuang format terstruktur request dan menjawab teks bebas |
| Responses `text.format` yang sama | sama | identik |
| Responses `text.verbosity` | `verbosity: Low\|Medium\|High` | diteruskan verbatim hanya pada jalur Responses→upstream; tidak ada padanan di dialek lain |
| Anthropic `output_config.format` (json_schema) | `JsonSchema` | dikonversi ke bentuk Responses di atas; `output_config.effort` dipetakan 1:1 ke effort kanonis (`low`…`max`) dan menang atas `budget_tokens` bila keduanya ada, mengikuti urutan yang dipakai omp pada inbound Anthropic-nya |
| Anthropic `output_config.task_budget` | — | dicabut + peringatan; tidak ada padanan upstream di MVP |

Skema JSON disimpan sebagai `serde_json::Value` apa adanya; router
tidak memvalidasi isi skema terhadap dialek asal selain bentuk
minimal (`name`/`schema` wajib untuk json_schema). Validasi skema
penuh dengan crate `jsonschema` tetap fase hardening.

### Cache control, prompt cache key, metadata, dan header beta

- `cache_control` Anthropic (system/text/tool/tool_result blocks)
  diterima dan dicabut. Upstream tidak menerima breakpoint per blok;
  manfaat cache dialihkan ke routing `prompt_cache_key` bersama
  upstream untuk model yang memang eligible (Spark 1.3, Spark 1.3
  Contributor, Wonder, Wonder Contributor — daftar yang sama dengan
  yang diiklankan rules omp).
- `prompt_cache_key` dari client Responses diteruskan **hanya**
  bila model terpilih masuk daftar eligible di atas; untuk model
  lain dicabut + peringatan. Router tidak mengarang key dari session
  client pada MVP.
- Breakpoint eksplisit Responses (`prompt_cache_breakpoint` pada
  content) dicabut seperti `cache_control`; hanya key di level
  request yang dipertimbangkan.
- `metadata` (semua dialek, termasuk `metadata.user_id` Anthropic)
  diterima dan tidak diteruskan ke upstream di MVP; nilainya tidak
  pernah masuk log. Ini perbedaan sadar dari gateway yang meneruskan
  metadata untuk abuse tracking: router lokal tidak mencatat sinyal
  itu dan tidak boleh membocorkannya ke upstream secara tidak sengaja.
- Header `anthropic-version`, `anthropic-beta`, `OpenAI-Beta`, dan
  header sesi client (`session_id`, `x-codex-*`, `x-request-id` dari
  client) diterima apa adanya dan tidak memengaruhi routing, selain
  pencatatan request-id lokal router sendiri. Fitur beta bekerja
  berdasarkan field di body yang memang router pahami (mis.
  `thinking`), bukan berdasarkan header betanya. Ketiadaan header
  versi tidak pernah menjadi alasan menolak request.

### Custom tool, built-in tool, dan namespace (inbound Responses)

Koreksi atas penyederhanaan lama "tool bukan function ditolak":
Codex nyata mengirim bentuk di luar function, dan menolaknya berarti
mematikan Codex, bukan melindungi upstream.

- **Custom tool satu-input-string** (`{type:"custom", name:"apply_patch",
  format:{...}}`): dijembatani ke function tool upstream
  `_<name>` dengan skema `{type:"object", properties:{input:{type:"string"}},
  required:["input"]}` dan deskripsi asli ditambah format aslinya
  sebagai teks instruksi. Panggilan dikembalikan ke client sebagai
  `custom_tool_call` (stream: `response.custom_tool_call_input.delta`
  dari nilai `input` pada arguments function upstream; non-stream:
  field `input`). Riwayat `custom_tool_call`/`custom_tool_call_output`
  dari client direplay sebagai `function_call`/`function_call_output`
  upstream dengan `arguments` JSON `{"input":"…"}` — pola yang sama
  dengan downgrade yang dilakukan omp untuk model non-freeform.
  Custom tool yang inputnya bukan satu string bebas (grammar yang
  menuntut struktur lain) tidak dijembatani dan ditolak eksplisit.
- **Built-in/server tool** (`web_search`, `computer`, `file_search`,
  `image_generation`, `code_interpreter`, Anthropic server tools):
  definisinya dicabut dari request sebelum upstream, dengan satu
  peringatan terstruktur per tool. Request tetap berjalan dengan tool
  lokal client yang tersisa; model memang tidak mendapat pencarian
  server lewat router ini. Item replay bertipe computer/server tool
  pada history diubah menjadi catatan teks assistant berisi nama dan
  `call_id` (tanpa isi mentah), mengikuti pola demosi omp, agar
  pairing history tidak putus.
- **Namespace**: definisi tool Responses bernama namespace
  (`{namespace:"mcp__server", tools:[…]}`) diratakan kanonis menjadi
  nama `namespace__name` sebelum masuk peta nama tool (prefix `_` dan
  cap 64 tetap berlaku di lapisan itu), dan panggilan dikembalikan
  dengan field `namespace` yang sama. Nama hasil perataan yang sudah
  berprefix client sendiri (mis. nama function yang memang mengandung
  `__`) tidak dipecah ulang — perataan hanya untuk bentuk wrapper
  namespace yang eksplisit.
- `parallel_tool_calls:false` tetap dicabut + peringatan seperti yang sudah tertulis di bagian reasoning effort.

### Pasangan tool call dan normalisasi history

Setelah konversi ke kanonis, application memvalidasi pasangan
sebelum upstream, dengan disposisi eksplisit per kasus:

| Kasus | Perilaku MVP |
| --- | --- |
| Batch tool call assistant tidak terbaru (non-final) tanpa hasil untuk semua `call_id`-nya | tolak 400 dialek: history tidak berpasangan |
| Tool result yatim (tidak ada tool call pendahulu yang cocok di history) | tolak 400 dialek, kecuali hasil itu berada pada history yang oleh client dipadatkan — kasus ini hanya boleh dilonggarkan lewat bukti contract test client asli, bukan ditebak sekarang |
| Tool result ganda untuk `call_id` yang sama | tolak 400 dialek |
| Batch tool call sebagai output terakhir assistant (client belum sempat menjalankan tool) | sah; request berakhir di situ (client meneruskan setelah eksekusi) |
| Part teks kosong/whitespace pada konten user, assistant, tool result | dibuang pada normalisasi; pesan yang menjadi kosong tanpa media/tool menjadi pesan teks kosong eksplisit hanya pada render Anthropic bila dialeknya menuntut konten, tidak pernah menjadi pesan tanpa konten ke upstream |

Aturan ini sengaja lebih ketat daripada perbaikan diam-diam (omp
memperbaiki orphan karena konteks internalnya bisa ter-compact;
router menerima history dari client luar yang seharusnya utuh).
Pelanggaran selalu berbentuk error dialek yang dapat ditindaklanjuti
client, bukan repair yang mengubah makna.

### Lifecycle stream, error di tengah jalan, dan pembatalan

- **Ping saat upstream idle:** pada jalur Anthropic, encoder
  mengirim event `ping` bila tidak ada event kanonis terkirim selama
  interval yang dikonfigurasi (default 15 detik), agar Claude Code
  tidak memutus stream yang lambat. Pada jalur Chat, komentar SSE
  `: ping` dipakai dengan maksud yang sama. Jalur Responses tidak
  mengarang event ping di luar katalog event Responses.
- **Error setelah stream dimulai** tidak dapat mengubah status HTTP;
  bentuknya per dialek: Anthropic event `error` berisi objek error,
  Responses event `response.failed` dengan `response.error`,
  Chat baris data JSON berisi `error`. Error sebelum event pertama
  tetap HTTP status biasa. Satu stream menghasilkan tepat satu error
  terminal.
- **Usage di stream:** Anthropic selalu mendapat `usage` pada
  `message_start` (input) dan `message_delta` (output kumulatif);
  nilai yang belum diketahui ditulis 0, bukan field yang hilang.
  Chat hanya menyertakan chunk usage final bila client meminta
  `stream_options.include_usage` (pilihan itu kanonis menjadi
  `usage_in_stream`); tanpa permintaan tersebut tidak ada chunk
  usage tambahan. Responses menempatkan usage pada
  `response.completed` saja. Bila upstream berakhir tanpa usage,
  kanonis membawanya sebagai absen dan encoder tidak mengarang angka
  selain nol pada posisi Anthropic yang wajib.
- **Nomor urut Responses:** encoder Responses membangun
  `sequence_number` yang naik monoton per request; `id` response dan
  id item konsisten sepanjang stream request yang sama.
- **Timeout:** connect upstream terpisah dari idle-read; default
  connect 10 detik, idle antar-chunk mengikuti
  `upstream_timeout_secs` untuk chunk event, bukan timeout total.
  Timeout total request tidak dipasang router karena turn reasoning
  panjang yang sah bisa berjalan lama.
- **Retry:** hanya sebelum byte/event pertama dari upstream
  (kegagalan connect, 429/5xx pada respons header), maksimal dua
  percobaan dengan backoff dan jitter, dan tidak pernah setelah
  event pertama terkirim ke client. Stream yang sudah mulai tidak
  pernah di-retry.
- **Pemutusan oleh client:** body respons ke client yang putus
  membatalkan stream upstream pada request yang sama (drop body
  Reqwest membatalkan request). Karena stored responses default
  mati, tidak ada kelanjutan dari sisi router; log mencatatnya
  sebagai `client_disconnect`, bukan error upstream.
- **Field respons yang digemakan:** encoder selalu mengisi medan
  yang divalidasi client agent pada dialeknya — Chat:
  `object:"chat.completion"`, `created` dari jam sistem (tanpa crate
  tanggal), `choices[].finish_reason`, `logprobs:null`; Anthropic:
  `type:"message"`, urutan blok thinking → text/tool, `stop_reason`
  (termasuk `max_tokens` untuk incomplete beralasan panjang dan
  `refusal` untuk konten penolakan), `stop_sequence:null` karena
  stop upstream yang dicabut tidak pernah cocok; Responses: objek
  `response` dengan `output`, `usage`, `error`, `incomplete_details`
  bila upstream incomplete, dan field yang tidak router ketahui
  diisi nilai default dialek yang eksplisit (`temperature:null`
  bila tidak diminta client, bukan tebakan).

### Endpoint pendukung per dialek

- `GET /v1/models` pada MVP adalah bentuk OpenAI (untuk Codex dan
  client generik). Claude Code tidak membutuhkan penemuan model
  karena model datang dari env; bila client Anthropic memanggil path
  yang sama, router membalas bentuk OpenAI yang sama dan risiko itu
  dicatat di bagian risiko — bukan dibiarkan sebagai tebakan diam-
  diam.
- `POST /v1/messages/count_tokens` tetap di luar MVP fase 1–2.
  Pada fase 3 router menyediakan estimator untuk dialek Anthropic pada
  endpoint ini sebelum mengklaim dukungan Claude Code penuh:
  token diestimasi dari teks kanonis dengan rasio konservatif dan
  bagian media dihitung per gambar, berlabel internal sebagai
  estimasi. Estimator yang meleset hanya memengaruhi ambang
  auto-compact client, bukan kebenaran respons model.

## Representasi kanonis (ringkasan pemetaan)

`CompletionRequest` domain menyimpan, tanpa istilah dialek mana pun:
model terpilih + nama yang diminta client (untuk echo), instruksi
sistem sebagai `Vec<String>`, pesan bergiliran
(`User`/`Assistant`/`ToolResult`) dengan konten `Text`/`Image`/
`UnsupportedMedia`/`ToolCall`/`Thinking`/`Raw(Value)`; `ToolResult`
menyimpan daftar part yang sama, bukan hanya string (lihat bagian
kontrak media). Varian `Raw` adalah katup pengaman khusus item
non-media yang tidak dipahami router (mis. item `reasoning` replay
dari Codex/Responses): ia diteruskan ke payload upstream sebagai JSON
mentah, bukan dibuang atau gagal parse — sepanjang bentuknya item
input Responses yang valid. Item media asing tidak pernah masuk
`Raw`; ia menjadi `UnsupportedMedia` dan ditolak oleh kebijakan
media. Varian `Raw` hanya hidup di inbound Responses; dialek lain
yang mengirim bentuk asing ditolak dengan error validasi.

Peran sistem: Anthropic memakai field `system` terpisah, Chat memakai
message role `system`/`developer`, Responses memakai `instructions`
ditambah item role `system`. Kanonis menyatukannya ke daftar instruksi;
payload upstream merendernya sebagai field `instructions` yang
digabung, ditambah item-item `system` sebagai `input` messages agar
urutan relatifnya terhadap pesan tidak hilang di request campuran.

## Katalog library

Versi "terverifikasi" adalah `max_stable_version` di crates.io pada
2026-12-12 (diambil dengan API crates.io saat dokumen ini ditulis);
saat scaffolding, pin versi lewat `cargo add` dan kunci dengan
`Cargo.lock` yang di-commit.

### Dipilih

| Library | Versi terverifikasi | Peran | Crate |
| --- | --- | --- | --- |
| `tokio` | 1.54.2 | runtime async (`rt-multi-thread`, `macros`, `signal`) | server, adapters |
| `axum` | 0.8.9 | HTTP server, routing, extractor JSON, SSE response | server |
| `tower` / `tower-http` | 0.5.3 / 0.7.1 | middleware: trace, timeout, body limit, request-id | server |
| `reqwest` | 0.13.5 | HTTP client upstream: `rustls-tls`, `stream`, `json`; timeout connect/read terpisah | adapters (meta) |
| `bytes` + `futures-util` | 1.12.2 / 0.3.34 | `bytes_stream` Reqwest, `StreamExt` untuk pipeline SSE manual | adapters (meta) |
| `serde` + `serde_json` | 1.0.230 / 1.0.157 | DTO per dialek, IR, payload upstream, skema tool sebagai `Value` | semua crate |
| `base64` | 0.23.1 | decode/encode base64 media yang ketat dan terbatas ukurannya; sniffing magic bytes untuk JPEG/PNG/GIF/WebP ditulis manual (empat format, tanpa crate gambar) | adapters (media) |
| `thiserror` | 2.0.21 | error terstruktur di domain/application/adapters | semua crate |
| `anyhow` | 1.0.105 | hanya composition root (startup, membaca file config) | server |
| `clap` | 4.6.10 | CLI derive: `--bind`, `--config`, `--credential-file`, env fallback | server |
| `toml` | 1.2.3 | file config `~/.muse-router/config.toml` | adapters (config), server |
| `tracing` + `tracing-subscriber` | 0.1.44 / 0.3.23 | logging terstruktur, filter `RUST_LOG`/env lain, format JSON opsional | server |
| `secrecy` | 0.10.3 | `SecretString` untuk `apiKey`, `oauthAccessToken`, token lokal; tidak ter-log/ter-Debug | adapters (credential), server (auth) |
| `subtle` | 2.6.1 | perbandingan token constant-time | server (auth) |
| `uuid` | 1.29.3 | id request lokal dan id fallback respons (`msg_…`/`resp_…`/`chatcmpl-…` dibuat dari bentuk dialek, isinya uuid) | adapters |

Workspace settings: `edition = "2024"` pada semua crate (toolchain mesin
ini `rustc|cargo 1.100.1`), `resolver = "2"`, lints workspace
(`clippy` pedantic seperlunya, `unsafe_code = "forbid"`), dan
`rust-version` diisi dari hasil build pertama lalu dikunci.

### Cadangan, hanya bila kebutuhan nyata muncul

| Library | Versi terverifikasi | Dipakai bila |
| --- | --- | --- |
| `config` | 0.15.27 | config harus menyatu dari file + env + flag dengan presedensi rumit. Default tetap `clap` + `toml` manual agar sedikit dependensi |
| `wiremock` | 0.6.5 | (sudah masuk daftar test di bawah) mock upstream Meta dan client |
| `insta` | 1.49.0 | golden snapshot konverter per dialek di `adapters` |
| `proptest` | 1.12.0 | property test round-trip peta nama tool dan pemetaan effort |
| `jsonschema` | 0.65.0 | validasi `input_schema`/`parameters` tool di boundary (fase hardening; MVP meneruskan schema apa adanya) |
| `governor` | 0.10.4 | rate-limit per token lokal bila router diekspos non-loopback |
| `schemars` | 1.2.3 | hanya bila tool schema perlu digenerate dari tipe Rust; MVP tidak menggenerate schema apa pun |

Dev-dependencies yang direncanakan: `wiremock`, `insta`, `proptest`,
ditambah `tokio` test-util dan `tower` util untuk memanggil router Axum
in-process dalam integration test.

### Sengaja tidak dipakai, dan alasannya

| Kandidat | Alasan penolakan untuk proyek ini |
| --- | --- |
| SDK provider (`async-openai` 0.43.0, SDK Anthropic Rust) | Mengunci router ke satu dialek dan memaksakan model tipe SDK untuk dua dialek lain; event stream dan bentuk tool SDK tertinggal dari wire aslinya. Kebutuhan router adalah DTO wire sendiri per dialek — persis lapisan yang SDK sembunyikan. SDK juga bukan sumber kebenaran untuk upstream Meta. |
| `eventsource-stream` 0.2.3 | Terakhir di-update 2022; parser SSE manual di atas `bytes_stream` hanya puluhan baris, berperilaku dapat diprediksi terhadap event tak dikenal, dan tidak menambah dependensi basi |
| `actix-web` / `poem` | Axum dipilih untuk ekosistem Tower dan kesederhanaan extractor; mengganti framework tidak menyelesaikan masalah terjemahan dialek yang merupakan inti proyek |
| `native-tls`/`openssl` | Upstream hanya butuh TLS client modern; `reqwest` dengan rustls menghilangkan dependensi C dan masalah update CA di sistem |
| `image` 0.25.10 / `infer` 0.22.0 | MVP tidak me-resize, mentranskode, atau mengekstrak frame; empat magic header gambar diperiksa manual. Naik kelas hanya bila kebutuhan transkode/resize terbukti muncul |
| `sqlx`/Diesel/SQLite | MVP stateless dan tanpa histori. Bila kelak perlu menyimpan sesi untuk `previous_response_id`, itu keputusan terpisah dengan migrasi sendiri — bukan dititipkan sekarang |
| `async-trait` | `async fn` di trait sudah stabil; dependensi makro tidak perlu |
| `validator`/`garde` | Validasi boundary dilakukan konstruktor bertipe di domain (`ModelId`, `Effort`, peta nama tool) plus DTO serde; crate validasi umum menambah dependensi tanpa menambah jaminan kontrak di atas |
| Framework config berat (`figment` 0.10.19, terakhir 2024) | Presedensi config router sederhana (flag > env > file > default); `clap` + `toml` + resolusi manual 30 baris lebih transparan |

Catatan kejujuran versi: daftar versi di atas adalah fakta crates.io
pada tanggal penulisan, bukan janji kompatibilitas antar-versi mayor.
Reqwest 0.13, Axum 0.8, dan `toml` 1.x adalah generasi yang berjalan
saat ini; nama feature flag persisnya (`rustls-tls`, `stream`, `json`
pada Reqwest; `derive` pada clap/serde) wajib dikonfirmasi saat
`scaffolding` berjalan, bukan disalin membabi buta dari dokumentasi
versi lama.

## Credential dan konfigurasi

Sumber credential, dengan presedensi eksplisit (yang menang pertama):

1. File yang ditunjuk `--credential-file` / `credential_file` di config.
2. Default `~/.muse-router/credential.json`, bentuk
   `{oauthAccessToken, apiKey}`.
3. Env `MUSE_ROUTER_API_KEY` sebagai `apiKey` langsung (untuk pengujian
   dengan key pay-as-you-go Meta; tanpa `oauthAccessToken` fitur mint
   dan usage nonaktif). Env ini menang atas `apiKey` di file bila keduanya ada.

Router tidak membaca credential dari tool lain dan tidak menjalankan
binari eksternal apa pun untuk memperoleh credential; operator menempatkan
file credential di lokasinya sendiri.

Aturan mint: bila `apiKey` kosong tetapi `oauthAccessToken` ada,
adapter credential memanggil `POST https://api.meta.ai/muse-code/key`
dengan `{"onboard": true}` sekali, menyimpan hasilnya di memori sebagai
`SecretString`, dan tidak memanggilnya lagi. Kegagalan 429 diatur
backoff 5 menit (mengikuti perilaku usage omp) dan request yang
membutuhkan mint ditolak dengan error 503 dialek, bukan retry agresif.
Respons mint yang menunjukkan subscription nonaktif atau pembayaran
diperlukan diterjemahkan menjadi error startup yang jelas, bukan error
per-request yang muncul belakangan.

Config persisten (`~/.muse-router/config.toml`, semua opsional):

```toml
bind = "127.0.0.1:8787"
credential_file = "~/.muse-router/credential.json"
local_token_env = "MUSE_ROUTER_TOKEN"
default_model = "muse-spark-1.3-contributor"
max_request_body_bytes = 16777216   # 16 MiB
max_media_bytes_per_image = 10485760  # 10 MiB hasil decode base64
max_media_bytes_total = 12582912      # 12 MiB semua media inline per request
upstream_timeout_secs = 600         # timeout idle antar-chunk stream

[model_aliases]
"claude-haiku-*" = "muse-ember-1.1"
"claude-sonnet-*" = "muse-spark-1.3-contributor"
"gpt-5*" = "muse-spark-1.3-contributor"
```

Presedensi: flag CLI > env (`MUSE_ROUTER_BIND`, `MUSE_ROUTER_TOKEN`,
dst.) > file > default di kode. Token lokal hanya boleh dibaca dari
env/flag, tidak dari file config, agar file config aman ter-commit
sebagai contoh.

## Error, observability, keamanan

Error domain satu (`DomainError`) dirender per dialek oleh
`error_render`, karena client agent mem-parse bentuk yang berbeda:

| Kelas | Anthropic | OpenAI (Responses & Chat) |
| --- | --- | --- |
| Validasi request | 400 `invalid_request_error` | 400 `invalid_request_error` |
| Model tidak dikenal | 404 `not_found_error` | 404 `model_not_found` |
| Auth lokal gagal | 401 `authentication_error` | 401 `invalid_api_key` |
| Upstream 429/5xx | 429/529 `overloaded_error` atau 500 bertipe passthrough | status upstream diteruskan dengan `type` OpenAI |
| Upstream 403 attestation/entitlement | 403 dengan pesan dialek yang menyebut tool/model, tanpa isi upstream mentah | sama bentuknya |

Log (`tracing`) per request hanya berisi: request-id lokal, dialek,
model terpilih, effort ter-clamp bila terjadi, jumlah tool, durasi,
status akhir, dan bytes stream — tidak pernah isi prompt, isi tool
result, credential, atau header auth. Span upstream memisahkan waktu
connect, waktu header pertama, dan waktu chunk terakhir agar kelambatan
stream terlihat.

Keamanan minimum MVP:

- Bind loopback default; bind `0.0.0.0` tanpa token lokal menolak
  start.
- Credential file dibaca sekali, disimpan sebagai `SecretString`, file
  dengan izin longgar memberi peringatan startup (bukan diam-diam
  lanjut).
- Body limit 16 MiB default via `tower-http` `RequestBodyLimitLayer`.
- Tidak ada endpoint admin di jaringan; `/healthz` tanpa auth tidak
  membocorkan state credential selain boolean siap/tidak.
- Semua request upstream memakai HTTPS dengan verifikasi sertifikat
  default Reqwest/rustls; tidak ada flag insecure di config.
- Media tidak pernah masuk log: bukan data gambarnya, bukan URL
  lengkapnya (query string URL bertanda tangan bisa menjadi rahasia),
  dan bukan `file_id`. Log paling jauh mencatat jumlah media, format
  terdaftar, dan keputusan kebijakannya.
- Router tidak mengunduh URL media dan tidak menulis file temporer
  berisi media; media inline hanya hidup di memori selama request
  dalam batas ukuran kontrak media.

## Strategi pengujian kontrak

Pengujian ditulis dari kontrak di dokumen ini (bukan meniru kode):

1. Unit/golden per konverter dialek: fixture JSON request nyata
   (Messages dari Claude Code, Responses dari Codex, Chat dari curl)
   → kanonis → payload upstream yang diharapkan, dengan `insta`.
2. Property test `proptest`: untuk sembarang nama tool, nama asli
   selalu pulih dari peta; untuk sembarang effort kanonis + model
   katalog, effort upstream tidak pernah melebihi maksimum model.
3. Integration test: router Axum in-process melawan `wiremock` yang
   meniru SSE Responses Meta (termasuk function call arguments delta
   dan usage di `response.completed`), untuk ketiga dialek, stream
   dan non-stream.
4. Contract test manual/headless terhadap client asli sebelum rilis:
   `claude -p`, `codex exec`, dan `curl` Chat Completions, masing-masing
   satu turn teks dan satu turn tool call, dengan transcript disimpan
   sebagai fixture (tanpa credential).
5. Error-path test: model asing, gambar ke ember, kolisi nama tool
   setelah pemotongan, `tool_choice:"required"`, upstream 429/403.
6. Media contract test per dialek: gambar data URI sampai ke upstream
   sebagai `input_image` yang utuh; urutan part teks/gambar tidak
   berubah; hasil tool berisi gambar menjadi array output yang urut;
   gambar turn terbaru ke ember ditolak, gambar history lama ke ember
   menjadi placeholder pada posisi yang sama; base64 invalid, magic
   bytes tidak cocok dengan MIME, format HEIC, audio, file/dokumen,
   `file_id` asing, dan URL IP privat semuanya ditolak sebelum
   upstream; `detail:"original"` ter-clamp ke `auto`. Contract test
   dengan client asli fase 3/4 mencakup satu lampiran gambar lewat
   mekanisme lampiran tiap client (mis. `--image` pada Codex) dan
   satu screenshot hasil tool.
7. Kontrak pelengkap: fixture untuk tiap disposisi field (temperature
   di luar rentang dialek ditolak, `top_k`/`stop` dicabut dengan
   peringatan, `logprobs` ditolak), structured output diteruskan
   verbatim dan tidak pernah turun menjadi teks bebas, `cache_control`
   dicabut tanpa mengubah konten, custom tool `apply_patch` Codex
   berputar penuh (definisi→panggilan→hasil→replay), built-in server
   tool dicabut tanpa mematikan request, tool result yatim dan ganda
   ditolak, ping Anthropic muncul saat upstream idle pada stream
   panjang buatan wiremock, error upstream di tengah stream menjadi
   tepat satu error terminal per dialek, dan retry tidak pernah
   terjadi setelah event pertama.

## Roadmap MVP

1. **Fase 0 — scaffolding**: workspace empat crate, `server` menyala
   dengan `/healthz`/`/readyz`, config TOML, tracing, auth lokal,
   credential file terbaca. Kriteria selesai: `cargo test` hijau
   untuk crate kosong yang terstruktur, `cargo clippy` bersih.
2. **Fase 1 — Responses end-to-end**: inbound Responses + adapter Meta
   stream/non-stream + peta nama tool + effort clamp + media gambar
   (`input_image`, hasil tool bergambar, kebijakan posisi/kapabilitas).
   Kriteria: Codex headless satu turn teks, satu turn tool call, dan
   satu turn bergambar berhasil lewat router, plus fixture wiremock
   setara.
3. **Fase 2 — Chat Completions**: konverter + encoder stream Chat,
   `GET /v1/models`, part `image_url`. Kriteria: curl stream/non-stream
   bergambar dan satu client generik OpenAI-compatible berhasil.
4. **Fase 3 — Anthropic Messages**: konverter + encoder SSE Anthropic
   (termasuk `thinking`), pemetaan `budget_tokens`, alias model, blok
   `image` dan `tool_result` bergambar. Kriteria: `claude -p` satu
   turn teks, satu turn tool call, dan satu turn bergambar berhasil;
   stream event tercatat sesuai urutan Anthropic.
5. **Fase 4 — hardening**: mint-on-missing dengan backoff, validasi
   schema tool opsional (`jsonschema`), rate-limit opsional,
   dokumentasi konfigurasi per client, snapshot fixture dari client
   asli.

## Risiko dan keputusan terbuka

- **Tool call yatim dari history yang dipadatkan client**: kebijakan
  MVP menolak tool result yatim. Bila contract test client asli
  membuktikan client memadatkan history dengan cara yang menyisakan
  hasil tanpa panggilan, kebijakannya dilonggarkan menjadi perbaikan
  eksplisit pada satu kasus itu — keputusan dari bukti, bukan tebakan
  sekarang.
- **Custom tool Codex di luar `apply_patch`**: jembatan custom→function
  hanya berlaku untuk custom tool satu-input-string. Custom tool
  lain yang muncul dari client generik ditolak eksplisit sampai ada
  bukti bentuknya dapat dijembatani tanpa mengubah panggilan.
- **Replay blok thinking Anthropic**: signature tidak mempunyai
  padanan upstream. Router memperlakukan replay sebagai teks; bila
  Claude Code menolaknya, fallback-nya adalah membuang blok thinking
  dari history sebelum ke upstream. Keputusan diambil dari hasil
  contract test fase 3, bukan ditebak sekarang.
- **`previous_response_id` / sesi**: stateless per desain. Client yang
  mengandalkan chaining akan mendapat error eksplisit; mendukungnya
  berarti keputusan penyimpanan sesi terpisah (dan stored responses
  opt-in di upstream).
- **Media di luar gambar terdaftar**: format gambar lain (AVIF/HEIC),
  PDF/dokumen, audio, dan video bukan kapabilitas katalog mana pun
  hari ini, jadi selalu ditolak. Mendukungnya nanti butuh bukti
  kapabilitas upstream, bukan sekadar meneruskan field client.
  `detail:"original"` juga diturunkan ke `auto` sampai katalog
  mengiklankan dukungan `original`.
- **Katalog model usang**: model upstream berubah tanpa pemberitahuan.
  Mitigasi: nama `muse-*` tak dikenal tetap diteruskan; kapabilitasnya
  konservatif. Proses pembaruan katalog adalah edit config, bukan
  rilis kode.
- **Budget thinking Claude Code**: bucket budget→effort adalah
  aproksimasi yang disengaja; kualitas reasoning pada model 1.3 dengan
  effort rendah dari budget kecil perlu dilihat dari pemakaian nyata,
  lalu bucket disesuaikan di satu fungsi.
- **Upstream mengubah bentuk SSE**: parser adapter Meta mengabaikan
  event tak dikenal dan gagal hanya pada event inti yang hilang
  (mis. stream berakhir tanpa `response.completed`), dengan error
  dialek yang jelas — bukan stream menggantung.
- **Syarat layanan**: pemakaian `apiKey` subscription dari client di
  luar Muse CLI/omp mengikuti kontrak Model API yang sama seperti omp;
  router tidak menambah permukaan baru selain menerjemahkan dialek.
  Keputusan untuk menanggung risiko ini adalah milik operator.

## Ringkasan dependensi per crate

| Crate | Dependensi runtime | Dev-dependencies |
| --- | --- | --- |
| `domain` | `serde`, `thiserror` | — |
| `application` | `domain` | — (fake provider ditulis tangan di test crate lain) |
| `adapters` | `domain`, `application`, `serde`, `serde_json`, `thiserror`, `reqwest`, `bytes`, `futures-util`, `uuid`, `secrecy`, `toml`, `base64` | `insta`, `proptest`, `wiremock` |
| `server` | `domain`, `application`, `adapters`, `tokio`, `axum`, `tower`, `tower-http`, `clap`, `tracing`, `tracing-subscriber`, `anyhow`, `secrecy`, `subtle` | `wiremock`, `tower` util |

Total dependensi runtime langsung: 19 nama. Itu batas yang disengaja
untuk MVP; kandidat cadangan di atas hanya naik kelas bila kebutuhan
terbukti muncul.






