use crate::app::App;
use crate::crypto;
use crate::db::Who;
use crate::error::{Error, Result};
use crate::events::Event;
use crate::records::ListQuery;
use crate::value::{Row, now_ms};
use serde::{Deserialize, Serialize};
use serde_json::{Value as Json, json};
use std::sync::Arc;
use wasmi::{Caller, Config, Engine, Extern, Linker, Module, Store, StoreLimits, StoreLimitsBuilder};

/// What a server key or a function may touch: "visits:read", "visits:write", "*:read", "mail:send".
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Can(pub Vec<String>);

impl Can {
    pub fn allows(&self, what: &str, action: &str) -> bool {
        self.0
            .iter()
            .any(|c| c.split_once(':').is_some_and(|(w, a)| (w == what || w == "*") && (a == action || a == "*")))
    }
    /// A permission with a mistake in it would be taken and allow nothing.
    pub fn check(&self, schema: &crate::schema::Schema) -> Result<()> {
        for c in &self.0 {
            let (what, action) = c.split_once(':').unwrap_or_default();
            let ok = match action {
                "read" | "write" => schema.tables.contains_key(what) || ["*", "files", "channels"].contains(&what),
                "send" => ["*", "mail", "sms", "push"].contains(&what),
                "use" => ["*", "ai"].contains(&what),
                "query" | "call" | "*" => what == "*" || crate::schema::valid_name(what),
                _ => false,
            };
            if !ok {
                let how = "is not here. Say read, write, send, use, query, call or * of a thing that exists";
                return Err(Error::field("can", format!("{c} {how}")));
            }
        }
        Ok(())
    }
    /// Whether it may hand out personal data. A saved query or another function can return any of it.
    pub fn personal(&self, schema: &crate::schema::Schema) -> bool {
        self.0.iter().filter_map(|c| c.split_once(':')).any(|(what, action)| match action {
            "query" | "call" => true,
            "send" | "use" => false,
            _ => matches!(what, "*" | "files") || schema.is_personal(what),
        })
    }
    /// A view asks for the permission of every table it reads, when it reads them.
    pub fn need_read(&self, schema: &crate::schema::Schema, name: &str) -> Result<()> {
        if schema.views.contains_key(name) { Ok(()) } else { self.need(name, "read") }
    }
    pub fn need(&self, what: &str, action: &str) -> Result<()> {
        if self.allows(what, action) {
            return Ok(());
        }
        Err(Error::forbidden(format!("this needs the permission {what}:{action}")))
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Setup {
    /// Changes of rows that start it, like a webhook.
    pub on: Vec<String>,
    /// Open at `/fn/{name}`: "anyone", "user" or a role.
    pub http: Option<String>,
    pub cron: Option<String>,
    pub can: Can,
    pub secrets: Vec<String>,
}

const FUEL: u64 = 500_000_000;
const MEMORY: usize = 64 * 1024 * 1024;
const REPLY: usize = 8 * 1024 * 1024;

struct Host {
    app: Arc<App>,
    name: String,
    setup: Setup,
    limits: StoreLimits,
    rt: tokio::runtime::Handle,
    calls: u32,
}

pub fn compile(wasm: &[u8]) -> Result<(Engine, Module)> {
    let mut c = Config::default();
    c.consume_fuel(true);
    let engine = Engine::new(&c);
    let m = Module::new(&engine, wasm).map_err(|e| Error::field("wasm", format!("is not a module: {e}")))?;
    for want in ["memory", "alloc", "handle"] {
        if m.exports().all(|e| e.name() != want) {
            return Err(Error::field("wasm", format!("has no export {want}")));
        }
    }
    if let Some(i) = m.imports().find(|i| i.module() != "velesdb" || i.name() != "call") {
        return Err(Error::field("wasm", format!("asks for {}.{}, only velesdb.call exists", i.module(), i.name())));
    }
    Ok((engine, m))
}

/// Bytes in the memory of the guest. The guest gives a place and a length, nothing it says is trusted.
fn read(c: &Caller<'_, Host>, ptr: u32, len: u32) -> std::result::Result<Vec<u8>, wasmi::Error> {
    let m = c.get_export("memory").and_then(Extern::into_memory).ok_or_else(|| wasmi::Error::new("no memory"))?;
    let end = (ptr as usize).checked_add(len as usize).filter(|_| len as usize <= REPLY);
    let part = end.and_then(|end| m.data(c).get(ptr as usize..end));
    part.map(<[u8]>::to_vec).ok_or_else(|| wasmi::Error::new("a place outside of the memory"))
}

fn host_call(mut c: Caller<'_, Host>, ptr: u32, len: u32) -> std::result::Result<u64, wasmi::Error> {
    let ask = read(&c, ptr, len)?;
    c.data_mut().calls += 1;
    if c.data().calls > 1000 {
        return Err(wasmi::Error::new("more than 1000 calls to the server"));
    }
    let h = c.data();
    let (app, name, setup) = (h.app.clone(), h.name.clone(), h.setup.clone());
    let reply = match serde_json::from_slice::<Json>(&ask) {
        Ok(ask) => h.rt.block_on(serve(&app, &name, &setup, &ask)),
        Err(e) => Err(Error::bad(e.to_string())),
    };
    let reply = match reply {
        Ok(v) => json!({ "ok": v }),
        Err(e) => json!({ "error": e }),
    };
    let body = reply.to_string().into_bytes();
    let alloc = c.get_export("alloc").and_then(Extern::into_func).ok_or_else(|| wasmi::Error::new("no alloc"))?;
    let at = alloc.typed::<u32, u32>(&c)?.call(&mut c, body.len() as u32)?;
    let m = c.get_export("memory").and_then(Extern::into_memory).ok_or_else(|| wasmi::Error::new("no memory"))?;
    m.write(&mut c, at as usize, &body).map_err(|_| wasmi::Error::new("alloc gave a place outside of the memory"))?;
    Ok(u64::from(at) << 32 | body.len() as u64)
}

/// The whole world of a function: what is not here, it cannot do.
async fn serve(app: &App, name: &str, setup: &Setup, ask: &Json) -> Result<Json> {
    let text = |k: &str| ask[k].as_str().unwrap_or("");
    let (table, id) = (text("table"), text("id"));
    let schema = app.schema();
    let scope = crate::records::Scope { can: Some(&setup.can), ..app.scope(&schema, None) };
    let body = || ask["row"].as_object().cloned().ok_or_else(|| Error::bad("row must be an object"));
    match text("do") {
        "list" => {
            setup.can.need_read(&schema, table)?;
            let q: ListQuery = serde_json::from_value(ask["query"].clone()).unwrap_or_default();
            scope.list(table, &q).await
        }
        "get" => {
            setup.can.need_read(&schema, table)?;
            scope.get(table, id, None).await.map(Json::Object)
        }
        what @ ("create" | "update" | "delete") => {
            setup.can.need(table, "write")?;
            let mut tx = app.db.write(Who::Admin).await?;
            tx.by(&format!("function:{name}")).await?;
            let row = match what {
                "create" => Json::Object(scope.create_in(&mut tx, table, &body()?).await?),
                "update" => Json::Object(scope.update_in(&mut tx, table, id, &body()?, None).await?),
                _ => scope.delete_in(&mut tx, table, id, None).await.map(|()| Json::Null)?,
            };
            tx.commit().await?;
            if what == "delete" && crate::privacy::takes_people(&schema, table) {
                app.answers.clear();
            }
            app.written.notify_waiters();
            Ok(row)
        }
        "send" => {
            let channel = if text("channel").is_empty() { "mail" } else { text("channel") };
            setup.can.need(channel, "send")?;
            crate::mail::queue(app, channel, text("to"), text("template"), &ask["params"]).await?;
            Ok(Json::Null)
        }
        "ask" => {
            setup.can.need("ai", "use")?;
            Ok(app.model.complete(text("prompt")).await?.into())
        }
        "secret" => {
            if !setup.secrets.iter().any(|s| s == text("name")) {
                return Err(Error::forbidden("this secret is not given to the function"));
            }
            secret(app, text("name")).await?.map(Json::String).ok_or_else(Error::not_found)
        }
        "log" => {
            let line: String = text("text").chars().take(2000).collect();
            app.db
                .admin(
                    "insert into _logs (at, method, path, status, ms, detail) values ($1, 'LOG', $2, 0, 0, $3)",
                    &[now_ms().into(), format!("/fn/{name}").into(), line.into()],
                )
                .await?;
            Ok(Json::Null)
        }
        "now" => Ok(crate::value::iso(now_ms()).into()),
        other => Err(Error::bad(format!("unknown call {other}"))),
    }
}

pub fn seal(app: &App, text: &str) -> String {
    crypto::b64(&crypto::seal(&crypto::derive(&app.secret, "secrets"), text.as_bytes()))
}

pub fn unseal(app: &App, sealed: &str) -> Option<String> {
    String::from_utf8(crypto::open(&crypto::derive(&app.secret, "secrets"), &crypto::unb64(sealed)?)?).ok()
}

pub async fn secret(app: &App, name: &str) -> Result<Option<String>> {
    Ok(app.state(&format!("secret {name}")).await?.and_then(|v| unseal(app, &v)))
}

pub async fn set_secret(app: &App, name: &str, value: &str) -> Result<()> {
    app.put_state(&format!("secret {name}"), &seal(app, value)).await
}

pub async fn run(app: &Arc<App>, name: &str, input: Json) -> Result<Json> {
    let sql = "select wasm, config from _functions where name = $1";
    let r = app.db.admin_read(sql, &[name.into()]).await?.pop().ok_or_else(Error::not_found)?;
    let wasm = crypto::unb64(&r[0].text()).ok_or_else(|| Error::internal("a function is stored wrong"))?;
    let setup: Setup = serde_json::from_str(&r[1].text()).map_err(Error::internal)?;
    run_wasm(app, name, wasm, setup, input).await
}

pub async fn run_wasm(app: &Arc<App>, name: &str, wasm: Vec<u8>, setup: Setup, input: Json) -> Result<Json> {
    let host = Host {
        app: app.clone(),
        name: name.into(),
        setup,
        limits: StoreLimitsBuilder::new().memory_size(MEMORY).instances(1).memories(1).tables(4).build(),
        rt: tokio::runtime::Handle::current(),
        calls: 0,
    };
    let done = tokio::task::spawn_blocking(move || -> Result<Json> {
        let broken = |e: wasmi::Error| {
            let why = match e.as_trap_code() {
                Some(wasmi::TrapCode::OutOfFuel) => "it ran too long".into(),
                _ => e.to_string(),
            };
            Error::new(axum::http::StatusCode::BAD_GATEWAY, "function", format!("the function broke: {why}"))
        };
        let (engine, module) = compile(&wasm)?;
        let mut store = Store::new(&engine, host);
        store.limiter(|h| &mut h.limits);
        store.set_fuel(FUEL).map_err(broken)?;
        let mut linker = Linker::<Host>::new(&engine);
        linker.func_wrap("velesdb", "call", host_call).map_err(|e| Error::internal(e.to_string()))?;
        let inst = linker.instantiate_and_start(&mut store, &module).map_err(broken)?;
        let memory = inst.get_memory(&store, "memory").ok_or_else(|| Error::field("wasm", "has no memory"))?;
        let alloc = inst.get_typed_func::<u32, u32>(&store, "alloc").map_err(broken)?;
        let handle = inst.get_typed_func::<(u32, u32), u64>(&store, "handle").map_err(broken)?;
        let body = input.to_string().into_bytes();
        let at = alloc.call(&mut store, body.len() as u32).map_err(broken)?;
        memory.write(&mut store, at as usize, &body).map_err(|e| broken(wasmi::Error::new(e.to_string())))?;
        let out = handle.call(&mut store, (at, body.len() as u32)).map_err(broken)?;
        let (ptr, len) = ((out >> 32) as usize, (out & 0xffff_ffff) as usize);
        let bytes = ptr.checked_add(len).filter(|_| len <= REPLY).and_then(|end| memory.data(&store).get(ptr..end));
        let bytes = bytes.ok_or_else(|| broken(wasmi::Error::new("the answer is outside of the memory")))?;
        serde_json::from_slice(bytes).map_err(|e| broken(wasmi::Error::new(format!("the answer is not JSON: {e}"))))
    });
    done.await.map_err(Error::internal)?
}

pub async fn on_event(app: &App, e: &Event) -> Result<()> {
    for r in app.db.admin_read("select name, config from _functions", &[]).await? {
        let setup: Setup = serde_json::from_str(&r[1].text()).unwrap_or_default();
        if crate::hooks::wants(&setup.on, &e.table, &e.action) {
            let schema = app.schema();
            let row: Row = app.scope(&schema, None).open_part(&e.table, &e.body);
            let input = json!({ "event": e.action, "table": e.table, "id": e.id, "row": row });
            let key = format!("fn {} {}-{}", r[0].text(), e.at.0, e.at.1);
            crate::jobs::add(app, "function", &json!({ "name": r[0].text(), "input": input }), 0, Some(&key)).await?;
        }
    }
    Ok(())
}

pub async fn run_job(app: &Arc<App>, p: &Json) -> anyhow::Result<()> {
    run(app, p["name"].as_str().unwrap_or(""), p["input"].clone()).await?;
    Ok(())
}

pub async fn save(app: &App, name: &str, wasm: Vec<u8>, setup: &Setup) -> Result<()> {
    if !crate::schema::valid_name(name) {
        return Err(Error::field("name", "is up to 28 lowercase letters, digits and _"));
    }
    setup.can.check(&app.schema())?;
    compile(&wasm)?;
    let now = now_ms();
    let mut tx = app.db.write(Who::Admin).await?;
    tx.query(
        "insert into _functions (name, wasm, config, updated_at, version) values ($1, $2, $3, $4, 1)
         on conflict (name) do update set wasm = excluded.wasm, config = excluded.config, updated_at = excluded.updated_at,
         version = _functions.version + 1",
        &[name.into(), crypto::b64(&wasm).into(), json!(setup).to_string().into(), now.into()],
    )
    .await?;
    let key = format!("fn:{name}");
    tx.query("delete from _schedules where name = $1", &[key.clone().into()]).await?;
    if let Some(cron) = &setup.cron {
        let next = crate::jobs::next_run(cron, now).ok_or_else(|| Error::field("cron", "is not a cron line"))?;
        let p = json!({ "name": name, "input": { "event": "schedule" } });
        tx.query(
            "insert into _schedules (name, cron, kind, payload, enabled, next_at) values ($1, $2, 'function', $3, 1, $4)",
            &[key.into(), cron.into(), p.to_string().into(), next.into()],
        )
        .await?;
    }
    tx.commit().await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn permissions() {
        let c = Can(vec!["visits:read".into(), "mail:*".into()]);
        assert!(c.allows("visits", "read") && c.allows("mail", "send"));
        assert!(!c.allows("visits", "write") && !c.allows("users", "read"));
        assert!(Can(vec!["*:read".into()]).allows("users", "read"));
    }

    #[test]
    fn a_module_that_asks_for_more_is_refused() {
        let bad = wat::parse_str(
            r#"(module (import "wasi" "fd_write" (func)) (memory (export "memory") 1)
            (func (export "alloc")) (func (export "handle")))"#,
        )
        .unwrap();
        assert!(compile(&bad).unwrap_err().to_string().contains("wasi.fd_write"));
        assert!(compile(b"junk").is_err());
    }
}
