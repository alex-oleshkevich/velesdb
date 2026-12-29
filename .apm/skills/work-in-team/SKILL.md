---
name: work-in-team
description: What every worker and reviewer of velesdb must be told. Use when you brief a subagent or a CLI worker, review its diff, or run several tasks at once.
---

# Work in a team

You plan, brief, read every diff and decide. A finding goes back to the worker that owns the code.

## A brief carries

- The acceptance criteria, verbatim, with the error cases and both databases.
- Its own worktree and branch, and its own names for servers, ports, databases and containers.
- The skills to load: `karpathy-guidelines`, plus `data-isolation`, `studio-ui`, `testing` or `live-testing` by what it touches. For a change to the API, rules or migrations: keep `skill/` true.
- One build: `cargo` is a queue for all agents. Workers that share a worktree edit different files and leave the full `just test` and `just lint` to you.

## A review asks

- Who can read, change or learn of data they could not before? (`data-isolation`)
- Does it behave the same on SQLite, where the server adds the rules, and on Postgres, where row level security does?
- Did `docs/status.md` and `skill/` stay true?

Use the skills `spec-precision` for the brief and `adversarial-review` for the reviewer.

## Done

The diff is read, `just test` and `just lint` pass, the change was tried on a running server (`live-testing`), and every worker's servers and containers are gone.
