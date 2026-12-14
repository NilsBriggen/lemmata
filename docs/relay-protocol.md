# lemmata-relay: what Lemmata sends

Lemmata talks to a [lemmata-relay](https://relay.lemmata.briggen.dev/privacy) server for two optional
features, **Share for review** and **crash reports**. Both are off until the user switches them on
(the one-time privacy card, or Preferences → Relay / Privacy), and the relay address is editable, so a
self-hoster can run their own. This page is the wire format the client in `crates/lemmata-relay`
implements. It fills in what `lemmata-relay/SPEC.md` leaves open (header names, the layout of
ciphertext and comments), so the server and the browser viewer must match it.

Binary values in JSON, headers and URLs are **base64url without padding**. Times are Unix seconds (a
number; an RFC 3339 string is also accepted when reading).

## Keys and encryption

- `K`: 256 random bits, made on the author's machine per share. It lives only in the link
  fragment: `https://relay…/s/{share_id}#k={base64url(K)}`. Browsers never send a fragment to a
  server, so the relay cannot read the PDF or the comments.
- Without a password the key that encrypts is `K`. With a password the author's machine makes a random
  16-byte salt (sent as `X-Relay-Password-Salt`) and the key is

  ```
  K_eff = HKDF-SHA256(ikm = K, salt = PBKDF2-HMAC-SHA256(password, salt, 600 000 rounds, 32 bytes),
                      info = "lemmata-relay/v1 share key", 32 bytes)
  ```

  In WebCrypto: `PBKDF2` deriveBits (256) → `HKDF` deriveKey with `salt` = those bits and `info` as above.
  Lemmata keeps `K`, the salt and `K_eff` (never the password) in its settings, so updating a share and
  syncing its comments need no password prompt.
- Cipher: **AES-256-GCM**, 96-bit random nonce per message, empty AAD, output = ciphertext followed by
  the 16-byte tag (the layout WebCrypto's `decrypt` takes). A nonce is never reused with a key.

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
At most 256 KB. Answer: `{ "crash_id": "…" }`. Nothing is sent without a click on "Send crash report".

## Share for review

| Call | Auth | Request | Answer |
| --- | --- | --- | --- |
| `POST /api/v1/shares` | none | body: ciphertext (`application/octet-stream`); headers below | `{ share_id, owner_token, revision: 1, expires_at }` |
| `PUT /api/v1/shares/{id}` | `Authorization: Bearer <owner_token>` | same as `POST`: the same `K`, a new nonce | `{ revision, expires_at }` (revision + 1, expiry restarted) |
| `DELETE /api/v1/shares/{id}` | `Authorization: Bearer <owner_token>` | none | 2xx; the blob and every comment are deleted. A 404 counts as already revoked |
| `GET /api/v1/shares/{id}/comments?since={cursor}` | `Authorization: Bearer <owner_token>` | `since` is the cursor of the last sync, omitted the first time | `{ comments: [Comment], cursor: "…" }` (`next_cursor` is accepted too) |

Upload headers (`POST` and `PUT`):

| Header | Value |
| --- | --- |
| `X-Relay-Ttl-Days` | `1`, `7`, `14` or `30` |
| `X-Relay-Nonce` | the nonce of the PDF ciphertext |
| `X-Relay-Password-Salt` | only when the author set a password |

The viewer reads the blob from `GET /api/v1/shares/{id}/blob` and needs the nonce, salt and revision
back, as response headers `X-Relay-Nonce`, `X-Relay-Password-Salt`, `X-Relay-Revision`,
`X-Relay-Expires-At`. The PDF is at most 25 MB (ciphertext).

`Comment` (what the browser posts to `POST /api/v1/shares/{id}/comments` and Lemmata reads back):

```json
{ "comment_id": "uuid-or-random", "revision": 2, "nonce": "…", "ciphertext": "…" }
```

`ciphertext` is AES-256-GCM (under `K_eff`) over the JSON

```json
{ "author": "Dr. Meier", "page": 3, "x": 120.5, "y": 410.0,
  "quote": "optional selected text", "body": "Please cite Euler.", "created_at": 1760000000000 }
```

`page` is 1-based; `x`/`y` are PDF points from the page's top-left corner, the same as SyncTeX, which
Lemmata uses to find the source line. `created_at` is milliseconds (seconds are recognised too).
Anyone can post to the relay, so Lemmata **drops comments that do not decrypt** and counts them.

### What Lemmata does with comments

- Syncing imports each `comment_id` once: an id already imported (kept per share) or already in the
  Comments panel is skipped, and a repeat inside one answer counts once.
- A comment becomes a thread `rv-{comment_id}` in `.lemmata/comments/`, placed with
  `synctex backward(page, x, y)`. Without a SyncTeX hit it goes to the main file's first line with
  `[p. N]` in front. A comment from an older revision than the share's current one gets `[rev N]`.

## Symbol upload (CI)

`POST /api/v1/admin/symbols`, `Authorization: Bearer <LEMMATA_SYMBOLS_TOKEN>`,
`Content-Type: application/gzip`, headers `X-Relay-Version` (e.g. `4.7.0`) and `X-Relay-Target`
(the target triple), body: a `.tar.gz` of the `.pdb` / `.dwp` / `.debug` files.
`scripts/upload-symbols.sh` sends it from `release.yml` when `LEMMATA_SYMBOLS_TOKEN` is set, and never
fails the release.

## Where Lemmata keeps things

- `settings.json`: `shareEnabled`, `crashReportingEnabled`, `relayUrl`, `relayOnboardingSeen`, and
  `shares` (project → `{ shareId, key, ownerToken, revision, expiresAt, ttlDays, relayUrl,
  passwordSalt?, effectiveKey?, commentCursor?, imported[] }`). The record holds the decryption key
  and the token that can replace or delete the share, so it is machine-local and **not** in the project
  folder or `lemmata.toml`, which get committed and zipped.
- `<data>/logs/relay-answered`: the name of the newest crash report the user has answered, so the same
  crash is not offered twice.
