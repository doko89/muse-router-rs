# Oh My Pi (`omp`) Login ke Muse Code Plan

Tanggal eksplorasi: 2026-12-12. Semua klaim di dokumen ini diverifikasi langsung di
mesin ini terhadap instalasi `omp` v18.18.6 dan Muse Code 1.4.28, bukan dari
dokumentasi publik. Nilai kuota adalah snapshot pada tanggal tersebut.

## Kesimpulan

Bisa. Oh My Pi (binari `omp`, paket `@oh-my-pi/pi-coding-agent`) mendukung login
ke subscription Muse Code sebagai provider OAuth resmi dengan id `muse-code`.
Login memakai device-code flow Meta yang sama dengan Muse CLI, lalu menukar
token akun Meta dengan Model API key yang diotorisasi subscription.
Di mesin ini login itu sudah aktif dan terbukti bisa memanggil model.

Bukti langsung:

```text
$ omp token muse-code --list
1. <akun terdaftar>

$ omp -p --no-session --model muse-code/muse-spark-1.3-contributor \
    "Reply with exactly: OK"
Working...
OK
```

## Fakta terverifikasi di mesin ini

| Hal | Nilai |
| --- | --- |
| Binari | `omp` di `~/.bun/bin/omp` |
| Paket | `@oh-my-pi/pi-coding-agent` v18.18.6 (repo `can1357/oh-my-pi`) |
| Provider id di omp | `muse-code` (label: "Muse Code (Subscription)") |
| Provider id di Muse CLI | `meta` |
| Muse CLI | Muse Code 1.4.28 (`muse --version`) |
| Tier teramati | Muse Code High Usage |
| Default model di omp | `muse-spark-1.3` (seed provider); `modelRoles.default` lokal: `muse-code/muse-spark-1.3-contributor` |
| Default model di Muse CLI (lokal) | `muse-ember-1.1` |

Kuota yang sama terlihat dari kedua sisi pada 2026-12-12, yaitu window 5 jam
pada 1% terpakai dan weekly pada 39% terpakai. Ini mengonfirmasi bahwa omp dan
Muse CLI berbagi meter subscription yang sama, bukan dua kuota terpisah.

## Cara login

```bash
# Terminal counterpart dari slash command /login di TUI omp
omp login muse-code

# Tanpa argumen provider: pilih provider secara interaktif
omp login
```

Di dalam TUI omp, perintah yang sama tersedia sebagai `/login`.
Login bersifat device-code: omp menampilkan `user_code` dan `verification_uri`,
pengguna menyetujui di browser, lalu omp melakukan polling sampai token akun
Meta diterbitkan. Tidak ada password, API key manual, atau callback port lokal.

Setelah login, verifikasi tanpa membocorkan token:

```bash
omp token muse-code --list              # daftar akun OAuth (index + identitas)
omp usage --provider muse-code --redact # kuota tier subscription
omp models muse-code                    # katalog model live
```

## Alur token (device code, lalu key exchange)

Definisi provider dan auth omp berada di rules KDL
(`pi-catalog/src/compat/rules/providers/muse-code.kdl` dan
`.../rules/auth/muse-code.kdl`), sedangkan logika exchange ada di
`pi-ai/src/registry/oauth/muse-code.ts`.

```text
1. omp  -> POST https://auth.meta.com/oidc/device/authorization/
           header: x-api-version: 1.0.0
           client-id: 1031625952748946
           <- device_code, user_code, verification_uri(_complete), interval, expires_in

2. Pengguna membuka verification_uri, memasukkan user_code, menyetujui login.

3. omp  -> POST https://auth.meta.com/oidc/device/token/   (polling)
           header: x-api-version: 1.0.0
           <- OAuth access token akun Meta ("oauthAccessToken")

4. omp  -> POST https://api.meta.ai/muse-code/key
           Authorization: Bearer <oauthAccessToken>
           x-api-version: 1.0.0
           body: {"onboard": true}        (hanya saat login-for-exchange)
           <- api_key subscription, user_id/user_email,
              is_subs_active, subs_tier_id/name, subs_usage
              (window, weekly), action_url bila pembayaran diperlukan

5. omp menyimpan credential gabungan (lihat bawah) dan memakai api_key
   untuk semua request model ke https://api.meta.ai/v1
```

Poin penting dari source:

- `refresh: none` dan credential `expires: never`. Response device Meta tidak
  membawa expiry dan menolak grant `refresh_token`, jadi omp tidak pernah
  me-refresh token akun.
