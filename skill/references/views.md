# Views

A view is a read written in SQL: joins, totals, a part of the columns. The server reads it for each caller with only the rows and fields that the rules of its tables give them.

```toml
[views.totals]
sql = """
select u.id, u.name, count(v.id) as visits, sum(v.price) as total
from users u left join visits v on v.assignee = u.id
group by u.id, u.name
"""
note = "Visits of each person"

[views.totals.fields]
name = { type = "text" }
visits = { type = "int" }
total = { type = "decimal", scale = 2 }
```

- The query must give a column `id` that is different in every row, and a column for every field, under the same name. Other columns are not shown. A row whose `id` is null is left out.
- The query is at most 8192 bytes.
- A field takes only `type`, `scale` of a decimal (up to 9) and `note`. The types are those of a table without `choice`, `choices`, `link`, `point`, `files` and `vector`: give a link as `uuid`, a choice as `text`. Give a decimal the `scale` of its source, or it is rounded.
- One `select`, with joins, subqueries, `group by`, window functions and `union`. No `with`, no schema before a name, no parameters and no `auth`.
- Only tables of the schema are read, not other views. A table is named as in the schema.
- Postgres reads `row.name` as a call of the function `name` when the row has no such column. So the functions it has for a whole row, such as `to_json`, `concat` or `pg_typeof`, are refused after a dot, for a column of that name too.
- Functions: `count`, `sum`, `avg`, `min`, `max`, `coalesce`, `nullif`, `abs`, `round`, `lower`, `upper`, `length`, `trim`, `ltrim`, `rtrim`, `replace`, `substr`, `date`, `row_number`, `rank`, `dense_rank`, `lag`, `lead`, `first_value`. `case` works too, and `cast` to text or a number. SQLite has no other types to cast to: for a day write `date(x)`, and leave the rest to the type of the field.
- Write what both databases read the same way. The migration tries the query with no rows, on the database it runs on: it finds a table or a column that is not there, not a field of a wrong type. Give a field the type of its column, or cast it: a wrong type fails or gives odd values when read.
- A view and a table cannot have the same name. A view has no rules, indexes or options.
- A column changed by hand under a view cannot be recorded while the view stands: delete the view, record, then make it again.

## Who sees what

The query runs over the tables as the caller sees them: a row that a `read` rule refuses is not there, so totals differ between people. A field that is `hidden`, or that its `read` rule refuses, is `null` inside the query, in conditions and joins too.

On SQLite, each table whose rows a `read` rule filters for the person is copied whole on every request, so a view over a large table is several times slower for them than for the admin.

A table without a `read` rule closes the view for people with `403`. A server key needs `{table}:read` for every table the view reads. The studio and keys see all rows.

## Reading

`GET /api/{view}` takes `filter`, `search`, `sort`, `select`, `limit`, `after`, `before`, `page`, `offset` and `count`, as a table does. Without `sort` the rows go by `id`. There are no links to follow, no live events and no types from `velesdb gen ts`.

The OpenAPI description lists views. Database logins do not have them.
