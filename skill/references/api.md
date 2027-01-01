# API

| Request | Does |
|---|---|
| `GET /api/{table}` | list: `filter`, `search`, `sort=-created_at,title`, `select=id,customer.name,photos.url`, `limit`, `after`, `before`, `page`, `offset`, `count=none\|about\|exact` |
| `GET /api/{table}?search=` | rows that hold every word, or a word that begins so, in the fields of `options.search`; without that option a substring of any open text field, which reads the whole table |
| `GET /api/{table}/{id}` | one row |
| `POST /api/{table}` | a row, or a list of rows in one transaction |
| `PATCH /api/{table}/{id}` | change. `If-Match: "<updated_at>"` here, in `PUT` and in `DELETE` answers 412 when the row is changed or gone |
| `PUT /api/{table}/{id}` | create or change |
| `DELETE /api/{table}/{id}` | delete |
| `PATCH`, `DELETE /api/{table}?filter=` | up to 1000 rows |
| `GET /api/{table}/group?by=status&show=count,sum(price)` | totals; `day(x)`, `week(x)`, `month(x)` |
| `POST /api/batch` | `[{"do":"create","table":"visits","row":{}}]`, all or nothing |
| `GET /events?sub=[{"table":"visits"}]` | changes as they happen; the stream ends when the caller loses the right to it |
| `GET /api/{view}`, `/api/{view}/{id}`, `/api/{view}/group` | a [view](views.md), read like a table; every write answers `405` |
| `GET /q/{name}?day=2026-12-28` | a saved query: SQL a developer wrote in the studio, for whom its `who` allows: `anyone`, `user`, `key` or a role. The answer is `{"data":[...]}`, at most 1000 rows |

The parameters of a saved query stand in the order of `$1`, `$2` and have a type after the name: `day:date`, or `text` (also without a type), `int`, `float`, `bool`, `datetime`. A missing value or one of another type answers `422` with the name in `fields`. `auth.id` and `auth.role` are filled by the server. The rules of tables do not apply to this SQL: it has to compare with `auth.id` itself. With `cache`, 1 to 86400 seconds, the same caller with the same values gets the same answer for that time, even if the rows changed or are deleted; the right to call is checked every time.

A server key does only what its `can` list says: `visits:read`, `visits:write`, `visits:*`, `{function}:call`, `{saved query}:query`, `channels:read`, `channels:write`, `files:write`. A linked table in `select` or `filter` needs its own `:read`. A key may be tied to addresses and networks: from elsewhere it answers `401` like a wrong one.

Limits a minute for an address, a person, a key and a table are in the settings. Over them the answer is `429` with the seconds to wait. A batch counts once for each of its tables.

`Idempotency-Key` makes a repeat safe. Errors: `{"error":{"code","message","fields"}}`. `403` means the rule refuses, `404` means the row is not there or not visible. A link to a row the caller cannot read is refused like a link to no row; links to `users` are not checked.

The rights of the studio team need the header `x-velesdb-admin: 1`. Without it an owner is an ordinary person and the rules apply.

## Files

| Request | Does |
|---|---|
| `POST /files` | a `multipart/form-data` form; every part with a file name is saved, and the answer is `{"data":[{"id","name","mime","size","sha256",…}]}`. A visitor cannot upload |
| `GET /files/{id}` | the content; `Range` works, `?download` saves instead of showing |
| `POST /files/{id}/link` | `{"minutes":60}`, up to a week: `{"url"}` that works without signing in |
| `DELETE /files/{id}` | a file that no row holds |
| `POST /files/tus` | TUS 1.0.0, with creation and termination: an upload that goes on after a broken connection. Any TUS client works, such as `tus-js-client` with the header `Authorization`. `upload-metadata` may name `filename`; `upload-length` is required |
| `HEAD`, `PATCH`, `DELETE /files/tus/{id}` | how much arrived, send from there, cancel. Only the person or the key that began it |

A finished upload is an ordinary file with the `{id}` of its address, and `HEAD` says so for a day. The limit per file and `file_quota_mb` are the same, and an unfinished upload holds its `upload-length` of the quota. It is removed after a day.

The server takes the place and the camera out of every upload before it stores it, so `size` and `sha256` may differ from what was sent. JPEG, PNG and WebP keep only what is needed to show them and the turn of the picture; HEIC and AVIF lose their EXIF and XMP; MP4 and MOV lose their tags (title and cover too) and data tracks; WebM and MKV lose their tags. `415` with `metadata` is a file of these kinds that cannot be cleaned without harm, such as a movie with a track the server does not know. Other files are stored as they are: GIF, TIFF, camera raw (Canon CR3 and Blackmagic RAW too), PDF, office documents, archives, MP3 and Ogg keep what is written inside them, and so does text drawn or spoken in a video, such as the subtitles of a drone.

A row holds files by their ids in a `files` field: `{"photo":["…"]}`. A person gives a row only files they uploaded. Whoever reads that field reads the file; before that only its owner. A file that no row holds is removed a day after its upload, or later.

`413` with `too_large` means one file is over the limit of the project, with `quota` that the files of the person would be over `file_quota_mb` together. Then nothing of the form is saved. A file of a deleted row still counts while the row waits in the trash or keeps its versions. The studio team, with `x-velesdb-admin: 1`, and server keys have no quota.

## Accounts

| Request | Does |
|---|---|
| `POST /auth/sign-up`, `/auth/sign-in` | `{"email","password"}` gives `{"token","user"}`, or `{"mfa","methods"}` when a second factor is on. With `verify_email`, sign-up returns `202` even if the address or a key computed from it is taken. |
| `POST /auth/mfa` | `{"mfa","code"}` |
| `POST /auth/link`, `/auth/link/confirm` | a letter; then `{"token"}` or `{"email","code"}` |
| `POST /auth/reset`, `/auth/reset/confirm` | a letter; then the same with `password` |
| `POST /auth/verify` | `{"token"}` confirms the address; without a token sends the letter again |
| `GET`, `PATCH`, `DELETE /auth/me` | the own account; the rules of `users` say what a person may change, deleting needs a fresh proof from `POST /auth/sudo` |

A new address set by an administrator ends every way into the account: password, passkeys, authenticator, linked providers and sessions. The person comes in by a letter to that address. It stays as it was with `"verified": true` in the same request, and for an owner who changes their own address.

Letters to people outside the studio team lead to `{app_url}/auth/{link,verify,reset}?token=…`: the app needs these three pages, each sends the token on. `app_url` is in the settings; while it is empty the server shows its own pages. An authenticator app or a passkey can be added only when the address is confirmed.
