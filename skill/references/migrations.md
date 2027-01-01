# Migrations

`velesdb migration diff <name>` compares `schema.toml` with the files in `migrations/` and writes the next one. The parts always run in this order:

`role`, `drop_role`, `channel`, `drop_channel`, `rename_table`, `rename_field`, `add_table`, `add_field`, `raw`, `change_field`, `drop_field`, `drop_table`, `indexes`, `options`, `rules`, `describe`.

A view is added or changed by `[[set_view]]` with `name` and the whole `view`, and removed by `[[drop_view]]` with `name`. Every view is tried at the end of a migration: one that names a table or a column that is gone stops it.

A new required field without a default needs `raw` to fill old rows:

```toml
[[add_field]]
table = "visits"
name = "region"
field = { type = "text", required = true }

[[raw]]
why = "Old visits get the region of the office"
sqlite = "update visits set region = 'berlin'"
postgres = "update visits set region = 'berlin'"
```

Fields:

```toml
[tables.bookings.fields]
opens = { type = "time" }
ends = { type = "time", check = "record.ends > record.opens" }
sku = { type = "text", pattern = "[A-Z]{2}\\d+" }
total = { type = "float", computed = "record.price * record.hours" }
ref = { type = "uuid", auto = "create" }
touched = { type = "datetime", auto = "update" }
```

- Types: `text`, `email`, `url`, `markdown`, `int`, `float`, `decimal`, `bool`, `datetime`, `date`, `time`, `uuid`, `choice`, `choices`, `link`, `point`, `files`, `json`, `vector`. A `decimal` with more than 15 digits is sent as text.
- `vector` needs `dimensions` from 1 to 16000: `{ type = "vector", dimensions = 1536 }`. A value is a list of exactly that many numbers, kept as four-byte floats. It cannot be sorted, indexed, unique or compared, only with null; there is no search by similarity yet. On Postgres the server needs the extension pgvector, in the schema `extensions`: without it the migration fails, changes nothing and says what to run. Raw SQL writes `::extensions.vector` and `operator(extensions.<->)`.
- `pattern` fits the whole text. `check` reads fields of its own row without following links or using `auth`. A null result passes. Existing rows are checked when a source changes. A check may not compare a `hidden` field with an open one, including system fields.
- Whoever cannot read a source of a check cannot change its other sources. This includes the inputs of computed fields.
- Whoever cannot read a field of a unique key sets no field of that key, in a new row too: "already taken" would tell the value. Where people write rows, a unique key may not mix `hidden` fields with open ones.
- `computed` is `text`, `int`, `float`, `decimal` or `bool`, made of fields of the row with `+ - * /`, comparisons, `lower`, `length`, `contains`, `starts_with`; `+` joins texts. It is null when a part is null. A number that does not fit becomes the largest one that does. A source with a `read` rule asks for the same rule or `hidden`.
- Nobody sends a `computed` or `auto` field. A field with values cannot become computed: add a new one.

Options of a table, all off by default:

```toml
[tables.visits.options]
search = ["title", "note"]
trash = 30
history = 90
expire = "status == 'done' && updated_at < ago('90d')"
```

`search` finds words by their beginnings in these text fields; a field that is `hidden` or has a `read` rule is refused. A query has at most 16 words. `trash` and `history` are days; a deleted row lives `trash` days when both are set. `expire` is a filter and deletes the rows it is true for, once an hour, into the trash when there is one; it cannot use `auth`.

- One migration is one transaction. If a value does not fit a new type, nothing changes.
- Dropping a field or a table and `raw` make a backup first.
- A policy added with `raw` on Postgres stays after later migrations. The names `reader`, `read`, `create`, `update` and `delete` are taken. A table with such a policy is not visible to database logins.
- `velesdb migration check` (Check on a change set in the studio) runs it on a copy of the data and says how long writes will wait and who loses access. Writes go on while it does. It needs free disk for a copy of the database, on SQLite three times its size. On Postgres the copy is made inside the database and has the tables of the schema with their indexes, links and checks. A migration with `raw` SQL for Postgres is not tried there, and neither is one when the copy cannot be made: it is "not measured", with the reason. Rules, triggers, and tables, views and other things made by hand are not on the copy: their time is not counted, and what fails on them shows at apply, which changes nothing then. A change of views alone needs no copy. On Postgres, events (webhooks, functions, live updates) arrive only after the check ends, also those of other projects on the same server; none is lost.
- A table or a channel opened to everybody needs `--reason`.
- `velesdb migration pull` brings what was applied in the studio into `migrations/` and `schema.toml`. A `schema.toml` with changes of its own stays as it is.
- `velesdb migration pull --from <postgres url or sqlite file>` starts `schema.toml` from a database made elsewhere, which is only read. It refuses when `schema.toml` already has tables. Read the comments at the top of the file: they name what was skipped, renamed or loosened. Passwords, checks, triggers, indexes that are not B-trees, other Postgres schemas and defaults of links stay behind, and `users` fields without a default are not required. Rows come later, with `db copy`. An address with a password can go in `VELESDB_FROM`.

