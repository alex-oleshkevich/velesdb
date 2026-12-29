# Rules and filters

One language for access rules and for the `filter` parameter.

```toml
[tables.visits.rules]
read = "record.assignee == auth.id || auth.can(\"visits:read\")"
create = "auth.can(\"visits:create\")"
update = "record.assignee == auth.id && next.assignee == record.assignee"
```

| Name | Meaning |
|---|---|
| `record` | the row as it is, for `create` the new row |
| `next` | the row after an update, only in `update` |
| `auth.id`, `auth.role`, `auth.<field>` | the person, `null` for a visitor; fields come from `users` |

- `==` `!=` `<` `<=` `>` `>=` `&&` `||` `!` `+` `-` `*` `/`
- `x in ["a", "b"]`, `record.tags has "gas"`
- `record.customer.name` goes through a link, up to 3 deep
- `auth.can("visits:read")` looks into `can` of the role, `auth.sudo("10m")` wants a fresh proof of the person
- `now()`, `ago("7d")`, `ahead("2h")`, `date("2026-12-28")`
- `lower(x)`, `length(x)`, `contains(x, "a")`, `starts_with(x, "a")`
- `geo.within(record.location, point(13.4, 52.5), 5000)`, `geo.box(p, west, south, east, north)`, `geo.within(p, polygon(point(..), point(..), point(..)))`, `geo.distance(a, b)`

In a filter names stand alone: `status == "open" && customer.name != null`.

A field may have its own `read` and `write` rule. `hidden = true` means it does not exist for callers. `personal = true` marks personal data: rules decide for people of the app as usual, and in the studio only owners and members with the right see it. `users.email` and `users.name` have it from the start.

`velesdb rules probe` tries to read and change every table as a visitor and rolls it back. `velesdb rules close visits --reason "…"` closes a table to everybody except the studio and server keys at once: every rule gets `&& false`. `velesdb migration undo` opens it again.

Tests:

```toml
[[given]]
table = "customers"
row = { id = "00000000-0000-7000-8000-000000000001", name = "Anna" }

[[test]]
name = "a stranger cannot change a visit"
as = { id = "u2", role = "user" }
do = "update"
table = "visits"
record = { assignee = "u1" }
next = { title = "x" }
allow = false
```
