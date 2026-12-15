# lemmata-relay: how Lemmata talks to it

Lemmata talks to a [lemmata-relay](https://relay.lemmata.briggen.dev/privacy) server for two optional
features, **Share for review** and **crash reports**. Both are off until the user switches them on
(the one-time privacy card, or Preferences → Relay / Privacy), and the relay address is editable, so a
self-hoster can run their own.

**The protocol is defined by the relay, not here.** The authoritative description is
[`docs/CRYPTO.md`](../../lemmata-relay/docs/CRYPTO.md) in the lemmata-relay repository (a sibling
checkout; keys, encryption, every route, headers and JSON shapes) plus its README
(crash and symbol endpoints). The client in `crates/lemmata-relay` follows it exactly; this page lists
only what the client does with it. If the two ever disagree, the relay's docs win and this client is
the one with the bug.

## What the client implements

| Call | Auth | Notes |
| --- | --- | --- |
| `POST /api/v1/shares` | none | body = ciphertext; headers `X-Nonce` (required), `X-Ttl-Days` (1/7/14/30), `X-Password-Salt` (only with a password). `201 { share_id, owner_token, revision, expires_at, ttl_days }` |
| `PUT /api/v1/shares/{id}` | `Bearer owner_token` | same `K`, **fresh** `X-Nonce`, same `X-Password-Salt`, `X-Ttl-Days` restarts the expiry. `200 { share_id, revision, expires_at, ttl_days }` |
| `DELETE /api/v1/shares/{id}` | `Bearer owner_token` | `204`. A `404` counts as already revoked |
| `GET /api/v1/shares/{id}/comments?since=N` | none (public; the owner token is not sent) | `{ comments: [{ seq, comment_id, revision, nonce, ciphertext, created_at }], next_cursor, revision, expires_at }` |
| `POST /api/v1/crashes` | none | the exact JSON the user inspected; `201 { crash_id, group_id, symbolicated }` |
| `POST /api/v1/admin/symbols?version=V&target=T&name=F` | `Bearer LEMMATA_SYMBOLS_TOKEN` | CI only, `scripts/upload-symbols.sh`: one raw or gzipped debug file per request |

Details that are easy to get wrong, each covered by a test in `crates/lemmata-relay`:

- Headers are `X-Nonce`, `X-Ttl-Days`, `X-Password-Salt` (not `X-Relay-…`).
- With a password: `K_eff = HKDF-SHA256(ikm = K, salt = PBKDF2-HMAC-SHA256(NFC(password), salt, 600 000
  rounds, 32 bytes), info = "lemmata-relay/v1/share-key")`. A fixed vector made by the relay's
  `scripts/share_client.py` pins this (`crypto.rs`, `the_password_key_matches_the_relays_reference_client`).
  Salt: 16 random bytes (the relay accepts 8–64). Nonce: 12 random bytes, new for every upload.
- AES-256-GCM, empty AAD, ciphertext followed by the 16-byte tag, base64url without padding on the wire.
- `next_cursor` is a **JSON integer** (the last `seq`). The client accepts a number or text, keeps it as
  text in the share record, and sends it back as `since`.
- Comment plaintext is `{ author, page, x, y, quote?, body, created_at }`. `page` is 1-based, `x`/`y` are
  **fractions (0–1) of the page width/height from the top-left**, `created_at` is Unix milliseconds.

## What Lemmata does with comments

- Syncing imports each `comment_id` once: an id already imported (kept per share) or already in the
  Comments panel is skipped, and a repeat inside one answer counts once. Anyone can post to the relay, so
  comments that do not decrypt are dropped and counted.
- The reviewer's position is turned into PDF points with the page sizes of the current PDF (`x * width`,
  `y * height`), then placed with `synctex backward(page, x, y)` as a thread `rv-{comment_id}` in
  `.lemmata/comments/`. When SyncTeX has no hit, or the page size is unknown, the comment goes to the main
  file's first line with `[p. N]` in front. A comment from an older revision than the share's current one
  gets `[rev N]`.

## Crash reports

`POST /api/v1/crashes`, `Content-Type: application/json`. The body is exactly the text the user saw
under "Inspect exact payload":

```json
{
  "version": "4.6.0",
  "os": "linux",
  "arch": "x86_64",
  "target": "x86_64-unknown-linux-gnu",
  "panic_location": "apps/lemmata/src/editor/buffer.rs:88:9",
  "message": "index out of bounds",
  "backtrace": "0: lemmata::editor::buffer::slice …",
  "app_log_tail": "main.tex:12: Undefined control sequence."
}
```

File paths are removed from every text field first (`<path>`). `app_log_tail` is left out when empty.
At most 256 KB. Nothing is sent without a click on "Send crash report".

## Symbol upload (CI)

`scripts/upload-symbols.sh <target> <version>` runs from `release.yml` when `LEMMATA_SYMBOLS_TOKEN` is
set. The release profile keeps line tables in the build (`Cargo.toml`), and
`scripts/split-debuginfo.sh` moves them out of the program that ships, so the installers stay stripped:

| Platform | Symbol file | Matched to a crash by |
|---|---|---|
| Linux | `lemmata-app.debug` (`objcopy --only-keep-debug`; the program keeps a `.gnu_debuglink`) | GNU build ID |
| macOS | `lemmata-app.dwarf`, the DWARF file inside `lemmata-app.dSYM` (one per architecture) | Mach-O UUID |
| Windows | `lemmata_app.pdb` (the linker writes it beside the `.exe`) | PDB GUID and age |

The script gzips each file and sends it as
`POST /api/v1/admin/symbols?version=<version>&target=<target>&name=<file>` with
`Authorization: Bearer <token>`. It never fails the release: a rejected file becomes a `::warning::`
that carries the relay's answer.

## Where Lemmata keeps things

- `settings.json`: `shareEnabled`, `crashReportingEnabled`, `relayUrl`, `relayOnboardingSeen`, and
  `shares` (project → `{ shareId, key, ownerToken, revision, expiresAt, ttlDays, relayUrl,
  passwordSalt?, effectiveKey?, commentCursor?, imported[] }`). The record holds the decryption key
  and the token that can replace or delete the share, so it is machine-local and **not** in the project
  folder or `lemmata.toml`, which get committed and zipped.
- `<data>/logs/relay-answered`: the name of the newest crash report the user has answered, so the same
  crash is not offered twice.
