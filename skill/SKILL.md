---
name: velesdb
description: Work with a velesdb project. Use when changing its schema, access rules, migrations or generated types, when calling its API, or when writing a function for its server.
---

# velesdb

`schema.toml` is the schema: tables, fields, links, rules, views. The server makes tables and Postgres policies from it.

1. Read `schema.toml` first, or `references/schema.md`.
2. Change `schema.toml`. Never change a file in `migrations/` that was applied.
3. Write or change tests in `rules/*.test.toml`, then run `velesdb rules test`.
4. Run `velesdb migration diff <name>` and read the file it wrote. A renamed field needs `--rename table.old=new`, or its data is lost.
5. Run `velesdb gen ts --out <file>` for the types.
6. A person applies it with `velesdb migration apply` or in the studio. Exit code 4 means a person is needed: stop and say so.

A table without a rule is closed. Never write `true` as a rule to make an error go away: `velesdb rules explain` says which part refuses.

- Rules and filters: [references/rules.md](references/rules.md)
- Migrations: [references/migrations.md](references/migrations.md)
- API: [references/api.md](references/api.md)
- Views, a read written in SQL: [references/views.md](references/views.md)
- Functions on the server: [references/functions.md](references/functions.md)