- Key endpoint agresif di-rate-limit (429). Setelah `apiKey` ter-mint, omp
  mem-parse ulang credential yang ada dan melewatkan key call pada setiap
  refresh berikutnya. Hanya login pertama atau mint yang sebelumnya gagal
  yang memanggil ulang endpoint itu. Endpoint yang sama (tanpa `onboard`)
  dipakai `omp usage` untuk membaca `subs_usage`.
- Timeout request key: 20 detik; redirect ditolak (`redirect: "error"`).
- Error entitlement diparing secara eksplisit: `is_subs_active === false`
  menjadi 403 "subscription is inactive"; `require_payment` atau
  `action_url` / `require_payment_action_url` menjadi error entitlement
  berisi URL pembayaran; respons tanpa `api_key` (dan tanpa URL aksi) adalah
  error validasi.

## Format dan lokasi credential

Credential `muse-code` yang disimpan omp adalah satu JSON string
(`oauthAccessToken` 275 karakter dan `apiKey` 48 karakter pada snapshot ini,
total 358 karakter), dibungkus sebagai bearer OAuth store omp:

```json
{"oauthAccessToken": "<token-akun-meta>", "apiKey": "<model-api-key-subscription>"}
```

`apiKey` adalah yang benar-benar dikirim ke Model API; `oauthAccessToken` hanya
dipakai untuk key exchange dan pembacaan usage (lihat
`pi-ai/src/registry/muse-code.ts`: transport membongkar JSON itu dan hanya
mengirim `apiKey` plus header `x-api-version: 1.0.0`).

| Sisi | Lokasi | Bentuk |
| --- | --- | --- |
| omp | `~/.omp/agent/agent.db` (SQLite, direktori mode 0700) | credential OAuth provider `muse-code`, bearer-nya JSON di atas |
| Muse CLI | `~/.config/muse/auth.json`, `providers.meta` | `access_token`, `api_key`, `api_base_url=https://api.meta.ai/v1`, `mechanism=oauth`, `obtained_via=device_code`, `subs_active` |
| Router lokal | `~/.muse-router/credential.json` | JSON persis `{oauthAccessToken, apiKey}` — sama bentuknya dengan credential mentah omp |

Cara aman mengambil credential untuk tool lain tanpa membuka store:

```bash
omp token muse-code --raw   # mencetak JSON {oauthAccessToken, apiKey} apa adanya
```

`omp auth export` juga mengekspor semua credential sebagai JSON, tetapi itu
rahasia penuh: jangan pernah di-commit, di-log, atau ditempel ke issue.

## Katalog model (`omp models muse-code`)

Provider ini `dynamic-models-authoritative`: daftar live dari server yang
menang. Pada 2026-12-12 katalog live berisi 11 model:

| Model | Context | Max out | Thinking | Images |
| --- | --- | --- | --- | --- |
| `muse-spark-1.1` | 1M | 131K | minimal–xhigh | ya |
| `muse-spark-1.2` | 1M | 131K | minimal–xhigh | ya |
| `muse-spark-1.2-contributor` | 1M | 131K | minimal–xhigh | ya |
| `muse-spark-1.3` | 1M | 131K | minimal–max | ya |
| `muse-spark-1.3-contributor` | 1M | 131K | minimal–max | ya |
| `muse-wonder-1.0` | 1M | 131K | minimal–max | ya |
| `muse-wonder-1.0-contributor` | 1M | 131K | minimal–max | ya |
| `muse-ember-1.0` | - | - | minimal–xhigh | tidak |
| `muse-ember-1.1` | - | - | minimal–xhigh | tidak |
| `assetgen-nano-1.0` | - | - | minimal–xhigh | tidak |
| `assetgen-pro-1.0` | - | - | minimal–xhigh | tidak |

Catatan: rules seed omp juga mendefinisikan baris subscription-only
`muse-wonder-full-1.0` dan `muse-wonder-full-1.0-contributor` (context 1M,
max-out 131K, effort sampai `max`, harga API-ekuivalen $4/$20 per 1M token
masuk/keluar). Baris itu tidak muncul di katalog live untuk tier yang diamati
di sini, jadi jangan asumsikan keduanya selalu tersedia.

Pemakaian:

```bash
omp --model muse-code/muse-spark-1.3 "..."     # provider/model eksplisit
omp --model muse-spark-1.3-contributor "..."   # fuzzy match
omp -p "prompt"                                # modelRoles.default dari config
```

