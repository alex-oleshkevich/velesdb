# velesdb

A backend server in one Rust binary, an alternative to PocketBase and Supabase: SQLite or Postgres, an API with access rules, sign-in, files, mail, events, WASM functions, analytics, backups, and an admin studio. A second binary, `velesdb-panel`, makes instances for a team through Docker Compose and Uncloud.

| Read | When |
|---|---|
| `docs/plan.md`, `docs/features.md` | Before a new feature: the intent and the decisions. Where they disagree with the code, the code is right |
| `skill/` | Before a change to the API, rules or migrations: this is the public skill for agents that use velesdb, keep it true |
| Denrei, project `VEL` | Before you plan, start or report work: the only backlog |
| `dogfood-output/report.md` | Before you report a problem: the ones already fixed |

Load `karpathy-guidelines` before you change code, and also:

| Skill | When |
|---|---|
| `data-isolation` | Anything that reads, returns, stores, logs or streams data |
| `studio-ui` | Anything in `studio/` |
| `live-testing` | You run the server, and before you say that something works |
| `testing` | You write or judge a test |
| `work-in-team` | You brief a worker or a reviewer, or run several tasks at once |

## Decided

- One project is one instance. There are no tenants.
- Mail, SMS, push, webhooks, S3, sign-in providers and models are a trait and a test implementation. Real connections wait for the user.
- Everything in a project can be done in the studio, without a file. Files are for functions, migrations and the like, as in Supabase; `schema.toml` is a snapshot nobody has to write.
- The studio is plain JavaScript without a build step, and it ships inside the binary.
- Rules are the same on both databases. Postgres turns them into row level security; on SQLite the server adds them to every query.

## Tracker

Denrei, project `VEL`, app `velesdb` (the MCP server `denrei`, `https://denrei.dev/mcp/VEL`). Every epic, task, plan and decision lives there, not in markdown lists: no status file says what is built or missing. A finding or leftover is fixed in the issue and pull request at hand, with an added acceptance criterion at most; a new issue only when the user asks for it or approved a plan that lists it.

## Work

- `just` lists the commands. Before a pull request: `just lint` and `just test`. `cargo` on this machine is a queue for all agents: wait for your slot. Collect changes and build once.
- `rustfmt` and `node --check` need no slot.
- Test on SQLite and Postgres. The macro `both!` in `src/tests.rs` runs a case on both. A security fix gets a test that fails without it.
- Other agents share this checkout. Keep their changes, and give your servers, ports, databases and containers your own names.
- Commit and push to your own `t3/<topic>` branch without asking. Pull requests go to `master` with the issue key first in the title (`VEL-12 ...`). The author merges it when the reviewer approved its current commit and the checks are green.
- A release is a tag: merge the new `version` of `Cargo.toml`, then push `vX.Y.Z` on `master`. GitHub builds, attests and publishes it. Before a tag without a `-rc` suffix, the release `X.Y.Z` exists in Denrei with its issues: the workflow marks it released.
- Write a comment only for a fact the code cannot show, in one line: a vendor quirk, an order that matters, a security reason. Help texts of the command line stay.
- Code, commits, this file and skills are in English. `README.md` and `docs/` are in Russian.
- When a change makes `skill/` false, correct it in the same change.

## Skills

Outside skills are pinned in `apm.yml`, ours live in `.apm/skills/`. Edit there, then run `just install-skills`: `.claude/skills` and `.agents/skills` are generated.
