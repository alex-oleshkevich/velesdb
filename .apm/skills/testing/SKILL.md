---
name: testing
description: Where a test of velesdb goes, how it runs on SQLite and Postgres, and what proves it. Use when writing or judging a test, and before calling a change verified.
---

# Testing

| The code | The test |
|---|---|
| Behaviour of the server, seen through the API | `src/tests.rs`, inside `both!` so it runs on SQLite and Postgres |
| A function without a database | `#[cfg(test)] mod tests` in the same file |
| The built binary: the command line, start and stop | `tests/binary.rs` |
| Access rules of a project | `rules/*.test.toml`, run by `velesdb rules test` |
| `studio/` | `node --check`, then the screen in a browser (skill `live-testing`) |

The Postgres half runs only when `VELESDB_TEST_PG` holds an address; the skill `live-testing` starts the container. One case needs a server without pgvector, in `VELESDB_TEST_PG_PLAIN`. CI runs it on Linux, not on macOS.

`just test <name>` while you work, the whole `just test` and `just lint` once before the pull request.

A test of a security fix or of an access rule must go red with the fix removed: remove it, watch the failure, restore it.
