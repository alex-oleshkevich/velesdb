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
