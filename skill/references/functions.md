# Functions

A function is a WASM module that the server runs. It has no network, no files and no clock of its own: everything goes through one import. Any language that compiles to WASM without WASI works.

| | |
|---|---|
| Exports | `memory`, `alloc(len: i32) -> i32`, `handle(at: i32, len: i32) -> i64` |
| Import | `velesdb.call(at: i32, len: i32) -> i64`, the only one allowed |
| Data | JSON in UTF-8. A result is `address << 32 \| length` |
| Limits | 500 million steps, 64 MB of memory, 1000 calls, 8 MB for one answer |

`handle` gets the input and gives the answer:

| Started by | Input |
|---|---|
| a change (`on`: `visits.create`, `visits.*`, `*`) | `{"event":"insert","table":"visits","id":"…","row":{…}}`; `update` and `delete` too, hidden fields are absent |
| a schedule (`cron`: `0 9 * * 1-5`, UTC) | `{"event":"schedule"}` |
| `POST /fn/{name}` (`http`: `anyone`, `user` or a role) | `{"event":"http","body":…,"user":"id or null"}` |

`velesdb.call` takes `{"do": …}` and gives `{"ok": …}` or `{"error":{"code","message"}}`:

| `do` | Fields | Permission in `can` |
|---|---|---|
| `list` | `table`, `query`: `{"filter","sort","limit"}` as in the API | `visits:read` |
| `get` | `table`, `id` | `visits:read` |
| `list`, `get` of a [view](views.md) | the view as `table` | `read` of every table it reads |
| `create`, `update`, `delete` | `table`, `id`, `row` | `visits:write` |
| `send` | `channel` (`mail`), `to`, `template`, `params` | `mail:send` |
| `ask` | `prompt` | `ai:use` |
| `secret` | `name` | the name in `secrets`; an owner gives it |
| `log` | `text` | |
| `now` | | |

Access rules do not apply to a function, `can` does. A function started by a change runs in the queue and is tried again when it fails, so it must stand a second run.

In Rust, with `crate-type = ["cdylib"]` and `serde_json`:

```rust
use serde_json::{Value, json};

#[link(wasm_import_module = "velesdb")]
unsafe extern "C" {
    fn call(at: *const u8, len: usize) -> u64;
}

#[unsafe(no_mangle)]
pub extern "C" fn alloc(len: usize) -> *mut u8 {
    Box::leak(vec![0u8; len].into_boxed_slice()).as_mut_ptr()
}

fn give(v: &Value) -> (*const u8, usize) {
    let b = Box::leak(v.to_string().into_bytes().into_boxed_slice());
    (b.as_ptr(), b.len())
}

fn take(at: usize, len: usize) -> Value {
    serde_json::from_slice(unsafe { std::slice::from_raw_parts(at as *const u8, len) }).unwrap_or(Value::Null)
}

/// Gives `{"ok": …}` or `{"error": {"code", "message"}}`.
fn server(ask: Value) -> Value {
    let (at, len) = give(&ask);
    let r = unsafe { call(at, len) };
    take((r >> 32) as usize, r as u32 as usize)
}

#[unsafe(no_mangle)]
pub extern "C" fn handle(at: usize, len: usize) -> u64 {
    let (at, len) = give(&answer(take(at, len)));
    (at as u64) << 32 | len as u64
}

/// A new visit writes to its customer.
fn answer(input: Value) -> Value {
    if input["event"] != "insert" {
        return json!({ "skipped": true });
    }
    let customer = server(json!({ "do": "get", "table": "customers", "id": input["row"]["customer"] }));
    let Some(email) = customer["ok"]["email"].as_str() else { return customer };
    server(json!({ "do": "send", "to": email, "template": "visit", "params": { "title": input["row"]["title"] } }))
}
```

```sh
cargo build --release --target wasm32-unknown-unknown
```

Upload `target/wasm32-unknown-unknown/release/*.wasm` in the studio under Functions, or send it as base64: `PUT /admin/functions/{name}` with `{"wasm": "…", "config": {"on": ["visits.create"], "can": ["customers:read", "mail:send"]}}`. Lines of `log` are in Logs, failed runs in Queue.