## Moving from Supabase or PocketBase

```sh
velesdb migration pull --from "$OLD"   # schema.toml, and review.sql with what a person has to decide
velesdb migration diff start           # look at the rules first
velesdb dev                            # applies migrations/, stop it again
velesdb db copy --from "$OLD"          # rows, people and passwords; takes --db and --data as `serve` does
```

- `--from` is the address of the Supabase database (the `postgres` user, which sees past row level security) or the `data.db` of PocketBase 0.23 or newer.
- Supabase: simple policies become rules. Simple means equality: a column with `auth.uid()`, with another column or with a written value of its own type, a yes or no column and its `not`, `in` a list, `is not null`, `is null`, `auth.role()`, joined with `and` and `or`. `<>`, `<`, `>`, `not` of anything else, casts, functions and other tables are not translated: a value that the copy changed could open a row through them. Nor is anything about ids that are no uuid, `users.role`, `email` or `verified`, JSON, computed columns or `numeric` longer than 15 digits. A generated or `generated always` column gets the write rule `false`: it stays as copied, and is empty in new rows. `is null` is translated only where nothing there fills the column or requires it: no default, no `not null`, no link, not in `users`. A trigger or a `create rule` of a table does not come over, so what it runs on (insert, update, delete) gets no rule: `review.sql` shows the rule that would be. A role needs the use of the schema and the privilege on the whole table. Every other policy is in `review.sql` with the reason, and what it opened stays closed until you write a rule. A narrowing (`restrictive`) policy that is not understood closes its action.
- What came from another database into `users` is not set at sign-up (the write rule `record.id == auth.id`), and its person reads it only where they could there: PocketBase shows them all but hidden fields, Supabase what a translated `select` policy says, another database nothing. Open a field in the studio when the app needs it.
- `users.email` and `users.verified` from `auth.users` are read by their own person only, and with a `public.users` names are not taken from `auth.users`. Without `public.users` the names are.
- PocketBase: relations become links, dates become times and hidden fields stay hidden, from `_collections`. Its rules are only listed in `review.sql`, so every table is closed.
- Without rules a table is closed. Triggers and CHECK constraints do not come over and are named in the notes: velesdb takes values they refused, so check what may be written to such a table.
- `db copy` works on the database of the project itself, best before anyone uses it. All rows are saved or none; `--skip-bad` saves the good ones. Rows that are here already are left as they are, so a second run adds only what is new. An id that is not a uuid becomes one, the same at every run, and links follow. An empty value stays empty, whatever default the field has. `jsonb` values come as they are; a number in JSON that a float cannot hold is rounded and named, and times are kept to the millisecond. `users.email` and `users.verified` are those of `auth.users`, whatever `public.users` says. A `public.users` with a key of its own (and `auth_id` beside it) has to be renamed before the move. Two old keys that are one uuid written in two ways are a bad row. A ban whose end cannot be read (`infinity`) is for good.
- People of `users` (`auth.users`) keep their id and their bcrypt password (cost 12 at most), hashed anew when they first sign in. A person whose address has an account here is that account when both have confirmed the address, and their rows follow it. Otherwise, as with two people with one address, they are a bad row. A required text that is empty there is a bad row too. Roles, second factors, sign-in providers and the people of other PocketBase auth collections are not copied, and neither are files. Give roles in the studio, and people who signed in by a provider do so again with the same address.
- Webhooks and functions that follow a table see copied rows as new ones: add them after the copy.

- `velesdb migration undo` writes the way back. Dropped data stays in the backup.
- SQL that goes past migrations (psql, sqlite3, a write in the studio's SQL screen) is seen: the server warns at start, `velesdb status` names each change and exits with 3, and `migration apply` and `changes apply` warn first. In the studio, under Changes, a developer records it as a migration and an owner reverts it. A migration that would undo such a change (drop or rename its table, copy the table without it), or cannot run because of it (a table of the schema is gone), fails and names it: record or revert first. A recorded new column is hidden and personal until a change set opens it, and a column with a new type keeps its rules. In a project from before this version, what was changed by hand before the update is not seen. A revert never loses values: it refuses while an added column or table holds any, or a changed type cannot keep them, so move those away by hand. Recording is refused when the migration would not say exactly what the database has (a table made by hand, a type velesdb does not make, a partial or expression index): revert it, or change it by hand into what velesdb makes. The SQL of your own inside a migration is not a change by hand.
