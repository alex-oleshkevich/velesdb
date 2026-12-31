---
name: live-testing
description: How to run velesdb for a check by hand on throwaway data, with SQLite, Postgres, the studio, the panel and a browser. Use when starting the server, trying an endpoint or a screen, reproducing a problem, dogfooding, and before saying that something works.
---

# Live testing

Work in your scratch folder, never in the repository. Copy the binary there first: somebody else may be building.

```
cp target/debug/velesdb $SCRATCH/ && cd $SCRATCH && ./velesdb init
./velesdb dev --listen 127.0.0.1:PORT                       # SQLite in ./data
./velesdb dev --listen 127.0.0.1:PORT --db postgres://...   # Postgres
```

- The link that makes the first owner is printed only to a terminal. Without one run `script -qfc "./velesdb dev ..." out.log`, or `velesdb owner <email>` with the password on stdin.
- `--test-services` turns on the test sign-in provider, and letters with sign-in links are readable in Mail, Sent. Without it they are sealed.
- Postgres is a container of your own. Agents here run inside a container too (`/.dockerenv` exists), so a published port is not reachable; share the network instead:
  `docker run -d --rm --name velesdb-<task> --network container:$(hostname) --tmpfs /var/lib/postgresql -e POSTGRES_PASSWORD=t -e POSTGRES_INITDB_ARGS=--auth-host=scram-sha-256 pgvector/pgvector:0.8.3-pg18 -c port=PORT -c listen_addresses=127.0.0.1`
  The address `postgres://postgres:t@127.0.0.1:PORT/postgres` in `VELESDB_TEST_PG` turns on the Postgres half of the tests. `VELESDB_TEST_PG_PLAIN` is the same for a server without pgvector, `postgres:18-alpine`.

## Through the API

`POST /auth/sign-in` returns `token`, send it as `Authorization: Bearer`. A person of the studio team gets their studio rights only with the header `x-velesdb-admin: 1`; without it they are an ordinary user and the rules apply.

## In the browser

`agent-browser --session <task>`. Follow the skill `dogfood` for a full pass, write the evidence to `dogfood-output/report.md`, and fix each open finding in the issue at hand.

## Try more than the happy path

Bad input, the other database, a second person, a viewer, a stopped server in the middle, two requests at once, a slow answer.

## Done

You saw the result yourself: an answer, a row or a screenshot. Your servers, browser sessions, containers and scratch files are gone.
