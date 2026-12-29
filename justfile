set shell := ["bash", "-euo", "pipefail", "-c"]
set positional-arguments

[doc("List commands")]
@default:
    just --list --unsorted

[doc("Install the skills of apm.yml and .apm/skills into .claude/skills and .agents/skills")]
install-skills *args:
    uvx --from apm-cli==0.40.2 apm install "$@"

[doc("Run the server for development")]
dev *args:
    cargo run -- dev "$@"

[doc("Run the panel for development")]
panel *args:
    cargo run --bin velesdb-panel -- serve "$@"

[doc("Build the container image of the server for this machine")]
image tag="velesdb:dev":
    cargo build --release --bin velesdb
    dir=$(mktemp -d); trap 'rm -rf "$dir"' EXIT; arch=$(docker version --format '{{{{.Server.Arch}}')
    mkdir "$dir/$arch"; cp target/release/velesdb "$dir/$arch/"
    docker build -t "{{tag}}" -f - "$dir" < Dockerfile

[doc("Tests; Postgres too when VELESDB_TEST_PG holds an address")]
test *args:
    cargo test "$@"

[doc("Format, check the studio, clippy without warnings")]
lint:
    cargo fmt --check
    for f in studio/*.js; do node --check "$f"; done
    cargo clippy --all-targets -- -D warnings