Di mesin ini `~/.omp/agent/config.yml` sudah menetapkan
`modelRoles.default: muse-code/muse-spark-1.3-contributor`.

## Wire contract ke Model API

Subscription Muse Code memakai kontrak Model API Meta yang sama dengan API
key langsung, yaitu OpenAI Responses API di `https://api.meta.ai/v1` dengan
header `x-api-version: 1.0.0`. Kekhasan yang terukur di rules provider omp
dan relevan untuk client apa pun yang memanggil endpoint ini:

- Hanya `tool_choice: "auto"` yang diterima. `"none"`, `"required"`, dan
  named choice ditolak 400, jadi field itu harus dihilangkan.
- Tool `custom` ditolak 400 ("`custom` tools are not supported on this
  endpoint`"); apply-patch harus berupa function tool biasa.
- Nama tool yang dilarang persis (case-sensitive) memicu 403
  `client_attestation_denied` pada subscription key: `bash`, `shell`,
  `web_search`, `web_fetch`, `apply_patch`, `read_file`, `update_plan`.
  omp mengatasinya dengan prefix `_` pada semua function tool. Key
  pay-as-you-go Meta tidak terkena attestation ini.
- Nama tool maksimal 64 karakter di endpoint ini.
- Stored responses bersifat opt-in (privacy: prompt dan output tersimpan di
  sisi Meta). Di omp: setting `providers.muse-code.storeResponses` atau
  env `PI_MUSE_STORE_RESPONSES=1`; default mati. Stored run bisa dipulihkan
  lewat `GET /responses/{id}` bila koneksi putus di tengah jalan.
- `prompt_cache_key` bersama (shared-prefix routing) diaktifkan omp hanya
  untuk `muse-spark-1.3`, `muse-spark-1.3-contributor`, `muse-wonder-1.0`,
  dan `muse-wonder-1.0-contributor`.
- Biaya di katalog adalah spend ekuivalen-API untuk keperluan estimasi omp;
  penagihan subscription sendiri per request/meter, bukan per token API.

## Kuota dan usage

`omp usage --provider muse-code` membaca endpoint key yang sama
(`POST /muse-code/key` tanpa `onboard`) dan menampilkan `subs_usage.window`
(window bergulir, default terdokumentasi 300 menit) dan `subs_usage.weekly`.
Bila respons tidak membawa `subs_usage` karena window sedang idle, omp
menurunkan limit idle dari report sebelumnya — angka weekly saat itu adalah
batas bawah, bukan angka live. Tier subscription tercatat sebagai scope
bersama (`shared: true`) antar-akun/client pada subscription yang sama,
sejalan dengan observasi 1% / 39% yang identik antara `muse usage` dan
`omp usage` di atas. Snapshot angka akan basi; jalankan ulang perintahnya
untuk angka terkini.

## Perbandingan omp vs Muse CLI untuk subscription yang sama

| Aspek | omp (`muse-code`) | Muse CLI (`meta`) |
| --- | --- | --- |
| Login | `omp login muse-code` atau `/login` di TUI | `muse login` (device code di browser) |
| Mekanisme | device code Meta, lalu mint `api_key` di `/muse-code/key` | device code Meta (`obtained_via=device_code`, `mechanism=oauth`) |
| Credential | JSON `{oauthAccessToken, apiKey}` di `~/.omp/agent/agent.db` | `providers.meta` di `~/.config/muse/auth.json` |
| Endpoint model | `https://api.meta.ai/v1` (OpenAI Responses) | `api_base_url=https://api.meta.ai/v1` |
| Refresh | tidak ada (`refresh: none`, expiry `never`) | token akun + `api_key` tersimpan di record yang sama |
| Cek kuota | `omp usage --provider muse-code` | `muse usage` |
| Meter | bersama (scope `shared: true`) | bersama |

## Implikasi untuk router lokal (`muse_router`)

Karena bentuk credential router lokal (`~/.muse-router/credential.json`)
identik dengan credential mentah omp, router dapat dibangun di atas fakta
berikut tanpa login ulang:

1. Baca credential dari `omp token muse-code --raw` atau dari
   `~/.muse-router/credential.json`; parse `{oauthAccessToken, apiKey}`.
2. Untuk request model, kirim hanya `apiKey` sebagai Bearer ke
   `https://api.meta.ai/v1/responses` dengan header `x-api-version: 1.0.0`.
   `oauthAccessToken` tidak dikirim ke Model API.
3. Jangan re-mint key per request. Endpoint `/muse-code/key` di-rate-limit
   agresif (429); mint sekali saat login/boot, lalu pakai ulang `apiKey`
   yang sama — persis strategi `attachMuseCodeApiKey` di omp.
4. Hormati batas wire di atas: tanpa `tool_choice` selain omit/`"auto"`,
   tanpa tool `custom`, nama tool diawali `_` dan maksimal 64 karakter.
5. `oauthAccessToken` hanya dibutuhkan bila kelak perlu re-mint (misalnya
   `apiKey` dicabut) atau membaca `subs_usage` untuk menampilkan kuota.
   Simpan file credential dengan izin 0600 dan jangan log isinya.

## Troubleshooting

| Gejala | Penyebab | Tindakan |
| --- | --- | --- |
| `Muse Code subscription is inactive` (403) | `is_subs_active === false` dari endpoint key | Periksa status subscription akun; login ulang tidak menyelesaikan tier yang nonaktif |
| `Muse Code subscription is required: <url>` | `require_payment` atau `action_url` tanpa `api_key` | Buka URL aksi dari respons untuk menyelesaikan pembayaran/onboarding |
| 429 pada `/muse-code/key` | rate limit mint key | Pakai `apiKey` yang sudah ter-mint; jangan loop re-mint (backoff di omp: 5 menit untuk fetch usage yang gagal) |
| `Muse Code credential is invalid; sign in again` | bearer `muse-code` omp bukan JSON `{oauthAccessToken, apiKey}` yang valid | Login ulang: `omp login muse-code` |
| 403 `client_attestation_denied` | nama tool terlarang terdeklarasi apa adanya (mis. `bash`) | Prefix semua function tool dengan `_`, seperti yang dilakukan omp |
| 400 soal `tool_choice` atau tool `custom` | bentuk request tidak didukung `api.meta.ai/v1` | Omit `tool_choice`; deklarasikan semua tool sebagai function |
| Katalog model tidak memuat model tertentu | `dynamic-models-authoritative`: katalog live server yang menang atas seed | Cek `omp models muse-code`, jangan hard-code daftar model |

## Keamanan

- Credential `muse-code` adalah rahasia penuh (token akun + API key
  subscription dalam satu JSON). Perlakukan `~/.omp/agent/agent.db`,
  `~/.config/muse/auth.json`, `~/.muse-router/credential.json`, dan output
  `omp token muse-code --raw` / `omp auth export` sebagai secret.
- Dokumen ini sengaja tidak memuat email akun, user id, token, maupun API
  key — hanya bentuk, panjang, dan lokasi.
- Stored responses (`storeResponses`) menyimpan prompt/output di server
  Meta; biarkan mati kecuali pemulihan sesi memang dibutuhkan.
- Penggunaan credential subscription dari client lain (router) mengikuti
  kontrak Model API yang sama; otorisasi akhirnya adalah `api_key` yang
  di-mint endpoint key untuk akun tersebut.

## Sumber eksplorasi

Instalasi lokal omp v18.18.6 di
`~/.bun/install/global/node_modules/@oh-my-pi/`:

- `pi-catalog/src/compat/rules/auth/muse-code.kdl` — definisi auth:
  client-id, endpoint device/authorization dan device/token, `refresh: none`,
  hook `muse-code-key`.
- `pi-catalog/src/compat/rules/providers/muse-code.kdl` — seed provider:
  base URL, model subscription-only, batasan wire (tool_choice, prefix
  tool, attestation), stored responses.
- `pi-ai/src/registry/oauth/muse-code.ts` — `requestMuseCodeKey`
  (`POST https://api.meta.ai/muse-code/key`, timeout 20s), skema respons,
  `attachMuseCodeApiKey` (reuse key, error entitlement/inactive).
- `pi-ai/src/registry/muse-code.ts` — transport: bongkar credential JSON,
  kirim `apiKey` + `x-api-version: 1.0.0`.
- `pi-ai/src/usage/muse-code.ts` — pembacaan `subs_usage` untuk `omp usage`.
- `pi-coding-agent/src/session/settings.ts` — setting
  `providers.muse-code.storeResponses` / env `PI_MUSE_STORE_RESPONSES`.

Verifikasi runtime pada 2026-12-12: `omp token muse-code --list`,
`omp usage --provider muse-code --redact`, `omp models muse-code`,
`omp -p --model muse-code/muse-spark-1.3-contributor`, serta sisi Muse CLI
`muse usage` dan record `providers.meta` di `~/.config/muse/auth.json`
(dibaca hanya field non-rahasia).


