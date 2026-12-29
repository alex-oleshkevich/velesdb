# API

| Request | Does |
|---|---|
| `GET /api/{table}` | list: `filter`, `search`, `sort=-created_at,title`, `select=id,customer.name,photos.url`, `limit`, `after`, `before`, `page`, `offset`, `count=none\|about\|exact` |
| `GET /api/{table}/{id}` | one row |
| `POST /api/{table}` | a row, or a list of rows in one transaction |
| `PATCH /api/{table}/{id}` | change; `If-Match: "<updated_at>"` refuses when somebody was first |
| `PUT /api/{table}/{id}` | create or change |
| `DELETE /api/{table}/{id}` | delete |
| `PATCH`, `DELETE /api/{table}?filter=` | up to 1000 rows |
| `GET /api/{table}/group?by=status&show=count,sum(price)` | totals; `day(x)`, `week(x)`, `month(x)` |
| `POST /api/batch` | `[{"do":"create","table":"visits","row":{}}]`, all or nothing |
| `GET /events?sub=[{"table":"visits"}]` | changes as they happen |

A server key does only what its `can` list says: `visits:read`, `visits:write`, `visits:*`, `{function}:call`, `{saved query}:query`, `channels:read`, `channels:write`, `files:write`. A linked table in `select` or `filter` needs its own `:read`.

`Idempotency-Key` makes a repeat safe. Errors: `{"error":{"code","message","fields"}}`. `403` means the rule refuses, `404` means the row is not there or not visible.
