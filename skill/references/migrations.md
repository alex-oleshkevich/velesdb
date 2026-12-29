# Migrations

`velesdb migration diff <name>` compares `schema.toml` with the files in `migrations/` and writes the next one. The parts always run in this order:

`role`, `drop_role`, `channel`, `drop_channel`, `rename_table`, `rename_field`, `add_table`, `add_field`, `raw`, `change_field`, `drop_field`, `drop_table`, `indexes`, `options`, `rules`, `describe`.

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

Options of a table, all off by default:

```toml
[tables.visits.options]
search = ["title", "note"]
trash = 30
history = 90
expire = "status == 'done' && updated_at < ago('90d')"
```

`search` finds words by their beginnings in these text fields; a field that is `hidden` or has a `read` rule is refused. `trash` and `history` are days. `expire` is a filter and deletes the rows it is true for, once an hour, into the trash when there is one; it cannot use `auth`.

- One migration is one transaction. If a value does not fit a new type, nothing changes.
- Dropping a field or a table and `raw` make a backup first.
- A policy added with `raw` on Postgres stays after later migrations. The names `reader`, `read`, `create`, `update` and `delete` are taken. A table with such a policy is not visible to database logins.
- `velesdb migration check` runs it on the server and rolls it back.
- A table opened to everybody needs `--reason`.
- `velesdb migration pull` brings what was applied in the studio into `migrations/` and `schema.toml`. A `schema.toml` with changes of its own stays as it is.
- `velesdb migration undo` writes the way back. Dropped data stays in the backup.
