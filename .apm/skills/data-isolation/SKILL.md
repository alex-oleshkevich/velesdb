---
name: data-isolation
description: How velesdb keeps one person's data from another, on SQLite and on Postgres. Use when a change reads, returns, stores, logs, counts or streams data, adds an endpoint, a service table, a role or a permission, and when reviewing one for security or privacy.
---

# Data isolation

The bar: person A learns nothing about a row, field, file or event that the rules close to them. A count, a sort order, an error text or a different status code is also a leak.

## Who asks

| Caller | Sees |
|---|---|
| Visitor, person | What the rules of the table and of each field allow |
| Server key, function | Only what its `can` list names. Rules do not apply |
| Studio `viewer` | Reads, no secrets, changes nothing |
| Studio `developer` | Schema, data, functions. Cannot become `owner` or act as one |
| Studio `owner` | Everything. Dangerous actions need `careful` (sudo, 10 minutes) |

## Where it is enforced

- A row for a person comes through `Scope` in `src/records.rs`, with `person` set. `person: None` switches the rules off: use it only for the studio, keys and functions, and give `can` for the last two.
- `Db::admin` and `Db::admin_read` go around the rules. Their results reach a person only through a check you can point at.
- On Postgres people work as `{database}_app` and studio SQL as `{database}_read`. Row level security is the second wall, not the only one. On SQLite the condition in the query is the only wall.
- Studio endpoints start with `admin(&c, role)` or `careful(&c, role)`. The studio hides buttons for comfort only.
- `OPEN` in `src/db.rs` lists the service tables that studio SQL may read. A new service table stays out of it unless it holds no secret.

## Check every way out

For a changed table, field or endpoint go through all of them, on both databases:

list, one row, linked rows in both directions, filter and sort by a closed field, search, groups and totals, page counts and cursors, batch, repeat with `Idempotency-Key`, `If-Match`, errors of unique and linked fields, events and their replay, channels, files and their links, OpenAPI and generated code, saved queries, functions, studio SQL, `x-velesdb-as`, logs, audit, backups.

## Personal data

- Passwords, tokens and codes are stored as hashes; secrets and letters with keys are sealed. None of them reaches a log, an error, an address or an event.
- Say where new personal data lands, who reads it and when it is deleted. Deleting a person must reach it: add a new place to `src/privacy.rs`, to `sweep` in `src/jobs.rs` and to the table in `docs/status.md`.
- What takes a right away (a session, a role, a key, a block) wakes the open streams: `app.rights.send_replace(())`.
- Limits count `Client::net()`, not the raw address. A limit on somebody's address must not let a stranger lock them out.

## Done

A test shows person A refused and person B served, on both databases, and the refusal looks the same as for a row that does not exist.
