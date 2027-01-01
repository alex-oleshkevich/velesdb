use crate::app::{App, Config, Settings};
use crate::schema::Schema;
use crate::{admin, backup, http};
use serde_json::{Value, json};
use std::net::SocketAddr;
use std::sync::Arc;

const SCHEMA: &str = r#"
[roles.admin]
[roles.dispatcher]
can = ["visits:create"]
[roles.user]

[channels.room]
listen = "auth.id != null"
say = "auth.role == 'dispatcher'"

[tables.users.fields.company]
type = "text"

[tables.customers.rules]
read = "record.company == auth.company"
create = "record.company == auth.company"
[tables.customers.fields]
name = { type = "text", required = true }
company = { type = "text" }
phone = { type = "text", hidden = true }

[tables.visits.rules]
read = "record.assignee == auth.id || auth.role == 'dispatcher'"
create = "auth.can('visits:create')"
update = "record.assignee == auth.id && next.assignee == record.assignee || auth.role == 'dispatcher'"
delete = "auth.role == 'dispatcher'"
[tables.visits.fields]
title = { type = "text", required = true, max = 40 }
status = { type = "choice", choices = ["open", "done"], default = "open", required = true }
price = { type = "decimal" }
hours = { type = "float" }
done = { type = "bool" }
starts_at = { type = "datetime" }
day = { type = "date" }
tags = { type = "choices" }
place = { type = "point" }
meta = { type = "json" }
code = { type = "text", unique = true }
note = { type = "text", read = "auth.role == 'dispatcher'", write = "auth.role == 'dispatcher'" }
customer = { type = "link", to = "customers", on_delete = "block" }
assignee = { type = "link", to = "users", on_delete = "clear" }

[tables.photos.rules]
read = "record.visit.assignee == auth.id"
create = "record.visit.assignee == auth.id"
[tables.photos.fields]
visit = { type = "link", to = "visits", required = true, on_delete = "cascade" }
caption = { type = "text" }
file = { type = "files" }
"#;

struct Server {
    app: Arc<App>,
    url: String,
    http: reqwest::Client,
    owner: String,
    _dir: tempfile::TempDir,
}

#[derive(Clone, Copy, PartialEq)]
enum As<'a> {
    Visitor,
    Admin,
    Token(&'a str),
}

impl Server {
    async fn start(database: Option<&str>) -> Server {
        Server::start_as(database, None).await
    }

    async fn start_as(database: Option<&str>, panel: Option<crate::panel::Setup>) -> Server {
        let database = match database {
            None => String::new(),
            Some(pg) => fresh_database(pg).await,
        };
        Server::start_at(database, panel).await
    }

    /// On this empty database, or on a new file.
    async fn start_at(mut database: String, panel: Option<crate::panel::Setup>) -> Server {
        let dir = tempfile::tempdir().unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        if database.is_empty() {
            database = dir.path().join("t.db").to_str().unwrap().to_string();
        }
        let config = Config {
            database,
            data: dir.path().join("data"),
            public_url: url.clone(),
            test_services: true,
            trust_proxy: false,
            panel,
        };
        let app = App::open(config).await.unwrap();
        app.set_settings(Settings { analytics: true, ai: true, backup_hour: None, ..Settings::default() })
            .await
            .unwrap();
        crate::jobs::start(&app);
        crate::events::start(&app);
        crate::logins::start(&app);
        crate::panel::start(&app).await.unwrap();
        let service = http::router(app.clone()).into_make_service_with_connect_info::<SocketAddr>();
        tokio::spawn(async move { axum::serve(listener, service).await });
        let http = reqwest::Client::builder().redirect(reqwest::redirect::Policy::none()).build().unwrap();
        let mut s = Server { app, url, http, owner: String::new(), _dir: dir };
        let token = admin::setup_token(&s.app).await.unwrap().unwrap();
        let (st, _) = s
            .send(
                "POST",
                "/admin/setup",
                As::Visitor,
                Some(json!({ "token": "wrong", "email": "o@x.de", "password": "long enough" })),
            )
            .await;
        assert_eq!(st, 422);
        let owner = json!({ "token": token, "email": "owner@x.de", "password": "long enough" });
        assert_eq!(s.send("POST", "/admin/setup", As::Visitor, Some(owner.clone())).await.0, 200);
        assert_eq!(s.send("POST", "/admin/setup", As::Visitor, Some(owner)).await.0, 409);
        s.owner = s.enter("owner@x.de").await;
        let r = s.ok("POST", "/admin/schema/apply", As::Admin, Some(json!({ "name": "first", "toml": SCHEMA }))).await;
        assert_eq!(r["name"], "first");
        s
    }

    async fn send(&self, method: &str, path: &str, who: As<'_>, body: Option<Value>) -> (u16, Value) {
        let mut r = self.http.request(method.parse().unwrap(), format!("{}{path}", self.url));
        r = match who {
            As::Visitor => r,
            As::Admin => r.bearer_auth(&self.owner).header("x-velesdb-admin", "1"),
            As::Token(t) => r.bearer_auth(t),
        };
        if let Some(b) = body {
            r = r.json(&b);
        }
        let r = r.send().await.unwrap();
        let st = r.status().as_u16();
        let text = r.text().await.unwrap();
        (st, serde_json::from_str(&text).unwrap_or(Value::String(text)))
    }

    async fn ok(&self, method: &str, path: &str, who: As<'_>, body: Option<Value>) -> Value {
        let (st, v) = self.send(method, path, who, body).await;
        assert!((200..300).contains(&st), "{method} {path}: {st} {v:#}");
        v
    }

    async fn get(&self, table: &str, q: &[(&str, &str)], who: As<'_>) -> (u16, Value) {
        let q: Vec<String> = q.iter().map(|(k, v)| format!("{k}={}", crate::services::urlencode(v))).collect();
        self.send("GET", &format!("/api/{table}?{}", q.join("&")), who, None).await
    }

    async fn titles(&self, filter: &str, who: As<'_>) -> Vec<String> {
        let (st, v) = self.get("visits", &[("filter", filter), ("sort", "title")], who).await;
        assert_eq!(st, 200, "{filter}: {v}");
        v["data"].as_array().unwrap().iter().map(|r| r["title"].as_str().unwrap().to_string()).collect()
    }

    async fn enter(&self, email: &str) -> String {
        let v = self
            .ok("POST", "/auth/sign-in", As::Visitor, Some(json!({ "email": email, "password": "long enough" })))
            .await;
        v["token"].as_str().unwrap().to_string()
    }

    async fn person(&self, name: &str, role: &str, company: &str) -> (String, String) {
        let email = format!("{name}@x.de");
        let b = json!({ "email": email, "password": "long enough", "role": role, "company": company, "name": name, "verified": true });
        let id = self.ok("POST", "/admin/people", As::Admin, Some(b)).await["id"].as_str().unwrap().to_string();
        (id, self.enter(&email).await)
    }

    async fn undo(&self) -> Value {
        let l = self.ok("GET", "/admin/migrations", As::Admin, None).await;
        self.ok("POST", "/admin/migrations/undo", As::Admin, Some(json!({ "name": l["data"][0]["name"] }))).await
    }

    /// Runs SQL past everything and gives the first cell as a number.
    async fn count(&self, sql: &str) -> i64 {
        self.app.db.admin_read(sql, &[]).await.unwrap()[0][0].int()
    }

    async fn letter(&self, to: &str, template: &str) -> Value {
        for _ in 0..100 {
            let v = self.ok("GET", &format!("/admin/inbox?search={to}"), As::Admin, None).await;
            if let Some(m) =
                v["data"].as_array().unwrap().iter().find(|m| m["template"] == template && m["status"] != "queued")
            {
                return m.clone();
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        panic!("no letter {template} to {to}");
    }
}

async fn fresh_database(url: &str) -> String {
    let name = format!("t_{}", crate::crypto::hex(&crate::crypto::random::<6>()));
    let (c, conn) = tokio_postgres::connect(url, tokio_postgres::NoTls).await.unwrap();
    tokio::spawn(conn);
    c.batch_execute(&format!("create database {name}")).await.unwrap();
    let (head, _) = url.rsplit_once('/').unwrap();
    format!("{head}/{name}")
}

/// Runs a case on SQLite, and on Postgres when `VELESDB_TEST_PG` holds an address. The answers have to be the same.
macro_rules! both {
    ($name:ident, $s:ident, $body:block) => {
        mod $name {
            use super::*;
            async fn case($s: Server) $body
            #[tokio::test(flavor = "multi_thread")]
            async fn sqlite() {
                case(Server::start(None).await).await;
            }
            #[tokio::test(flavor = "multi_thread")]
            async fn postgres() {
                match std::env::var("VELESDB_TEST_PG") {
                    Ok(u) => case(Server::start(Some(&u)).await).await,
                    Err(_) => eprintln!("skipped: VELESDB_TEST_PG is not set"),
                }
            }
        }
    };
}

fn token_in(letter: &Value) -> String {
    let body = letter["body"].as_str().unwrap();
    body.split("token=").nth(1).unwrap().split_whitespace().next().unwrap().to_string()
}

/// Turns the authenticator app on and gives the key behind it.
async fn turn_totp_on(s: &Server, t: &str) {
    let v = s.ok("POST", "/auth/totp", As::Token(t), Some(json!({}))).await;
    let abc = "ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";
    let bits: String = v["secret"].as_str().unwrap().chars().map(|c| format!("{:05b}", abc.find(c).unwrap())).collect();
    let key: Vec<u8> = (0..bits.len() / 8).map(|k| u8::from_str_radix(&bits[k * 8..k * 8 + 8], 2).unwrap()).collect();
    let now = crate::crypto::totp_at(&key, crate::value::now_ms() / 30_000);
    s.ok("POST", "/auth/totp/confirm", As::Token(t), Some(json!({ "ticket": v["ticket"], "code": now }))).await;
}

fn code(v: &Value) -> &str {
    v["error"]["code"].as_str().unwrap_or("")
}

both!(rules_hold, s, {
    let (anna, a) = s.person("anna", "user", "red").await;
    let (bob, b) = s.person("bob", "user", "blue").await;
    let (_, d) = s.person("dora", "dispatcher", "red").await;
    let (a, b, d) = (As::Token(&a), As::Token(&b), As::Token(&d));

    assert_eq!(s.send("POST", "/api/visits", a, Some(json!({ "title": "x" }))).await.0, 403);
    assert_eq!(s.send("POST", "/api/visits", As::Visitor, Some(json!({ "title": "x" }))).await.0, 403);
    let v = s.ok("POST", "/api/visits", d, Some(json!({ "title": "one", "assignee": anna, "note": "secret" }))).await;
    let one = format!("/api/visits/{}", v["id"].as_str().unwrap());
    assert_eq!(v["note"], "secret");

    let seen = s.ok("GET", &one, a, None).await;
    assert_eq!((&seen["title"], &seen["note"]), (&json!("one"), &Value::Null));
    assert_eq!(s.send("GET", &one, b, None).await.0, 404);
    assert_eq!(s.send("GET", &one, As::Visitor, None).await.0, 404);
    assert!(s.titles("note == 'secret'", a).await.is_empty(), "a closed field cannot be probed by a filter");
    assert_eq!(s.titles("note == 'secret'", d).await, ["one"]);

    assert_eq!(s.ok("PATCH", &one, a, Some(json!({ "title": "two" }))).await["title"], "two");
    let (st, e) = s.send("PATCH", &one, a, Some(json!({ "assignee": bob }))).await;
    assert_eq!((st, code(&e)), (403, "forbidden"), "{e}");
    assert_eq!(s.ok("GET", &one, a, None).await["assignee"], anna.as_str());
    assert_eq!(s.send("PATCH", &one, a, Some(json!({ "note": "x" }))).await.0, 403);
    assert_eq!(s.send("PATCH", &one, b, Some(json!({ "title": "x" }))).await.0, 404);
    assert_eq!(s.send("DELETE", &one, a, None).await.0, 403);

    let (st, e) = s.send("PATCH", &format!("/api/users/{anna}"), a, Some(json!({ "role": "dispatcher" }))).await;
    assert!(st == 403 || st == 422, "{e}");
    let (_, e) = s.send("PATCH", "/auth/me", a, Some(json!({ "company": "blue" }))).await;
    assert_ne!(e["company"], "blue", "a field rules look at is not for the person to change");

    let c = s.ok("POST", "/api/customers", a, Some(json!({ "name": "C", "company": "red" }))).await;
    assert_eq!(s.send("POST", "/api/customers", a, Some(json!({ "name": "C", "company": "blue" }))).await.0, 403);
    assert_eq!(
        s.send("POST", "/api/customers", a, Some(json!({ "name": "C", "company": "red", "phone": "1" }))).await.0,
        422
    );
    let cid = c["id"].as_str().unwrap();
    s.ok("PATCH", &one, As::Admin, Some(json!({ "customer": cid, "assignee": bob }))).await;
    let (_, v) = s.get("visits", &[("select", "title,customer.name")], b).await;
    assert_eq!(v["data"][0]["customer"], Value::Null, "a link does not open a row the person cannot read");
    assert!(s.titles("customer.name == 'C'", b).await.is_empty());
    assert_eq!(s.get("visits", &[("filter", "customer.phone == '1'")], d).await.0, 400);

    let id = v["data"][0]["id"].as_str().unwrap_or("").to_string();
    assert!(id.is_empty(), "id was not asked for");
    assert_eq!(s.send("DELETE", &one, d, None).await.0, 204);
    assert_eq!(s.send("GET", &one, d, None).await.0, 404);
});

both!(linked_rules, s, {
    let (anna, a) = s.person("anna", "user", "red").await;
    let (_, b) = s.person("bob", "user", "red").await;
    let v = s.ok("POST", "/api/visits", As::Admin, Some(json!({ "title": "v", "assignee": anna }))).await;
    let photo = json!({ "visit": v["id"], "caption": "roof" });
    assert_eq!(
        s.send("POST", "/api/photos", As::Token(&b), Some(photo.clone())).await.0,
        409,
        "bob sees no such visit"
    );
    let (_, d) = s.person("dora", "dispatcher", "red").await;
    assert_eq!(s.send("POST", "/api/photos", As::Token(&d), Some(photo.clone())).await.0, 403);
    s.ok("POST", "/api/photos", As::Token(&a), Some(photo)).await;
    assert_eq!(s.get("photos", &[], As::Token(&a)).await.1["data"].as_array().unwrap().len(), 1);
    assert_eq!(s.get("photos", &[], As::Token(&b)).await.1["data"].as_array().unwrap().len(), 0);
    let (_, l) = s.get("visits", &[("select", "title,photos.caption")], As::Token(&a)).await;
    assert_eq!(l["data"], json!([{ "title": "v", "photos": [{ "caption": "roof" }] }]));
    s.ok("DELETE", &format!("/api/visits/{}", v["id"].as_str().unwrap()), As::Admin, None).await;
    assert_eq!(s.get("photos", &[], As::Admin).await.1["data"].as_array().unwrap().len(), 0, "deleted with the visit");
});

both!(values_and_filters, s, {
    let full = json!({
        "title": "a", "status": "done", "price": "185.50", "hours": 1.5, "done": true, "starts_at": "2026-12-28T10:00:00+01:00",
        "day": "2026-12-28", "tags": ["gas", "roof"], "place": [13.4050, 52.5200], "meta": { "kind": "x", "n": 5 }, "code": "A1",
    });
    let v = s.ok("POST", "/api/visits", As::Admin, Some(full)).await;
    assert_eq!(v["price"], "185.50");
    assert_eq!(v["starts_at"], "2026-12-28T09:00:00.000Z");
    assert_eq!((&v["day"], &v["done"], &v["hours"]), (&json!("2026-12-28"), &json!(true), &json!(1.5)));
    assert_eq!(v["place"], json!({ "type": "Point", "coordinates": [13.4050, 52.5200] }));
    assert_eq!((&v["tags"], &v["meta"]["n"]), (&json!(["gas", "roof"]), &json!(5)));
    for (t, price, place) in [("b", json!("9.99"), json!([13.0645, 52.3906])), ("c", json!(null), json!(null))] {
        s.ok("POST", "/api/visits", As::Admin, Some(json!({ "title": t, "price": price, "place": place }))).await;
    }
    for (f, want) in [
        ("price > 100", "a"),
        ("price < 100.01", "b"),
        ("price == null", "c"),
        ("price * 2 > 370", "a"),
        ("hours == 1.5 && done == true", "a"),
        ("starts_at >= '2026-12-28T09:00:00Z' && starts_at < date('2026-12-29')", "a"),
        ("day == '2026-12-28'", "a"),
        ("tags has 'gas'", "a"),
        ("meta.kind == 'x' && meta.n > 4", "a"),
        ("title in ['a', 'c']", "ac"),
        ("!(title == 'a')", "bc"),
        ("status == 'open' && contains(title, 'B')", "b"),
        ("geo.within(place, point(13.4, 52.5), 5000)", "a"),
        ("geo.within(place, point(13.4, 52.5), 50000)", "ab"),
        ("geo.box(place, 13, 52.3, 13.2, 52.6)", "b"),
        ("geo.within(place, polygon(point(13.3, 52.4), point(13.6, 52.4), point(13.6, 52.6), point(13.3, 52.6)))", "a"),
        ("created_at > ago('1h')", "abc"),
        ("length(tags) == 2", "a"),
    ] {
        assert_eq!(s.titles(f, As::Admin).await.concat(), want, "{f}");
    }
    let (_, near) =
        s.get("visits", &[("sort", "geo.distance(place, point(13.06, 52.39))"), ("select", "title")], As::Admin).await;
    assert_eq!(near["data"], json!([{ "title": "b" }, { "title": "a" }, { "title": "c" }]));
    let (_, found) = s.get("visits", &[("search", "A1")], As::Admin).await;
    assert_eq!(found["data"].as_array().unwrap().len(), 1);
    let at = format!("/api/visits/{}", v["id"].as_str().unwrap());
    for n in [1851851835185185.0, 4502979085432180.5, 9384.622566266335] {
        assert_eq!(
            s.ok("PATCH", &at, As::Admin, Some(json!({ "hours": n }))).await["hours"],
            json!(n),
            "to the last digit"
        );
    }

    for (body, field) in [
        (json!({ "title": "x".repeat(41) }), "title"),
        (json!({}), "title"),
        (json!({ "title": "x", "price": "1.005" }), "price"),
        (json!({ "title": "x", "price": 1234567890123456.8 }), "price"),
        (json!({ "title": "x", "status": "maybe" }), "status"),
        (json!({ "title": "x", "nope": 1 }), "nope"),
        (json!({ "title": "x", "created_at": "2020-01-01" }), "created_at"),
        (json!({ "title": "x", "id": "1" }), "id"),
    ] {
        let (st, e) = s.send("POST", "/api/visits", As::Admin, Some(body)).await;
        assert_eq!(st, 422, "{e}");
        assert!(e["error"]["fields"].get(field).is_some(), "{e}");
    }
    let (st, e) = s.send("POST", "/api/visits", As::Admin, Some(json!({ "title": "x", "code": "A1" }))).await;
    assert_eq!((st, &e["error"]["fields"]["code"]), (409, &json!("is already taken")));
    let nobody = uuid::Uuid::now_v7().to_string();
    let (st, e) = s.send("POST", "/api/visits", As::Admin, Some(json!({ "title": "x", "customer": nobody }))).await;
    assert_eq!((st, code(&e)), (409, "link"));

    let g = s.ok("GET", "/api/visits/group?by=status&show=count,sum(price),max(price)", As::Admin, None).await;
    assert_eq!(g["data"][0], json!({ "status": "done", "count": 1, "sum(price)": "185.50", "max(price)": "185.50" }));
    assert_eq!(g["data"][1]["count"], 2);
    let g = s.ok("GET", "/api/visits/group?by=day(starts_at)&filter=starts_at%20!%3D%20null", As::Admin, None).await;
    assert_eq!(g["data"], json!([{ "day(starts_at)": "2026-12-28", "count": 1 }]));
});

both!(pages_never_skip_or_repeat, s, {
    let rows: Vec<Value> =
        (0..25).map(|n| json!({ "title": format!("t{n:02}"), "price": if n % 5 == 0 { Value::Null } else { json!((n % 4).to_string()) } })).collect();
    s.ok("POST", "/api/visits", As::Admin, Some(rows.into())).await;
    for sort in ["title", "-title", "price", "-price", "price,-title", "created_at", "-hours"] {
        let (_, all) = s.get("visits", &[("sort", sort), ("limit", "100"), ("select", "id")], As::Admin).await;
        let all: Vec<Value> = all["data"].as_array().unwrap().clone();
        let (mut seen, mut after, mut last) = (vec![], String::new(), Value::Null);
        loop {
            let mut q = vec![("sort", sort), ("limit", "4"), ("select", "id")];
            if !after.is_empty() {
                q.push(("after", &after));
            }
            let (st, p) = s.get("visits", &q, As::Admin).await;
            assert_eq!(st, 200, "{p}");
            seen.extend(p["data"].as_array().unwrap().clone());
            let next = p["next"].as_str().unwrap_or("").to_string();
            last = if next.is_empty() { p["prev"].clone() } else { last };
            if next.is_empty() {
                break;
            }
            after = next;
        }
        assert_eq!(seen, all, "{sort}");
        let (_, p) = s
            .get(
                "visits",
                &[("sort", sort), ("limit", "4"), ("select", "id"), ("before", last.as_str().unwrap())],
                As::Admin,
            )
            .await;
        assert_eq!(p["data"].as_array().unwrap()[..], all[20..24], "back by {sort}");
    }
    let (_, p) =
        s.get("visits", &[("page", "3"), ("limit", "10"), ("count", "exact"), ("sort", "title")], As::Admin).await;
    assert_eq!((p["data"].as_array().unwrap().len(), &p["count"]), (5, &json!(25)));
    let (_, one) = s.get("visits", &[("limit", "4"), ("sort", "title")], As::Admin).await;
    let c = one["next"].as_str().unwrap();
    assert_eq!(
        s.get("visits", &[("after", c), ("sort", "price")], As::Admin).await.0,
        400,
        "a cursor of another order"
    );
});

both!(changes_are_all_or_nothing, s, {
    let steps = json!([{ "do": "create", "table": "visits", "row": { "title": "x" } }, { "do": "create", "table": "visits", "row": {} }]);
    let (st, e) = s.send("POST", "/api/batch", As::Admin, Some(steps)).await;
    assert_eq!(st, 422);
    assert!(e["error"]["message"].as_str().unwrap().starts_with("step 1"), "{e}");
    assert!(s.titles("title == 'x'", As::Admin).await.is_empty());

    let v = s.ok("POST", "/api/visits", As::Admin, Some(json!({ "title": "x" }))).await;
    let at = format!("{}/api/visits/{}", s.url, v["id"].as_str().unwrap());
    let patch = |seen: String, t: &str| {
        s.http
            .patch(&at)
            .bearer_auth(&s.owner)
            .header("x-velesdb-admin", "1")
            .header("if-match", format!("\"{seen}\""))
            .json(&json!({ "title": t }))
            .send()
    };
    let seen = v["updated_at"].as_str().unwrap().to_string();
    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    assert_eq!(patch(seen.clone(), "y").await.unwrap().status(), 200);
    assert_eq!(patch(seen, "z").await.unwrap().status(), 412);

    let post = |t: &str| {
        s.http
            .post(format!("{}/api/visits", s.url))
            .bearer_auth(&s.owner)
            .header("x-velesdb-admin", "1")
            .header("idempotency-key", "k1")
            .json(&json!({ "title": t }))
            .send()
    };
    let (one, two) = (post("once").await.unwrap(), post("once").await.unwrap());
    assert_eq!((one.status(), two.status()), (reqwest::StatusCode::CREATED, reqwest::StatusCode::CREATED));
    assert_eq!(one.text().await.unwrap(), two.text().await.unwrap());
    assert_eq!(s.titles("title == 'once'", As::Admin).await.len(), 1);
    assert_eq!(post("other").await.unwrap().status(), 409);

    let id = uuid::Uuid::now_v7();
    s.ok("PUT", &format!("/api/visits/{id}"), As::Admin, Some(json!({ "title": "put" }))).await;
    s.ok("PUT", &format!("/api/visits/{id}"), As::Admin, Some(json!({ "title": "put2" }))).await;
    assert_eq!(s.titles("starts_with(title, 'put')", As::Admin).await, ["put2"]);
    let n = s.ok("DELETE", "/api/visits?filter=starts_with(title,'put')", As::Admin, None).await;
    assert_eq!(n["count"], 1);
    assert_eq!(s.send("DELETE", "/api/visits?filter=", As::Admin, None).await.0, 400);
});

both!(signing_in, s, {
    let up = json!({ "email": "New@x.de", "password": "long enough", "name": "N" });
    let v = s.ok("POST", "/auth/sign-up", As::Visitor, Some(up.clone())).await;
    let t = v["token"].as_str().unwrap().to_string();
    assert_eq!(
        (&v["user"]["email"], &v["user"]["role"], &v["user"]["verified"]),
        (&json!("new@x.de"), &json!("user"), &json!(false))
    );
    assert_eq!(s.send("POST", "/auth/sign-up", As::Visitor, Some(up)).await.0, 409);
    let sly = json!({ "email": "sly@x.de", "password": "long enough", "role": "admin" });
    assert_eq!(s.send("POST", "/auth/sign-up", As::Visitor, Some(sly)).await.0, 422);
    let bad = json!({ "email": "new@x.de", "password": "not this one" });
    let (st, e1) = s.send("POST", "/auth/sign-in", As::Visitor, Some(bad)).await;
    let (_, e2) = s
        .send("POST", "/auth/sign-in", As::Visitor, Some(json!({ "email": "who@x.de", "password": "not this one" })))
        .await;
    assert_eq!((st, &e1), (401, &e2), "an unknown address looks the same");
    assert_eq!(s.send("GET", "/admin/overview", As::Token(&t), None).await.0, 403);
    assert_eq!(s.send("GET", "/admin/overview", As::Visitor, None).await.0, 401);

    let m = s.letter("new@x.de", "verify").await;
    let token =
        m["body"].as_str().unwrap().split("token=").nth(1).unwrap().split_whitespace().next().unwrap().to_string();
    let sly = json!({ "email": "other@x.de", "password": "long enough" });
    let other = s.ok("POST", "/auth/sign-up", As::Visitor, Some(sly)).await["token"].as_str().unwrap().to_string();
    let with = |p: &str| Some(json!({ "token": token, "password": p }));
    assert_eq!(s.send("POST", "/auth/verify", As::Visitor, with("")).await.0, 422, "the letter alone is not enough");
    assert_eq!(s.send("POST", "/auth/verify", As::Token(&other), with("")).await.0, 422);
    let change = |old: &str, new: &str| Some(json!({ "old": old, "new": new }));
    for (old, new, field) in [("not this one", "long enough 2", "old"), ("long enough", "short", "new")] {
        let (st, e) = s.send("POST", "/auth/password", As::Token(&other), change(old, new)).await;
        assert_eq!((st, e["error"]["fields"][field].is_string()), (422, true), "{e}");
    }
    s.ok("POST", "/auth/password", As::Token(&other), change("long enough", "long enough 2")).await;
    let again = json!({ "email": "other@x.de", "password": "long enough 2" });
    assert!(s.ok("POST", "/auth/sign-in", As::Visitor, Some(again)).await["token"].is_string());
    assert_eq!(s.send("POST", "/auth/verify", As::Visitor, with("not this one")).await.0, 401);
    assert_eq!(s.ok("GET", "/auth/me", As::Token(&t), None).await["user"]["verified"], false);
    s.ok("POST", "/auth/verify", As::Visitor, with("long enough")).await;
    let m = s.letter("other@x.de", "verify").await;
    let theirs = m["body"].as_str().unwrap().split("token=").nth(1).unwrap().split_whitespace().next().unwrap();
    s.ok("POST", "/auth/verify", As::Token(&other), Some(json!({ "token": theirs }))).await;
    assert_eq!(s.ok("GET", "/auth/me", As::Token(&t), None).await["user"]["verified"], true);
    assert_eq!(s.send("POST", "/auth/verify", As::Visitor, Some(json!({ "token": token }))).await.0, 410, "works once");

    s.ok("POST", "/auth/reset", As::Visitor, Some(json!({ "email": "new@x.de" }))).await;
    s.ok("POST", "/auth/reset", As::Visitor, Some(json!({ "email": "nobody@x.de" }))).await;
    let m = s.letter("new@x.de", "reset").await;
    let short = m["body"].as_str().unwrap().split("code ").nth(1).unwrap()[..6].to_string();
    let b = json!({ "email": "new@x.de", "code": short, "password": "another long one" });
    s.ok("POST", "/auth/reset/confirm", As::Visitor, Some(b)).await;
    assert_eq!(s.send("GET", "/auth/me", As::Token(&t), None).await.0, 401, "a reset ends old sessions");

    s.ok("POST", "/auth/link", As::Visitor, Some(json!({ "email": "link@x.de" }))).await;
    let m = s.letter("link@x.de", "link").await;
    let short = m["body"].as_str().unwrap().split("code ").nth(1).unwrap()[..6].to_string();
    for _ in 0..5 {
        let wrong = if short == "000000" { "111111" } else { "000000" };
        assert_eq!(
            s.send("POST", "/auth/link/confirm", As::Visitor, Some(json!({ "email": "link@x.de", "code": wrong })))
                .await
                .0,
            410
        );
    }
    assert_eq!(
        s.send("POST", "/auth/link/confirm", As::Visitor, Some(json!({ "email": "link@x.de", "code": short }))).await.0,
        410,
        "five wrong tries burn it"
    );
    let b = json!({ "token": token_in(&m) });
    assert!(s.ok("POST", "/auth/link/confirm", As::Visitor, Some(b)).await["token"].is_string(), "the link lives on");
});

#[tokio::test(flavor = "multi_thread")]
async fn a_stuck_log_does_not_stop_the_server() {
    let Ok(url) = std::env::var("VELESDB_TEST_PG") else { return eprintln!("skipped: VELESDB_TEST_PG is not set") };
    let s = Server::start(Some(&url)).await;
    let mut tx = s.app.db.write(crate::db::Who::Admin).await.unwrap();
    tx.query("lock table _logs in exclusive mode", &[]).await.unwrap();
    for _ in 0..40 {
        s.ok("GET", "/api/visits", As::Admin, None).await;
    }
    drop(tx);
    let sql = "select count(*) from _logs where path = '/api/visits'";
    for _ in 0..100 {
        if s.app.db.admin_read(sql, &[]).await.unwrap()[0][0].int() == 40 {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    panic!("lines of the log are missing");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_form_of_another_site_signs_nobody_in() {
    let s = Server::start(None).await;
    let body = r#"{"email":"owner@x.de","password":"long enough","cookie":true}"#;
    let r = s
        .http
        .post(format!("{}/auth/sign-in", s.url))
        .header("content-type", "text/plain")
        .body(body)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 415);
    assert!(r.headers().get("set-cookie").is_none());
}

both!(second_factor, s, {
    let (_, t) = s.person("mia", "user", "red").await;
    let me = As::Token(&t);
    let v = s.ok("POST", "/auth/totp", me, Some(json!({}))).await;
    let secret = v["secret"].as_str().unwrap();
    let abc = "ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";
    let bits: String = secret.chars().map(|c| format!("{:05b}", abc.find(c).unwrap())).collect();
    let key: Vec<u8> = bits
        .as_bytes()
        .as_chunks::<8>()
        .0
        .iter()
        .map(|c| u8::from_str_radix(std::str::from_utf8(c).unwrap(), 2).unwrap())
        .collect();
    let now = crate::crypto::totp_at(&key, crate::value::now_ms() / 30_000);
    let r = s.ok("POST", "/auth/totp/confirm", me, Some(json!({ "ticket": v["ticket"], "code": now }))).await;
    let recovery = r["recovery"][0].as_str().unwrap().to_string();

    let login = json!({ "email": "mia@x.de", "password": "long enough" });
    let v = s.ok("POST", "/auth/sign-in", As::Visitor, Some(login.clone())).await;
    assert!(v.get("token").is_none() && v["methods"][0] == "totp");
    let (st, _) = s.send("POST", "/auth/mfa", As::Visitor, Some(json!({ "mfa": v["mfa"], "code": now }))).await;
    assert_eq!(st, 401, "the code that turned it on is used up");
    let v2 = s.ok("POST", "/auth/mfa", As::Visitor, Some(json!({ "mfa": v["mfa"], "code": recovery }))).await;
    assert!(v2["token"].is_string());
    let v = s.ok("POST", "/auth/sign-in", As::Visitor, Some(login)).await;
    assert_eq!(
        s.send("POST", "/auth/mfa", As::Visitor, Some(json!({ "mfa": v["mfa"], "code": recovery }))).await.0,
        401
    );
    assert_eq!(
        s.send("POST", "/auth/sudo", me, Some(json!({ "password": "long enough" }))).await.0,
        401,
        "a password alone is not enough"
    );
});

both!(passkeys, s, {
    let (_, t) = s.person("pia", "user", "red").await;
    let mut key = crate::passkey::tests::SoftKey::new();
    let host = "127.0.0.1";
    let o = s.ok("POST", "/auth/passkeys/options", As::Token(&t), Some(json!({}))).await;
    let a = key.create(host, &s.url, o["challenge"].as_str().unwrap());
    s.ok("POST", "/auth/passkeys/add", As::Token(&t), Some(a.clone())).await;
    assert_eq!(s.send("POST", "/auth/passkeys/add", As::Token(&t), Some(a)).await.0, 410, "a challenge works once");
    let o = s.ok("POST", "/auth/passkey/options", As::Visitor, Some(json!({}))).await;
    let q = o["challenge"].as_str().unwrap();
    let evil = key.get(host, "https://evil.test", q);
    assert_eq!(s.send("POST", "/auth/passkey", As::Visitor, Some(evil)).await.0, 401);
    let v = s.ok("POST", "/auth/passkey", As::Visitor, Some(key.get(host, &s.url, q))).await;
    assert_eq!(v["user"]["email"], "pia@x.de");
    let o = s.ok("POST", "/auth/passkey/options", As::Visitor, Some(json!({}))).await;
    key.counter = 0;
    let old = key.get(host, &s.url, o["challenge"].as_str().unwrap());
    assert_eq!(s.send("POST", "/auth/passkey", As::Visitor, Some(old)).await.0, 401, "a copy counts back");
});

both!(outside_identity, s, {
    let jar = reqwest::Client::builder().redirect(reqwest::redirect::Policy::none()).build().unwrap();
    let go = |url: String, cookie: String| jar.get(url).header("cookie", cookie).send();
    let r = go(format!("{}/auth/oauth/test?to=https://evil.test", s.url), String::new()).await.unwrap();
    let cookie = r.headers()["set-cookie"].to_str().unwrap().split(';').next().unwrap().to_string();
    let form = r.headers()["location"].to_str().unwrap().to_string();
    let r = go(format!("{form}&email=owner%40x.de"), String::new()).await.unwrap();
    let back = r.headers()["location"].to_str().unwrap().to_string();
    assert_eq!(go(back.clone(), String::new()).await.unwrap().status(), 400, "another browser cannot finish it");
    let r = go(back, cookie).await.unwrap();
    assert_eq!(r.status(), 303);
    assert_eq!(r.headers()["location"], "/studio", "never to a strange site");
    let c = r.headers()["set-cookie"].to_str().unwrap().split(';').next().unwrap().to_string();
    let me: Value = go(format!("{}/auth/me", s.url), c.clone()).await.unwrap().json().await.unwrap();
    assert_eq!(me["user"]["email"], "owner@x.de");
    let post = |origin: Option<&str>| {
        let mut r = jar.post(format!("{}/auth/sign-out", s.url)).header("cookie", &c).json(&json!({}));
        if let Some(o) = origin {
            r = r.header("origin", o);
        }
        r.send()
    };
    assert_eq!(post(Some("https://evil.test")).await.unwrap().status(), 403);
    assert_eq!(post(None).await.unwrap().status(), 403);
    assert_eq!(post(Some(&s.url)).await.unwrap().status(), 204);
});

both!(files_of_a_person_have_a_quota, s, {
    let (_, anna) = s.person("anna", "user", "red").await;
    let (_, bob) = s.person("bob", "user", "red").await;
    let body = |fill: u8| vec![fill; 600 * 1024];
    let up = |t: &str, admin: bool, files: &[u8]| {
        let mut form = reqwest::multipart::Form::new();
        for fill in files {
            let body = body(*fill);
            form = form.part("file", reqwest::multipart::Part::bytes(body).file_name("a.bin"));
        }
        let mut r = s.http.post(format!("{}/files", s.url)).bearer_auth(t).multipart(form);
        if admin {
            r = r.header("x-velesdb-admin", "1");
        }
        async {
            let r = r.send().await.unwrap();
            (r.status().as_u16(), r.json::<Value>().await.unwrap())
        }
    };
    let kept = "select count(*) from _files";
    let stored = |fill: u8| crate::files::blob_key(&crate::crypto::sha(body(fill)));
    for bad in [json!(-1), json!(1_000_001)] {
        let (st, e) = s.send("PATCH", "/admin/settings", As::Admin, Some(json!({ "file_quota_mb": bad }))).await;
        assert!(st == 400 || st == 422, "{bad}: {e}");
    }
    s.ok("PATCH", "/admin/settings", As::Admin, Some(json!({ "file_quota_mb": 1 }))).await;

    let (st, e) = up(&anna, false, b"12").await;
    assert_eq!((st, &e["error"]["code"]), (413, &json!("quota")), "{e}");
    assert_eq!(s.count(kept).await, 0, "no row of a refused form stays");
    assert!(s.app.blobs.get(&stored(b'1')).await.unwrap().is_none(), "nor its content");
    let all =
        tokio::join!(up(&anna, false, b"a"), up(&anna, false, b"b"), up(&anna, false, b"c"), up(&anna, false, b"d"));
    let all = [all.0, all.1, all.2, all.3];
    assert_eq!(all.iter().filter(|r| r.0 == 201).count(), 1, "{all:?}");
    assert_eq!(s.count(kept).await, 1);
    let first = all.iter().find(|r| r.0 == 201).unwrap().1["data"][0]["id"].as_str().unwrap().to_string();

    assert_eq!(up(&bob, false, b"e").await.0, 201, "every person has their own room");
    assert_eq!(up(&s.owner, true, b"fg").await.0, 201, "the studio is not limited");
    let k = s.ok("POST", "/admin/keys", As::Admin, Some(json!({ "name": "k", "can": ["files:write"] }))).await;
    assert_eq!(up(k["key"].as_str().unwrap(), false, b"hi").await.0, 201, "nor is a key");

    s.ok("DELETE", &format!("/files/{first}"), As::Token(&anna), None).await;
    assert_eq!(up(&anna, false, b"j").await.0, 201, "a deleted file frees its room");
    s.ok("PATCH", "/admin/settings", As::Admin, Some(json!({ "file_quota_mb": 0 }))).await;
    assert_eq!(up(&anna, false, b"kl").await.0, 201, "0 is no limit");
    let (st, two) = up(&bob, false, b"op").await;
    assert_eq!(st, 201, "{two}");
    for (f, fill) in two["data"].as_array().unwrap().iter().zip(*b"op") {
        let at = format!("{}/files/{}", s.url, f["id"].as_str().unwrap());
        let r = s.http.get(at).bearer_auth(&bob).send().await.unwrap();
        assert!(r.bytes().await.unwrap() == body(fill), "each file of a form keeps its own content");
    }
    s.ok("PATCH", "/admin/settings", As::Admin, Some(json!({ "file_limit_mb": 1 }))).await;
    let rows = s.count(kept).await;
    // Over by one byte: the server cuts a longer body off, and the client may see only that.
    let parts = [vec![b'm'; 10], vec![b'n'; 1024 * 1024 + 1]].into_iter();
    let form = parts.fold(reqwest::multipart::Form::new(), |f, b| {
        f.part("file", reqwest::multipart::Part::bytes(b).file_name("a.bin"))
    });
    let r = s.http.post(format!("{}/files", s.url)).bearer_auth(&anna).multipart(form).send().await.unwrap();
    assert_eq!(r.status(), 413);
    assert_eq!(s.count(kept).await, rows, "nor does a file beside one that is too large");
});

/// A request of the TUS protocol: status, headers and body.
async fn tus(
    s: &Server,
    method: &str,
    path: &str,
    token: &str,
    headers: &[(&str, &str)],
    body: Vec<u8>,
) -> (u16, reqwest::header::HeaderMap) {
    let url = if path.starts_with("http") { path.to_string() } else { format!("{}{path}", s.url) };
    let mut r = s.http.request(method.parse().unwrap(), url).bearer_auth(token).header("tus-resumable", "1.0.0");
    if method == "PATCH" {
        r = r.header("content-type", "application/offset+octet-stream");
    }
    for (k, v) in headers {
        r = r.header(*k, *v);
    }
    let r = r.body(body).send().await.unwrap();
    (r.status().as_u16(), r.headers().clone())
}

/// Begins an upload and gives its address.
async fn begin(s: &Server, token: &str, length: usize) -> String {
    let h = [("upload-length", &*length.to_string()), ("upload-metadata", "filename YmlnLmJpbg==")];
    let (st, h) = tus(s, "POST", "/files/tus", token, &h, vec![]).await;
    assert_eq!(st, 201);
    h["location"].to_str().unwrap().to_string()
}

async fn offset(s: &Server, at: &str, token: &str) -> usize {
    let (st, h) = tus(s, "HEAD", at, token, &[], vec![]).await;
    assert_eq!(st, 200);
    h["upload-offset"].to_str().unwrap().parse().unwrap()
}

/// Sends the head of a `PATCH` and a part of its body, then drops the connection.
async fn break_off(s: &Server, at: &str, token: &str, from: usize, promised: usize, sent: &[u8]) {
    use tokio::io::AsyncWriteExt;
    let host = s.url.strip_prefix("http://").unwrap();
    let path = at.strip_prefix(&s.url).unwrap();
    let mut socket = tokio::net::TcpStream::connect(host).await.unwrap();
    let head = format!(
        "PATCH {path} HTTP/1.1\r\nhost: {host}\r\nauthorization: Bearer {token}\r\ntus-resumable: 1.0.0\r\n\
         content-type: application/offset+octet-stream\r\nupload-offset: {from}\r\ncontent-length: {promised}\r\n\r\n"
    );
    socket.write_all(head.as_bytes()).await.unwrap();
    socket.write_all(sent).await.unwrap();
    socket.shutdown().await.unwrap();
}

both!(uploads_go_on_after_a_break, s, {
    let (anna, a) = s.person("anna", "user", "red").await;
    let (_, b) = s.person("bob", "user", "red").await;
    let body: Vec<u8> = (0..3_000_000u32).map(|i| (i % 251) as u8).collect();

    let at = begin(&s, &a, body.len()).await;
    assert_eq!(offset(&s, &at, &a).await, 0);
    let first = tus(&s, "PATCH", &at, &a, &[("upload-offset", "0")], body[..1_000_000].to_vec()).await;
    assert_eq!((first.0, &first.1["upload-offset"]), (204, &"1000000".parse().unwrap()));
    break_off(&s, &at, &a, 1_000_000, 1_000_000, &body[1_000_000..1_500_000]).await;
    let mut got = 0;
    for _ in 0..100 {
        got = offset(&s, &at, &a).await;
        if got == 1_500_000 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert_eq!(got, 1_500_000, "what arrived before the break stays");
    let early = tus(&s, "PATCH", &at, &a, &[("upload-offset", "1000000")], vec![1; 10]).await;
    assert_eq!(early.0, 409);

    for (method, headers) in [("HEAD", vec![]), ("PATCH", vec![("upload-offset", "1500000")]), ("DELETE", vec![])] {
        assert_eq!(tus(&s, method, &at, &b, &headers, vec![]).await.0, 404, "{method} of somebody else");
        assert_eq!(tus(&s, method, &at, "", &headers, vec![]).await.0, 401, "{method} of a visitor");
    }
    let r = s.http.head(&at).bearer_auth(&a).send().await.unwrap();
    assert_eq!((r.status().as_u16(), &r.headers()["tus-version"]), (412, &"1.0.0".parse().unwrap()));
    let r = s.http.patch(&at).bearer_auth(&a).header("tus-resumable", "1.0.0").header("upload-offset", "1500000");
    assert_eq!(r.body("x").send().await.unwrap().status(), 415);
    let small = begin(&s, &a, 10).await;
    assert_eq!(tus(&s, "PATCH", &small, &a, &[("upload-offset", "0")], vec![0; 11]).await.0, 413);
    assert_eq!(offset(&s, &small, &a).await, 0, "a request longer than announced leaves nothing");

    let from = offset(&s, &at, &a).await;
    let last = tus(&s, "PATCH", &at, &a, &[("upload-offset", &from.to_string())], body[from..].to_vec()).await;
    assert_eq!((last.0, &last.1["upload-offset"]), (204, &"3000000".parse().unwrap()));
    assert_eq!(offset(&s, &at, &a).await, 3_000_000, "a lost last answer is told again");
    let id = at.rsplit('/').next().unwrap();
    let r = s.http.get(format!("{}/files/{id}", s.url)).bearer_auth(&a).send().await.unwrap();
    assert!(r.headers()["content-disposition"].to_str().unwrap().ends_with("big.bin"));
    assert!(r.bytes().await.unwrap() == body, "byte for byte");
    assert_eq!(s.send("GET", &format!("/files/{id}"), As::Token(&b), None).await.0, 404);
    let v = s.ok("POST", "/api/visits", As::Admin, Some(json!({ "title": "v", "assignee": anna }))).await;
    s.ok("POST", "/api/photos", As::Token(&a), Some(json!({ "visit": v["id"], "file": [id] }))).await;

    let jpeg = b"\xff\xd8\xff\xe1\x00\x0fExif\0\0SECRET!\xff\xda\x00\x02px";
    let at = begin(&s, &a, jpeg.len()).await;
    tus(&s, "PATCH", &at, &a, &[("upload-offset", "0")], jpeg[..9].to_vec()).await;
    tus(&s, "PATCH", &at, &a, &[("upload-offset", "9")], jpeg[9..].to_vec()).await;
    let url = format!("{}/files/{}", s.url, at.rsplit('/').next().unwrap());
    let r = s.http.get(url).bearer_auth(&a).send().await.unwrap();
    assert_eq!(r.headers()["content-type"], "image/jpeg");
    assert!(!r.bytes().await.unwrap().windows(6).any(|w| w == b"SECRET"));
    let (_, h) = tus(&s, "HEAD", &at, &a, &[], vec![]).await;
    let announced: reqwest::header::HeaderValue = jpeg.len().into();
    assert_eq!((&h["upload-length"], &h["upload-offset"]), (&announced, &announced), "not the size without EXIF");
    assert_eq!(h["upload-metadata"], "filename YmlnLmJpbg==");

    let at = begin(&s, &a, 0).await;
    assert_eq!(s.send("GET", &at.replace("/tus", "").replace(&s.url, ""), As::Token(&a), None).await.0, 200);
    let at = begin(&s, &a, 10).await;
    assert_eq!(tus(&s, "DELETE", &at, &a, &[], vec![]).await.0, 204);
    assert_eq!(tus(&s, "HEAD", &at, &a, &[], vec![]).await.0, 404);

    let k = s.ok("POST", "/admin/keys", As::Admin, Some(json!({ "name": "k", "can": ["files:write"] }))).await;
    let key = k["key"].as_str().unwrap();
    let k = s.ok("POST", "/admin/keys", As::Admin, Some(json!({ "name": "l", "can": ["files:write"] }))).await;
    let other = k["key"].as_str().unwrap();
    let at = begin(&s, key, 3).await;
    assert_eq!(tus(&s, "HEAD", &at, &a, &[], vec![]).await.0, 404);
    assert_eq!(tus(&s, "PATCH", &at, key, &[("upload-offset", "0")], b"abc".to_vec()).await.0, 204);
    assert_eq!(offset(&s, &at, key).await, 3);
    assert_eq!(tus(&s, "HEAD", &at, other, &[], vec![]).await.0, 404, "a finished upload of another key");

    let over = |m: &'static str| [("x-http-method-override", m), ("upload-offset", "0")];
    let at = begin(&s, &a, 3).await;
    let r = s
        .http
        .post(&at)
        .bearer_auth(&a)
        .header("tus-resumable", "1.0.0")
        .header("content-type", "application/offset+octet-stream");
    let r = r.header("x-http-method-override", "PATCH").header("upload-offset", "0").body("abc").send().await.unwrap();
    assert_eq!(r.status(), 204);
    assert_eq!(tus(&s, "DELETE", &at, &a, &[], vec![]).await.0, 409, "it is a file now");
    s.ok("DELETE", &at.replace("/tus", "").replace(&s.url, ""), As::Token(&a), None).await;
    assert_eq!(tus(&s, "HEAD", &at, &a, &[], vec![]).await.0, 404, "the file is deleted");
    let at = begin(&s, &a, 3).await;
    assert_eq!(tus(&s, "POST", &at, &a, &over("DELETE"), vec![]).await.0, 204);
    assert_eq!(tus(&s, "HEAD", &at, &a, &[], vec![]).await.0, 404);
});

both!(an_upload_is_complete_only_with_its_file, s, {
    let (_, a) = s.person("anna", "user", "red").await;
    let set = |v: Value| s.ok("PATCH", "/admin/settings", As::Admin, Some(v));
    let body = vec![7; 2 * 1024 * 1024];
    let at = begin(&s, &a, body.len()).await;
    let file = at.replace("/tus", "").replace(&s.url, "");
    set(json!({ "file_limit_mb": 1 })).await;
    assert_eq!(tus(&s, "PATCH", &at, &a, &[("upload-offset", "0")], body.clone()).await.0, 413);
    assert_eq!(tus(&s, "HEAD", &at, &a, &[], vec![]).await.0, 413, "all bytes came, but there is no file");
    assert_eq!(s.send("GET", &file, As::Token(&a), None).await.0, 404);
    set(json!({ "file_limit_mb": 50, "read_only": true })).await;
    assert_eq!(tus(&s, "HEAD", &at, &a, &[], vec![]).await.0, 503);
    set(json!({ "read_only": false, "file_quota_mb": 3 })).await;
    let ask = || tus(&s, "HEAD", &at, &a, &[], vec![]);
    let all = tokio::join!(ask(), ask(), ask(), ask());
    for r in [all.0, all.1, all.2, all.3] {
        assert_eq!(r.0, 200, "the file is made once and counted once");
    }
    assert_eq!(s.count("select count(*) from _files").await, 1);
    assert_eq!(s.send("GET", &file, As::Token(&a), None).await.0, 200);

    // Its row went while the file was being made: nothing of it stays.
    let mut form = crate::files::Form::new(&s.app).unwrap();
    form.add(&s.app, "f.txt", b"of a gone upload".to_vec()).await.unwrap();
    assert!(form.save(&s.app, None, false, Some("gone")).await.unwrap().is_empty());
    let key = crate::files::blob_key(&crate::crypto::sha(b"of a gone upload"));
    assert!(s.app.blobs.get(&key).await.unwrap().is_none());
    assert_eq!(s.count("select count(*) from _files").await, 1);
});

both!(unfinished_uploads_are_limited_and_forgotten, s, {
    let (anna, a) = s.person("anna", "user", "red").await;
    let (_, b) = s.person("bob", "user", "red").await;
    let mb = 1024 * 1024;
    s.ok("PATCH", "/admin/settings", As::Admin, Some(json!({ "file_limit_mb": 1, "file_quota_mb": 1 }))).await;
    let create = |token: &str, length: usize| {
        let length = length.to_string();
        let token = token.to_string();
        let s = &s;
        async move { tus(s, "POST", "/files/tus", &token, &[("upload-length", &length)], vec![]).await.0 }
    };
    assert_eq!(create(&a, mb + 1).await, 413);
    let first = begin(&s, &a, 700 * 1024).await;
    assert_eq!(create(&a, 700 * 1024).await, 413, "an unfinished upload holds its room");
    let form = reqwest::multipart::Form::new()
        .part("file", reqwest::multipart::Part::bytes(vec![1; 700 * 1024]).file_name("a.bin"));
    let r = s.http.post(format!("{}/files", s.url)).bearer_auth(&a).multipart(form).send().await.unwrap();
    assert_eq!(r.status(), 413, "from a form too");
    let body = vec![7; 700 * 1024];
    assert_eq!(tus(&s, "PATCH", &first, &a, &[("upload-offset", "0")], body).await.0, 204, "but not against itself");

    let theirs = begin(&s, &b, 10).await;
    let part = s.app.config.data.join("uploads").join(theirs.rsplit('/').next().unwrap());
    let stray = s.app.config.data.join("uploads").join("stray");
    std::fs::write(&stray, "x").unwrap();
    crate::tus::sweep(&s.app).await.unwrap();
    assert!(part.exists() && !stray.exists());
    let sql = json!({ "sql": "select * from _uploads", "write": false });
    assert_eq!(s.send("POST", "/admin/sql", As::Admin, Some(sql)).await.0, 422, "closed to SQL of the studio");
    let other = begin(&s, &a, 10).await;
    s.ok("DELETE", &format!("/admin/people/{anna}"), As::Admin, None).await;
    let left = format!("select count(*) from _uploads where id = '{}'", other.rsplit('/').next().unwrap());
    assert_eq!(s.count(&left).await, 0, "gone with the person");

    s.app.db.admin("update _uploads set created_at = created_at - 90000000", &[]).await.unwrap();
    crate::tus::sweep(&s.app).await.unwrap();
    assert_eq!(tus(&s, "HEAD", &theirs, &b, &[], vec![]).await.0, 404);
    assert!(!part.exists(), "a day old");
});

both!(uploads_from_a_browser, s, {
    s.ok("PATCH", "/admin/settings", As::Admin, Some(json!({ "origins": ["https://app.example.com"] }))).await;
    let ask = s.http.request(reqwest::Method::OPTIONS, format!("{}/files/tus", s.url));
    let r = ask.header("origin", "https://app.example.com").send().await.unwrap();
    let h = r.headers();
    assert_eq!((r.status().as_u16(), &h["tus-version"]), (204, &"1.0.0".parse().unwrap()));
    assert_eq!(h["tus-extension"], "creation,termination");
    let listed = |name: &str| h[name].to_str().unwrap().to_string();
    for header in ["tus-resumable", "upload-length", "upload-metadata", "upload-offset"] {
        assert!(listed("access-control-allow-headers").contains(header), "{header}");
    }
    for header in ["location", "upload-offset", "upload-length"] {
        assert!(listed("access-control-expose-headers").contains(header), "{header}");
    }
});

both!(files_follow_their_row, s, {
    let (anna, a) = s.person("anna", "user", "red").await;
    let (_, b) = s.person("bob", "user", "red").await;
    let up = |t: String, body: &'static [u8]| {
        let form =
            reqwest::multipart::Form::new().part("file", reqwest::multipart::Part::bytes(body).file_name("a.html"));
        s.http.post(format!("{}/files", s.url)).bearer_auth(t).multipart(form).send()
    };
    let f: Value = up(a.clone(), b"<script>alert(1)</script>").await.unwrap().json().await.unwrap();
    let id = f["data"][0]["id"].as_str().unwrap().to_string();
    let at = format!("/files/{id}");
    assert_eq!(s.send("GET", &at, As::Token(&b), None).await.0, 404);
    let r = s.http.get(format!("{}{at}", s.url)).bearer_auth(&a).send().await.unwrap();
    assert!(r.headers()["content-type"].to_str().unwrap().starts_with("text/plain"));
    assert!(r.headers()["content-disposition"].to_str().unwrap().starts_with("attachment"));

    let v = s.ok("POST", "/api/visits", As::Admin, Some(json!({ "title": "v", "assignee": anna }))).await;
    let g: Value = up(b.clone(), b"of bob").await.unwrap().json().await.unwrap();
    let steal = json!({ "visit": v["id"], "file": [g["data"][0]["id"]] });
    assert_eq!(s.send("POST", "/api/photos", As::Token(&a), Some(steal)).await.0, 422, "a file of somebody else");
    let p = s.ok("POST", "/api/photos", As::Token(&a), Some(json!({ "visit": v["id"], "file": [id] }))).await;
    assert_eq!(p["file"], json!([id]));
    assert_eq!(s.send("DELETE", &at, As::Token(&a), None).await.0, 409);
    s.ok("PATCH", &format!("/api/visits/{}", v["id"].as_str().unwrap()), As::Admin, Some(json!({ "assignee": null })))
        .await;
    assert_eq!(s.send("GET", &at, As::Token(&a), None).await.0, 404, "the row closed, so did its file");
    let l = s.ok("POST", &format!("{at}/link"), As::Admin, Some(json!({ "minutes": 5 }))).await;
    let url = l["url"].as_str().unwrap();
    assert_eq!(s.http.get(url).send().await.unwrap().status(), 200);
    assert_eq!(s.http.get(url.replace("until=", "until=9")).send().await.unwrap().status(), 410);

    s.ok("POST", "/admin/schema/apply", As::Admin, Some(with_options(&s, "photos", json!({ "trash": 7 })))).await;
    s.ok("DELETE", &format!("/api/photos/{}", p["id"].as_str().unwrap()), As::Admin, None).await;
    assert_eq!(s.http.get(url).send().await.unwrap().status(), 410, "the row is in the trash");
    let l = s.ok("GET", "/admin/history?table=photos&trash=true", As::Admin, None).await;
    s.ok("POST", &format!("/admin/history/{}/restore", l["data"][0]["id"]), As::Admin, None).await;
    assert_eq!(s.http.get(url).send().await.unwrap().status(), 200, "it came back with its file");
    s.ok("DELETE", &format!("/api/photos/{}", p["id"].as_str().unwrap()), As::Admin, None).await;
    let mut again = json!({ "id": p["id"], "visit": v["id"] });
    s.ok("POST", "/api/photos", As::Admin, Some(again.clone())).await;
    assert_eq!(s.http.get(url).send().await.unwrap().status(), 410);
    let path = format!("/api/photos/{}", p["id"].as_str().unwrap());
    s.ok("PATCH", &path, As::Admin, Some(json!({ "file": [] }))).await;
    assert_eq!(s.http.get(url).send().await.unwrap().status(), 410);
    assert_eq!(s.send("PATCH", &path, As::Admin, Some(json!({ "file": [id] }))).await.0, 422);
    s.ok("DELETE", &path, As::Admin, None).await;
    again["file"] = json!([id]);
    assert_eq!(s.send("POST", "/api/photos", As::Admin, Some(again.clone())).await.0, 422);

    let h: Value = up(a.clone(), b"new").await.unwrap().json().await.unwrap();
    again["file"] = json!([h["data"][0]["id"]]);
    s.ok("POST", "/api/photos", As::Admin, Some(again)).await;
    let tied = "select count(*) from _files where table_name = 'photos'";
    crate::history::sweep(&s.app).await.unwrap();
    assert_eq!(s.count(tied).await, 2, "the trash still holds the old file");
    s.app.db.admin("update _history set at = at - 864000000 where table_name = 'photos'", &[]).await.unwrap();
    crate::history::sweep(&s.app).await.unwrap();
    assert_eq!(s.count(tied).await, 1, "the row that came after does not");
    assert_eq!(s.send("GET", &at, As::Admin, None).await.0, 404);
    crate::files::sweep(&s.app).await.unwrap();
    assert_eq!(s.count(&format!("select count(*) from _files where id = '{id}'")).await, 0);
    let new = h["data"][0]["id"].as_str().unwrap();
    assert_eq!(s.send("GET", &format!("/files/{new}"), As::Admin, None).await.0, 200);
    let options = with_options(&s, "photos", json!({ "trash": 7, "history": 7 }));
    s.ok("POST", "/admin/schema/apply", As::Admin, Some(options)).await;
    let w = s.ok("POST", "/api/visits", As::Admin, Some(json!({ "title": "w" }))).await;
    s.ok("PATCH", &path, As::Admin, Some(json!({ "file": [], "visit": w["id"] }))).await;
    s.ok("DELETE", &format!("/files/{new}"), As::Admin, None).await;
    let l = s.ok("GET", "/admin/history?table=photos", As::Admin, None).await;
    let back = v["id"].clone();
    let v = s.ok("POST", &format!("/admin/history/{}/restore", l["data"][0]["id"]), As::Admin, None).await;
    assert_eq!(v["visit"], back);
    assert_eq!(v["file"], json!([]), "a deleted file does not stop the row");
});

both!(live_changes, s, {
    let (anna, a) = s.person("anna", "user", "red").await;
    let (_, b) = s.person("bob", "user", "red").await;
    let sub = crate::services::urlencode(r#"[{"table":"visits"}]"#);
    let open = |t: String| s.http.get(format!("{}/events?sub={sub}&channels=room:1", s.url)).bearer_auth(t).send();
    let (mut ra, mut rb) = (open(a.clone()).await.unwrap(), open(b.clone()).await.unwrap());
    async fn until(r: &mut reqwest::Response, want: &str) -> String {
        let mut all = String::new();
        let wait = tokio::time::timeout(std::time::Duration::from_secs(20), async {
            while !all.contains(want) {
                all += &String::from_utf8_lossy(&r.chunk().await.unwrap().unwrap());
            }
        });
        let ok = wait.await.is_ok();
        assert!(ok, "waited for {want}, got {all}");
        all
    }
    until(&mut ra, "ready").await;
    until(&mut rb, "ready").await;
    let v = s
        .ok("POST", "/api/visits", As::Admin, Some(json!({ "title": "live one", "assignee": anna, "note": "hush" })))
        .await;
    let got = until(&mut ra, "live one").await;
    assert!(!got.contains("hush"));
    s.ok("PATCH", &format!("/api/visits/{}", v["id"].as_str().unwrap()), As::Admin, Some(json!({ "assignee": null })))
        .await;
    until(&mut ra, r#""action":"delete""#).await;
    assert_eq!(s.send("POST", "/channels/room:1", As::Token(&b), Some(json!("hi"))).await.0, 403);
    s.ok("POST", "/channels/room:1", As::Admin, Some(json!("the end"))).await;
    let got = until(&mut rb, "the end").await;
    assert!(!got.contains("live one"), "{got}");
});

both!(schema_changes, s, {
    s.ok("POST", "/api/visits", As::Admin, Some(json!({ "title": "7", "price": "2.50", "code": "x" }))).await;
    let step = |f: &dyn Fn(&mut Schema)| {
        let mut n = (*s.app.schema()).clone();
        f(&mut n);
        json!({ "schema": n })
    };
    let field = |t: &str| toml::from_str::<crate::schema::Field>(t).unwrap();
    let bad = step(&|n| n.tables.get_mut("visits").unwrap().fields["code"] = field("type = 'int'"));
    let (st, e) = s.send("POST", "/admin/schema/apply", As::Admin, Some(bad)).await;
    assert_eq!((st, code(&e)), (422, "migration"), "{e}");
    assert_eq!(s.titles("code == 'x' && price == 2.5", As::Admin).await, ["7"], "nothing changed");

    let mut b = step(&|n| {
        let v = n.tables.get_mut("visits").unwrap();
        v.fields["title"] = field("type = 'int'\nrequired = true");
        v.fields["price"] = field("type = 'text'");
        v.fields.shift_remove("code");
        v.fields.shift_remove("hours");
        v.fields.insert("spent".into(), field("type = 'float'"));
        v.fields.insert("rank".into(), field("type = 'int'\nrequired = true\ndefault = 3"));
    });
    b["rename_field"] = json!([{ "table": "visits", "from": "hours", "to": "spent" }]);
    let c = s.ok("POST", "/admin/schema/check", As::Admin, Some(b.clone())).await;
    assert!(c.get("error").is_none() && c["took_ms"].is_number(), "{c:#}");
    assert!(s.app.schema().tables["visits"].fields.contains_key("code"), "a check changes nothing");
    let r = s.ok("POST", "/admin/schema/apply", As::Admin, Some(b)).await;
    assert!(r["backup"].is_string(), "a backup before data is dropped");
    let (_, v) = s.get("visits", &[("select", "title,price,rank")], As::Admin).await;
    assert_eq!(v["data"], json!([{ "title": 7, "price": "2.50", "rank": 3 }]));

    s.undo().await;
    let (_, v) = s.get("visits", &[("select", "title,price,code")], As::Admin).await;
    assert_eq!(v["data"], json!([{ "title": "7", "price": "2.50", "code": null }]));

    let open = step(&|n| n.tables.get_mut("visits").unwrap().rules.read = Some("true".into()));
    let (st, e) = s.send("POST", "/admin/schema/apply", As::Admin, Some(open.clone())).await;
    assert_eq!((st, code(&e)), (422, "reason"));
    assert_eq!(s.get("visits", &[], As::Visitor).await.1["data"], json!([]));
    let mut open = open;
    open["reason"] = "a public list".into();
    s.ok("POST", "/admin/schema/apply", As::Admin, Some(open)).await;
    assert_eq!(s.get("visits", &[], As::Visitor).await.1["data"].as_array().unwrap().len(), 1);

    s.ok("POST", "/admin/changes", As::Admin, Some(json!({ "name": "one" }))).await;
    s.ok("POST", "/admin/changes", As::Admin, Some(json!({ "name": "two" }))).await;
    let b = step(&|n| n.tables.get_mut("customers").unwrap().fields["name"].max = Some(10.0));
    s.ok("PUT", "/admin/changes/one", As::Admin, Some(b)).await;
    let b = step(&|n| n.tables.get_mut("customers").unwrap().fields["name"].max = Some(20.0));
    s.ok("PUT", "/admin/changes/two", As::Admin, Some(b)).await;
    s.ok("POST", "/admin/changes/one/apply", As::Admin, Some(json!({}))).await;
    let (st, e) = s.send("POST", "/admin/changes/two/apply", As::Admin, Some(json!({}))).await;
    assert_eq!((st, code(&e)), (409, "conflict"));
    assert!(e["error"]["fields"].get("customers.name").is_some());
});

both!(a_backup_restores, s, {
    let (anna, _) = s.person("anna", "user", "red").await;
    s.ok(
        "POST",
        "/api/visits",
        As::Admin,
        Some(json!({ "title": "kept", "price": "1.10", "assignee": anna, "place": [1, 2], "tags": ["a"] })),
    )
    .await;
    let mut form = crate::files::Form::new(&s.app).unwrap();
    form.add(&s.app, "f.txt", b"file body".to_vec()).await.unwrap();
    form.save(&s.app, Some(&anna), true, None).await.unwrap();
    let name = s.ok("POST", "/admin/backups", As::Admin, Some(json!({}))).await["name"].as_str().unwrap().to_string();
    let c = s.ok("POST", &format!("/admin/backups/{name}/check"), As::Admin, Some(json!({}))).await;
    assert_eq!((&c["rows"]["visits"], &c["files"]), (&json!(1), &json!(1)));

    let store = s.app.backups.as_ref();
    let key = backup::key(&s.app);
    let raw = store.get(&format!("{name}/part-00000")).await.unwrap().unwrap();
    assert!(!raw.windows(4).any(|w| w == b"kept"), "nothing readable leaves the server");
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("new");
    let db = data.join("n.db").to_str().unwrap().to_string();
    assert!(backup::restore(store, &name, &[1; 32], &db, &data).await.is_err());
    backup::restore(store, &name, &key, &db, &data).await.unwrap();
    let config = Config {
        database: db,
        data,
        public_url: "http://x".into(),
        test_services: false,
        trust_proxy: false,
        panel: None,
    };
    let copy = App::open(config).await.unwrap();
    let schema = copy.schema();
    assert_eq!(*schema, *s.app.schema());
    let l = copy.scope(&schema, None).list("visits", &Default::default()).await.unwrap();
    let (_, was) = s.get("visits", &[], As::Admin).await;
    assert_eq!(l["data"], was["data"]);
    let e = crate::auth::sign_in(&copy, "anna@x.de", "long enough".into(), &Default::default()).await;
    assert!(e.is_ok(), "people sign in with the same password");
});

/// A function that echoes what the server answers to the request written in its memory.
fn asking(json: &str) -> String {
    let text = json.replace('"', "\\\"");
    let wat = format!(
        r#"(module (import "velesdb" "call" (func $call (param i32 i32) (result i64)))
           (memory (export "memory") 4) (global $top (mut i32) (i32.const 65536)) (data (i32.const 16) "{text}")
           (func (export "alloc") (param $n i32) (result i32) (local $at i32)
             (local.set $at (global.get $top)) (global.set $top (i32.add (global.get $top) (local.get $n))) (local.get $at))
           (func (export "handle") (param i32 i32) (result i64) (call $call (i32.const 16) (i32.const {}))))"#,
        json.len()
    );
    crate::crypto::b64(&wat::parse_str(wat).unwrap())
}

both!(functions_do_only_what_they_may, s, {
    let put = |name: &'static str, wasm: String, can: Value| {
        let s = &s;
        async move {
            s.ok(
                "PUT",
                &format!("/admin/functions/{name}"),
                As::Admin,
                Some(json!({ "wasm": wasm, "config": { "http": "anyone", "can": can } })),
            )
            .await
        }
    };
    let make = r#"{"do":"create","table":"visits","row":{"title":"by wasm"}}"#;
    put("maker", asking(make), json!(["visits:write"])).await;
    let r = s.ok("POST", "/fn/maker", As::Visitor, Some(json!({}))).await;
    assert!(r["ok"]["id"].is_string() && r["ok"]["title"].is_null(), "who may only write learns the id: {r}");
    put("maker", asking(make), json!(["visits:read"])).await;
    let r = s.ok("POST", "/fn/maker", As::Visitor, Some(json!({}))).await;
    assert_eq!(r["error"]["code"], "forbidden");
    assert_eq!(s.titles("title == 'by wasm'", As::Admin).await.len(), 1);
    put("maker", String::new(), json!(["visits:read", "visits:write"])).await;
    let r = s.ok("POST", "/fn/maker", As::Visitor, Some(json!({}))).await;
    assert_eq!(r["ok"]["title"], "by wasm", "settings change without the module: {r}");
    let none = Some(json!({ "config": {} }));
    assert_eq!(s.send("PUT", "/admin/functions/nothing", As::Admin, none).await.0, 422);
    let forever = r#"(module (memory (export "memory") 1) (func (export "alloc") (param i32) (result i32) (i32.const 0))
        (func (export "handle") (param i32 i32) (result i64) (loop (br 0)) (i64.const 0)))"#;
    put("forever", crate::crypto::b64(&wat::parse_str(forever).unwrap()), json!([])).await;
    assert_eq!(s.send("POST", "/fn/forever", As::Visitor, Some(json!({}))).await.0, 502);
});

both!(keys_and_studio_roles, s, {
    let k = s.ok("POST", "/admin/keys", As::Admin, Some(json!({ "name": "ci", "can": ["visits:read"] }))).await;
    let key = k["key"].as_str().unwrap().to_string();
    assert_eq!(s.get("visits", &[], As::Token(&key)).await.0, 200);
    assert_eq!(s.get("customers", &[], As::Token(&key)).await.0, 403);
    assert_eq!(s.send("POST", "/api/visits", As::Token(&key), Some(json!({ "title": "x" }))).await.0, 403);
    assert_eq!(s.send("GET", "/admin/schema", As::Token(&key), None).await.0, 403);
    s.ok("DELETE", &format!("/admin/keys/{}", k["id"].as_str().unwrap()), As::Admin, None).await;
    assert_eq!(s.get("visits", &[], As::Token(&key)).await.0, 401);

    let (id, t) = s.person("view", "user", "red").await;
    s.ok("PUT", &format!("/admin/team/{id}"), As::Admin, Some(json!({ "role": "viewer" }))).await;
    let call = |m: &'static str, p: &'static str| {
        let r =
            s.http.request(m.parse().unwrap(), format!("{}{p}", s.url)).bearer_auth(&t).header("x-velesdb-admin", "1");
        async move { r.json(&json!({})).send().await.unwrap().status().as_u16() }
    };
    assert_eq!(call("GET", "/admin/overview").await, 200);
    assert_eq!(call("POST", "/admin/backups").await, 403);
    assert_eq!(call("DELETE", "/api/visits?filter=true").await, 403);
    let owner = s.ok("GET", "/auth/me", As::Admin, None).await["user"]["id"].as_str().unwrap().to_string();
    assert_eq!(s.send("DELETE", &format!("/admin/team/{owner}"), As::Admin, None).await.0, 409, "the last owner stays");

    let (anna, _) = s.person("anna", "user", "red").await;
    s.ok("POST", "/api/visits", As::Admin, Some(json!({ "title": "of anna", "assignee": anna }))).await;
    let r = s
        .http
        .get(format!("{}/api/visits", s.url))
        .bearer_auth(&s.owner)
        .header("x-velesdb-as", &anna)
        .send()
        .await
        .unwrap();
    assert_eq!(r.json::<Value>().await.unwrap()["data"].as_array().unwrap().len(), 1);
    let v = s.ok("POST", &format!("/admin/people/{anna}/enter"), As::Admin, Some(json!({ "reason": "help" }))).await;
    let inside = v["token"].as_str().unwrap().to_string();
    assert_eq!(s.send("DELETE", "/auth/me", As::Token(&inside), None).await.0, 403, "no sudo as somebody else");
});

both!(webhooks_and_failed_letters, s, {
    let h = s
        .ok(
            "POST",
            "/admin/webhooks",
            As::Admin,
            Some(json!({ "url": "https://hook.test/x", "events": ["visits.insert"] })),
        )
        .await;
    s.ok("POST", "/api/visits", As::Admin, Some(json!({ "title": "hooked", "price": "1.10" }))).await;
    let mut got = Value::Null;
    for _ in 0..100 {
        let v = s.ok("GET", "/admin/inbox?search=hook.test", As::Admin, None).await;
        got = v["data"][0].clone();
        if got["status"] == "sent" {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    let body: Value = serde_json::from_str(got["body"].as_str().unwrap()).unwrap();
    assert_eq!((&body["row"]["title"], &body["row"]["price"]), (&json!("hooked"), &json!("1.10")));
    let sig = got["html"].as_str().unwrap();
    let at: i64 = sig.strip_prefix("t=").unwrap().split(',').next().unwrap().parse().unwrap();
    assert_eq!(sig, crate::hooks::signature(h["secret"].as_str().unwrap(), at, got["body"].as_str().unwrap()));

    s.ok(
        "POST",
        "/admin/send",
        As::Admin,
        Some(json!({ "to": "never@x.de", "template": "alert", "params": { "title": "t", "text": "x" } })),
    )
    .await;
    assert_eq!(s.letter("never@x.de", "alert").await["status"], "failed");
    s.ok(
        "POST",
        "/admin/send",
        As::Admin,
        Some(json!({ "to": "never@x.de", "template": "alert", "params": { "title": "t", "text": "x" } })),
    )
    .await;
    assert_eq!(s.letter("never@x.de", "alert").await["status"], "suppressed");
    let (st, _) = s.send("POST", "/admin/send", As::Admin, Some(json!({ "to": "a@x.de", "template": "alert" }))).await;
    assert_eq!(st, 422, "a hole in a letter is an error");
});

both!(rule_tools, s, {
    let (anna, _) = s.person("anna", "user", "red").await;
    let v = s.ok("POST", "/api/visits", As::Admin, Some(json!({ "title": "v" }))).await;
    let x = s
        .ok(
            "POST",
            "/admin/rules/explain",
            As::Admin,
            Some(json!({ "table": "visits", "id": v["id"], "do": "read", "user": anna })),
        )
        .await;
    assert_ne!(x["value"], true);
    assert_eq!(x["parts"][1]["value"], false);
    let t = r#"
[[given]]
table = "visits"
row = { id = "00000000-0000-7000-8000-000000000001", title = "g" }
[[test]]
name = "stranger"
as = { id = "u2" }
do = "update"
table = "visits"
record = { assignee = "u1" }
next = { title = "x" }
allow = false
[[test]]
name = "own"
as = { id = "u1" }
do = "update"
table = "visits"
record = { assignee = "u1" }
next = { title = "x" }
allow = true
[[test]]
name = "give away"
as = { id = "u1" }
do = "update"
table = "visits"
record = { assignee = "u1" }
next = { assignee = "u2" }
allow = true
"#;
    let r = s.ok("POST", "/admin/rules/test", As::Admin, Some(json!({ "toml": t }))).await;
    let ok: Vec<bool> = r["tests"].as_array().unwrap().iter().map(|t| t["ok"] == true).collect();
    assert_eq!(ok, [true, true, false]);
    assert!(s.titles("title == 'g'", As::Admin).await.is_empty(), "given rows do not stay");
    s.ok("GET", "/admin/advisor", As::Admin, None).await;
    s.ok("GET", "/admin/access", As::Admin, None).await;
});

both!(analytics_and_sql, s, {
    let track = |b: Value| s.ok("POST", "/track", As::Visitor, Some(b));
    track(json!([{ "name": "page", "path": "/a?token=1", "referrer": "https://news.test/x" }, { "name": "order" }]))
        .await;
    let v = s.ok("GET", "/admin/analytics?days=7", As::Admin, None).await;
    assert_eq!(v["paths"], json!([{ "key": "/a", "visitors": 1, "events": 1 }]));
    assert_eq!(v["referrers"][0]["key"], "news.test");
    let f = s
        .ok(
            "POST",
            "/admin/analytics/funnel",
            As::Admin,
            Some(json!({ "steps": ["page", "order", "paid"], "days": 7, "within": 24 })),
        )
        .await;
    let n: Vec<i64> = f["data"].as_array().unwrap().iter().map(|s| s["people"].as_i64().unwrap()).collect();
    assert_eq!(n, [1, 1, 0]);
    s.ok("GET", "/admin/analytics/retention", As::Admin, None).await;

    let q = |sql: &str, write: bool| json!({ "sql": sql, "write": write });
    let r = s.ok("POST", "/admin/sql", As::Admin, Some(q("select 1 as one", false))).await;
    assert_eq!((&r["columns"], &r["rows"]), (&json!(["one"]), &json!([[1]])));
    assert_eq!(
        s.send("POST", "/admin/sql", As::Admin, Some(q("delete from visits", false))).await.0,
        422,
        "reading cannot write"
    );
    let saved =
        json!({ "sql": "select count(*) as n from visits where title = $1", "params": ["title"], "who": "anyone" });
    s.ok("PUT", "/admin/queries/by_title", As::Admin, Some(saved)).await;
    assert_eq!(s.ok("GET", "/q/by_title?title=x", As::Visitor, None).await["data"], json!([{ "n": 0 }]));
    assert_eq!(s.send("GET", "/q/by_title", As::Visitor, None).await.0, 422);
    let o = s.ok("GET", "/admin/overview", As::Admin, None).await;
    assert!(o["requests"]["count"].as_i64().unwrap() > 0);
});

both!(a_saved_query_can_run, s, {
    let q = |sql: &str, params: Value| Some(json!({ "sql": sql, "params": params, "who": "anyone" }));
    for (sql, params) in [
        ("selec 1", json!([])),
        ("select title from visits where title = $1", json!([])),
        ("select title from nothing", json!([])),
        ("select 1", json!(["day"])),
    ] {
        let r = s.send("PUT", "/admin/queries/one", As::Admin, q(sql, params)).await;
        assert_eq!((r.0, r.1["error"]["fields"]["sql"].is_string()), (422, true), "{sql}: {}", r.1);
    }
    assert_eq!(s.send("GET", "/q/one", As::Visitor, None).await.0, 404);
});

both!(permissions_name_what_exists, s, {
    for can in ["visitz:read", "visits:raed", "visits:create", "visits", "fax:send"] {
        let r = s.send("POST", "/admin/keys", As::Admin, Some(json!({ "name": "k", "can": [can] }))).await;
        assert_eq!((r.0, r.1["error"]["fields"]["can"].is_string()), (422, true), "{can}: {}", r.1);
    }
    for can in ["visits:read", "*:write", "files:write", "channels:read", "mail:send", "pay:call", "one:query"] {
        s.ok("POST", "/admin/keys", As::Admin, Some(json!({ "name": "k", "can": [can] }))).await;
    }
});

both!(imports, s, {
    let rows = json!([{ "title": "a" }, { "title": "b", "price": "x" }, { "title": "c" }]);
    let r = s.ok("POST", "/admin/import/visits", As::Admin, Some(json!({ "rows": rows }))).await;
    assert_eq!((&r["saved"], &r["errors"][0]["row"]), (&json!(0), &json!(2)));
    let r = s.ok("POST", "/admin/import/visits", As::Admin, Some(json!({ "rows": rows, "skip_bad": true }))).await;
    assert_eq!(r["saved"], 2);
    assert_eq!(s.titles("true", As::Admin).await, ["a", "c"]);
});

fn setup() -> crate::panel::Setup {
    crate::panel::Setup {
        address: "http://localhost:{port}".into(),
        hosts: vec!["docker".parse().unwrap(), "prod".parse().unwrap()],
        image: "velesdb:test".into(),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_panel_refuses_bad_parameters() {
    let p = Server::start_as(None, Some(setup())).await;
    let good = json!({ "name": "shop", "host": "docker", "database": "sqlite" });
    for (field, value) in [
        ("name", json!("../x")),
        ("host", json!("staging")),
        ("host", json!("")),
        ("address", json!("http://shop.example.com")),
        ("address", json!("https://shop.example.com/a")),
        ("address", json!("https://shop.invalid")),
        ("image", json!("a{{b}}")),
        ("machine", json!("one")),
        ("memory_mb", json!(1)),
        ("cpus", json!(0)),
        ("database", json!("mysql")),
        ("database_url", json!("postgres://a:b@localhost/x")),
        ("database_url", json!("host=/tmp")),
    ] {
        let mut b = good.clone();
        b[field] = value.clone();
        if field == "database_url" {
            b["database"] = json!("existing");
        }
        let (status, e) = p.send("POST", "/panel/instances", As::Admin, Some(b)).await;
        assert_eq!(status, 422, "{field} {value}");
        assert!(e["error"]["fields"][field].is_string(), "{field} {value}: {e}");
    }
    let (_, e) = p
        .send(
            "POST",
            "/panel/instances",
            As::Admin,
            Some(json!({ "name": "shop", "host": "prod", "database": "sqlite" })),
        )
        .await;
    assert!(e["error"]["fields"]["address"].is_string(), "a port of this machine means nothing in a cluster: {e}");
    let mut b = good;
    b["settings"] = json!({ "file_limit_mb": 0 });
    let (_, e) = p.send("POST", "/panel/instances", As::Admin, Some(b)).await;
    assert!(e["error"]["fields"]["file_limit_mb"].is_string(), "{e}");
    assert_eq!(p.ok("GET", "/panel/instances", As::Admin, None).await["data"], json!([]));
}

/// Adds a vector to `visits` and gives the answer of the server.
async fn with_vector(s: &Server, name: &str, dimensions: u32) -> (u16, Value) {
    let mut n = (*s.app.schema()).clone();
    let f = json!({ "type": "vector", "dimensions": dimensions });
    n.tables.get_mut("visits").unwrap().fields.insert("about".into(), serde_json::from_value(f).unwrap());
    s.send("POST", "/admin/schema/apply", As::Admin, Some(json!({ "name": name, "toml": n.to_toml() }))).await
}

both!(vectors, s, {
    let (st, e) = with_vector(&s, "none", 0).await;
    assert_eq!(st, 422, "{e}");
    let (st, e) = with_vector(&s, "vector", 3).await;
    assert_eq!(st, 200, "{e}");
    let mut n = (*s.app.schema()).clone();
    n.tables.get_mut("visits").unwrap().options.history = Some(5);
    // Postgres gives every table a type of the same name.
    n.tables.insert("vector".into(), n.tables["visits"].clone());
    s.ok("POST", "/admin/schema/apply", As::Admin, Some(json!({ "name": "keep", "toml": n.to_toml() }))).await;
    s.ok("POST", "/api/vector", As::Admin, Some(json!({ "title": "v", "about": [4, 5, 6] }))).await;

    let about = json!([0.1, -2, 1e10]);
    let v = s.ok("POST", "/api/visits", As::Admin, Some(json!({ "title": "a", "about": about }))).await;
    assert_eq!(v["about"], json!([0.1, -2, 10_000_000_000i64]));
    let one = format!("/api/visits/{}", v["id"].as_str().unwrap());
    assert_eq!(s.ok("GET", &one, As::Admin, None).await["about"], v["about"]);
    for bad in [json!([1, 2]), json!([1, 2, 3, 4]), json!([1, 2, "x"]), json!([1, 2, 1e39]), json!("x")] {
        let (st, e) = s.send("PATCH", &one, As::Admin, Some(json!({ "about": bad }))).await;
        assert_eq!((st, e["error"]["fields"]["about"].is_string()), (422, true), "{bad}: {e}");
    }
    s.ok("POST", "/api/visits", As::Admin, Some(json!({ "title": "b" }))).await;
    assert_eq!(s.titles("about != null", As::Admin).await, ["a"]);
    assert_eq!(s.get("visits", &[("sort", "about")], As::Admin).await.0, 400);
    assert_eq!(s.get("visits", &[("filter", "about == about")], As::Admin).await.0, 400);
    let sql = json!({ "sql": "select about from visits where about is not null" });
    let r = s.ok("POST", "/admin/sql", As::Admin, Some(sql)).await;
    assert_eq!(r["rows"], json!([["[0.1,-2,10000000000]"]]), "SQL of the studio reads it");

    s.ok("PATCH", &one, As::Admin, Some(json!({ "about": [1, 2, 3] }))).await;
    let h = s.ok("GET", "/admin/history?table=visits", As::Admin, None).await;
    assert_eq!(h["data"][0]["was"]["about"], v["about"], "{h}");

    // To the other database when there is one.
    let dir = tempfile::tempdir().unwrap();
    let to = match std::env::var("VELESDB_TEST_PG") {
        Ok(u) if s.app.db.dialect() == crate::sql::Dialect::Sqlite => fresh_database(&u).await,
        _ => dir.path().join("c.db").to_str().unwrap().to_string(),
    };
    let (store, key, data) = (s.app.backups.as_ref(), backup::key(&s.app), dir.path().join("copy"));
    let name = backup::create(&s.app, store).await.unwrap();
    backup::restore(store, &name, &key, &to, &data).await.unwrap();
    let copy = App::open(Config { database: to, data, ..s.app.config.clone() }).await.unwrap();
    let schema = copy.schema();
    let mut tx = copy.db.read(crate::db::Who::Admin).await.unwrap();
    let rows = copy.scope(&schema, None).dump(&mut tx, "visits", "", 10).await.unwrap();
    let a = rows.iter().find(|r| r["title"] == "a").unwrap();
    assert_eq!(a["about"], json!([1, 2, 3]));
    let rows = copy.scope(&schema, None).dump(&mut tx, "vector", "", 10).await.unwrap();
    assert_eq!(rows[0]["about"], json!([4, 5, 6]));
    drop(tx);

    let (st, e) = with_vector(&s, "other", 4).await;
    assert_eq!(st, 422, "three numbers do not become four: {e}");
    let mut n = (*s.app.schema()).clone();
    n.tables.get_mut("visits").unwrap().fields["about"] = crate::schema::Field::of(crate::schema::Kind::Json);
    s.ok("POST", "/admin/schema/apply", As::Admin, Some(json!({ "name": "json", "toml": n.to_toml() }))).await;
    assert_eq!(s.ok("GET", &one, As::Admin, None).await["about"], json!([1, 2, 3]));
    let (st, e) = with_vector(&s, "back", 3).await;
    assert_eq!(st, 200, "{e}");
    assert_eq!(s.ok("GET", &one, As::Admin, None).await["about"], json!([1, 2, 3]));
});

#[tokio::test(flavor = "multi_thread")]
async fn a_server_without_pgvector_refuses_only_vectors() {
    let Ok(u) = std::env::var("VELESDB_TEST_PG_PLAIN") else {
        return eprintln!("skipped: VELESDB_TEST_PG_PLAIN is not set");
    };
    let s = Server::start(Some(&u)).await;
    s.ok("POST", "/api/visits", As::Admin, Some(json!({ "title": "a" }))).await;
    let (st, e) = with_vector(&s, "vector", 3).await;
    assert_eq!(st, 422, "{e}");
    assert!(e.to_string().contains("does not have it: install pgvector on the server"), "{e}");
    assert_eq!(s.titles("true", As::Admin).await, ["a"]);
}

/// A role that may create roles, like the login of any instance on a shared server, and its connection.
async fn neighbour(c: &tokio_postgres::Client, admin: &str, name: &str) -> tokio_postgres::Client {
    c.batch_execute(&format!("create role {name} login createrole password 'n'")).await.unwrap();
    enter_as(admin, name).await.unwrap()
}

async fn enter_as(url: &str, name: &str) -> Result<tokio_postgres::Client, tokio_postgres::Error> {
    let mut cfg: tokio_postgres::Config = url.parse().unwrap();
    let (c, conn) = cfg.user(name).password("n").connect(tokio_postgres::NoTls).await?;
    tokio::spawn(conn);
    Ok(c)
}

#[tokio::test(flavor = "multi_thread")]
async fn a_neighbour_cannot_prepare_the_roles_of_a_database() {
    let Ok(admin) = std::env::var("VELESDB_TEST_PG") else {
        return eprintln!("skipped: VELESDB_TEST_PG is not set");
    };
    let (c, conn) = tokio_postgres::connect(&admin, tokio_postgres::NoTls).await.unwrap();
    tokio::spawn(conn);
    let url = fresh_database(&admin).await;
    let db = url.rsplit_once('/').unwrap().1.to_string();
    let (bad, owner) = (format!("{db}_n"), format!("{db}_o"));
    let n = neighbour(&c, &admin, &bad).await;
    c.batch_execute(&format!(
        "create role {owner} login createrole password 'n'; alter database {db} owner to {owner}"
    ))
    .await
    .unwrap();
    let port = admin.parse::<tokio_postgres::Config>().unwrap().get_ports()[0];
    let own = format!("postgres://{owner}:n@127.0.0.1:{port}/{db}");
    let open = async |url: &str| crate::db::Db::open(url, b"secret").await.map(drop);
    for role in ["app", "read", "direct"].map(|r| format!("{db}_{r}")) {
        n.batch_execute(&format!("create role {role} login password 'n'")).await.unwrap();
        for url in [&own, &url] {
            let e = open(url).await.expect_err(&role).to_string();
            assert!(e.contains(&format!("\"{role}\"")) && e.contains(&format!("\"{bad}\"")), "{e}");
        }
        n.batch_execute(&format!("drop role {role}")).await.unwrap();
    }

    // The one who made them is gone and nobody holds them, but a session goes on as the role under another name.
    let (helper, app) = (format!("{db}_h"), format!("{db}_app"));
    n.batch_execute(&format!("create role {helper} login createrole password 'n'")).await.unwrap();
    let h = enter_as(&admin, &helper).await.unwrap();
    let roles = ["app", "read", "direct"].map(|r| format!("{db}_{r}"));
    for role in &roles {
        h.batch_execute(&format!("create role {role}; grant {role} to {bad} with set true")).await.unwrap();
    }
    n.batch_execute(&format!("set role {app}")).await.unwrap();
    h.batch_execute(&format!("revoke {} from {bad}", roles.join(", "))).await.unwrap();
    drop(h);
    enter_as(&admin, &bad).await.unwrap().batch_execute(&format!("drop role {helper}")).await.unwrap();
    let mut advice = String::new();
    // The second time like a copy of `pg_dump`: it has the state of the project, and the roles are still not its own.
    let mark = crate::db::owner_mark(b"secret");
    let state = format!(
        "create table _state (key text primary key, value text); insert into _state values ('owner', '{mark}'); alter table _state owner to {owner}"
    );
    let (own_c, conn) = tokio_postgres::connect(&url, tokio_postgres::NoTls).await.unwrap();
    tokio::spawn(conn);
    for used in [false, true] {
        if used {
            own_c.batch_execute(&state).await.unwrap();
        }
        for url in [&own, &url] {
            let e = open(url).await.expect_err("roles of somebody else").to_string();
            advice = e.split_once("in this database: ").expect(&e).1.to_string();
            assert_eq!(advice.contains("drop owned by"), used, "{e}");
        }
    }
    own_c.batch_execute(&advice).await.unwrap();
    open(&url).await.unwrap();
    n.batch_execute(&format!("alter role {app} password 'n'")).await.expect_err("it is another role now");
    assert!(enter_as(&url, &app).await.is_err());

    // What was there before goes on: made by the owner of the database, and used by a superuser too.
    open(&url).await.unwrap();
    let url = fresh_database(&admin).await;
    let db = url.rsplit_once('/').unwrap().1;
    c.batch_execute(&format!("alter database {db} owner to {owner}")).await.unwrap();
    let own = format!("postgres://{owner}:n@127.0.0.1:{port}/{db}");
    for url in [&own, &own, &url, &own] {
        open(url).await.unwrap();
    }
    // A new database under the name of an old one takes its roles only with the same secret.
    c.batch_execute(&format!("drop database {db} with (force)")).await.unwrap();
    c.batch_execute(&format!("create database {db} owner {owner}")).await.unwrap();
    crate::db::Db::open(&url, b"another").await.map(drop).expect_err("made by another project");
    open(&url).await.unwrap();

    // The same when nobody may connect to the new one: the password is still the proof. A superuser leaves no other.
    let url = fresh_database(&admin).await;
    let db = url.rsplit_once('/').unwrap().1;
    open(&url).await.unwrap();
    c.batch_execute(&format!("drop database {db} with (force)")).await.unwrap();
    c.batch_execute(&format!("create database {db}")).await.unwrap();
    c.batch_execute(&format!("revoke connect on database {db} from public")).await.unwrap();
    crate::db::Db::open(&url, b"another").await.map(drop).expect_err("made by another project");
    open(&url).await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_start_gives_new_roles_their_rights_again() {
    let Ok(admin) = std::env::var("VELESDB_TEST_PG") else {
        return eprintln!("skipped: VELESDB_TEST_PG is not set");
    };
    let s = Server::start(Some(&admin)).await;
    let (c, conn) = tokio_postgres::connect(&s.app.config.database, tokio_postgres::NoTls).await.unwrap();
    tokio::spawn(conn);
    let db = s.app.config.database.rsplit_once('/').unwrap().1;
    let all = ["app", "read", "direct"].map(|r| format!("{db}_{r}")).join(", ");
    c.batch_execute(&format!("drop owned by {all}; drop role {all}")).await.unwrap();
    let again = App::open(Config { ..s.app.config.clone() }).await.unwrap();
    let schema = again.schema();
    let anna = s.ok("POST", "/api/users", As::Admin, Some(json!({ "name": "anna", "email": "a@x.de" }))).await;
    s.ok("POST", "/api/visits", As::Admin, Some(json!({ "title": "x", "assignee": anna["id"] }))).await;
    let rights = "select count(*) from pg_policies where roles = array[$1::name]";
    assert!(c.query_one(rights, &[&format!("{db}_app")]).await.unwrap().get::<_, i64>(0) > 0);
    let me = again.auth_of(anna["id"].as_str().unwrap(), 0).await.unwrap().unwrap();
    let mut tx = again.db.read(crate::db::Who::Person(&me)).await.unwrap();
    let rows = again.scope(&schema, Some(&me)).dump(&mut tx, "visits", "", 10).await.unwrap();
    assert_eq!(rows.len(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_neighbour_cannot_keep_a_login_open() {
    let Ok(admin) = std::env::var("VELESDB_TEST_PG") else {
        return eprintln!("skipped: VELESDB_TEST_PG is not set");
    };
    let (c, conn) = tokio_postgres::connect(&admin, tokio_postgres::NoTls).await.unwrap();
    tokio::spawn(conn);
    let url = fresh_database(&admin).await;
    let db = url.rsplit_once('/').unwrap().1.to_string();
    let owner = format!("{db}_o");
    c.batch_execute(&format!(
        "create role {owner} login createrole password 'n'; alter database {db} owner to {owner}"
    ))
    .await
    .unwrap();
    let port = admin.parse::<tokio_postgres::Config>().unwrap().get_ports()[0];
    let s = Server::start_at(format!("postgres://{owner}:n@127.0.0.1:{port}/{db}"), None).await;
    let n = neighbour(&c, &admin, &format!("{db}_n")).await;
    let planted = format!("{db}_l_00000000");
    n.batch_execute(&format!("create role {planted}")).await.unwrap();

    let (anna, _) = s.person("anna", "user", "red").await;
    let mut urls = Vec::new();
    for who in [json!({ "name": "a", "role": "user" }), json!({ "name": "b", "user": anna })] {
        urls.push(s.ok("POST", "/admin/logins", As::Admin, Some(who)).await);
    }
    let gone = async |l: &Value| {
        for _ in 0..200 {
            if tokio_postgres::connect(l["url"].as_str().unwrap(), tokio_postgres::NoTls).await.is_err() {
                return true;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        false
    };
    s.ok("DELETE", &format!("/admin/logins/{}", urls[0]["login"].as_str().unwrap()), As::Admin, None).await;
    assert!(tokio_postgres::connect(urls[0]["url"].as_str().unwrap(), tokio_postgres::NoTls).await.is_err());
    s.ok("DELETE", &format!("/admin/people/{anna}"), As::Admin, None).await;
    assert!(gone(&urls[1]).await, "the login outlived the person");

    // One login that cannot be shut, and one that can: a superuser took the rights over the first.
    let mut all = Vec::new();
    for name in ["c", "d"] {
        let l = s.ok("POST", "/admin/logins", As::Admin, Some(json!({ "name": name, "role": "user" }))).await;
        all.push(l["login"].as_str().unwrap().to_string());
        urls.push(l);
    }
    all.sort();
    c.batch_execute(&format!("revoke {} from {owner} cascade", all[0])).await.unwrap();
    s.app.db.admin("delete from _logins", &[]).await.unwrap();
    crate::logins::tidy(&s.app).await.expect_err("it says that one is open");
    let open = "select rolname::text from pg_roles where rolname::text = any($1) and rolcanlogin";
    let left: Vec<String> = c.query(open, &[&all]).await.unwrap().iter().map(|r| r.get(0)).collect();
    assert_eq!(left, all[..1]);
    let l = s.ok("POST", "/admin/logins", As::Admin, Some(json!({ "name": "e", "role": "user" }))).await;
    s.ok("DELETE", &format!("/admin/logins/{}", l["login"].as_str().unwrap()), As::Admin, None).await;
    assert_eq!(s.count(&format!("select count(*) from pg_roles where rolname = '{planted}'")).await, 1);
}

async fn a_panel_copy_keeps_the_compose_files(database: Option<&str>) {
    use std::os::unix::fs::PermissionsExt;
    let p = Server::start_as(database, Some(setup())).await;
    for name in ["shop", "gone", "blog"] {
        let new = json!({ "name": name, "host": "docker", "database": "sqlite", "image": "velesdb.invalid/none:1", "memory_mb": 256 });
        p.ok("POST", "/panel/instances", As::Admin, Some(new)).await;
    }
    let file = |data: &std::path::Path, name: &str| data.join("instances").join(name).join("compose.yaml");
    let made = p._dir.path().join("data");
    let blog = std::fs::read_to_string(file(&made, "blog")).unwrap();
    let text = std::fs::read_to_string(file(&made, "shop")).unwrap() + "# edited by hand\n";
    std::fs::write(file(&made, "shop"), &text).unwrap();
    std::fs::remove_file(file(&made, "gone")).unwrap();

    p.app.put_state("postgres_vectors", "off").await.unwrap();
    let (store, key) = (p.app.backups.as_ref(), backup::key(&p.app));
    let name = backup::create(&p.app, store).await.unwrap();
    for (part, _) in store.list("").await.unwrap() {
        let raw = store.get(&part).await.unwrap().unwrap();
        assert!(!raw.windows(14).any(|w| w == b"VELESDB_PANEL_"), "{part} is readable");
    }

    // A file that cannot be read stops the backup before anything goes out.
    std::fs::create_dir(file(&made, "gone")).unwrap();
    let parts = store.list("").await.unwrap().len();
    assert!(backup::create(&p.app, store).await.is_err());
    assert_eq!(store.list("").await.unwrap().len(), parts);

    let restored = async |data: &std::path::Path| {
        let db = data.join("velesdb.db");
        backup::restore(store, &name, &key, db.to_str().unwrap(), data).await.unwrap();
    };
    let empty = tempfile::tempdir().unwrap();
    restored(empty.path()).await;
    let c = rusqlite::Connection::open(empty.path().join("velesdb.db")).unwrap();
    let kept = "select value from _state where key = 'postgres_vectors'";
    assert_eq!(c.query_row(kept, [], |r| r.get::<_, String>(0)).unwrap(), "off");
    assert_eq!(std::fs::read_to_string(file(empty.path(), "shop")).unwrap(), text);
    let mode = std::fs::metadata(file(empty.path(), "shop")).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600);
    assert!(!file(empty.path(), "gone").exists());
    let limits = |data: &std::path::Path| std::fs::read_to_string(file(data, "shop").with_file_name("limits.yaml"));
    assert_eq!(limits(empty.path()).unwrap(), limits(&made).unwrap());

    let used = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(file(used.path(), "shop").parent().unwrap()).unwrap();
    std::fs::write(file(used.path(), "shop"), "newer").unwrap();
    std::fs::create_dir_all(file(used.path(), "blog").parent().unwrap()).unwrap();
    restored(used.path()).await;
    assert_eq!(std::fs::read_to_string(file(used.path(), "shop")).unwrap(), "newer");
    assert_eq!(std::fs::read_to_string(file(used.path(), "blog")).unwrap(), blog, "a folder alone is no file");

    // What cannot be written stops the restore before the database is filled, so the same call works later.
    let blocked = tempfile::tempdir().unwrap();
    std::fs::write(blocked.path().join("instances"), "").unwrap();
    let db = blocked.path().join("velesdb.db");
    let again = || backup::restore(store, &name, &key, db.to_str().unwrap(), blocked.path());
    assert!(again().await.is_err());
    std::fs::remove_file(blocked.path().join("instances")).unwrap();
    let shop = file(blocked.path(), "shop").parent().unwrap().to_path_buf();
    std::fs::create_dir_all(&shop).unwrap();
    std::fs::set_permissions(&shop, std::fs::Permissions::from_mode(0o500)).unwrap();
    // Root writes there anyway.
    if tempfile::tempfile_in(&shop).is_err() {
        assert!(again().await.is_err());
    }
    std::fs::set_permissions(&shop, std::fs::Permissions::from_mode(0o700)).unwrap();
    again().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_panel_copy_keeps_the_compose_files_on_sqlite() {
    a_panel_copy_keeps_the_compose_files(None).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_panel_copy_keeps_the_compose_files_on_postgres() {
    match std::env::var("VELESDB_TEST_PG") {
        Ok(u) => a_panel_copy_keeps_the_compose_files(Some(&u)).await,
        Err(_) => eprintln!("skipped: VELESDB_TEST_PG is not set"),
    }
}

/// A panel with the test server as its Postgres, and one instance on it: its address for this machine and its name.
async fn shared_instance(p: &Server, name: &str) -> (String, String) {
    let new = json!({ "name": name, "host": "docker", "database": "shared", "image": "velesdb.invalid/none:1" });
    p.ok("POST", "/panel/instances", As::Admin, Some(new)).await;
    let file = p._dir.path().join("data/instances").join(name).join("compose.yaml");
    let text = std::fs::read_to_string(file).unwrap();
    let line = text.lines().find_map(|l| l.trim().strip_prefix("VELESDB_DATABASE: ")).unwrap();
    let url: String = serde_json::from_str(line).unwrap();
    let database = url.rsplit_once('/').unwrap().1.split('?').next().unwrap().to_string();
    (url.replace("host.docker.internal", "127.0.0.1"), database)
}

#[tokio::test(flavor = "multi_thread")]
async fn instances_share_a_postgres_server_and_not_their_data() {
    let Ok(admin) = std::env::var("VELESDB_TEST_PG") else {
        return eprintln!("skipped: VELESDB_TEST_PG is not set");
    };
    let p = Server::start_as(None, Some(setup())).await;
    let new = json!({ "name": "early", "host": "docker", "database": "shared" });
    let (st, e) = p.send("POST", "/panel/instances", As::Admin, Some(new)).await;
    assert_eq!((st, e["error"]["fields"]["database"].is_string()), (422, true), "{e}");

    // A password of its own, to look for it everywhere.
    let word = crate::crypto::hex(&crate::crypto::random::<12>());
    let login = format!("panel_{}", &word[..8]);
    let (c, conn) = tokio_postgres::connect(&admin, tokio_postgres::NoTls).await.unwrap();
    tokio::spawn(conn);
    c.batch_execute(&format!("create role {login} login superuser password '{word}'")).await.unwrap();
    let parsed: tokio_postgres::Config = admin.parse().unwrap();
    let port = parsed.get_ports()[0];
    let url = format!("postgres://{login}:{word}@127.0.0.1:{port}/postgres");
    let wrong = json!({ "url": url.replace(&login, "nobody") });
    let (st, e) = p.send("POST", "/panel/postgres", As::Admin, Some(wrong)).await;
    assert_eq!(st, 422, "{e}");
    let r = p.ok("POST", "/panel/postgres", As::Admin, Some(json!({ "url": url }))).await;
    assert_eq!(r, json!({ "postgres": format!("127.0.0.1:{port}"), "vectors": "" }));

    let (one, first) = shared_instance(&p, "one").await;
    let (two, second) = shared_instance(&p, "two").await;
    let l = p.ok("GET", "/panel/instances", As::Admin, None).await;
    let state = p.app.state("postgres").await.unwrap().unwrap();
    let audit = p.ok("GET", "/admin/audit", As::Admin, None).await;
    let files = ["one", "two"]
        .map(|n| std::fs::read_to_string(p._dir.path().join("data/instances").join(n).join("compose.yaml")).unwrap());
    for text in [l.to_string(), state, audit.to_string(), files.concat()] {
        assert!(!text.contains(&word) && !text.contains(&login), "{text}");
    }

    // Before the second one starts nobody else may make or take the roles it will use.
    let (c1, conn) = tokio_postgres::connect(&one, tokio_postgres::NoTls).await.unwrap();
    tokio::spawn(conn);
    for role in ["app", "read", "direct"].map(|r| format!("\"{second}_{r}\"")) {
        let e = c1.batch_execute(&format!("create role {role} login password 'x'")).await.expect_err(&role);
        assert_eq!(e.code(), Some(&tokio_postgres::error::SqlState::DUPLICATE_OBJECT), "{role}");
    }

    // Both really run: every role that velesdb makes is made by the login of the instance, also at a second start.
    let a = Server::start_at(one.clone(), None).await;
    let b = Server::start_at(two.clone(), None).await;
    let again = Config { ..a.app.config.clone() };
    App::open(again).await.unwrap();
    let (anna, t) = a.person("anna", "user", "red").await;
    a.ok("POST", "/api/visits", As::Admin, Some(json!({ "title": "x", "assignee": anna }))).await;
    assert_eq!(a.titles("true", As::Token(&t)).await, ["x"]);
    assert_eq!(b.titles("true", As::Admin).await, Vec::<String>::new());
    let (st, e) = with_vector(&a, "vector", 3).await;
    assert_eq!(st, 200, "{e}");
    let l = a.ok("POST", "/admin/logins", As::Admin, Some(json!({ "name": "bi", "user": anna }))).await;
    let bi = l["url"].as_str().unwrap().to_string();
    let denied = Some(tokio_postgres::error::SqlState::INSUFFICIENT_PRIVILEGE);
    let count = async |url: &str| {
        let (c, conn) = tokio_postgres::connect(url, tokio_postgres::NoTls).await?;
        tokio::spawn(conn);
        c.query_one("select count(*) from velesdb_data.visits", &[]).await.map(|r| r.get::<_, i64>(0))
    };
    assert_eq!(count(&bi).await.unwrap(), 1);
    let (c2, conn) = tokio_postgres::connect(&bi, tokio_postgres::NoTls).await.unwrap();
    tokio::spawn(conn);
    let sql = "begin read write; select lo_create(0)";
    assert_eq!(c2.batch_execute(sql).await.expect_err("it leaves nothing behind").code().cloned(), denied);

    let refused = async |url: String| {
        let e = tokio_postgres::connect(&url, tokio_postgres::NoTls).await.err().expect("must be refused");
        e.code().cloned()
    };
    let to = |url: &str, name: &str| format!("{}/{name}", url.split('?').next().unwrap().rsplit_once('/').unwrap().0);
    assert_eq!(refused(to(&one, &second)).await, denied);
    assert_eq!(refused(to(&two, &first)).await, denied);
    assert_eq!(refused(to(&bi, &second)).await, denied, "a login of an instance is no way in either");
    for role in ["", "_app", "_read", "_direct"].map(|r| format!("\"{second}{r}\"")) {
        for sql in [
            format!("alter role {role} login password 'x'"),
            format!("alter role {role} rename to other"),
            format!("alter role {role} set work_mem = '64kB'"),
            format!("grant {role} to \"{first}\""),
            format!("create role other login in role {role}"),
            format!("set role {role}"),
            format!("reassign owned by {role} to \"{first}\""),
            format!("drop owned by {role}"),
            format!("drop role {role}"),
        ] {
            let e = c1.batch_execute(&sql).await.expect_err(&sql);
            assert_eq!(e.code().cloned(), denied, "{sql}");
        }
    }
    for sql in [
        format!("drop database \"{second}\""),
        format!("alter database \"{second}\" owner to \"{first}\""),
        format!("alter database \"{second}\" rename to other"),
        format!("alter database \"{second}\" allow_connections false"),
        format!("alter database \"{second}\" set work_mem = '64kB'"),
        format!("grant connect on database \"{second}\" to \"{first}\""),
        format!("revoke connect on database \"{second}\" from \"{second}\""),
        format!("alter database \"{first}\" owner to \"{second}\""),
        "grant pg_signal_backend to current_user".to_string(),
        "create role other createdb".to_string(),
        "create role other bypassrls".to_string(),
        "create role other replication".to_string(),
        "create extension dblink".to_string(),
        "select pg_read_file('/etc/passwd')".to_string(),
        "alter system set work_mem = '64kB'".to_string(),
        format!("grant pg_read_all_data to \"{first}\""),
        format!("alter role \"{first}\" superuser"),
        "create database more".to_string(),
        "copy (select 1) to program 'true'".to_string(),
    ] {
        let e = c1.batch_execute(&sql).await.expect_err(&sql);
        assert_eq!(e.code().cloned(), denied, "{sql}");
    }

    // The database stays when its instance goes.
    let l = p.ok("GET", "/panel/instances", As::Admin, None).await;
    let id = l["data"].as_array().unwrap().iter().find(|i| i["name"] == "two").unwrap()["id"].as_str().unwrap();
    let mut tries = 0;
    let pause = async |tries: &mut i32| {
        *tries += 1;
        assert!(*tries < 600, "the instance is not removed in a minute");
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    };
    let r = loop {
        let (st, r) = p.send("DELETE", &format!("/panel/instances/{id}"), As::Admin, None).await;
        if st != 409 {
            assert_eq!(st, 200, "{r}");
            break r;
        }
        // Docker still looks for the image that does not exist.
        pause(&mut tries).await;
    };
    assert_eq!(r["database"], second);
    loop {
        let l = p.ok("GET", "/panel/instances", As::Admin, None).await;
        let Some(i) = l["data"].as_array().unwrap().iter().find(|i| i["id"] == id) else { break };
        assert!(i["error"].is_null() || i["busy"] == "remove", "{i}");
        pause(&mut tries).await;
    }
    assert!(!p._dir.path().join("data/instances/two").exists());
    let left = "select count(*) from pg_database where datname = $1";
    assert_eq!(c.query_one(left, &[&second]).await.unwrap().get::<_, i64>(0), 1);
    assert_eq!(b.titles("true", As::Admin).await, Vec::<String>::new());

    // Without a row about it an instance leaves nothing, and its name is free again.
    let full = "create trigger full before insert on _instances begin select raise(abort, 'no space'); end";
    p.app.db.admin(full, &[]).await.unwrap();
    let left = r"select (select count(*) from pg_roles where rolname like 'velesdb\_three\_%') + (select count(*) from pg_database where datname like 'velesdb\_three\_%')";
    let before: i64 = c.query_one(left, &[]).await.unwrap().get(0);
    let new = json!({ "name": "three", "host": "docker", "database": "shared", "image": "velesdb.invalid/none:1" });
    let (st, e) = p.send("POST", "/panel/instances", As::Admin, Some(new)).await;
    assert_ne!(st, 200, "{e}");
    assert!(!p._dir.path().join("data/instances/three").exists());
    assert_eq!(c.query_one(left, &[]).await.unwrap().get::<_, i64>(0), before);
    p.app.db.admin("drop trigger full", &[]).await.unwrap();
    shared_instance(&p, "three").await;

    // It owns what it made in the databases, which stay like those of the other cases.
    c.batch_execute(&format!("alter role {login} nologin")).await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn only_a_new_project_is_adopted() {
    let dir = tempfile::tempdir().unwrap();
    let config = Config {
        database: dir.path().join("t.db").to_str().unwrap().into(),
        data: dir.path().into(),
        public_url: "http://x".into(),
        test_services: false,
        trust_proxy: false,
        panel: None,
    };
    let app = App::open(config).await.unwrap();
    assert!(crate::panel::adopt(&app, "a.key", Some(r#"{"name":"Shop","sign_up":false}"#)).await.unwrap());
    assert_eq!((app.settings().name.as_str(), app.settings().sign_up), ("Shop", false));
    assert!(!crate::panel::adopt(&app, "b.other", None).await.unwrap());
    assert_eq!(crate::panel::code(&app).await.unwrap(), "a.key", "another code does not replace the first");

    admin::make_owner(&app, "o@x.de", "long enough".into()).await.unwrap();
    crate::panel::leave(&app).await.unwrap();
    crate::panel::adopt(&app, "a.key", None).await.unwrap();
    assert_ne!(crate::panel::code(&app).await.unwrap(), "a.key", "the file must not undo `panel leave`");
}

both!(the_example_of_a_new_instance_keeps_people_apart, s, {
    crate::panel::example(&s.app).await;
    let (id, token) = s.person("pia", "user", "acme").await;
    let seen = async |who| s.ok("GET", "/api/tasks", who, None).await["data"].as_array().unwrap().len();
    assert_eq!((seen(As::Admin).await, seen(As::Token(&token)).await, seen(As::Visitor).await), (3, 0, 0));
    let mine = json!({ "title": "mine", "author": id });
    s.ok("POST", "/api/tasks", As::Token(&token), Some(mine)).await;
    let (other, _) = s.person("bo", "user", "acme").await;
    let theirs = json!({ "title": "theirs", "author": other });
    assert_eq!(s.send("POST", "/api/tasks", As::Token(&token), Some(theirs)).await.0, 403);
    assert_eq!(s.send("POST", "/api/tasks", As::Visitor, Some(json!({ "title": "nobody" }))).await.0, 403);
    assert_eq!((seen(As::Token(&token)).await, seen(As::Visitor).await), (1, 0));
    s.ok("DELETE", "/auth/me", As::Token(&token), None).await;
    assert_eq!(seen(As::Admin).await, 3, "a person takes their rows with them");
});

both!(the_example_leaves_a_table_of_its_name_alone, s, {
    // A database made elsewhere may have one that the project does not know.
    s.app.db.admin("create table tasks (x int)", &[]).await.unwrap();
    crate::panel::example(&s.app).await;
    assert!(!s.app.schema().tables.contains_key("tasks"));
    assert_eq!(s.count("select count(*) from tasks").await, 0);
});

both!(the_panel_learns_the_size_of_an_instance, s, {
    let p = Server::start_as(None, Some(setup())).await;
    let code = crate::panel::code(&s.app).await.unwrap();
    p.ok("POST", "/panel/instances", As::Admin, Some(json!({ "name": "shop", "url": s.url, "code": code }))).await;
    let size = async || {
        let l = p.ok("GET", "/panel/instances", As::Admin, None).await;
        l["data"][0]["state"]["size"].as_i64().unwrap_or_else(|| panic!("no size in {l}"))
    };
    let empty = size().await;
    assert!(empty > 0);

    let upload = async |byte: u8| {
        let part = reqwest::multipart::Part::bytes(vec![byte; 8_000_000]).file_name("big.bin");
        let form = reqwest::multipart::Form::new().part("file", part);
        let r = s.http.post(format!("{}/files", s.url)).bearer_auth(&s.owner).multipart(form).send().await.unwrap();
        assert!(r.status().is_success(), "{}", r.status());
    };
    // On Postgres the database is in the size too, and it moves by itself, down as well.
    let grown = |from: i64, by: i64| from + by - 1_000_000;
    upload(7).await;
    let filled = size().await;
    assert!(filled >= grown(empty, 8_000_000), "{empty} {filled}");

    s.ok("POST", "/admin/backups", As::Admin, None).await;
    let saved = size().await;
    assert!(saved >= grown(filled, 8_000_000), "{filled} {saved}");

    let at = begin(&s, &s.owner, 8_000_000).await;
    assert_eq!(tus(&s, "PATCH", &at, &s.owner, &[("upload-offset", "0")], vec![9; 4_000_000]).await.0, 204);
    let begun = size().await;
    assert!(begun >= grown(saved, 4_000_000), "an unfinished upload takes space too: {saved} {begun}");

    // While one count runs, the answer carries what the last one found.
    let busy = s.app.sizing.lock().await;
    upload(8).await;
    assert_eq!(size().await, begun);
    drop(busy);
    assert!(size().await >= grown(begun, 8_000_000));
});

#[tokio::test(flavor = "multi_thread")]
async fn a_panel_opens_its_instances() {
    let a = Server::start(None).await;
    let p = Server::start_as(None, Some(setup())).await;
    let code = crate::panel::code(&a.app).await.unwrap();
    let new = |code: &str| json!({ "name": "shop", "url": a.url, "code": code });
    assert_eq!(p.send("POST", "/panel/instances", As::Admin, Some(new("x.y"))).await.0, 422);
    let id = p.ok("POST", "/panel/instances", As::Admin, Some(new(&code))).await["id"].as_str().unwrap().to_string();
    let l = p.ok("GET", "/panel/instances", As::Admin, None).await;
    assert_eq!(l["data"][0]["state"]["name"], "velesdb");
    assert_eq!(a.send("GET", "/panel/instances", As::Admin, None).await.0, 404);

    let dev = p
        .ok("POST", "/admin/people", As::Admin, Some(json!({ "email": "dev@x.de", "password": "long enough" })))
        .await["id"]
        .as_str()
        .unwrap()
        .to_string();
    p.ok("PUT", &format!("/admin/team/{dev}"), As::Admin, Some(json!({ "role": "developer" }))).await;
    let token = p.enter("dev@x.de").await;
    let open = format!("/panel/instances/{id}/open");
    assert_eq!(
        p.send("POST", &open, As::Token(&token), None).await.0,
        403,
        "without the header a person is no administrator"
    );
    let r = p
        .http
        .post(format!("{}{open}", p.url))
        .bearer_auth(&token)
        .header("x-velesdb-admin", "1")
        .send()
        .await
        .unwrap();
    let url = r.json::<Value>().await.unwrap()["url"].as_str().unwrap().to_string();

    // Limits are for the owner, and only for instances the panel made.
    let limits = format!("/panel/instances/{id}/limits");
    let r = p.http.post(format!("{}{limits}", p.url)).bearer_auth(&token).header("x-velesdb-admin", "1");
    assert_eq!(r.json(&json!({ "cpus": 1 })).send().await.unwrap().status(), 403);
    assert_eq!(p.send("POST", &limits, As::Admin, Some(json!({ "cpus": 1 }))).await.0, 400);

    let r = a.http.get(&url).send().await.unwrap();
    assert_eq!(r.status(), 303);
    let cookie = r.headers()["set-cookie"].to_str().unwrap().split(';').next().unwrap().to_string();
    let me = |m: &str, path: &str| {
        let r = a
            .http
            .request(m.parse().unwrap(), format!("{}{path}", a.url))
            .header("cookie", &cookie)
            .header("origin", &a.url);
        async move { r.header("x-velesdb-admin", "1").json(&json!({ "sql": "select 1" })).send().await.unwrap() }
    };
    assert_eq!(me("GET", "/auth/me").await.json::<Value>().await.unwrap()["admin"], "developer");
    let r = me("DELETE", "/admin/people/x").await;
    assert_eq!(r.json::<Value>().await.unwrap()["error"]["code"], "sudo", "a panel alone never proves who sits there");
    assert_eq!(a.http.get(&url).send().await.unwrap().status(), 401, "a link works once");

    p.ok("DELETE", &format!("/admin/team/{dev}"), As::Admin, None).await;
    for _ in 0..100 {
        if me("GET", "/auth/me").await.status() == 401 {
            assert!(crate::panel::leave(&a.app).await.is_ok());
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    panic!("the instance still lets the person in");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_developer_does_not_become_an_owner() {
    let s = Server::start(None).await;
    let dev = s
        .ok("POST", "/admin/people", As::Admin, Some(json!({ "email": "dev@x.de", "password": "long enough" })))
        .await["id"]
        .as_str()
        .unwrap()
        .to_string();
    s.ok("PUT", &format!("/admin/team/{dev}"), As::Admin, Some(json!({ "role": "developer", "personal": true }))).await;
    let token = s.enter("dev@x.de").await;
    let me = s.ok("GET", "/auth/me", As::Admin, None).await;
    let owner = me["user"]["id"].as_str().unwrap().to_string();
    let as_dev = |m: &str, path: &str, b: Value| {
        let r = s
            .http
            .request(m.parse().unwrap(), format!("{}{path}", s.url))
            .bearer_auth(&token)
            .header("x-velesdb-admin", "1")
            .json(&b);
        async move { r.send().await.unwrap() }
    };
    let mail = json!({ "email": "dev+1@x.de" });
    let one = format!("/api/users/{owner}");
    assert_eq!(as_dev("PATCH", &one, mail.clone()).await.status(), 403);
    assert_eq!(as_dev("PUT", &one, mail.clone()).await.status(), 403);
    assert_eq!(as_dev("DELETE", &one, json!({})).await.status(), 403);
    assert_eq!(
        as_dev("PATCH", &format!("/api/users?filter=id%20%3D%3D%20%22{owner}%22"), mail.clone()).await.status(),
        403
    );
    assert_eq!(
        as_dev("POST", "/api/batch", json!([{ "do": "update", "table": "users", "id": owner, "row": mail }]))
            .await
            .status(),
        403
    );
    let r = as_dev("POST", "/admin/import/users", json!({ "rows": [{ "id": owner, "email": "dev+1@x.de" }] })).await;
    assert_eq!(r.json::<Value>().await.unwrap()["saved"], 0);
    let key = s.ok("POST", "/admin/keys", As::Admin, Some(json!({ "name": "k", "can": ["*:write"] }))).await["key"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(s.send("PATCH", &one, As::Token(&key), Some(mail)).await.0, 403);
    assert_eq!(as_dev("POST", "/admin/sql", json!({ "sql": "select 1", "write": true })).await.status(), 403);
    for q in ["pragma query_only = off", "attach database '/tmp/x.db' as x", "delete from _admins"] {
        assert_eq!(as_dev("POST", "/admin/sql", json!({ "sql": q })).await.status(), 422, "{q}");
    }
    assert_eq!(s.ok("GET", "/auth/me", As::Admin, None).await["user"]["email"], "owner@x.de");
    assert_eq!(s.send("DELETE", &one, As::Admin, None).await.0, 409, "the last owner stays");
}

both!(a_key_stays_in_its_tables, s, {
    let c =
        s.ok("POST", "/api/customers", As::Admin, Some(json!({ "name": "Ann", "phone": "555" }))).await["id"].clone();
    let v = s.ok("POST", "/api/visits", As::Admin, Some(json!({ "title": "v", "customer": c }))).await["id"]
        .as_str()
        .unwrap()
        .to_string();
    let key = async |can: Value| {
        s.ok("POST", "/admin/keys", As::Admin, Some(json!({ "name": "k", "can": can }))).await["key"]
            .as_str()
            .unwrap()
            .to_string()
    };
    let (visits, both, write) = (
        key(json!(["visits:read"])).await,
        key(json!(["visits:read", "customers:read"])).await,
        key(json!(["visits:write"])).await,
    );
    for path in [
        "/api/visits?select=title,customer.phone",
        "/api/visits?filter=customer.phone%20%3D%3D%20%22555%22",
        "/api/visits?sort=customer.phone",
        "/api/visits/group?by=customer.phone",
        &format!("/api/visits/{v}?select=customer.name"),
    ] {
        let (st, e) = s.send("GET", path, As::Token(&visits), None).await;
        assert!([400, 403].contains(&st) && e.to_string().contains("customers:read"), "{path}: {st} {e}");
        s.ok("GET", path, As::Token(&both), None).await;
    }
    let (st, e) = s
        .send("GET", "/api/customers?select=name,visits.title", As::Token(&key(json!(["customers:read"])).await), None)
        .await;
    assert_eq!(st, 403, "{e}");
    for body in [json!({}), json!({ "price": "2.00" })] {
        assert_eq!(s.ok("PATCH", &format!("/api/visits/{v}"), As::Token(&write), Some(body)).await, json!({ "id": v }));
    }
});

#[tokio::test(flavor = "multi_thread")]
async fn a_key_calls_only_functions_it_was_given_and_nobody_by_a_link() {
    use base64::Engine;
    let s = Server::start(None).await;
    let wat = r#"(module (memory (export "memory") 1) (data (i32.const 0) "{\"ok\":true}")
        (func (export "alloc") (param i32) (result i32) i32.const 1024)
        (func (export "handle") (param i32 i32) (result i64) i64.const 11))"#;
    let wasm = base64::engine::general_purpose::STANDARD.encode(wat::parse_str(wat).unwrap());
    s.ok("PUT", "/admin/functions/pay", As::Admin, Some(json!({ "wasm": wasm, "config": { "http": "admin" } }))).await;
    let key = async |can: &str| {
        s.ok("POST", "/admin/keys", As::Admin, Some(json!({ "name": "k", "can": [can] }))).await["key"]
            .as_str()
            .unwrap()
            .to_string()
    };
    assert_eq!(s.send("POST", "/fn/pay", As::Token(&key("visits:read").await), Some(json!({}))).await.0, 403);
    assert_eq!(s.send("POST", "/fn/pay", As::Token(&key("pay:call").await), Some(json!({}))).await.0, 200);
    assert_eq!(s.send("GET", "/fn/pay", As::Admin, None).await.0, 405);
}

both!(an_address_proven_later_takes_the_account, s, {
    let up = json!({ "email": "victim@x.de", "password": "of a stranger" });
    let stranger = s.ok("POST", "/auth/sign-up", As::Visitor, Some(up)).await["token"].as_str().unwrap().to_string();
    s.ok("POST", "/auth/link", As::Visitor, Some(json!({ "email": "victim@x.de" }))).await;
    let text = s.letter("victim@x.de", "link").await["body"].as_str().unwrap().to_string();
    let token = text.split("token=").nth(1).unwrap().split_whitespace().next().unwrap().to_string();
    s.ok("POST", "/auth/link/confirm", As::Visitor, Some(json!({ "token": token }))).await;
    assert_eq!(s.send("GET", "/auth/me", As::Token(&stranger), None).await.0, 401);
    let old = json!({ "email": "victim@x.de", "password": "of a stranger" });
    assert_eq!(s.send("POST", "/auth/sign-in", As::Visitor, Some(old)).await.0, 401);
});

both!(own_fields_follow_their_rules, s, {
    let add = |t: &str| toml::from_str::<crate::schema::Field>(t).unwrap();
    let mut n = (*s.app.schema()).clone();
    let users = &mut n.tables.get_mut("users").unwrap().fields;
    users.insert("credit".into(), add("type = 'int'\nwrite = \"auth.role == 'admin'\""));
    users.insert("risk".into(), add("type = 'text'\nhidden = true"));
    users.insert("score".into(), add("type = 'int'\nread = \"auth.role == 'admin'\""));
    s.ok("POST", "/admin/schema/apply", As::Admin, Some(json!({ "schema": n }))).await;

    let up = json!({ "email": "a@x.de", "password": "long enough", "credit": 5 });
    assert_eq!(s.send("POST", "/auth/sign-up", As::Visitor, Some(up)).await.0, 422);
    let made = json!({ "email": "a@x.de", "password": "long enough", "risk": "high", "score": 7, "credit": 1 });
    let id = s.ok("POST", "/admin/people", As::Admin, Some(made)).await["id"].as_str().unwrap().to_string();
    let v =
        s.ok("POST", "/auth/sign-in", As::Visitor, Some(json!({ "email": "a@x.de", "password": "long enough" }))).await;
    assert!(v["user"].get("risk").is_none(), "{v}");
    assert_eq!((&v["user"]["score"], &v["user"]["credit"]), (&Value::Null, &json!(1)));
    let t = v["token"].as_str().unwrap();
    s.ok("POST", "/api/visits", As::Admin, Some(json!({ "title": "v", "assignee": id }))).await;
    for name in ["risk", "score"] {
        assert_eq!(s.send("GET", &format!("/api/visits/group?by=auth.{name}"), As::Token(t), None).await.0, 400);
    }
    assert_eq!(s.titles("assignee == auth.id", As::Token(t)).await, ["v"]);
});

both!(people_made_by_the_api_can_enter, s, {
    s.ok("POST", "/api/users", As::Admin, Some(json!({ "email": "api@x.de" }))).await;
    s.ok("POST", "/admin/import/users", As::Admin, Some(json!({ "rows": [{ "email": "row@x.de" }] }))).await;
    for to in ["api@x.de", "row@x.de"] {
        s.ok("POST", "/auth/reset", As::Visitor, Some(json!({ "email": to }))).await;
        let text = s.letter(to, "reset").await["body"].as_str().unwrap().to_string();
        let token = text.split("token=").nth(1).unwrap().split_whitespace().next().unwrap().to_string();
        s.ok("POST", "/auth/reset/confirm", As::Visitor, Some(json!({ "token": token, "password": "long enough" })))
            .await;
        s.enter(to).await;
    }
});

both!(a_link_that_is_closed_stays_closed, s, {
    let mut n = (*s.app.schema()).clone();
    let more = Schema::from_toml(
        r#"
[tables.folders.rules]
read = "record.parent.owner == auth.id"
[tables.folders.fields]
name = { type = "text" }
owner = { type = "link", to = "users" }
parent = { type = "link", to = "folders" }
[tables.docs.rules]
read = "true"
[tables.docs.fields]
title = { type = "text" }
folder = { type = "link", to = "folders" }
[tables.reports.rules]
read = "true"
[tables.reports.fields]
text = { type = "text" }
author = { type = "link", to = "folders", read = "auth.role == 'admin'" }
"#,
    )
    .unwrap();
    for t in ["folders", "docs", "reports"] {
        n.tables.insert(t.into(), more.tables[t].clone());
    }
    s.ok("POST", "/admin/schema/apply", As::Admin, Some(json!({ "schema": n, "reason": "test" }))).await;
    let (anna, a) = s.person("anna", "user", "red").await;
    let (bob, b) = s.person("bob", "user", "red").await;
    let make = async |t: &str, r: Value| s.ok("POST", &format!("/api/{t}"), As::Admin, Some(r)).await["id"].clone();
    let root = make("folders", json!({ "name": "root", "owner": anna })).await;
    let f = make("folders", json!({ "name": "Invoices", "parent": root })).await;
    let own = make("folders", json!({ "name": "own", "owner": bob })).await;
    s.ok("PATCH", &format!("/api/folders/{}", own.as_str().unwrap()), As::Admin, Some(json!({ "parent": own }))).await;
    make("docs", json!({ "title": "d", "folder": f })).await;
    make("reports", json!({ "text": "r", "author": f })).await;
    let q = [("filter", "folder.name == 'Invoices'")];
    assert_eq!(s.get("docs", &q, As::Token(&a)).await.1["data"].as_array().unwrap().len(), 1);
    assert_eq!(s.get("docs", &q, As::Token(&b)).await.1["data"], json!([]));
    let (_, v) =
        s.get("folders", &[("select", "name,reports.text"), ("filter", "name == 'Invoices'")], As::Token(&a)).await;
    assert_eq!(v["data"][0]["reports"], json!([]), "who wrote it is closed, also from the other side");
});

both!(raw_sql_needs_proof_and_a_trial_leaves_nothing, s, {
    s.ok("POST", "/api/visits", As::Admin, Some(json!({ "title": "old" }))).await;
    let raw = |sql: &str| {
        Some(
            json!({ "migration": toml::to_string(&json!({ "raw": [{ "why": "t", "sqlite": sql, "postgres": sql }] })).unwrap() }),
        )
    };
    let check = async |sql: &str| s.send("POST", "/admin/schema/check", As::Admin, raw(sql)).await;
    let (st, r) = check("update visits set title = 'new'").await;
    assert!(st == 200 && r.get("error").is_none(), "{r}");
    // On Postgres the copy is inside the database in use, so SQL of your own is not run there.
    let tried = s.app.db.dialect() == crate::sql::Dialect::Sqlite;
    assert_eq!((r["took_ms"].is_number(), r["unmeasured"].is_string()), (tried, !tried), "{r}");
    for sql in [
        "update visits set title = 'new'; commit",
        "update visits set title = 'new'; commit; begin",
        "update visits set title = 'new'; rollback",
        "update visits set title = 'new'; begin",
    ] {
        assert_eq!(check(sql).await.1["error"].is_string(), tried, "{sql}");
        assert_eq!(s.send("POST", "/admin/schema/apply", As::Admin, raw(sql)).await.0, 422, "{sql}");
    }
    assert_eq!(s.titles("title != null", As::Admin).await, ["old"]);
    s.app.db.admin("update _sessions set sudo_at = 0", &[]).await.unwrap();
    assert_eq!(check("update visits set title = 'new'").await.0, 403);
});

both!(a_check_runs_on_a_copy_while_writes_go_on, s, {
    // What the copy has to carry: a search index, history, a computed column and links between tables.
    let mut n = (*s.app.schema()).clone();
    let v = n.tables.get_mut("visits").unwrap();
    v.options.search = vec!["title".into()];
    v.options.history = Some(30);
    v.fields.insert("twice".into(), toml::from_str("type = 'float'\ncomputed = 'record.hours * 2'").unwrap());
    s.ok("POST", "/admin/schema/apply", As::Admin, Some(json!({ "schema": n }))).await;
    for code in ["1", "2"] {
        let row = json!({ "title": "same", "code": code, "hours": 1.5 });
        let v = s.ok("POST", "/api/visits", As::Admin, Some(row)).await;
        s.ok("POST", "/api/photos", As::Admin, Some(json!({ "visit": v["id"] }))).await;
    }

    // Somebody in the middle of a write.
    let mut held = s.app.db.write(crate::db::Who::Admin).await.unwrap();
    held.query("update visits set title = 'held'", &[]).await.unwrap();
    let check = async |b: Value| {
        let sent = s.ok("POST", "/admin/schema/check", As::Admin, Some(b));
        tokio::time::timeout(std::time::Duration::from_secs(20), sent).await.expect("a check does not wait for writes")
    };

    let mut unique = n.clone();
    unique.tables.get_mut("visits").unwrap().fields["title"].unique = true;
    let r = check(json!({ "schema": unique })).await;
    assert!(r["error"].as_str().is_some_and(|e| e.contains("create unique index")), "two rows have one title: {r}");

    let mut next = n.clone();
    next.tables.get_mut("visits").unwrap().fields["price"] = toml::from_str("type = 'text'").unwrap();
    let pictures = next.tables.remove("photos").unwrap();
    next.tables.insert("pictures".into(), pictures);
    let r = check(json!({ "schema": next, "rename_table": [{ "from": "photos", "to": "pictures" }] })).await;
    assert!(r.get("error").is_none() && r["took_ms"].is_number(), "{r}");
    drop(held);
    assert_eq!(*s.app.schema(), n, "a check changes nothing");

    // A row and what links to it come between two tables of the copy. Tables go as they were made: filling `gate`
    // stops the copy with `customers` done and `kid` still to come. SQLite copies the file as of one moment.
    if s.app.db.dialect() == crate::sql::Dialect::Postgres {
        for sql in [
            "create function held() returns int language plpgsql immutable as $$ begin perform pg_advisory_xact_lock(7); return 1; end $$",
            "create table gate (a int, b int generated always as (held()) stored)",
            "insert into gate (a) values (1)",
            "create table kid (parent text references customers (id))",
        ] {
            s.app.db.admin(sql, &[]).await.unwrap();
        }
        let mut late = s.app.db.write(crate::db::Who::Admin).await.unwrap();
        late.batch("select pg_advisory_xact_lock(7)").await.unwrap();
        let add = async {
            tokio::time::sleep(std::time::Duration::from_secs(1)).await;
            for sql in [
                "insert into customers (id, created_at, updated_at, name) values ('late', now(), now(), 'late')",
                "insert into kid (parent) values ('late')",
            ] {
                late.batch(sql).await.unwrap();
            }
            late.commit().await.unwrap();
        };
        let (r, ()) = tokio::join!(check(json!({ "schema": next })), add);
        assert!(r.get("error").is_none(), "{r}");
    }

    // A view is tried: one that only reads needs no copy, and one that a change would break is named.
    let mut seen = n.clone();
    let view = "sql = 'select id, twice from visits'\n[fields.twice]\ntype = 'float'";
    seen.views.insert("doubles".into(), toml::from_str(view).unwrap());
    let r = check(json!({ "schema": seen })).await;
    assert!(r.get("error").is_none() && r["took_ms"] == 0, "{r}");
    s.ok("POST", "/admin/schema/apply", As::Admin, Some(json!({ "schema": seen }))).await;
    let mut gone = seen.clone();
    gone.tables.get_mut("visits").unwrap().fields.shift_remove("twice");
    let r = check(json!({ "schema": gone })).await;
    assert!(r["error"].as_str().is_some_and(|e| e.starts_with("view doubles")), "{r}");
    let mut n = seen;

    // An index removed by hand is not made again, also not on the copy.
    s.app.db.admin("drop index \"visits.code.key\"", &[]).await.unwrap();
    s.app.db.admin("update visits set code = 'twin'", &[]).await.unwrap();
    // A table made by hand whose rows Postgres keeps in parts, linked to a table that is copied.
    if !matches!(s.app.db.dialect(), crate::sql::Dialect::Sqlite) {
        for sql in [
            "create table parted (k int, visit text references visits (id)) partition by list (k)",
            "create table parted_1 partition of parted for values in (1)",
            // A link to rows in parts has one more entry in the catalog for each part.
            "create table shelf (k int primary key) partition by list (k)",
            "create table shelf_1 partition of shelf for values in (1)",
            "create table shelf_2 partition of shelf for values in (2)",
            "create table book (k int references shelf (k))",
            "insert into shelf values (1)",
            "insert into book values (1)",
            // Constraints that the rows there do not keep: Postgres lets them be.
            "alter table visits add constraint nobody check (title = 'nobody') not valid",
            "create unique index halfway on customers (company)",
            "update pg_index set indisvalid = false, indisready = false where indexrelid = 'halfway'::regclass",
            "insert into customers (id, created_at, updated_at, name, company) values ('c1', now(), now(), 'a', 'same')",
            "insert into customers (id, created_at, updated_at, name, company) values ('c2', now(), now(), 'b', 'same')",
        ] {
            s.app.db.admin(sql, &[]).await.unwrap();
        }
    }
    let more = &mut n;
    more.tables.get_mut("photos").unwrap().fields.insert("credit".into(), toml::from_str("type = 'text'").unwrap());
    let r = check(json!({ "schema": n })).await;
    assert!(r.get("error").is_none() && r["took_ms"].is_number(), "{r}");

    // A table of the schema that is not what the schema says leaves nothing to copy: that says nothing of the change.
    if !matches!(s.app.db.dialect(), crate::sql::Dialect::Sqlite) {
        s.app.db.admin("drop table photos cascade", &[]).await.unwrap();
        let r = check(json!({ "schema": n })).await;
        assert!(
            r.get("error").is_none() && r["unmeasured"].as_str().unwrap().ends_with("photos was changed by hand"),
            "{r}"
        );
    }
    if s.app.db.dialect() == crate::sql::Dialect::Postgres {
        assert_eq!(s.count("select count(*) from pg_namespace where nspname = '_velesdb_copy'").await, 0);
    } else {
        let left = std::fs::read_dir(&s.app.config.data).unwrap().map(|f| f.unwrap().file_name());
        assert!(left.into_iter().all(|f| !f.to_string_lossy().starts_with("check-")));
    }
});

both!(renames_undo_and_index_names, s, {
    let (anna, a) = s.person("anna", "user", "red").await;
    let v = s.ok("POST", "/api/visits", As::Admin, Some(json!({ "title": "v", "assignee": anna }))).await;
    let mut form = crate::files::Form::new(&s.app).unwrap();
    form.add(&s.app, "f.txt", b"body".to_vec()).await.unwrap();
    let id = form.save(&s.app, Some(&anna), true, None).await.unwrap().remove(0);
    let id = json!(id)["id"].as_str().unwrap().to_string();
    let p = s.ok("POST", "/api/photos", As::Token(&a), Some(json!({ "visit": v["id"], "file": [id] }))).await;
    let mut n = (*s.app.schema()).clone();
    let mut t = n.tables.remove("photos").unwrap();
    let f = t.fields.shift_remove("file").unwrap();
    t.fields.insert("pics".into(), f);
    n.tables.insert("pictures".into(), t);
    let b = json!({ "schema": n, "rename_table": [{ "from": "photos", "to": "pictures" }], "rename_field": [{ "table": "pictures", "from": "file", "to": "pics" }] });
    let r = s.ok("POST", "/admin/schema/diff", As::Admin, Some(b.clone())).await;
    assert_eq!(r["wider"], json!([]), "a new name gives no new access");
    s.ok("POST", "/admin/schema/apply", As::Admin, Some(b)).await;
    s.ok("GET", &format!("/files/{id}"), As::Token(&a), None).await;
    let one = format!("/api/pictures/{}", p["id"].as_str().unwrap());
    s.ok("PATCH", &one, As::Admin, Some(json!({ "pics": [id] }))).await;

    let before = (*s.app.schema()).clone();
    let mut n = before.clone();
    n.tables.get_mut("visits").unwrap().fields.shift_remove("title");
    let mut need = (*s.app.schema()).clone();
    need.tables.get_mut("visits").unwrap().fields["day"] = toml::from_str("type = 'text'").unwrap();
    let r = s.ok("POST", "/admin/schema/apply", As::Admin, Some(json!({ "schema": need }))).await;
    assert!(r["backup"].is_string(), "a new kind may lose values");
    s.undo().await;
    s.ok("POST", "/admin/schema/apply", As::Admin, Some(json!({ "schema": n }))).await;
    let r = s.undo().await;
    assert!(r["migration"].as_str().unwrap().contains("visits.title"));
    assert!(!s.app.schema().tables["visits"].fields["title"].required);

    let mut n = (*s.app.schema()).clone();
    let f = &mut n.tables.get_mut("pictures").unwrap().fields;
    f.insert("small".into(), toml::from_str("type = 'text'\ncomputed = 'lower(record.caption)'").unwrap());
    f.insert("spot".into(), toml::from_str("type = 'text'\ncomputed = 'lower(record.caption)'").unwrap());
    s.ok("POST", "/admin/schema/apply", As::Admin, Some(json!({ "schema": n }))).await;
    let mut to = n.clone();
    let mut t = to.tables.remove("pictures").unwrap();
    t.fields.shift_remove("small");
    t.fields.insert("tiny".into(), toml::from_str("type = 'text'").unwrap());
    t.fields["spot"] = toml::from_str("type = 'text'").unwrap();
    to.tables.insert("shots".into(), t);
    let b = json!({ "schema": to, "rename_table": [{ "from": "pictures", "to": "shots" }], "rename_field": [{ "table": "shots", "from": "small", "to": "tiny" }] });
    s.ok("POST", "/admin/schema/apply", As::Admin, Some(b)).await;
    s.undo().await;
    let f = &s.app.schema().tables["pictures"].fields;
    assert!(f["small"].computed.is_some() && f["spot"].computed.is_some());

    let mut n = (*s.app.schema()).clone();
    let add = Schema::from_toml("[tables.club.fields]\nteam_email = { type = \"text\", unique = true }\n[tables.club_team.fields]\nemail = { type = \"text\", unique = true }").unwrap();
    for t in ["club", "club_team"] {
        n.tables.insert(t.into(), add.tables[t].clone());
    }
    s.ok("POST", "/admin/schema/apply", As::Admin, Some(json!({ "schema": n }))).await;
    for (t, f) in [("club", "team_email"), ("club_team", "email")] {
        s.ok("POST", &format!("/api/{t}"), As::Admin, Some(json!({ f: "x" }))).await;
        assert_eq!(s.send("POST", &format!("/api/{t}"), As::Admin, Some(json!({ f: "x" }))).await.0, 409, "{t}.{f}");
    }
});

both!(a_text_becomes_an_address_only_when_it_is_one, s, {
    let c = s.ok("POST", "/api/visits", As::Admin, Some(json!({ "title": "v", "code": "abc" }))).await;
    let mut n = (*s.app.schema()).clone();
    n.tables.get_mut("visits").unwrap().fields["code"] = toml::from_str("type = 'email'").unwrap();
    let b = json!({ "schema": n });
    assert_eq!(s.send("POST", "/admin/schema/apply", As::Admin, Some(b.clone())).await.0, 422);
    s.ok("PATCH", &format!("/api/visits/{}", c["id"].as_str().unwrap()), As::Admin, Some(json!({ "code": "a@x.de" })))
        .await;
    s.ok("POST", "/admin/schema/apply", As::Admin, Some(b)).await;

    let at = format!("/api/visits/{}", c["id"].as_str().unwrap());
    let id = "01A2C354-569F-74DE-9113-9EFD5893C59A";
    for (kind, bad, good) in [("uuid", "nonsense", id), ("time", "25:00", "09:30")] {
        for (from, st) in [(bad, 422), (good, 200)] {
            n.tables.get_mut("visits").unwrap().fields["code"] = toml::from_str("type = 'text'").unwrap();
            s.send("POST", "/admin/schema/apply", As::Admin, Some(json!({ "schema": n }))).await;
            s.ok("PATCH", &at, As::Admin, Some(json!({ "code": from }))).await;
            n.tables.get_mut("visits").unwrap().fields["code"] = toml::from_str(&format!("type = '{kind}'")).unwrap();
            let r = s.send("POST", "/admin/schema/apply", As::Admin, Some(json!({ "schema": n }))).await;
            assert_eq!(r.0, st, "{from}: {}", r.1);
        }
        let v = s.ok("GET", &at, As::Admin, None).await;
        assert_eq!(v["code"], if kind == "uuid" { json!(id.to_lowercase()) } else { json!("09:30:00") });
    }
});

both!(written_sql_reads_everything_and_runs_nothing, s, {
    s.ok(
        "POST",
        "/api/visits",
        As::Admin,
        Some(json!({ "title": "v", "price": "1.50", "day": "2026-12-28", "done": true, "meta": { "a": 1 } })),
    )
    .await;
    let q = async |sql: &str| s.send("POST", "/admin/sql", As::Admin, Some(json!({ "sql": sql }))).await;
    let (st, r) = q("select * from visits").await;
    assert_eq!(st, 200, "{r}");
    assert_eq!(r["columns"].as_array().unwrap().len(), r["rows"][0].as_array().unwrap().len());
    let (_, r) = q("select title, id, title from visits").await;
    assert_eq!((&r["rows"][0][0], &r["rows"][0][2]), (&json!("v"), &json!("v")));
    for t in [
        "_accounts",
        "_sessions",
        "_codes",
        "_keys",
        "_state",
        "_webhooks",
        "_inbox",
        "_jobs",
        "_admins",
        "_sql_history",
    ] {
        let (st, r) = q(&format!("select * from {t}")).await;
        assert_eq!(st, 422, "{t}: {r}");
        assert_eq!(q(&format!("select count(*) from visits where exists (select 1 from {t})")).await.0, 422, "{t}");
    }
    for t in crate::db::OPEN {
        assert_eq!(q(&format!("select * from {t}")).await.0, 200, "{t}");
    }
    if matches!(s.app.db, crate::db::Db::Postgres(_)) {
        let (_, r) = q("select price, day, done from visits").await;
        assert_eq!(r["rows"], json!([["1.50", "2026-12-28", true]]));
        for sql in [
            "copy (select 1) to program 'true'",
            "do $$ begin perform set_config('role', 'postgres', true); execute 'copy (select 1) to program ''true'''; end $$",
        ] {
            assert_eq!(q(sql).await.0, 422, "{sql}");
        }
    }
});

#[tokio::test(flavor = "multi_thread")]
async fn whoever_is_not_in_the_team_can_still_leave() {
    let s = Server::start(None).await;
    let (_, t) = s.person("guest", "user", "red").await;
    let call = |m: &str, path: &str, b: Value| {
        s.http
            .request(m.parse().unwrap(), format!("{}{path}", s.url))
            .bearer_auth(&t)
            .header("x-velesdb-admin", "1")
            .json(&b)
            .send()
    };
    assert_eq!(call("GET", "/auth/me", json!({})).await.unwrap().json::<Value>().await.unwrap()["admin"], Value::Null);
    assert_eq!(call("GET", "/admin/overview", json!({})).await.unwrap().status(), 403);
    let owner = json!({ "email": "owner@x.de", "password": "long enough" });
    assert_eq!(call("POST", "/auth/sign-in", owner).await.unwrap().status(), 200);
    assert_eq!(call("POST", "/auth/sign-out", json!({})).await.unwrap().status(), 204);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_role_may_need_a_second_factor() {
    let s = Server::start(None).await;
    let mut n = (*s.app.schema()).clone();
    n.roles.get_mut("dispatcher").unwrap().mfa = true;
    s.ok("POST", "/admin/schema/apply", As::Admin, Some(json!({ "schema": n }))).await;
    let (_, t) = s.person("dora", "dispatcher", "red").await;
    assert_eq!(code(&s.get("visits", &[], As::Token(&t)).await.1), "mfa");
    s.ok("GET", "/auth/me", As::Token(&t), None).await;
    let (max, _) = s.person("max", "dispatcher", "red").await;
    s.ok("PUT", &format!("/admin/team/{max}"), As::Admin, Some(json!({ "role": "viewer" }))).await;
    let m = s.enter("max@x.de").await;
    for path in ["/api/visits", "/auth/me"] {
        let r = s.http.get(format!("{}{path}", s.url)).bearer_auth(&m).header("x-velesdb-as", "visitor");
        assert_eq!(code(&r.send().await.unwrap().json().await.unwrap()), "mfa", "{path}");
    }
    let mut key = crate::passkey::tests::SoftKey::new();
    let o = s.ok("POST", "/auth/passkeys/options", As::Token(&t), Some(json!({}))).await;
    let a = key.create("127.0.0.1", &s.url, o["challenge"].as_str().unwrap());
    s.ok("POST", "/auth/passkeys/add", As::Token(&t), Some(a)).await;
    assert_eq!(s.get("visits", &[], As::Token(&t)).await.0, 200);
}

#[tokio::test(flavor = "multi_thread")]
async fn keys_hear_only_what_they_were_given() {
    let s = Server::start(None).await;
    let k = s.ok("POST", "/admin/keys", As::Admin, Some(json!({ "name": "k", "can": ["visits:read"] }))).await;
    let k = k["key"].as_str().unwrap();
    assert_eq!(s.send("GET", "/events?channels=room:1", As::Token(k), None).await.0, 403);
}

#[tokio::test(flavor = "multi_thread")]
async fn letters_that_sign_in_are_for_owners() {
    let s = Server::start(None).await;
    let dev = s
        .ok("POST", "/admin/people", As::Admin, Some(json!({ "email": "dev@x.de", "password": "long enough" })))
        .await["id"]
        .as_str()
        .unwrap()
        .to_string();
    s.ok("PUT", &format!("/admin/team/{dev}"), As::Admin, Some(json!({ "role": "developer" }))).await;
    let t = s.enter("dev@x.de").await;
    let call = |path: &str, m: &str, b: Value| {
        let r = s
            .http
            .request(m.parse().unwrap(), format!("{}{path}", s.url))
            .bearer_auth(&t)
            .header("x-velesdb-admin", "1")
            .json(&b);
        async move { r.send().await.unwrap().status().as_u16() }
    };
    let body = json!({ "subject": "{{ link }}", "text": "x" });
    assert_eq!(call("/admin/templates/link", "PUT", body.clone()).await, 403);
    assert_eq!(call("/admin/templates/hello", "PUT", body).await, 204);
    assert_eq!(call(&format!("/admin/people/{dev}"), "PATCH", json!({ "email": "owner2@x.de" })).await, 403);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_database_has_one_secret() {
    let dir = tempfile::tempdir().unwrap();
    let config = |data: &str| Config {
        database: dir.path().join("t.db").to_str().unwrap().into(),
        data: dir.path().join(data),
        public_url: "http://x".into(),
        test_services: false,
        trust_proxy: false,
        panel: None,
    };
    let app = App::open(config("a")).await.unwrap();
    crate::functions::set_secret(&app, "TOKEN", "hush").await.unwrap();
    let name = backup::create(&app, app.backups.as_ref()).await.unwrap();
    assert!(App::open(config("b")).await.is_err());
    let (db, data) = (dir.path().join("c.db"), dir.path().join("c"));
    backup::restore(app.backups.as_ref(), &name, &backup::key(&app), db.to_str().unwrap(), &data).await.unwrap();
    let copy = App::open(Config { database: db.to_str().unwrap().into(), ..config("c") }).await.unwrap();
    assert_eq!(crate::functions::secret(&copy, "TOKEN").await.unwrap().as_deref(), Some("hush"));
}

both!(a_letter_never_removes_a_second_factor, s, {
    let up = json!({ "email": "eve@x.de", "password": "long enough" });
    let t = s.ok("POST", "/auth/sign-up", As::Visitor, Some(up)).await["token"].as_str().unwrap().to_string();
    let (st, e) = s.send("POST", "/auth/totp", As::Token(&t), Some(json!({}))).await;
    assert_eq!((st, code(&e)), (403, "verify"), "an address nobody proved gets no second factor");
    assert_eq!(s.send("POST", "/auth/passkeys/options", As::Token(&t), Some(json!({}))).await.0, 403);
    let b = json!({ "token": token_in(&s.letter("eve@x.de", "verify").await) });
    s.ok("POST", "/auth/verify", As::Token(&t), Some(b)).await;
    turn_totp_on(&s, &t).await;
    s.app.db.admin("update \"users\" set \"verified\" = $1", &[false.into()]).await.unwrap();
    s.ok("POST", "/auth/link", As::Visitor, Some(json!({ "email": "eve@x.de" }))).await;
    let b = json!({ "token": token_in(&s.letter("eve@x.de", "link").await) });
    let v = s.ok("POST", "/auth/link/confirm", As::Visitor, Some(b)).await;
    assert_eq!(v["methods"][0], "totp", "{v}");
});

both!(a_new_address_ends_what_the_old_one_opened, s, {
    let (id, t) = s.person("ann", "user", "red").await;
    s.ok("POST", "/auth/reset", As::Visitor, Some(json!({ "email": "ann@x.de" }))).await;
    let old = token_in(&s.letter("ann@x.de", "reset").await);
    let at = format!("/admin/people/{id}");
    let r = s.ok("PATCH", &at, As::Admin, Some(json!({ "email": "ann2@x.de" }))).await;
    assert_eq!(r["verified"], false);
    assert_eq!(s.send("GET", "/auth/me", As::Token(&t), None).await.0, 401);
    let b = json!({ "token": old, "password": "a whole new one" });
    assert_eq!(s.send("POST", "/auth/reset/confirm", As::Visitor, Some(b)).await.0, 410);
});

both!(a_new_address_ends_every_way_in, s, {
    let (id, t) = s.person("eve", "user", "red").await;
    turn_totp_on(&s, &t).await;
    s.ok("PATCH", &format!("/admin/people/{id}"), As::Admin, Some(json!({ "email": "ann@x.de" }))).await;
    let left =
        format!("select count(*) from _accounts where user_id = '{id}' and (password is not null or totp is not null)");
    assert_eq!(s.count(&left).await, 0);
    s.ok("POST", "/auth/link", As::Visitor, Some(json!({ "email": "ann@x.de" }))).await;
    let b = json!({ "token": token_in(&s.letter("ann@x.de", "link").await) });
    let v = s.ok("POST", "/auth/link/confirm", As::Visitor, Some(b)).await;
    assert!(v["token"].is_string(), "the factor of Eve asks nothing of Ann: {v}");

    let (bob, b) = s.person("bob", "user", "red").await;
    s.ok("PUT", &format!("/admin/team/{bob}"), As::Admin, Some(json!({ "role": "owner" }))).await;
    turn_totp_on(&s, &b).await;
    s.ok("PATCH", &format!("/api/users/{bob}"), As::Admin, Some(json!({ "email": "carl@x.de" }))).await;
    assert_eq!(s.count(&left.replace(&id, &bob)).await, 0, "the same for people of the studio");

    let owner = s.ok("GET", "/auth/me", As::Admin, None).await["user"]["id"].as_str().unwrap().to_string();
    s.ok("PATCH", &format!("/admin/people/{owner}"), As::Admin, Some(json!({ "email": "new@x.de" }))).await;
    assert_eq!(
        s.count("select count(*) from _accounts where password is not null").await,
        1,
        "an owner who changes their own still gets in"
    );
});

both!(switched_off_ways_stay_shut, s, {
    s.person("ann", "user", "red").await;
    s.ok("POST", "/auth/reset", As::Visitor, Some(json!({ "email": "ann@x.de" }))).await;
    let t = token_in(&s.letter("ann@x.de", "reset").await);
    s.ok("PATCH", "/admin/settings", As::Admin, Some(json!({ "password": false, "passkey": false }))).await;
    let b = json!({ "token": t, "password": "a whole new one" });
    assert_eq!(s.send("POST", "/auth/reset/confirm", As::Visitor, Some(b)).await.0, 403);
    assert_eq!(s.send("POST", "/auth/reset", As::Visitor, Some(json!({ "email": "ann@x.de" }))).await.0, 403);
    let b = json!({ "id": "x", "client_data": "", "auth_data": "", "signature": "" });
    let (_, e) = s.send("POST", "/auth/passkey", As::Visitor, Some(b)).await;
    assert_eq!(code(&e), "forbidden");
    s.ok("PATCH", "/admin/settings", As::Admin, Some(json!({ "password": true, "read_only": true }))).await;
    let b = json!({ "email": "late@x.de", "password": "long enough" });
    assert_eq!(s.send("POST", "/auth/sign-up", As::Visitor, Some(b)).await.0, 503);
    assert_eq!(s.count("select count(*) from \"users\" where \"email\" = 'late@x.de'").await, 0);
});

both!(an_owner_always_stays, s, {
    let (id, t) = s.person("second", "user", "red").await;
    s.ok("PUT", &format!("/admin/team/{id}"), As::Admin, Some(json!({ "role": "owner" }))).await;
    let first = s.ok("GET", "/auth/me", As::Admin, None).await["user"]["id"].as_str().unwrap().to_string();
    let drop = |t: String, who: String| {
        let r = s.http.delete(format!("{}/admin/team/{who}", s.url)).bearer_auth(t).header("x-velesdb-admin", "1");
        async move { r.send().await.unwrap().status().as_u16() }
    };
    tokio::join!(drop(s.owner.clone(), id.clone()), drop(t, first.clone()));
    assert_eq!(s.count("select count(*) from _admins where role = 'owner'").await, 1);

    let last = s.app.db.admin_read("select user_id from _admins", &[]).await.unwrap()[0][0].text();
    let t = if last == first { s.enter("owner@x.de").await } else { s.enter("second@x.de").await };
    let r = s
        .http
        .patch(format!("{}/admin/people/{last}", s.url))
        .bearer_auth(t)
        .header("x-velesdb-admin", "1")
        .json(&json!({ "banned_until": "2126-01-01T00:00:00Z" }));
    assert_eq!(r.send().await.unwrap().status(), 409, "the last owner cannot be blocked");
});

both!(a_borrowed_session_ends_with_its_owner, s, {
    let (ann, _) = s.person("ann", "user", "red").await;
    let (id, t) = s.person("second", "user", "red").await;
    s.ok("PUT", &format!("/admin/team/{id}"), As::Admin, Some(json!({ "role": "owner" }))).await;
    let r = s
        .http
        .post(format!("{}/admin/people/{ann}/enter", s.url))
        .bearer_auth(t)
        .header("x-velesdb-admin", "1")
        .json(&json!({ "reason": "help" }));
    let v: Value = r.send().await.unwrap().json().await.unwrap();
    let as_ann = v["token"].as_str().unwrap().to_string();
    s.ok("GET", "/auth/me", As::Token(&as_ann), None).await;
    s.ok("DELETE", &format!("/admin/team/{id}"), As::Admin, None).await;
    assert_eq!(s.send("GET", "/auth/me", As::Token(&as_ann), None).await.0, 401);
});

both!(a_deleted_person_leaves_nothing_behind, s, {
    s.ok("POST", "/admin/schema/apply", As::Admin, Some(with_options(&s, "users", json!({ "history": 30 })))).await;
    let (id, t) = s.person("zoe", "user", "red").await;
    let f = reqwest::multipart::Form::new().part("file", reqwest::multipart::Part::bytes(b"x").file_name("zoe.txt"));
    s.http.post(format!("{}/files", s.url)).bearer_auth(&t).multipart(f).send().await.unwrap();
    s.ok("POST", "/auth/link", As::Visitor, Some(json!({ "email": "zoe@x.de" }))).await;
    s.letter("zoe@x.de", "link").await;
    s.ok("PATCH", &format!("/api/users/{id}"), As::Admin, Some(json!({ "name": "Zoe Zebra" }))).await;
    s.ok("DELETE", "/auth/me", As::Token(&t), None).await;
    let last = "select count(*) from _logs where method = 'DELETE' and path = '/auth/me'";
    for _ in 0..200 {
        if s.count(last).await == 1 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert_eq!(s.count(last).await, 1);
    let clean = "update _jobs set run_at = 0 where kind = 'forget'";
    s.app.db.admin(clean, &[]).await.unwrap();
    s.app.job_ready.notify_one();
    for _ in 0..200 {
        if s.count("select count(*) from _jobs where kind = 'forget' and status <> 'done'").await == 0 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    for (table, cols) in [
        ("_events", "cast(body as text) || coalesce(cast(before as text), '')"),
        ("_inbox", "recipient || body"),
        ("_codes", "coalesce(email, '') || coalesce(user_id, '')"),
        ("_files", "coalesce(owner, '')"),
        ("_track", "coalesce(person, '')"),
        ("_logs", "coalesce(user_id, '')"),
        ("_audit", "detail"),
        ("_idempotency", "key || body"),
        ("_jobs", "payload"),
        ("_history", "coalesce(body, '') || record_id || who"),
        ("_sql_history", "sql || user_id"),
    ] {
        let sql = format!(
            "select count(*) from {table} where lower({cols}) like '%zebra%' or {cols} like '%zoe@x.de%' or {cols} like '%{id}%'"
        );
        assert_eq!(s.count(&sql).await, 0, "{table} still knows the person");
    }
});

both!(an_old_version_neither_deletes_nor_brings_back, s, {
    let v = s.ok("POST", "/api/visits", As::Admin, Some(json!({ "title": "a" }))).await;
    let id = v["id"].as_str().unwrap();
    let old = v["updated_at"].as_str().unwrap().to_string();
    let send = async |method: &str, seen: &str| {
        let r = s
            .http
            .request(method.parse().unwrap(), format!("{}/api/visits/{id}", s.url))
            .bearer_auth(&s.owner)
            .header("x-velesdb-admin", "1")
            .header("if-match", format!("\"{seen}\""))
            .json(&json!({ "title": "back" }));
        r.send().await.unwrap().status().as_u16()
    };
    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    let new = s.ok("PATCH", &format!("/api/visits/{id}"), As::Admin, Some(json!({ "title": "b" }))).await;
    let new = new["updated_at"].as_str().unwrap();
    assert_eq!((send("DELETE", &old).await, send("DELETE", "nonsense").await), (412, 412));
    assert_eq!(s.titles("true", As::Admin).await, ["b"]);
    assert_eq!(send("DELETE", new).await, 204);
    assert_eq!((send("PUT", new).await, send("DELETE", new).await), (412, 412));
    assert!(s.titles("true", As::Admin).await.is_empty());
});

both!(two_saves_at_once_do_not_both_win, s, {
    let v = s.ok("POST", "/api/visits", As::Admin, Some(json!({ "title": "start" }))).await;
    let save = |title: &'static str| {
        let r = s
            .http
            .patch(format!("{}/api/visits/{}", s.url, v["id"].as_str().unwrap()))
            .bearer_auth(&s.owner)
            .header("x-velesdb-admin", "1")
            .header("if-match", format!("\"{}\"", v["updated_at"].as_str().unwrap()))
            .json(&json!({ "title": title }));
        async move { r.send().await.unwrap().status().as_u16() }
    };
    let (a, b, c, d) = tokio::join!(save("a"), save("b"), save("c"), save("d"));
    let won = [a, b, c, d].iter().filter(|x| **x == 200).count();
    assert_eq!(won, 1, "{:?}", [a, b, c, d]);
});

both!(a_link_does_not_tell_what_is_there, s, {
    s.ok(
        "POST",
        "/admin/schema/apply",
        As::Admin,
        Some(json!({ "name": "notes", "toml": format!("{SCHEMA}\n[tables.notes.rules]\nread = \"auth.id != null\"\ncreate = \"auth.id != null\"\n[tables.notes.fields]\ncustomer = {{ type = \"link\", to = \"customers\" }}\n") })),
    )
    .await;
    let red = s.ok("POST", "/api/customers", As::Admin, Some(json!({ "name": "R", "company": "red" }))).await;
    let blue = s.ok("POST", "/api/customers", As::Admin, Some(json!({ "name": "B", "company": "blue" }))).await;
    let (_, t) = s.person("ann", "user", "red").await;
    let make = |id: Value| s.send("POST", "/api/notes", As::Token(&t), Some(json!({ "customer": id })));
    assert_eq!(make(red["id"].clone()).await.0, 201);
    let hidden = make(blue["id"].clone()).await;
    let absent = make("00000000-0000-7000-8000-000000000000".into()).await;
    assert_eq!(hidden, absent);
    assert!(hidden.0 >= 400);
});

both!(search_knows_other_alphabets, s, {
    s.ok("POST", "/api/visits", As::Admin, Some(json!({ "title": "ЗАМЕНА Кабеля" }))).await;
    s.ok("POST", "/api/visits", As::Admin, Some(json!({ "title": "ÄRGER" }))).await;
    for (q, n) in [("замена", 1), ("КАБЕЛЯ", 1), ("ärger", 1), ("argel", 0)] {
        let (_, v) = s.get("visits", &[("search", q)], As::Admin).await;
        assert_eq!(v["data"].as_array().unwrap().len(), n, "{q}");
    }
});

both!(a_stream_ends_with_the_rights_behind_it, s, {
    let (id, t) = s.person("dev", "user", "red").await;
    s.ok("PUT", &format!("/admin/team/{id}"), As::Admin, Some(json!({ "role": "viewer" }))).await;
    let sub = crate::services::urlencode(r#"[{"table":"visits"}]"#);
    let mut r = s
        .http
        .get(format!("{}/events?sub={sub}", s.url))
        .bearer_auth(&t)
        .header("x-velesdb-admin", "1")
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
    s.ok("DELETE", &format!("/admin/team/{id}"), As::Admin, None).await;
    s.ok("POST", "/api/visits", As::Admin, Some(json!({ "title": "after" }))).await;
    let mut got = String::new();
    let ended = tokio::time::timeout(std::time::Duration::from_secs(20), async {
        while let Ok(Some(c)) = r.chunk().await {
            got += &String::from_utf8_lossy(&c);
        }
    });
    assert!(ended.await.is_ok(), "the stream goes on");
    assert!(!got.contains("after"), "{got}");
});

both!(what_was_confirmed_is_what_runs, s, {
    s.ok("POST", "/admin/changes", As::Admin, Some(json!({ "name": "one" }))).await;
    let c = s.ok("GET", "/admin/changes/one", As::Admin, None).await;
    let with = |max: f64, at: &Value| {
        let mut n = (*s.app.schema()).clone();
        n.tables.get_mut("customers").unwrap().fields["name"].max = Some(max);
        json!({ "schema": n, "updated_at": at })
    };
    let mine = s.ok("PUT", "/admin/changes/one", As::Admin, Some(with(10.0, &c["updated_at"]))).await;
    let (st, e) = s.send("PUT", "/admin/changes/one", As::Admin, Some(with(20.0, &c["updated_at"]))).await;
    assert_eq!((st, code(&e)), (409, "changed"));
    s.ok("PUT", "/admin/changes/one", As::Admin, Some(with(30.0, &mine["updated_at"]))).await;
    let (st, _) = s.send("POST", "/admin/changes/one/apply", As::Admin, Some(json!({ "hash": mine["hash"] }))).await;
    assert_eq!(st, 409, "somebody changed it after it was read");
    let (st, e) = s.send("POST", "/admin/migrations/undo", As::Admin, Some(json!({ "name": "other" }))).await;
    assert_eq!((st, code(&e)), (409, "moved"));
});

both!(secrets_are_given_by_owners, s, {
    let (id, t) = s.person("dev", "user", "red").await;
    s.ok("PUT", &format!("/admin/team/{id}"), As::Admin, Some(json!({ "role": "developer" }))).await;
    s.ok("PUT", "/admin/secrets/API", As::Admin, Some(json!({ "value": "s3cret" }))).await;
    let wasm = crate::crypto::b64(
        &wat::parse_str(
            r#"(module (import "velesdb" "call" (func (param i32 i32) (result i64))) (memory (export "memory") 1)
               (func (export "alloc") (param i32) (result i32) (i32.const 0))
               (func (export "handle") (param i32 i32) (result i64) (i64.const 0)))"#,
        )
        .unwrap(),
    );
    let put = |t: String, b: Value| {
        let r = s.http.put(format!("{}/admin/functions/f", s.url)).bearer_auth(t).header("x-velesdb-admin", "1");
        async move { r.json(&b).send().await.unwrap().status().as_u16() }
    };
    let with = json!({ "wasm": wasm, "config": { "secrets": ["API"] } });
    assert_eq!(put(t.clone(), with.clone()).await, 422);
    assert_eq!(put(s.owner.clone(), with.clone()).await, 204);
    assert_eq!(put(t.clone(), with).await, 422, "new code would get the secret too");
    let kept = json!({ "wasm": "", "config": { "secrets": ["API"], "on": ["visits.create"] } });
    assert_eq!(put(t.clone(), kept).await, 204);
    assert_eq!(put(t, json!({ "wasm": "", "config": { "on": ["nosuch.update"] } })).await, 422);
    let l = s.ok("GET", "/admin/functions", As::Admin, None).await;
    assert_eq!(l["data"][0]["config"]["on"], json!(["visits.insert"]));
});

both!(a_checked_import_saves_nothing, s, {
    let b = |check: bool| Some(json!({ "rows": [{ "title": "a" }, { "title": "b" }], "check": check }));
    let r = s.ok("POST", "/admin/import/visits", As::Admin, b(true)).await;
    assert_eq!((&r["saved"], &r["errors"]), (&json!(0), &json!([])));
    assert_eq!(s.count("select count(*) from \"visits\"").await, 0);
    assert_eq!(s.ok("POST", "/admin/import/visits", As::Admin, b(false)).await["saved"], 2);
});

both!(letters_lead_to_the_app, s, {
    s.ok("PATCH", "/admin/settings", As::Admin, Some(json!({ "app_url": "https://app.example.com/" }))).await;
    let link = async |to: &str| {
        s.ok("POST", "/auth/link", As::Visitor, Some(json!({ "email": to }))).await;
        s.letter(to, "link").await["body"].as_str().unwrap().to_string()
    };
    s.person("ann", "user", "red").await;
    assert!(link("ann@x.de").await.contains("https://app.example.com/auth/link?token="));
    assert!(link("owner@x.de").await.contains(&format!("{}/auth/link?token=", s.url)));
    let bad = json!({ "app_url": "http://evil.example.com" });
    assert_eq!(s.send("PATCH", "/admin/settings", As::Admin, Some(bad)).await.0, 422);
});

#[tokio::test(flavor = "multi_thread")]
async fn others_on_the_machine_read_nothing() {
    use std::os::unix::fs::PermissionsExt;
    let s = Server::start(None).await;
    let mode = |p: std::path::PathBuf| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(s._dir.path().join("t.db")), 0o600);
    assert_eq!(mode(s._dir.path().join("data")), 0o700);
}

both!(sign_up_does_not_tell_who_is_here, s, {
    let (ann, _) = s.person("ann", "user", "red").await;
    s.ok("PATCH", "/admin/settings", As::Admin, Some(json!({ "verify_email": true }))).await;
    let up = |e: &str| Some(json!({ "email": e, "password": "long enough" }));
    let known = s.send("POST", "/auth/sign-up", As::Visitor, up("ann@x.de")).await;
    assert_eq!(known, s.send("POST", "/auth/sign-up", As::Visitor, up("new@x.de")).await);
    assert_eq!(known.0, 202);
    let mut n = (*s.app.schema()).clone();
    let f = &mut n.tables.get_mut("users").unwrap().fields;
    for (k, v) in [
        ("photo", json!({ "type": "files" })),
        ("shop", json!({ "type": "link", "to": "customers" })),
        ("nick", json!({ "type": "text", "unique": true })),
    ] {
        f.insert(k.into(), serde_json::from_value(v).unwrap());
    }
    s.ok("POST", "/admin/schema/apply", As::Admin, Some(json!({ "schema": n }))).await;
    s.ok("PATCH", &format!("/admin/people/{ann}"), As::Admin, Some(json!({ "nick": "taken" }))).await;
    let gone = "01a2c354-569f-74de-9113-9efd5893c59a";
    for (k, v) in [("photo", json!([gone])), ("shop", json!(gone)), ("nick", json!("taken"))] {
        let up = |e: &str| Some(json!({ "email": e, "password": "long enough", k: v }));
        let known = s.send("POST", "/auth/sign-up", As::Visitor, up("ann@x.de")).await;
        assert!(known.0 >= 400, "{k}: {}", known.1);
        assert_eq!(known, s.send("POST", "/auth/sign-up", As::Visitor, up("other@x.de")).await, "{k}");
    }
    s.letter("ann@x.de", "reset").await;
    s.letter("new@x.de", "verify").await;
});

both!(sign_up_hides_a_collision_on_email_length, s, {
    s.person("ann", "user", "red").await;
    s.ok("PATCH", "/admin/settings", As::Admin, Some(json!({ "verify_email": true }))).await;
    let mut n = (*s.app.schema()).clone();
    let len = json!({ "type": "int", "computed": "length(record.email)", "unique": true, "personal": true });
    n.tables.get_mut("users").unwrap().fields.insert("size".into(), serde_json::from_value(len).unwrap());
    s.ok("POST", "/admin/schema/apply", As::Admin, Some(json!({ "schema": n }))).await;
    let up = |e: &str| Some(json!({ "email": e, "password": "long enough" }));
    let known = s.send("POST", "/auth/sign-up", As::Visitor, up("ann@x.de")).await;
    assert_eq!(known.0, 202);
    assert_eq!(known, s.send("POST", "/auth/sign-up", As::Visitor, up("new@x.de")).await);

    let mut n = (*s.app.schema()).clone();
    let f = &mut n.tables.get_mut("users").unwrap().fields;
    f.shift_remove("size");
    f.insert("handle".into(), serde_json::from_value(json!({ "type": "text" })).unwrap());
    let key = json!({ "type": "text", "computed": "lower(record.handle)", "unique": true, "hidden": true });
    f.insert("handle_key".into(), serde_json::from_value(key).unwrap());
    s.ok("POST", "/admin/schema/apply", As::Admin, Some(json!({ "schema": n }))).await;
    let up = |e: &str, h: &str| Some(json!({ "email": e, "password": "long enough", "handle": h }));
    assert_eq!(s.send("POST", "/auth/sign-up", As::Visitor, up("bob@x.de", "bob")).await.0, 202);
    let known = s.send("POST", "/auth/sign-up", As::Visitor, up("ann@x.de", "Bob")).await;
    assert_eq!(known.0, 409, "no letter comes, so none is promised");
    assert_eq!(known, s.send("POST", "/auth/sign-up", As::Visitor, up("another@x.de", "Bob")).await);
});

both!(sign_up_hides_an_address_that_the_schema_looks_at, s, {
    let (ann, _) = s.person("ann", "user", "red").await;
    s.ok("PATCH", "/admin/settings", As::Admin, Some(json!({ "verify_email": true }))).await;
    let mut n = (*s.app.schema()).clone();
    let f = &mut n.tables.get_mut("users").unwrap().fields;
    for (k, v) in [
        ("nick", json!({ "type": "text", "unique": true })),
        ("handle", json!({ "type": "text", "check": "starts_with(record.email, record.handle)" })),
        ("login", json!({ "type": "text", "computed": "lower(record.email)", "unique": true, "personal": true })),
        ("seen", json!({ "type": "datetime", "auto": "update" })),
    ] {
        f.insert(k.into(), serde_json::from_value(v).unwrap());
    }
    s.ok("POST", "/admin/schema/apply", As::Admin, Some(json!({ "schema": n }))).await;
    for handle in ["ann", "zzz"] {
        let up = |e: &str| Some(json!({ "email": e, "password": "long enough", "handle": handle }));
        let known = s.send("POST", "/auth/sign-up", As::Visitor, up("ann@x.de")).await;
        assert_eq!(known.0, if handle == "ann" { 202 } else { 422 }, "{}", known.1);
        assert_eq!(known, s.send("POST", "/auth/sign-up", As::Visitor, up("anna@x.de")).await, "{handle}");
    }

    s.ok("PATCH", &format!("/admin/people/{ann}"), As::Admin, Some(json!({ "nick": "taken" }))).await;
    let up = |e: &str| Some(json!({ "email": e, "password": "long enough", "handle": "an", "nick": "taken" }));
    let known = s.send("POST", "/auth/sign-up", As::Visitor, up("ann@x.de")).await;
    assert_eq!((known.0, &known.1["error"]["fields"]["nick"]), (409, &json!("is already taken")));
    assert_eq!(known, s.send("POST", "/auth/sign-up", As::Visitor, up("ann2@x.de")).await, "a check on the address");

    let long = format!("@{}com", format!("{}.", "a".repeat(60)).repeat(4));
    s.ok("PATCH", &format!("/admin/people/{ann}"), As::Admin, Some(json!({ "email": format!("a{long}") }))).await;
    for name in ["a", "b"] {
        let b = json!({ "email": format!("{name}{long}"), "password": "long enough" });
        assert_eq!(s.send("POST", "/auth/sign-up", As::Visitor, Some(b)).await.0, 202, "{name}");
    }

    let one = format!("/admin/people/{ann}");
    s.ok("PATCH", &one, As::Admin, Some(json!({ "verified": false }))).await;
    let mut n = (*s.app.schema()).clone();
    n.tables.get_mut("users").unwrap().fields["handle"].check = Some("record.verified == false".into());
    s.ok("POST", "/admin/schema/apply", As::Admin, Some(json!({ "schema": n }))).await;
    let set = "update \"users\" set \"seen\" = null";
    s.app.db.admin(set, &[]).await.unwrap();
    assert!(crate::auth::prove_email(&s.app, &ann, "ann@x.de").await.is_err(), "the address has changed since");
    assert_eq!(s.ok("GET", &format!("/api/users/{ann}"), As::Admin, None).await["verified"], false);
    let now = format!("a{long}");
    crate::auth::prove_email(&s.app, &ann, &now).await.unwrap();
    let v = s.ok("GET", &format!("/api/users/{ann}"), As::Admin, None).await;
    assert!(v["verified"] == true && v["seen"].is_string(), "{v}");

    use crate::auth::Way;
    let pass = async |new: &str, way: Way<'_>| {
        crate::auth::set_password(&s.app, &ann, new.into(), None, &[way]).await.map_err(|e| e.code)
    };
    let open = async |way: Way<'_>| {
        crate::auth::open_session(&s.app, &ann, &Default::default(), "x", false, None, &[way]).await.map_err(|e| e.code)
    };
    let hash = async || {
        let r = s.app.db.admin_read("select password from _accounts where user_id = $1", &[ann.clone().into()]).await;
        r.unwrap()[0][0].text()
    };
    pass("first password", Way::Email(&now)).await.unwrap();
    let old = hash().await;
    open(Way::Password(&old)).await.unwrap();
    let ticket = async || crate::auth::put_code(&s.app, "mfa", Some(&ann), None, "password", 60_000).await.unwrap().0;
    let once = crate::crypto::sha(ticket().await);
    open(Way::Ticket(&once)).await.unwrap();
    assert_eq!(open(Way::Ticket(&once)).await.err(), Some("expired"));
    let late = crate::crypto::sha(ticket().await);
    s.app.db.admin("update _codes set expires_at = 1 where hash = $1", &[late.clone().into()]).await.unwrap();
    assert_eq!(open(Way::Ticket(&late)).await.err(), Some("expired"));
    let ticket = ticket().await;
    pass("second password", Way::Email(&now)).await.unwrap();
    let gone = [
        Way::Email("ann@x.de"),
        Way::Password(&old),
        Way::Identity("clerk"),
        Way::Passkey("x"),
        Way::Session("x"),
        Way::Ticket(&crate::crypto::sha(&ticket)),
        Way::Totp,
    ];
    for (n, way) in gone.into_iter().enumerate() {
        assert_eq!(open(way).await.err(), Some("expired"), "{n}");
        assert_eq!(pass("third password", way).await.err(), Some("expired"), "{n}");
    }
    assert_eq!(s.count(&format!("select count(*) from _sessions where user_id = '{ann}'")).await, 0);
    open(Way::Password(&hash().await)).await.unwrap();
});

both!(unique_keys_respect_field_access, s, {
    let mut n = (*s.app.schema()).clone();
    let t = n.tables.get_mut("visits").unwrap();
    t.fields["done"].hidden = true;
    t.fields["done"].default = Some(false.into());
    t.indexes.push(crate::schema::Index { fields: vec!["title".into(), "done".into()], unique: true });
    let diff = s.ok("POST", "/admin/schema/diff", As::Admin, Some(json!({ "schema": n }))).await;
    assert!(diff["problems"].to_string().contains("hidden"), "{diff}");

    let (anna, token) = s.person("anna", "user", "red").await;
    let mut restricted = n.clone();
    let t = restricted.tables.get_mut("visits").unwrap();
    t.fields["done"].hidden = false;
    t.fields["done"].read = Some("auth.role == 'dispatcher'".into());
    t.rules.create = Some("true".into());
    s.ok("POST", "/admin/schema/apply", As::Admin, Some(json!({ "schema": restricted, "reason": "test" }))).await;
    let add = |title: &str| Some(json!({ "title": title, "assignee": anna }));
    let v = s.ok("POST", "/api/visits", As::Admin, add("first")).await;
    s.ok("POST", "/api/visits", As::Admin, add("taken")).await;
    let at = format!("/api/visits/{}", v["id"].as_str().unwrap());
    let user = As::Token(&token);
    for title in ["taken", "free"] {
        assert_eq!(s.send("POST", "/api/visits", user, add(title)).await.0, 403);
        for b in [json!({"title": title}), json!({"title": title, "done": false})] {
            let (st, v) = s.send("PATCH", &at, user, Some(b)).await;
            assert_eq!(st, 403, "{v}");
        }
    }
    s.ok("PATCH", &at, user, Some(json!({"hours": 3}))).await;
    let (_, dispatcher) = s.person("boss", "dispatcher", "red").await;
    s.ok("PATCH", &at, As::Token(&dispatcher), Some(json!({"title": "free"}))).await;
    let mut empty = (*s.app.schema()).clone();
    let t = empty.tables.get_mut("visits").unwrap();
    t.fields["done"].default = None;
    t.indexes.clear();
    let none = json!({ "type": "bool", "computed": "record.done == null", "read": "auth.role == 'dispatcher'" });
    t.fields.insert("none".into(), serde_json::from_value(none).unwrap());
    t.indexes.push(crate::schema::Index { fields: vec!["title".into(), "none".into()], unique: true });
    s.ok("POST", "/admin/schema/apply", As::Admin, Some(json!({ "schema": empty }))).await;
    assert_eq!(s.send("POST", "/api/visits", user, add("empty")).await.0, 403, "an empty value can be a part of a key");
    // An existing project may predate the schema check.
    s.app.set_schema(n);
    let r = s.send("PATCH", &at, user, Some(json!({"title": "taken"}))).await;
    assert_eq!(r.0, 403, "{}", r.1);
    assert!(!r.1.to_string().contains("done"));
});

both!(unique_keys_do_not_compare_closed_values, s, {
    let (dev, token) = s.person("dev", "user", "red").await;
    s.ok("PUT", &format!("/admin/team/{dev}"), As::Admin, Some(json!({ "role": "developer" }))).await;
    let add = async |phone: &str, branch: &str| {
        let b = json!({ "name": "C", "phone": phone, "company": branch });
        s.ok("POST", "/api/customers", As::Admin, Some(b)).await["id"].clone()
    };
    add("123", "A").await;
    let same = add("123", "B").await;
    let other = add("456", "B").await;
    for computed in [false, true] {
        let mut n = (*s.app.schema()).clone();
        let t = n.tables.get_mut("customers").unwrap();
        t.fields["phone"].personal = true;
        t.fields["phone"].hidden = false;
        if computed {
            t.indexes.clear();
            let key = json!({ "type": "text", "personal": true, "unique": true, "hidden": true,
                "computed": "record.phone + record.company" });
            t.fields.insert("combined".into(), serde_json::from_value(key).unwrap());
        } else {
            t.indexes.push(serde_json::from_value(json!({ "fields": ["phone", "company"], "unique": true })).unwrap());
        }
        s.ok("POST", "/admin/schema/apply", As::Admin, Some(json!({ "schema": n }))).await;
        let trial = async |id: &Value, company: &str| {
            let b = json!({ "check": true, "rows": [{ "id": id, "company": company }] });
            let r = s
                .http
                .post(format!("{}/admin/import/customers", s.url))
                .bearer_auth(&token)
                .header("x-velesdb-admin", "1")
                .json(&b)
                .send()
                .await
                .unwrap();
            (r.status().as_u16(), r.json::<Value>().await.unwrap())
        };
        let refused = trial(&same, "A").await;
        assert_eq!(refused, trial(&other, "A").await, "computed = {computed}");
        assert_eq!(trial(&same, "B").await.1["errors"], json!([]), "what stays the same asks nothing");
        assert_eq!(refused.1["errors"][0]["fields"]["company"], "is checked against personal data");
    }
});

both!(personal_fields_need_the_right, s, {
    use crate::schema::{Field, Kind};
    let mut n = (*s.app.schema()).clone();
    let files = Field { personal: true, ..Field::of(Kind::Files) };
    let f = &mut n.tables.get_mut("customers").unwrap().fields;
    f.insert("passport".into(), files);
    (f["phone"].personal, f["phone"].unique) = (true, true);
    f.insert("credit".into(), Field { personal: true, ..Field::of(Kind::Int) });
    f.insert("owes".into(), Field { check: Some("record.owes <= record.credit".into()), ..Field::of(Kind::Int) });
    let users = n.tables.get_mut("users").unwrap();
    users.rules.read = Some("record.id == auth.id".into());
    users.options.search = vec!["name".into()];
    users.fields.insert("phone".into(), Field { personal: true, unique: true, ..Field::of(Kind::Text) });
    let login = json!({ "type": "text", "computed": "lower(record.email)", "unique": true, "personal": true });
    users.fields.insert("login".into(), serde_json::from_value(login).unwrap());
    s.ok("POST", "/admin/schema/apply", As::Admin, Some(json!({ "schema": n.clone() }))).await;
    let (zoe, _) = s.person("zoe", "dispatcher", "red").await;
    let v = s.ok("POST", "/api/visits", As::Admin, Some(json!({ "title": "v", "assignee": zoe }))).await;
    let visit = v["id"].as_str().unwrap();
    s.ok("POST", "/auth/link", As::Visitor, Some(json!({ "email": "zoe@x.de" }))).await;
    s.letter("zoe@x.de", "link").await;
    let pic = reqwest::multipart::Part::bytes(b"of zoe").file_name("zoe.txt");
    let f = reqwest::multipart::Form::new().part("file", pic);
    let r = s.http.post(format!("{}/files", s.url)).bearer_auth(&s.owner).header("x-velesdb-admin", "1").multipart(f);
    let f: Value = r.send().await.unwrap().json().await.unwrap();
    let file = format!("/files/{}", f["data"][0]["id"].as_str().unwrap());
    let c = json!({ "name": "C", "passport": [f["data"][0]["id"]] });
    let customer = s.ok("POST", "/api/customers", As::Admin, Some(c)).await["id"].as_str().unwrap().to_string();
    s.ok("PUT", "/admin/queries/mails", As::Admin, Some(json!({ "sql": "select email from users", "who": "key" })))
        .await;

    let (dev, t) = s.person("dev", "user", "red").await;
    s.ok("PUT", &format!("/admin/team/{dev}"), As::Admin, Some(json!({ "role": "developer" }))).await;
    let call = async |m: &str, path: &str, b: Value| {
        let path = path.replace(' ', "%20").replace('\'', "%27");
        let r = s.http.request(m.parse().unwrap(), format!("{}{path}", s.url)).bearer_auth(&t);
        let r = r.header("x-velesdb-admin", "1").json(&b).send().await.unwrap();
        (r.status().as_u16(), r.text().await.unwrap())
    };
    let one = format!("/api/users/{zoe}");
    let reads = [
        "/api/users".to_string(),
        one.clone(),
        "/api/visits?select=title,assignee.email,assignee.name".into(),
        "/admin/people".into(),
        format!("/admin/people/{zoe}"),
        "/admin/files".into(),
        "/admin/inbox".into(),
        "/admin/jobs".into(),
        "/admin/logs".into(),
    ];
    for path in &reads {
        let (st, v) = call("GET", path, json!({})).await;
        assert!(st == 200 && !v.contains("zoe"), "{path}: {st} {v}");
    }
    for path in
        ["/api/users?search=zoe", "/admin/people?search=zoe", "/admin/files?search=zoe", "/admin/inbox?search=zoe"]
    {
        let (st, v) = call("GET", path, json!({})).await;
        assert!(st == 200 && v.contains("\"data\":[]"), "{path}: {st} {v}");
    }
    for path in [
        "/api/users?filter=email == 'zoe@x.de'",
        "/api/users?sort=email",
        "/api/visits?filter=assignee.email == 'zoe@x.de'",
        "/api/visits?sort=assignee.name",
        "/api/users/group?by=email",
        "/api/users/group?show=max(email)",
    ] {
        assert_eq!(call("GET", path, json!({})).await.0, 400, "{path}");
    }
    let look = async |path: &str| {
        let r = s.http.get(format!("{}{path}", s.url)).bearer_auth(&t).header("x-velesdb-as", &zoe);
        let r = r.send().await.unwrap();
        (r.status().as_u16(), r.text().await.unwrap())
    };
    let id = &customer;
    s.ok("PATCH", &format!("/api/customers/{id}"), As::Admin, Some(json!({ "credit": 50, "phone": "123" }))).await;
    s.ok("PATCH", &one, As::Admin, Some(json!({ "phone": "123" }))).await;
    for owes in [10, 90] {
        let (st, v) = call("PATCH", &format!("/api/customers/{id}"), json!({ "owes": owes })).await;
        assert!(st == 422 && v.contains("against personal data"), "{owes}: {st} {v}");
    }
    for phone in ["123", "456"] {
        let b = json!([{ "do": "create", "table": "customers", "row": { "name": "guess", "phone": phone } },
            { "do": "delete", "table": "customers" }]);
        let (st, v) = call("POST", "/api/batch", b).await;
        assert_eq!(st, 422, "{phone}: {v}");
        assert_eq!(serde_json::from_str::<Value>(&v).unwrap()["error"]["fields"]["phone"], crate::records::CLOSED);
        let b = json!({ "rows": [{ "name": "guess", "phone": phone }], "check": true });
        let (st, v) = call("POST", "/admin/import/customers", b).await;
        assert!(st == 422 && v.contains("phone") && !v.contains("taken"), "{phone}: {st} {v}");
        let (st, v) = call("POST", "/admin/people", json!({ "email": "guess@x.de", "phone": phone })).await;
        assert!(st == 422 && v.contains(crate::records::CLOSED), "{phone}: {st} {v}");
    }
    let given =
        |t: &str, row: &str| json!({ "toml": format!("test = []\n[[given]]\ntable = '{t}'\nrow = {{ {row} }}") });
    for (t, known, new) in [
        ("customers", "name = 'g', phone = '123'", "name = 'g', phone = '456'"),
        ("users", "email = 'zoe@x.de'", "email = 'g@x.de'"),
    ] {
        let (st, v) = call("POST", "/admin/rules/test", given(t, known)).await;
        assert!(st >= 400 && !v.contains("taken"), "{st} {v}");
        assert_eq!((st, v), call("POST", "/admin/rules/test", given(t, new)).await);
    }
    let mut rule = (*s.app.schema()).clone();
    rule.tables.get_mut("customers").unwrap().rules.update =
        Some("auth.role == 'boss' && (next.phone == record.phone || next.name == record.phone)".into());
    rule.tables.get_mut("visits").unwrap().rules.update = Some("next.title == auth.email".into());
    s.ok("POST", "/admin/schema/apply", As::Admin, Some(json!({ "schema": rule, "reason": "test" }))).await;
    for title in ["zoe@x.de", "g@x.de"] {
        let b = json!({ "table": "visits", "id": visit, "do": "update", "user": zoe, "next": { "title": title } });
        let (st, v) = call("POST", "/admin/rules/explain", b).await;
        assert!(st == 422 && v.contains(crate::records::CLOSED), "{title}: {st} {v}");
    }
    let mut b = json!({ "table": "customers", "id": id, "do": "update" });
    assert_eq!(call("POST", "/admin/rules/explain", b.clone()).await.0, 200);
    for next in [json!({ "phone": "123" }), json!({ "phone": "456" }), json!({ "name": "123" })] {
        b["next"] = next;
        let (st, v) = call("POST", "/admin/rules/explain", b.clone()).await;
        assert!(st == 422 && v.contains(crate::records::CLOSED), "{b}: {st} {v}");
    }
    s.undo().await;
    for email in ["zoe@x.de", "g@x.de"] {
        let b = json!([{ "do": "create", "table": "users", "row": { "email": email } },
            { "do": "delete", "table": "customers" }]);
        let (st, v) = call("POST", "/api/batch", b).await;
        assert!(st == 422 && v.contains(crate::records::CLOSED), "{email}: {st} {v}");
    }
    for phone in ["123", "456"] {
        let mut usual = (*s.app.schema()).clone();
        usual.tables.get_mut("customers").unwrap().fields["phone"].default = Some(phone.into());
        s.ok("POST", "/admin/schema/apply", As::Admin, Some(json!({ "schema": usual }))).await;
        let b = json!({ "rows": [{ "name": "guess" }, { "id": id, "name": "C" }], "check": true });
        let (st, v) = call("POST", "/admin/import/customers", b).await;
        let v: Value = serde_json::from_str(&v).unwrap();
        assert_eq!(st, 200);
        assert_eq!(v["errors"][0]["fields"]["phone"], crate::records::CLOSED, "{phone}: {v}");
        assert_eq!((v["errors"].as_array().unwrap().len(), &v["errors"][0]["row"]), (1, &json!(1)), "{v}");
        s.undo().await;
    }
    let b = json!({ "rows": [{ "name": "fine", "phone": null }], "check": true });
    assert_eq!(call("POST", "/admin/import/customers", b).await.0, 200);

    let (st, v) = look("/api/users").await;
    assert!(st == 200 && v.contains(&zoe) && !v.contains("zoe@x.de"), "{v}");
    assert_eq!(look("/api/users?filter=auth.email%20%3D%3D%20%27zoe@x.de%27").await.0, 400);

    assert_eq!(call("PATCH", &one, json!({ "name": "x" })).await.0, 422);
    assert_eq!(call("PATCH", &one, json!({ "company": "blue" })).await.0, 422, "rules trust it");
    assert_eq!(call("PATCH", &format!("/admin/people/{dev}"), json!({ "role": "dispatcher" })).await.0, 422);
    let new = |role: &str| json!({ "email": format!("{role}2@x.de"), "password": "long enough", "role": role });
    assert_eq!(call("POST", "/admin/people", new("dispatcher")).await.0, 422);
    assert_eq!(call("POST", "/admin/people", new("user")).await.0, 200);
    let (st, v) = call("PATCH", &one, json!({ "company": null })).await;
    assert!(st == 200 && !v.contains("zoe"), "{v}");
    let mut plain = n.clone();
    plain.tables.get_mut("customers").unwrap().fields["passport"].personal = false;
    let mut open = n.clone();
    open.tables.get_mut("users").unwrap().rules.read = Some("auth.id != null".into());
    let with = |can: &str, on: &str| json!({ "wasm": "x", "config": { "can": [can], "on": [on] } });
    let mut to = n.clone();
    let moved = to.tables.remove("customers").unwrap();
    to.tables.insert("clients".into(), moved);
    to.tables.get_mut("visits").unwrap().fields["customer"].to = Some("clients".into());
    let renamed = json!({ "schema": to, "rename_table": [{ "from": "customers", "to": "clients" }] });
    let mut usual = n.clone();
    usual.tables.get_mut("users").unwrap().fields["role"].default = Some("dispatcher".into());
    for (m, path, b) in [
        ("POST", "/admin/schema/apply", renamed),
        ("POST", "/admin/schema/apply", json!({ "schema": usual })),
        ("POST", "/admin/sql", json!({ "sql": "select email from users" })),
        ("PUT", "/admin/queries/q", json!({ "sql": "select email from users", "who": "user" })),
        ("GET", "/q/mails", json!({})),
        ("GET", file.as_str(), json!({})),
        ("POST", &format!("{file}/link"), json!({ "minutes": 5 })),
        ("PUT", "/admin/functions/f", with("users:read", "visits.update")),
        ("PUT", "/admin/functions/f", with("*:query", "visits.update")),
        ("PUT", "/admin/functions/f", with("visits:read", "users.update")),
        ("POST", "/admin/webhooks", json!({ "url": "https://x.de", "events": ["users.*"] })),
        ("POST", "/admin/schema/apply", json!({ "schema": plain })),
        ("POST", "/admin/schema/check", json!({ "schema": plain })),
        ("POST", "/admin/schema/apply", json!({ "schema": open, "reason": "r" })),
        ("POST", "/admin/export/users", json!({ "reason": "r" })),
    ] {
        let (st, v) = call(m, path, b).await;
        assert!(st == 403 && !v.contains("sudo"), "{m} {path}: {st} {v}");
    }
    assert_eq!(s.send("GET", &file, As::Token(&t), None).await.0, 403, "a link in the studio sends no header");
    let visits = json!({ "url": "https://x.de", "events": ["visits.*"] });
    assert_eq!(call("POST", "/admin/webhooks", visits).await.0, 200);
    n.tables.get_mut("visits").unwrap().fields.insert("extra".into(), Field::of(Kind::Text));
    assert_eq!(call("POST", "/admin/schema/apply", json!({ "schema": n })).await.0, 200);

    let sub = crate::services::urlencode(r#"[{"table":"users"}]"#);
    let r = s.http.get(format!("{}/events?sub={sub}", s.url)).bearer_auth(&t).header("x-velesdb-admin", "1");
    let mut r = r.send().await.unwrap();
    let mut got = String::new();
    let wait = tokio::time::timeout(std::time::Duration::from_secs(20), async {
        while !got.contains("ready") {
            got += &String::from_utf8_lossy(&r.chunk().await.unwrap().unwrap());
        }
        s.ok("PATCH", &one, As::Admin, Some(json!({ "company": "green" }))).await;
        while !got.contains("green") {
            got += &String::from_utf8_lossy(&r.chunk().await.unwrap().unwrap());
        }
    });
    assert!(wait.await.is_ok() && !got.contains("zoe"), "{got}");

    s.ok("PATCH", &format!("/api/customers/{customer}"), As::Admin, Some(json!({ "passport": [] }))).await;
    let v = s.ok("POST", "/api/photos", As::Admin, Some(json!({ "visit": visit }))).await;
    let photo = format!("/api/photos/{}", v["id"].as_str().unwrap());
    let steal = json!({ "file": [file[7..]] });
    assert_eq!(call("PATCH", &photo, steal.clone()).await.0, 422, "a free file of somebody else");
    assert_eq!(call("POST", "/api/photos", json!({ "visit": visit, "file": steal["file"] })).await.0, 422);
    assert_eq!(call("GET", &file, json!({})).await.0, 403);
    assert_eq!(s.send("PATCH", &photo, As::Admin, Some(steal.clone())).await.0, 422, "a function would do the same");
    assert!(!call("GET", "/admin/files", json!({})).await.1.contains(&file[7..]));
    assert!(!call("GET", "/admin/logs", json!({})).await.1.contains(&file[7..]));
    let v = call("GET", &format!("/admin/logs?search={}", &file[7..]), json!({})).await.1;
    assert!(v.contains("\"data\":[]"), "{v}");
    let back = json!({ "passport": steal["file"] });
    s.ok("PATCH", &format!("/api/customers/{customer}"), As::Admin, Some(back)).await;

    let given = json!({ "role": "developer", "personal": true });
    s.ok("PUT", &format!("/admin/team/{dev}"), As::Admin, Some(given)).await;
    for path in
        ["/api/users?filter=email == 'zoe@x.de'", "/admin/people?search=zoe", "/admin/files?search=zoe", "/q/mails"]
    {
        let (st, v) = call("GET", path, json!({})).await;
        assert!(st == 200 && v.contains("zoe"), "{path}: {st} {v}");
    }
    assert_eq!(call("GET", &file, json!({})).await.0, 200);
    assert_eq!(call("POST", "/admin/sql", json!({ "sql": "select email from users" })).await.0, 200);
    assert_eq!(call("POST", "/admin/export/users", json!({})).await.0, 422);
    assert_eq!(call("POST", "/admin/export/users", json!({ "reason": "audit" })).await.0, 204);
    s.ok("PUT", &format!("/admin/team/{dev}"), As::Admin, Some(json!({ "role": "viewer" }))).await;
    assert!(call("GET", &one, json!({})).await.1.contains("zoe"), "a new role keeps the right");

    let taken = json!({ "role": "developer", "personal": false });
    s.ok("PUT", &format!("/admin/team/{dev}"), As::Admin, Some(taken)).await;
    let mut n = (*s.app.schema()).clone();
    n.tables.get_mut("users").unwrap().fields["email"].personal = false;
    s.ok("POST", "/admin/schema/apply", As::Admin, Some(json!({ "schema": n }))).await;
    assert_eq!(call("PATCH", &one, json!({ "email": "dev+1@x.de" })).await.0, 422, "an address opens the account");
    let plain = Field::of(Kind::Files);
    for f in [None, Some(plain)] {
        let mut n = (*s.app.schema()).clone();
        let fields = &mut n.tables.get_mut("customers").unwrap().fields;
        match f {
            None => drop(fields.shift_remove("passport")),
            Some(f) => drop(fields.insert("passport".into(), f)),
        }
        s.ok("POST", "/admin/schema/apply", As::Admin, Some(json!({ "schema": n }))).await;
        assert_eq!(call("GET", &file, json!({})).await.0, 403, "a file stays closed when its field is gone");
        assert!(!call("GET", "/admin/files", json!({})).await.1.contains("zoe"));
    }
});

both!(an_old_project_gets_the_new_column, s, {
    let part = reqwest::multipart::Part::bytes(b"x").file_name("x.txt");
    let f = reqwest::multipart::Form::new().part("file", part);
    s.http.post(format!("{}/files", s.url)).bearer_auth(&s.owner).multipart(f).send().await.unwrap();
    s.app.db.admin("alter table _files drop column personal", &[]).await.unwrap();
    let name = backup::create(&s.app, s.app.backups.as_ref()).await.unwrap();
    let (db, data) = (s._dir.path().join("c.db"), s._dir.path().join("c"));
    backup::restore(s.app.backups.as_ref(), &name, &backup::key(&s.app), db.to_str().unwrap(), &data).await.unwrap();
    let copy = Config { database: db.to_str().unwrap().into(), data, ..s.app.config.clone() };
    let copy = App::open(copy).await.unwrap();
    let r = copy.db.admin_read("select personal from _files", &[]).await.unwrap();
    assert_eq!((r.len(), r[0][0].int()), (1, 1), "an old backup does not say where a free file was");
    s.app.db.admin("alter table _files add column personal bigint not null default 0", &[]).await.unwrap();

    let f = "insert into _files (id, bucket, name, mime, size, sha256, table_name, record_id, field, created_at)
        values ('a', 'main', 'a', 'x', 1, 'a', 'photos', 'r', 'file', 1), ('b', 'main', 'b', 'x', 1, 'b', 'photos', 'r', 'gone', 1)";
    s.app.db.admin(f, &[]).await.unwrap();
    for t in ["_admins", "_files"] {
        s.app.db.admin(&format!("alter table {t} drop column personal"), &[]).await.unwrap();
    }
    s.app.db.admin("alter table _keys drop column nets", &[]).await.unwrap();
    s.app.db.admin("alter table _queries drop column cache", &[]).await.unwrap();
    crate::migrate::prepare(&s.app.db).await.unwrap();
    assert_eq!(s.count("select personal from _admins").await, 0);
    s.app.db.admin_read("select nets from _keys", &[]).await.unwrap();
    s.app.db.admin_read("select cache from _queries", &[]).await.unwrap();
    assert_eq!(s.count("select personal from _files where id = 'a'").await, 0);
    assert_eq!(s.count("select personal from _files where id = 'b'").await, 1, "its field is gone, so it stays shut");
    assert_eq!(s.ok("GET", "/auth/me", As::Admin, None).await["personal"], true, "an owner needs no mark");
});

both!(a_login_in_postgres_sees_what_the_rules_open, s, {
    let (anna, _) = s.person("anna", "user", "red").await;
    let (bob, _) = s.person("bob", "user", "blue").await;
    let new = |who: Value| {
        let mut b = json!({ "name": "bi" });
        b.as_object_mut().unwrap().extend(who.as_object().unwrap().clone());
        Some(b)
    };
    let (st, v) = s.send("POST", "/admin/logins", As::Admin, new(json!({ "user": anna }))).await;
    if s.app.db.dialect() == crate::sql::Dialect::Sqlite {
        assert_eq!((st, code(&v)), (409, "postgres"));
        return;
    }
    assert_eq!(st, 200, "{v}");
    for who in
        [json!({}), json!({ "role": "nosuch" }), json!({ "user": "nobody" }), json!({ "user": anna, "role": "user" })]
    {
        assert!(s.send("POST", "/admin/logins", As::Admin, new(who)).await.0 >= 400);
    }
    let company = json!({ "name": "C", "company": "red", "phone": "+49" });
    let c = s.ok("POST", "/api/customers", As::Admin, Some(company)).await;
    for (title, who) in [("of anna", &anna), ("of bob", &bob)] {
        let b = json!({ "title": title, "assignee": who, "note": "hush", "customer": c["id"] });
        let v = s.ok("POST", "/api/visits", As::Admin, Some(b)).await;
        s.ok("POST", "/api/photos", As::Admin, Some(json!({ "visit": v["id"], "caption": title }))).await;
    }
    async fn open(url: &str) -> Result<tokio_postgres::Client, tokio_postgres::Error> {
        let (c, conn) = tokio_postgres::connect(url, tokio_postgres::NoTls).await?;
        tokio::spawn(conn);
        Ok(c)
    }
    async fn ask(c: &tokio_postgres::Client, sql: &str) -> Result<Vec<String>, String> {
        let r = c.simple_query(sql).await.map_err(|e| format!("{e:?}"))?;
        let first = |m| match m {
            tokio_postgres::SimpleQueryMessage::Row(r) => Some(r.get(0).unwrap_or("null").to_string()),
            _ => None,
        };
        Ok(r.into_iter().filter_map(first).collect())
    }
    let a = open(v["url"].as_str().unwrap()).await.unwrap();
    let titles = "select title from visits order by title";
    assert_eq!(ask(&a, titles).await.unwrap(), ["of anna"]);
    assert_eq!(ask(&a, "select note from visits").await.unwrap(), ["null"], "a field with a rule");
    assert_eq!(ask(&a, "select caption from photos").await.unwrap(), ["of anna"], "a rule over a link");
    assert_eq!(ask(&a, "select name from customers").await.unwrap(), ["C"], "a rule over a field of the person");
    assert!(ask(&a, "select email from users").await.is_err(), "users has no read rule here");
    let linked = "select velesdb.\"visits.assignee\"(id) from visits";
    let forge = format!("select set_config('velesdb.auth', '{{\"id\":\"{bob}\",\"role\":\"dispatcher\"}}', false)");
    ask(&a, &forge).await.unwrap();
    ask(&a, "set default_transaction_read_only = off").await.unwrap();
    assert_eq!(ask(&a, titles).await.unwrap(), ["of anna"], "nobody can call themselves somebody else");
    let app =
        s.app.db.admin_read("select rolname::text from pg_roles where rolname = current_database() || '_app'", &[]);
    let app = app.await.unwrap()[0][0].text();
    for sql in [
        "select phone from customers",
        "select title from public.visits",
        "select user_id from public._accounts",
        "select login from public._logins",
        "insert into visits (id, title) values ('x', 'x')",
        "update visits set title = 'x'",
        "insert into public.visits (id, title) values ('x', 'x')",
        "create table public.x (n int)",
        "create temp table x (n int)",
        "create domain pg_temp.text as pg_catalog.text",
        "select lo_create(0)",
        linked,
        &format!("set role \"{app}\""),
        &format!("set session authorization \"{app}\""),
    ] {
        assert!(ask(&a, sql).await.is_err(), "{sql}");
    }
    let open_path =
        "select count(*) from pg_proc p join pg_namespace n on n.oid = p.pronamespace where nspname = 'velesdb'
        and prosecdef and not coalesce(proconfig @> array['search_path=pg_catalog, pg_temp'], false)";
    assert_eq!(s.count(open_path).await, 0, "a login must not put its own types before those of Postgres");
    let long = open(v["url"].as_str().unwrap()).await.unwrap();
    ask(&long, "begin read write; select pg_current_xact_id()").await.unwrap();
    crate::logins::overdue(&s.app, 0).await.unwrap();
    assert!(ask(&long, "select 1").await.is_err(), "it held back the events");
    ask(&a, "select 1").await.unwrap();

    let d = s.ok("POST", "/admin/logins", As::Admin, new(json!({ "role": "dispatcher" }))).await;
    let d = open(d["url"].as_str().unwrap()).await.unwrap();
    assert_eq!(ask(&d, titles).await.unwrap(), ["of anna", "of bob"]);
    assert_eq!(ask(&d, "select note from visits limit 1").await.unwrap(), ["hush"]);

    let far = json!({ "banned_until": "2999-01-01T00:00:00Z" });
    s.ok("PATCH", &format!("/admin/people/{anna}"), As::Admin, Some(far)).await;
    assert!(ask(&a, titles).await.unwrap().is_empty(), "blocked");
    s.ok("PATCH", &format!("/admin/people/{anna}"), As::Admin, Some(json!({ "banned_until": null }))).await;
    assert_eq!(ask(&a, titles).await.unwrap(), ["of anna"]);

    let mut n = (*s.app.schema()).clone();
    n.tables
        .get_mut("visits")
        .unwrap()
        .fields
        .insert("extra".into(), crate::schema::Field::of(crate::schema::Kind::Int));
    n.roles.get_mut("dispatcher").unwrap().mfa = true;
    s.ok("POST", "/admin/schema/apply", As::Admin, Some(json!({ "schema": n }))).await;
    assert_eq!(ask(&a, "select extra from visits").await.unwrap(), ["null"], "a new field without a new connection");
    assert!(ask(&d, titles).await.unwrap().is_empty(), "the role needs a second factor now");
    assert_eq!(s.send("POST", "/admin/logins", As::Admin, new(json!({ "role": "dispatcher" }))).await.0, 422);

    let own = "create policy \"mine\" on visits as restrictive for select to public using (title <> 'of anna')";
    let raw = json!({ "raw": [{ "why": "t", "sqlite": "select 1", "postgres": own }] });
    let raw = json!({ "migration": toml::to_string(&raw).unwrap() });
    s.ok("POST", "/admin/schema/apply", As::Admin, Some(raw)).await;
    let mut n = (*s.app.schema()).clone();
    n.tables.get_mut("visits").unwrap().fields.shift_remove("extra");
    s.ok("POST", "/admin/schema/apply", As::Admin, Some(json!({ "schema": n }))).await;
    let sql = s.ok("GET", "/admin/rules/sql", As::Admin, None).await;
    assert!(
        sql["sql"].as_str().unwrap().contains("create policy mine on visits as RESTRICTIVE"),
        "a policy of the project stays"
    );
    let t = s.enter("anna@x.de").await;
    assert!(s.titles("id != null", As::Token(&t)).await.is_empty(), "and works");
    assert!(ask(&a, titles).await.is_err(), "a view would go past it, so there is none");

    let l = s.ok("GET", "/admin/logins", As::Admin, None).await;
    assert_eq!(l["data"].as_array().unwrap().len(), 2);
    assert!(!l.to_string().contains("postgres://"));
    let of = |k: &str| l["data"].as_array().unwrap().iter().find(|r| !r[k].is_null()).unwrap()["login"].clone();
    s.ok("DELETE", &format!("/admin/logins/{}", of("role").as_str().unwrap()), As::Admin, None).await;
    assert!(ask(&d, "select 1").await.is_err(), "the connection ends with the login");
    s.ok("DELETE", &format!("/admin/people/{anna}"), As::Admin, None).await;
    let known = format!("select count(*) from pg_roles where rolname = '{}'", of("user_id").as_str().unwrap());
    for _ in 0..200 {
        if s.count(&known).await == 0 {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    panic!("the login outlived the person");
});

both!(a_key_works_only_from_its_addresses, s, {
    let key = |nets: Value| json!({ "name": "k", "can": ["visits:read"], "nets": nets });
    for (nets, st) in [
        (json!([]), 200),
        (json!(["127.0.0.0/8"]), 200),
        (json!(["10.0.0.1", "127.0.0.1"]), 200),
        (json!(["10.0.0.0/8", "::1"]), 401),
        (json!(["127.0.0.2"]), 401),
    ] {
        let k = s.ok("POST", "/admin/keys", As::Admin, Some(key(nets.clone()))).await;
        let r = s.send("GET", "/api/visits", As::Token(k["key"].as_str().unwrap()), None).await;
        assert_eq!(r.0, st, "{nets}: {}", r.1);
    }
    for bad in ["", "10.0.0.0/33", "10.0.0", "x", "10.0.0.0/-1", "::/129"] {
        assert_eq!(s.send("POST", "/admin/keys", As::Admin, Some(key(json!([bad])))).await.0, 422, "{bad}");
    }
    let holds = |n: &str, ip: &str| n.parse::<crate::auth::Net>().unwrap().holds(ip);
    assert!(holds("0.0.0.0/0", "1.2.3.4") && holds("10.1.0.0/16", "::ffff:10.1.2.3") && holds("fd00::/8", "fd12::1"));
    assert!(!holds("10.1.0.0/16", "10.2.0.1") && !holds("::/0", "1.2.3.4") && !holds("0.0.0.0/0", ""));
});

both!(limits_come_from_settings, s, {
    let set = |v: Value| s.send("PATCH", "/admin/settings", As::Admin, Some(v));
    for bad in [
        json!({ "requests_key": 0 }),
        json!({ "requests_table": ["visits"] }),
        json!({ "requests_table": ["visits:0"] }),
        json!({ "requests_table": ["nosuch:5"] }),
    ] {
        assert_eq!(set(bad.clone()).await.0, 422, "{bad}");
    }
    let (_, anna) = s.person("anna", "user", "red").await;
    let (_, bob) = s.person("bob", "user", "red").await;
    async fn hit(s: &Server, path: &str, who: As<'_>, n: usize) -> Vec<u16> {
        let mut l = Vec::new();
        for _ in 0..n {
            l.push(s.send("GET", path, who, None).await.0);
        }
        l
    }
    assert_eq!(set(json!({ "requests_table": ["visits:12"] })).await.0, 200);
    assert_eq!(hit(&s, "/api/visits", As::Token(&anna), 3).await, [200, 200, 429]);
    assert_eq!(hit(&s, "/api/v%69sits", As::Token(&anna), 1).await, [429], "the same table spelled another way");
    let step = json!([{ "do": "delete", "table": "visits", "id": uuid::Uuid::now_v7().to_string() }]);
    assert_eq!(s.send("POST", "/api/batch", As::Token(&anna), Some(step)).await.0, 429);
    assert_eq!(hit(&s, "/api/customers", As::Token(&anna), 1).await, [200], "another table");
    assert_eq!(hit(&s, "/api/visits", As::Token(&bob), 1).await, [200], "another person");
    assert_eq!(hit(&s, "/api/visits", As::Admin, 4).await, [200; 4], "the studio");

    let mut n = (*s.app.schema()).clone();
    let photos = n.tables.remove("photos").unwrap();
    n.tables.insert("pictures".into(), photos);
    let rename = json!({ "schema": n, "rename_table": [{ "from": "photos", "to": "pictures" }] });
    assert_eq!(
        set(json!({ "requests_table": ["photos:6"], "requests_person": 12, "requests_address": 6 })).await.0,
        200
    );
    s.ok("POST", "/admin/schema/apply", As::Admin, Some(rename)).await;
    assert_eq!(s.app.settings().requests_table, ["pictures:6"]);
    assert!(hit(&s, "/health", As::Token(&bob), 4).await.contains(&429));
    assert!(hit(&s, "/health", As::Visitor, 3).await.contains(&429));
    assert_eq!(hit(&s, "/admin/settings", As::Admin, 4).await, [200; 4], "the way back stays open");
});

both!(visitor_can_update_a_field_outside_a_closed_key, s, {
    let mut n = (*s.app.schema()).clone();
    let table = r#"
        [tables.clients.rules]
        read = "true"
        update = "true"
        [tables.clients.fields]
        company = { type = "text" }
        note = { type = "text" }
        phone = { type = "text", read = "auth.id != null" }
        [[tables.clients.indexes]]
        fields = ["phone", "company"]
        unique = true
    "#;
    n.tables.insert("clients".into(), Schema::from_toml(table).unwrap().tables["clients"].clone());
    let step = |n: &Schema| Some(json!({ "schema": n, "reason": "test" }));
    s.ok("POST", "/admin/schema/apply", As::Admin, step(&n)).await;
    let body = json!({ "company": "C", "note": "n", "phone": "123" });
    let v = s.ok("POST", "/api/clients", As::Admin, Some(body)).await;
    let at = format!("/api/clients/{}", v["id"].as_str().unwrap());
    let probe = async || {
        let v = s.ok("POST", "/admin/access/probe", As::Admin, None).await;
        let row = v["data"].as_array().unwrap().iter().find(|r| r["table"] == "clients").unwrap();
        assert_eq!(row["update"], true, "{row}");
    };
    probe().await;
    n.tables.get_mut("clients").unwrap().fields["company"].check = Some("record.company != record.phone".into());
    s.ok("POST", "/admin/schema/apply", As::Admin, step(&n)).await;
    assert_eq!(s.send("PATCH", &at, As::Visitor, Some(json!({ "company": "C" }))).await.0, 403);
    s.ok("PATCH", &at, As::Visitor, Some(json!({ "note": "changed" }))).await;
    probe().await;
});

both!(a_channel_is_opened_with_a_reason, s, {
    let mut n = (*s.app.schema()).clone();
    n.channels.get_mut("room").unwrap().listen = Some("true".into());
    let d = s.ok("POST", "/admin/schema/diff", As::Admin, Some(json!({ "schema": n }))).await;
    assert_eq!(d["risky"], true);
    let (code, e) = s.send("POST", "/admin/schema/apply", As::Admin, Some(json!({ "schema": n }))).await;
    assert_eq!((code, &e["error"]["code"]), (422, &json!("reason")), "{e}");
    assert!(e["error"]["fields"]["channels.room.listen"].is_string(), "{e}");
    s.ok("POST", "/admin/schema/apply", As::Admin, Some(json!({ "schema": n, "reason": "test" }))).await;
    let found = s.ok("GET", "/admin/advisor", As::Admin, None).await;
    let open = json!({ "level": "warning", "kind": "open", "at": "channels.room", "action": "listen" });
    assert!(found["data"].as_array().unwrap().contains(&open), "{found}");
    let who = s.ok("GET", "/admin/access", As::Admin, None).await["channels"][0].clone();
    assert_eq!(who["roles"][0], json!({ "role": null, "listen": "always", "say": "never" }));

    // A bad name elsewhere does not hide a bad rule.
    n.roles.insert("Bad".into(), Default::default());
    n.channels.get_mut("room").unwrap().listen = Some("nope(".into());
    let at: Vec<String> = n.problems().into_iter().map(|p| p.at).collect();
    assert_eq!(at, ["roles.Bad", "channels.room.listen"]);
});

both!(access_is_seen_tried_and_shut, s, {
    let (anna, _) = s.person("anna", "user", "red").await;
    for title in ["a", "b"] {
        s.ok("POST", "/api/visits", As::Admin, Some(json!({ "title": title, "assignee": anna, "code": title }))).await;
    }
    let find = |v: &Value, t: &str| v["data"].as_array().unwrap().iter().find(|r| r["table"] == t).unwrap().clone();
    let r = s.ok("POST", "/admin/access/probe", As::Admin, Some(json!({}))).await;
    let shut = json!({ "table": "visits", "read": 0, "create": false, "update": false, "delete": false });
    assert_eq!(find(&r, "visits"), shut);
    assert_eq!(find(&r, "users")["create"], false);

    let mut n = (*s.app.schema()).clone();
    let rules = &mut n.tables.get_mut("visits").unwrap().rules;
    (rules.read, rules.create) = (Some("record.title == 'a'".into()), Some("true".into()));
    (rules.update, rules.delete) = (Some("record.title == 'a' || false && false".into()), None);
    let step = json!({ "schema": n, "reason": "test" });
    let d = s.ok("POST", "/admin/schema/diff", As::Admin, Some(step.clone())).await;
    let has = |k: &str, action: &str, role: Value| {
        d[k].as_array().unwrap().iter().any(|w| w["action"] == action && w["role"] == role)
    };
    assert!(has("wider", "create", Value::Null) && !has("narrower", "create", Value::Null));
    assert!(has("narrower", "delete", json!("dispatcher")) && !has("wider", "delete", json!("dispatcher")));
    let w = d["narrower"].as_array().unwrap().iter().find(|w| w["action"] == "delete").unwrap();
    assert_eq!((w["was"].as_str(), w["now"].as_str()), (Some("always"), Some("never")));
    s.ok("POST", "/admin/schema/apply", As::Admin, Some(step)).await;

    let r = s.ok("POST", "/admin/access/probe", As::Admin, Some(json!({}))).await;
    let open = json!({ "table": "visits", "read": 1, "create": true, "update": true, "delete": false });
    assert_eq!(find(&r, "visits"), open);
    assert_eq!(s.count("select count(*) from visits").await, 2, "nothing stays of a try");

    let close = |reason: &str| Some(json!({ "table": "visits", "reason": reason }));
    assert_eq!(s.send("POST", "/admin/access/close", As::Admin, close(" ")).await.0, 422);
    assert_eq!(s.send("POST", "/admin/access/close", As::Visitor, close("x")).await.0, 401);
    s.ok("POST", "/admin/access/close", As::Admin, close("a leak")).await;
    assert!(s.titles("id != null", As::Visitor).await.is_empty());
    assert_eq!(s.send("POST", "/api/visits", As::Visitor, Some(json!({ "title": "c" }))).await.0, 403);
    assert_eq!(s.titles("id != null", As::Admin).await, ["a", "b"]);
    let rules = s.app.schema().tables["visits"].rules.clone();
    assert_eq!(rules.update.unwrap(), "(record.title == 'a' || false && false) && false", "its end only looked shut");
    let log = s.ok("GET", "/admin/audit?limit=5", As::Admin, None).await;
    assert!(log.to_string().contains("a leak"));
    s.undo().await;
    assert_eq!(s.titles("id != null", As::Visitor).await, ["a"], "undo opens it again");

    let customers = Some(json!({ "table": "customers", "reason": "x" }));
    s.ok("POST", "/admin/access/close", As::Admin, customers.clone()).await;
    assert_eq!(s.send("POST", "/admin/access/close", As::Admin, customers).await.0, 400, "it is shut already");
    let kept = s.app.schema().trusted_user_fields().contains(&"company".to_string());
    assert!(kept, "nobody may pick a company of their own while the rules that look at it are shut");
});

#[test]
fn the_proxy_names_the_client() {
    let of = |l: &[&[u8]]| {
        let v = l.iter().map(|b| ("x-forwarded-for".parse().unwrap(), axum::http::HeaderValue::from_bytes(b).unwrap()));
        http::forwarded(&v.collect())
    };
    assert_eq!(of(&[]), None);
    assert_eq!(of(&[b"10.0.0.1, 1.2.3.4"]).unwrap(), "1.2.3.4");
    assert_eq!(of(&[b"10.0.0.1", b"1.2.3.4"]).unwrap(), "1.2.3.4");
    assert_eq!(of(&[b"\xff, 1.2.3.4"]).unwrap(), "1.2.3.4", "odd bytes must not bring the address of the proxy");
}

fn with_options(s: &Server, table: &str, o: Value) -> Value {
    let mut n = (*s.app.schema()).clone();
    n.tables.get_mut(table).unwrap().options = serde_json::from_value(o).unwrap();
    json!({ "schema": n })
}

both!(search_by_words_keeps_to_the_rules, s, {
    let (anna, _) = s.person("anna", "user", "red").await;
    let make = async |title: &str, code: &str, who: Value| {
        let b = json!({ "title": title, "code": code, "assignee": who });
        s.ok("POST", "/api/visits", As::Admin, Some(b)).await["id"].as_str().unwrap().to_string()
    };
    make("Oil change, Straße 7", "ab-12", json!(anna)).await;
    let hers = make("Замена масла", "x", json!(anna)).await;
    make("Oil of somebody", "y", Value::Null).await;
    make("İstanbul, cafe\u{301}s", "z", Value::Null).await;
    for bad in [json!({ "search": ["phone"] }), json!({ "search": ["note"] }), json!({ "search": ["price"] })] {
        let r = s.send("POST", "/admin/schema/apply", As::Admin, Some(with_options(&s, "visits", bad))).await;
        assert!(r.0 >= 400, "{}", r.1);
    }
    s.ok(
        "POST",
        "/admin/schema/apply",
        As::Admin,
        Some(with_options(&s, "visits", json!({ "search": ["title", "code"] }))),
    )
    .await;
    let token = s.enter("anna@x.de").await;
    let found = async |q: &str, who: As<'_>| {
        let (st, v) = s.get("visits", &[("search", q), ("sort", "title")], who).await;
        assert_eq!(st, 200, "{q}: {v}");
        v["data"].as_array().unwrap().len()
    };
    for (q, all, own) in [
        ("oil", 2, 1),
        ("OIL cha", 1, 1),
        ("il", 0, 0),
        ("ab 12", 1, 1),
        ("ab-12 oil", 1, 1),
        ("straße", 1, 1),
        ("МАСЛ зам", 1, 1),
        ("somebody", 1, 0),
        ("oil nothing", 0, 0),
        ("\"*'):&|!(", 0, 0),
        ("oil' | 'x", 0, 0),
        ("İstanbul", 1, 0),
        ("cafe\u{301}s", 1, 0),
        ("CAFE\u{301}S", 1, 0),
    ] {
        assert_eq!((found(q, As::Admin).await, found(q, As::Token(&token)).await), (all, own), "{q}");
    }
    let many = format!("{}nothing", "oil ".repeat(16));
    assert_eq!(s.get("visits", &[("search", &many)], As::Admin).await.0, 400, "no word is left out in silence");
    let mut n = (*s.app.schema()).clone();
    n.tables.get_mut("visits").unwrap().fields.insert("rowid".into(), toml::from_str("type = 'text'").unwrap());
    let (st, v) = s.send("POST", "/admin/schema/apply", As::Admin, Some(json!({ "schema": n }))).await;
    assert!(st == 422 && v.to_string().contains("named rowid"), "{st} {v}");
    s.ok("PATCH", &format!("/api/visits/{hers}"), As::Admin, Some(json!({ "title": "Filter" }))).await;
    assert_eq!((found("масла", As::Admin).await, found("filt", As::Admin).await), (0, 1), "the index follows");
    s.ok("DELETE", &format!("/api/visits/{hers}"), As::Admin, None).await;
    assert_eq!(found("filt", As::Admin).await, 0);

    let mut n = (*s.app.schema()).clone();
    let t = n.tables.get_mut("visits").unwrap();
    let f = t.fields.shift_remove("title").unwrap();
    t.fields.insert("name".into(), f);
    t.options.search[0] = "name".into();
    t.fields.shift_remove("hours");
    let r = json!({ "schema": n, "rename_field": [{ "table": "visits", "from": "title", "to": "name" }] });
    s.ok("POST", "/admin/schema/apply", As::Admin, Some(r)).await;
    let v = s.ok("GET", "/api/visits?search=oil", As::Admin, None).await;
    assert_eq!(v["data"].as_array().unwrap().len(), 2, "a rename and a copied table");
    let name = backup::create(&s.app, s.app.backups.as_ref()).await.unwrap();
    let (db, data) = (s._dir.path().join("c.db"), s._dir.path().join("c"));
    backup::restore(s.app.backups.as_ref(), &name, &backup::key(&s.app), db.to_str().unwrap(), &data).await.unwrap();
    let copy = Config { database: db.to_str().unwrap().into(), data, ..s.app.config.clone() };
    let copy = App::open(copy).await.unwrap();
    let q = crate::records::ListQuery { search: Some("oil".into()), ..Default::default() };
    let schema = copy.schema();
    assert_eq!(copy.scope(&schema, None).list("visits", &q).await.unwrap()["data"].as_array().unwrap().len(), 2);
    s.ok("POST", "/admin/schema/apply", As::Admin, Some(with_options(&s, "visits", json!({})))).await;
    let v = s.ok("GET", "/api/visits?search=il", As::Admin, None).await;
    assert_eq!(v["data"].as_array().unwrap().len(), 2, "without the option it is a part of a text again");
});

both!(old_versions_and_deleted_rows_come_back, s, {
    let (anna, token) = s.person("anna", "user", "red").await;
    let mut n = (*s.app.schema()).clone();
    let t = n.tables.get_mut("visits").unwrap();
    t.options = serde_json::from_value(json!({ "history": 30, "trash": 7 })).unwrap();
    n.tables.get_mut("customers").unwrap().options.trash = Some(7);
    n.tables.get_mut("customers").unwrap().fields["name"].personal = true;
    s.ok("POST", "/admin/schema/apply", As::Admin, Some(json!({ "schema": n }))).await;
    let bad = with_options(&s, "users", json!({ "trash": 3 }));
    assert!(s.send("POST", "/admin/schema/apply", As::Admin, Some(bad)).await.0 >= 400);

    let row = json!({ "title": "one", "assignee": anna, "price": "185.50", "tags": ["a"], "place": [13.4, 52.5],
        "starts_at": "2026-12-28T10:00:00Z", "done": true, "meta": { "a": [1] } });
    let first = s.ok("POST", "/api/visits", As::Admin, Some(row)).await;
    let id = first["id"].as_str().unwrap();
    let at = format!("/api/visits/{id}");
    s.ok("PATCH", &at, As::Token(&token), Some(json!({ "title": "two", "price": "1.00" }))).await;
    let list =
        async |q: &str| s.ok("GET", &format!("/admin/history?table=visits&{q}"), As::Admin, None).await["data"].clone();
    let l = list(&format!("record={id}")).await;
    let acts: Vec<_> = l.as_array().unwrap().iter().map(|h| h["action"].as_str().unwrap()).collect();
    assert_eq!(acts, ["update", "insert"]);
    assert_eq!(
        (l[0]["who"].as_str(), &l[0]["was"]["title"], &l[0]["was"]["price"]),
        (Some(&*anna), &json!("one"), &json!("185.50"))
    );
    assert!(l[1]["was"].is_null() && l[1]["who"] != "" && l[1]["who"] != json!(anna));
    let restore = |h: &Value| format!("/admin/history/{}/restore", h["id"]);
    assert_eq!(s.send("POST", &restore(&l[1]), As::Admin, None).await.0, 400);
    assert_eq!(s.send("POST", &restore(&l[0]), As::Token(&token), None).await.0, 403);
    let now = s.ok("POST", &restore(&l[0]), As::Admin, None).await;
    assert_eq!((&now["title"], &now["price"]), (&json!("one"), &json!("185.50")));

    s.ok("DELETE", &at, As::Admin, None).await;
    assert!(s.titles("id != null", As::Admin).await.is_empty());
    let l = list("trash=true").await;
    assert_eq!(l.as_array().unwrap().len(), 1);
    let mut now = s.ok("POST", &restore(&l[0]), As::Admin, None).await;
    let mut was = first.clone();
    for r in [&mut now, &mut was] {
        r.as_object_mut().unwrap().remove("updated_at");
    }
    assert_eq!(now, was, "every kind of field and the day it was made");
    assert_eq!(s.send("POST", &restore(&l[0]), As::Admin, None).await.0, 409);
    assert!(list("trash=true").await.as_array().unwrap().is_empty());
    assert_eq!(s.send("GET", "/admin/history?table=visits", As::Token(&token), None).await.0, 403);

    let c = json!({ "name": "Zoe Quick", "company": "Quick Ltd" });
    let c = s.ok("POST", "/api/customers", As::Admin, Some(c)).await;
    s.ok("DELETE", &format!("/api/customers/{}", c["id"].as_str().unwrap()), As::Admin, None).await;
    let (dev, _) = s.person("dev", "user", "red").await;
    s.ok("PUT", &format!("/admin/team/{dev}"), As::Admin, Some(json!({ "role": "developer" }))).await;
    let dev = s.enter("dev@x.de").await;
    let call = async |m: &str, p: &str| {
        let r = s
            .http
            .request(m.parse().unwrap(), format!("{}{p}", s.url))
            .bearer_auth(&dev)
            .header("x-velesdb-admin", "1");
        let r = r.send().await.unwrap();
        (r.status().as_u16(), r.text().await.unwrap())
    };
    let (st, l) = call("GET", "/admin/history?table=customers&trash=true").await;
    assert!(st == 200 && !l.contains("Zoe") && l.contains("Quick Ltd"), "{l}");
    let mut n = (*s.app.schema()).clone();
    n.tables.get_mut("customers").unwrap().fields["company"].personal = true;
    s.ok("POST", "/admin/schema/apply", As::Admin, Some(json!({ "schema": n }))).await;
    let l = call("GET", "/admin/history?table=customers&trash=true").await.1;
    assert!(!l.contains("Quick"), "a field that became personal is closed in old versions too: {l}");
    let l: Value = serde_json::from_str(&l).unwrap();
    assert_eq!(call("POST", &restore(&l["data"][0])).await.0, 403);

    let mut n = (*s.app.schema()).clone();
    let t = n.tables.get_mut("visits").unwrap();
    let f = t.fields.shift_remove("title").unwrap();
    t.fields.insert("name".into(), f);
    t.fields.shift_remove("meta");
    let r = json!({ "schema": n, "rename_field": [{ "table": "visits", "from": "title", "to": "name" }] });
    s.ok("POST", "/admin/schema/apply", As::Admin, Some(r)).await;
    let l = list(&format!("record={id}")).await;
    let last = l.as_array().unwrap().iter().rev().find(|h| !h["was"].is_null()).unwrap();
    assert_eq!(
        (&last["was"]["name"], &last["was"]["place"]),
        (&json!("one"), &first["place"]),
        "old versions follow a rename"
    );
    assert_eq!(
        s.count("select count(*) from _history where body like '%\"meta\"%'").await,
        0,
        "a dropped field is gone there too"
    );

    s.app.db.admin("update _history set at = at - 864000000", &[]).await.unwrap();
    crate::history::sweep(&s.app).await.unwrap();
    assert!(s.count("select count(*) from _history where table_name = 'visits'").await > 0);
    assert_eq!(s.count("select count(*) from _history where table_name = 'customers'").await, 0, "its week is over");
    s.ok("PATCH", &at, As::Admin, Some(json!({ "name": "last change" }))).await;
    s.ok("DELETE", &at, As::Admin, None).await;
    let versions = list(&format!("record={id}")).await;
    assert_eq!(versions[0]["action"], "delete");
    assert_eq!(versions[1]["action"], "update");
    s.app.db.admin("update _history set at = at - 864000000", &[]).await.unwrap();
    assert!(list("trash=true").await.as_array().unwrap().is_empty());
    assert_eq!(list(&format!("record={id}")).await, json!([]));
    for version in [&versions[0], &versions[1]] {
        assert_eq!(s.send("POST", &restore(version), As::Admin, None).await.0, 404);
    }
    crate::history::sweep(&s.app).await.unwrap();
    assert_eq!(s.count("select count(*) from _history").await, 0, "a deleted row lives as long as the trash says");
    s.ok("POST", "/api/visits", As::Admin, Some(json!({ "name": "last" }))).await;
    s.ok("POST", "/admin/schema/apply", As::Admin, Some(with_options(&s, "visits", json!({})))).await;
    crate::history::sweep(&s.app).await.unwrap();
    assert_eq!(s.count("select count(*) from _history").await, 0, "no option, no memory");
});

both!(a_person_leaves_no_versions_and_old_rows_expire, s, {
    let (anna, _) = s.person("anna", "user", "red").await;
    let mut n = (*s.app.schema()).clone();
    n.tables.get_mut("users").unwrap().options.history = Some(30);
    let t = n.tables.get_mut("visits").unwrap();
    t.options.trash = Some(7);
    t.options.expire = Some("status == \"done\"".into());
    t.fields["assignee"].on_delete = crate::schema::OnDelete::Cascade;
    let t = n.tables.get_mut("photos").unwrap();
    t.fields["visit"].on_delete = crate::schema::OnDelete::Block;
    t.options.trash = Some(7);
    let t = n.tables.get_mut("customers").unwrap();
    t.options.history = Some(30);
    t.fields.insert("agent".into(), toml::from_str("type = 'link'\nto = 'users'\non_delete = 'clear'").unwrap());
    t.fields.insert("copy".into(), toml::from_str("type = 'text'\ncomputed = 'record.agent'").unwrap());
    t.fields.insert("changed".into(), t.fields["copy"].clone());
    s.ok("POST", "/admin/schema/apply", As::Admin, Some(json!({ "schema": n }))).await;
    let bad = with_options(&s, "visits", json!({ "expire": "auth.id == null" }));
    assert!(s.send("POST", "/admin/schema/apply", As::Admin, Some(bad)).await.0 >= 400);

    let add = async |title: &str, status: &str| {
        let b = json!({ "title": title, "status": status, "assignee": anna });
        s.ok("POST", "/api/visits", As::Admin, Some(b)).await["id"].clone()
    };
    add("open", "open").await;
    add("old", "done").await;
    let held = add("held", "done").await;
    let photo = s.ok("POST", "/api/photos", As::Admin, Some(json!({ "visit": held }))).await;
    crate::history::expire(&s.app).await.unwrap();
    assert_eq!(s.titles("id != null", As::Admin).await, ["held", "open"], "what is in use stays");
    let l = s.ok("GET", "/admin/history?table=visits&trash=true", As::Admin, None).await;
    assert_eq!((&l["data"][0]["was"]["title"], &l["data"][0]["who"]), (&json!("old"), &json!("expiry")));
    let old = l["data"][0]["record"].as_str().unwrap().to_string();
    let far = 9_000_000_000_000i64;
    for sql in [
        format!("delete from _events where record_id = '{old}'"),
        format!(
            "insert into _jobs (kind, payload, run_at, status, created_at)
             values ('webhook', '{old}', {far}, 'failed', {far}), ('webhook', '{old}', {far}, 'ready', {far})"
        ),
        format!(
            "insert into _inbox (channel, recipient, subject, body, html, status, at)
             values ('webhook', 'https://x.de', 's', '{old}', '', 'sent', {far}), ('webhook', 'https://y.de', 's', '{old}', '', 'queued', {far})"
        ),
        "insert into _jobs (kind, payload, run_at, status, created_at)
         select 'send', '{\"id\":' || id || '}', at, 'ready', at from _inbox where recipient = 'https://y.de'"
            .into(),
    ] {
        s.app.db.admin(&sql, &[]).await.unwrap();
    }

    s.ok("DELETE", &format!("/api/photos/{}", photo["id"].as_str().unwrap()), As::Admin, None).await;
    let mut n = (*s.app.schema()).clone();
    n.tables.get_mut("photos").unwrap().fields["visit"].on_delete = crate::schema::OnDelete::Cascade;
    s.ok("POST", "/admin/schema/apply", As::Admin, Some(json!({ "schema": n }))).await;
    let c = s.ok("POST", "/api/customers", As::Admin, Some(json!({ "name": "C", "agent": anna }))).await;
    assert_eq!(c["copy"], anna);
    s.ok("PATCH", &format!("/api/customers/{}", c["id"].as_str().unwrap()), As::Admin, Some(json!({ "agent": null })))
        .await;
    let mut n = (*s.app.schema()).clone();
    n.tables.get_mut("customers").unwrap().fields["changed"].computed = Some("record.name".into());
    s.ok("POST", "/admin/schema/apply", As::Admin, Some(json!({ "schema": n }))).await;
    let l = s.ok("GET", "/admin/history?table=customers", As::Admin, None).await;
    assert_eq!(l["data"][0]["was"]["copy"], anna);
    assert!(l["data"][0]["was"]["changed"].is_null());
    let now = s.ok("GET", &format!("/api/customers/{}", c["id"].as_str().unwrap()), As::Admin, None).await;
    assert_eq!(now["changed"], "C");
    s.ok("PATCH", &format!("/admin/people/{anna}"), As::Admin, Some(json!({ "name": "Annabel" }))).await;
    let (bob, _) = s.person("bob", "user", "red").await;
    let given = add("given", "open").await;
    let at = format!("/api/visits/{}", given.as_str().unwrap());
    s.ok("DELETE", &at, As::Admin, None).await;
    let l = s.ok("GET", "/admin/history?table=visits&trash=true", As::Admin, None).await;
    s.ok("POST", &format!("/admin/history/{}/restore", l["data"][0]["id"]), As::Admin, None).await;
    s.ok("PATCH", &at, As::Admin, Some(json!({ "assignee": bob }))).await;
    s.ok("DELETE", &at, As::Admin, None).await;
    assert!(s.count("select count(*) from _history where body like '%anna@x.de%'").await > 0);
    s.ok("DELETE", &format!("/admin/people/{anna}"), As::Admin, None).await;
    assert_eq!(s.count("select count(*) from _history where body like '%anna@x.de%'").await, 0);
    let l = s.ok("GET", "/admin/history?table=visits&trash=true", As::Admin, None).await;
    let left: Vec<_> = l["data"].as_array().unwrap().iter().map(|h| &h["was"]["title"]).collect();
    assert_eq!(left, ["given"], "what would have gone with the person is not in the trash, what belongs to Bob is");
    assert_eq!(s.count("select count(*) from _history where table_name = 'photos'").await, 0, "nor what hung on it");
    assert_eq!(s.count(&format!("select count(*) from _history where body like '%{anna}%'")).await, 0);
    assert_eq!(s.count("select count(*) from _history where table_name = 'customers'").await, 2, "the rest stays");

    let forget = async || {
        let sql = "select payload from _jobs where kind = 'forget' order by id desc limit 1";
        let p = s.app.db.admin_read(sql, &[]).await.unwrap()[0][0].text();
        let mut tx = s.app.db.write(crate::db::Who::Admin).await.unwrap();
        crate::privacy::forget_events(&mut tx, &serde_json::from_str(&p).unwrap()).await.unwrap();
        tx.commit().await.unwrap();
        let jobs = s.count(&format!("select count(*) from _jobs where payload = '{old}'")).await;
        (jobs, s.count(&format!("select count(*) from _inbox where body = '{old}'")).await)
    };
    assert_eq!(forget().await, (1, 1), "a failed job goes without its event, what is still tried stays");
    let end = format!("update _jobs set status = 'failed' where payload = '{old}' or kind = 'send'");
    s.app.db.admin(&end, &[]).await.unwrap();
    assert_eq!(forget().await, (0, 0));
});

both!(fields_check_and_fill_themselves, s, {
    let (anna, token) = s.person("anna", "user", "red").await;
    let old = json!({ "title": "Old", "price": "10.50", "hours": 2, "assignee": anna });
    let old = s.ok("POST", "/api/visits", As::Admin, Some(old)).await["id"].as_str().unwrap().to_string();
    let mut n = (*s.app.schema()).clone();
    let t = n.tables.get_mut("visits").unwrap();
    t.rules.update = Some("record.assignee == auth.id && next.total < 1000 || auth.role == 'dispatcher'".into());
    let add = [
        ("opens", json!({ "type": "time" })),
        ("ends", json!({ "type": "time", "check": "record.ends > record.opens" })),
        ("ref", json!({ "type": "uuid", "auto": "create" })),
        ("touched", json!({ "type": "datetime", "auto": "update" })),
        ("total", json!({ "type": "float", "computed": "record.price * record.hours" })),
        ("label", json!({ "type": "text", "computed": "lower(record.title) + ' / ' + record.status", "unique": true })),
        ("text", json!({ "type": "markdown" })),
        ("sku", json!({ "type": "text", "pattern": "[A-Z]{2}\\d+" })),
    ];
    for (k, f) in add {
        t.fields.insert(k.into(), serde_json::from_value(f).unwrap());
    }
    for (k, f) in [
        ("x", json!({ "type": "float", "computed": "record.nope" })),
        ("x", json!({ "type": "text", "computed": "record.price * 2" })),
        ("x", json!({ "type": "text", "computed": "record.customer.phone" })),
        ("x", json!({ "type": "text", "computed": "record.note" })),
        ("x", json!({ "type": "bool", "computed": "record.starts_at < now()" })),
        ("x", json!({ "type": "bool", "computed": "record.starts_at < '2026-01-01'" })),
        ("x", json!({ "type": "bool", "computed": "record.total > 5" })),
        ("x", json!({ "type": "text", "check": "record.customer.phone == '1'" })),
        ("x", json!({ "type": "text", "check": "auth.id != null" })),
        ("x", json!({ "type": "text", "pattern": "(" })),
        ("x", json!({ "type": "int", "auto": "create" })),
    ] {
        let mut n = n.clone();
        n.tables.get_mut("visits").unwrap().fields.insert(k.into(), serde_json::from_value(f.clone()).unwrap());
        let (st, v) = s.send("POST", "/admin/schema/apply", As::Admin, Some(json!({ "schema": n }))).await;
        assert!((400..500).contains(&st), "{f}: {st} {v}");
    }
    s.ok("POST", "/admin/schema/apply", As::Admin, Some(json!({ "schema": n }))).await;

    let path = format!("/api/visits/{old}");
    let v = s.ok("GET", &path, As::Token(&token), None).await;
    assert_eq!((&v["total"], &v["label"], &v["ref"]), (&json!(21.0), &json!("old / open"), &Value::Null), "{v}");
    for (b, field) in [
        (json!({ "total": 5 }), "total"),
        (json!({ "ref": anna }), "ref"),
        (json!({ "opens": "10:00", "ends": "09:59" }), "ends"),
        (json!({ "opens": "soon" }), "opens"),
        (json!({ "sku": "AB12c" }), "sku"),
    ] {
        for who in [As::Admin, As::Token(&token)] {
            let (st, v) = s.send("PATCH", &path, who, Some(b.clone())).await;
            assert!(st == 422 && v["error"]["fields"][field].is_string(), "{b}: {st} {v}");
        }
    }
    let b = json!({ "opens": "09:30", "ends": "18:00", "sku": "AB12", "hours": 4, "text": "# Hi" });
    let v = s.ok("PATCH", &path, As::Token(&token), Some(b)).await;
    assert_eq!((&v["opens"], &v["total"]), (&json!("09:30:00"), &json!(42.0)), "{v}");
    assert!(v["touched"].is_string());
    let late = s.send("PATCH", &path, As::Token(&token), Some(json!({ "opens": "18:00" }))).await;
    assert_eq!((late.0, &late.1["error"]["fields"]["ends"]), (422, &json!("does not pass its check")), "{}", late.1);
    assert_eq!(
        s.send("PATCH", &path, As::Token(&token), Some(json!({ "hours": 400, "ends": "00:00" }))).await.0,
        403,
        "the rule answers before the check"
    );
    for f in [
        "total > 41 && total < 43",
        "opens == '09:30'",
        "opens < '10:00' && ends >= '18:00:00'",
        "label == 'old / open'",
    ] {
        assert_eq!(s.titles(f, As::Token(&token)).await, ["Old"], "{f}");
    }
    let twin = s.send("POST", "/api/visits", As::Admin, Some(json!({ "title": "OLD" }))).await;
    assert_eq!(twin.0, 409, "{}", twin.1);
    let v = s.ok("POST", "/api/visits", As::Admin, Some(json!({ "title": "New" }))).await;
    assert!(v["ref"].is_string() && v["touched"].is_string() && v["total"].is_null(), "{v}");

    let dir = tempfile::tempdir().unwrap();
    let (db, data) = (dir.path().join("copy.db"), dir.path().join("data"));
    let name = backup::create(&s.app, s.app.backups.as_ref()).await.unwrap();
    backup::restore(s.app.backups.as_ref(), &name, &backup::key(&s.app), db.to_str().unwrap(), &data).await.unwrap();
    let copy = crate::db::Db::open(db.to_str().unwrap(), &[0; 32]).await.unwrap();
    let l = copy.admin_read("select label from visits where total = 42", &[]).await.unwrap();
    assert_eq!(l[0][0].text(), "old / open");

    let mut n = (*s.app.schema()).clone();
    let f = &mut n.tables.get_mut("visits").unwrap().fields;
    f["price"].kind = crate::schema::Kind::Float;
    f["total"].computed = Some("record.price * 2".into());
    f["label"].computed = None;
    f["label"].unique = false;
    f.shift_remove("sku");
    s.ok("POST", "/admin/schema/apply", As::Admin, Some(json!({ "schema": n }))).await;
    let v = s.ok("PATCH", &path, As::Admin, Some(json!({ "price": 3 }))).await;
    assert_eq!((&v["total"], &v["label"]), (&json!(6.0), &json!("old / open")), "{v}");
    s.ok("PATCH", &path, As::Admin, Some(json!({ "label": "mine" }))).await;
    s.undo().await;
    assert_eq!(s.ok("GET", &path, As::Admin, None).await["label"], "old / open", "undo makes it computed again");
    s.ok("POST", "/admin/schema/apply", As::Admin, Some(json!({ "schema": n }))).await;
    n.tables.get_mut("visits").unwrap().fields["label"].computed = Some("record.title".into());
    assert!(s.send("POST", "/admin/schema/apply", As::Admin, Some(json!({ "schema": n }))).await.0 >= 400);

    let was = (*s.app.schema()).clone();
    let mut n = was.clone();
    let f = &mut n.tables.get_mut("users").unwrap().fields;
    let level = json!({ "type": "text", "computed": "lower(record.company)" });
    f.insert("level".into(), serde_json::from_value(level).unwrap());
    f["company"].check = Some("record.email != 'a@x.de'".into());
    assert_eq!(crate::access::unveils(&was, &n).as_deref(), Some("users.company.check"));
    for (table, name, field, options, at) in [
        (
            "users",
            "x",
            json!({ "type": "text", "personal": true, "computed": "lower(record.name)" }),
            json!({}),
            Some("users.x.computed"),
        ),
        (
            "visits",
            "x",
            json!({ "type": "text" }),
            json!({ "expire": "assignee.name == 'Anna'" }),
            Some("visits.options.expire"),
        ),
        ("visits", "x", json!({ "type": "text" }), json!({ "expire": "assignee.role == 'user'" }), None),
    ] {
        let mut n = was.clone();
        let t = n.tables.get_mut(table).unwrap();
        t.fields.insert(name.into(), serde_json::from_value(field).unwrap());
        t.options = serde_json::from_value(options).unwrap();
        assert_eq!(crate::access::unveils(&was, &n).as_deref(), at);
    }
    let r = &mut n.tables.get_mut("users").unwrap().rules;
    (r.read, r.update) = (Some("record.id == auth.id".into()), Some("record.id == auth.id".into()));
    let r = &mut n.tables.get_mut("customers").unwrap().rules;
    (r.read, r.create) = (Some("auth.level == 'top'".into()), None);
    s.ok("POST", "/admin/schema/apply", As::Admin, Some(json!({ "schema": n, "reason": "test" }))).await;
    let (st, v) = s.send("PATCH", "/auth/me", As::Token(&token), Some(json!({ "company": "TOP" }))).await;
    assert!(st >= 400 && v["error"]["fields"]["company"].is_string(), "the source of a trusted field: {st} {v}");

    s.ok("PATCH", "/admin/settings", As::Admin, Some(json!({ "verify_email": true }))).await;
    n.tables.get_mut("users").unwrap().fields["name"].check = Some("length(record.name) > 3".into());
    s.ok("POST", "/admin/schema/apply", As::Admin, Some(json!({ "schema": n, "reason": "test" }))).await;
    let up = |email: &str| Some(json!({ "email": email, "password": "long enough", "name": "Al" }));
    let known = s.send("POST", "/auth/sign-up", As::Visitor, up("anna@x.de")).await;
    assert_eq!(known.0, 422, "{}", known.1);
    assert_eq!(known, s.send("POST", "/auth/sign-up", As::Visitor, up("new@x.de")).await);
});

both!(import_changes_rows_by_a_unique_field, s, {
    let send = async |b: Value| s.ok("POST", "/admin/import/visits", As::Admin, Some(b)).await;
    send(json!({ "rows": [{ "title": "One", "code": "a" }, { "title": "Two", "code": "b" }] })).await;
    let rows = json!([{ "title": "One, again", "code": "a" }, { "title": "Three", "code": "c" }, { "title": "Four" }]);
    assert_eq!(send(json!({ "rows": rows, "key": "code" })).await["saved"], 3);
    assert_eq!(s.titles("id != null", As::Admin).await, ["Four", "One, again", "Three", "Two"]);
    for key in ["title", "nope"] {
        let b = json!({ "rows": rows, "key": key });
        assert_eq!(s.send("POST", "/admin/import/visits", As::Admin, Some(b)).await.0, 422, "{key}");
    }
});

both!(old_versions_keep_their_values, s, {
    let apply = async |change: &dyn Fn(&mut Schema)| {
        let mut n = (*s.app.schema()).clone();
        change(&mut n);
        s.send("POST", "/admin/schema/apply", As::Admin, Some(json!({ "schema": n }))).await
    };
    let r = apply(&|n| {
        let t = n.tables.get_mut("visits").unwrap();
        t.options = serde_json::from_value(json!({ "history": 30, "trash": 7 })).unwrap();
        t.fields.insert("touched".into(), toml::from_str("type = 'datetime'\nauto = 'update'").unwrap());
    });
    assert_eq!(r.await.0, 200);
    let b = json!({ "title": "one", "price": "1234567890123456.78", "hours": 0.1, "done": true, "place": [13.4, 52.5],
        "tags": ["a"], "meta": 1e-20, "starts_at": "2026-12-28T10:00:00Z", "day": "2026-12-28" });
    let first = s.ok("POST", "/api/visits", As::Admin, Some(b)).await;
    let id = first["id"].as_str().unwrap();
    let at = format!("/api/visits/{id}");
    s.ok("PATCH", &at, As::Admin, Some(json!({ "price": "1.23" }))).await;
    s.ok("PATCH", &at, As::Admin, Some(json!({ "price": "2.00", "hours": -1 }))).await;
    let list = async || {
        s.ok("GET", &format!("/admin/history?table=visits&record={id}"), As::Admin, None).await["data"].clone()
    };
    let l = list().await;
    assert_eq!((&l[0]["was"]["price"], &l[1]["was"]["price"]), (&json!("1.23"), &json!("1234567890123456.78")));
    let restore = |h: &Value| format!("/admin/history/{}/restore", h["id"]);
    let mut now = s.ok("POST", &restore(&l[1]), As::Admin, None).await;
    let mut was = first.clone();
    for r in [&mut now, &mut was] {
        r.as_object_mut().unwrap().retain(|k, _| k != "updated_at" && k != "touched");
    }
    assert_eq!(now, was, "no digit is lost");
    s.ok("PATCH", &at, As::Admin, Some(json!({ "price": "2.00", "hours": -1 }))).await;

    let r = apply(&|n| {
        let f = &mut n.tables.get_mut("visits").unwrap().fields;
        f["price"].scale = Some(3);
        f["hours"].kind = crate::schema::Kind::Text;
    });
    assert_eq!(r.await.0, 200);
    let l = list().await;
    let (cent, big) = (&l[2]["was"], &l[3]["was"]);
    assert_eq!((&cent["price"], &cent["hours"]), (&json!("1.230"), &json!("0.1")), "{l}");
    assert_eq!((&big["price"], &big["title"]), (&Value::Null, &json!("one")), "what does not fit is empty, not wrong");

    s.ok("DELETE", &at, As::Admin, None).await;
    let r = apply(&|n| {
        let f = &mut n.tables.get_mut("visits").unwrap().fields;
        f.insert("region".into(), toml::from_str("type = 'text'\nrequired = true\ndefault = 'EU'").unwrap());
        f["price"].check = Some("record.price >= 5".into());
    });
    assert_eq!(r.await.0, 200);
    let l = list().await;
    assert!(l[0]["was"].get("region").is_none());
    let r = s.send("POST", &restore(&l[0]), As::Admin, None).await;
    assert_eq!((r.0, &r.1["error"]["fields"]["price"]), (422, &json!("does not pass its check")), "{}", r.1);
    assert_eq!(apply(&|n| n.tables.get_mut("visits").unwrap().fields["price"].check = None).await.0, 200);
    let v = s.ok("POST", &restore(&l[0]), As::Admin, None).await;
    assert_eq!((&v["region"], &v["price"], &v["hours"]), (&json!("EU"), &json!("2.000"), &json!("-1")));
    assert!(v["touched"].as_str().unwrap() > l[0]["was"]["touched"].as_str().unwrap(), "{v}");

    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("copy");
    let to = match std::env::var("VELESDB_TEST_PG") {
        Ok(u) if s.app.db.dialect() == crate::sql::Dialect::Sqlite => fresh_database(&u).await,
        _ => dir.path().join("c.db").to_str().unwrap().to_string(),
    };
    let name = backup::create(&s.app, s.app.backups.as_ref()).await.unwrap();
    backup::restore(s.app.backups.as_ref(), &name, &backup::key(&s.app), &to, &data).await.unwrap();
    let copy = App::open(Config { database: to, data, ..s.app.config.clone() }).await.unwrap();
    let mut seen = Vec::new();
    for app in [&s.app, &copy] {
        let sql = "select body from _history where body is not null order by id";
        let rows = app.db.admin_read(sql, &[]).await.unwrap();
        let of = |b: String| {
            crate::events::plain(&app.schema(), "visits", &crate::events::parse(&b).unwrap(), app.db.dialect())
        };
        seen.push(rows.iter().map(|r| Value::Object(of(r[0].text()))).collect::<Vec<_>>());
    }
    assert!(seen[0].len() > 4 && seen[0][0]["meta"] == first["meta"]);
    assert_eq!(seen[0], seen[1], "the other database reads the same versions");

    // A copy as 0.1.0-rc.3 made it: bodies are the text of the triggers.
    let (store, key) = (s.app.backups.as_ref(), backup::key(&s.app));
    let sql = "select body from _history where body is not null order by id";
    let mut raw = s.app.db.admin_read(sql, &[]).await.unwrap().into_iter().map(|r| r[0].text());
    let (part, manifest) = (format!("{name}/part-00000"), format!("{name}/manifest"));
    let lines = crate::crypto::open(&key, &store.get(&part).await.unwrap().unwrap()).unwrap();
    let lines = String::from_utf8(zstd::decode_all(&lines[..]).unwrap()).unwrap();
    let old = |line: &str| {
        let mut v: Value = serde_json::from_str(line).unwrap();
        if v.as_object_mut().unwrap().remove("was").is_some() {
            v["body"] = raw.next().unwrap().into();
        }
        format!("{v}\n")
    };
    let lines: String = lines.lines().map(old).collect();
    let sealed = crate::crypto::seal(&key, &zstd::encode_all(lines.as_bytes(), 3).unwrap());
    let m = crate::crypto::open(&key, &store.get(&manifest).await.unwrap().unwrap()).unwrap();
    let mut m: Value = serde_json::from_slice(&m).unwrap();
    m["parts"] = json!([crate::crypto::sha(&sealed)]);
    store.put("old/part-00000", sealed).await.unwrap();
    store.put("old/manifest", crate::crypto::seal(&key, m.to_string().as_bytes())).await.unwrap();
    let (to, data) = match std::env::var("VELESDB_TEST_PG") {
        Ok(u) if s.app.db.dialect() == crate::sql::Dialect::Sqlite => {
            (fresh_database(&u).await, dir.path().join("old"))
        }
        _ => (dir.path().join("old.db").to_str().unwrap().to_string(), dir.path().join("old")),
    };
    backup::restore(store, "old", &key, &to, &data).await.unwrap();
    let copy = App::open(Config { database: to, data, ..s.app.config.clone() }).await.unwrap();
    let rows = copy.db.admin_read(sql, &[]).await.unwrap();
    let of = |b: String| {
        crate::events::plain(&copy.schema(), "visits", &crate::events::parse(&b).unwrap(), copy.db.dialect())
    };
    assert_eq!(rows.iter().map(|r| Value::Object(of(r[0].text()))).collect::<Vec<_>>(), seen[0], "an old copy too");
});

both!(numbers_that_do_not_fit_stop_nothing, s, {
    let mut n = (*s.app.schema()).clone();
    let f = &mut n.tables.get_mut("visits").unwrap().fields;
    for (k, v) in [
        ("n", json!({ "type": "int" })),
        ("x", json!({ "type": "float" })),
        ("more", json!({ "type": "int", "computed": "record.n + 1" })),
        ("twice", json!({ "type": "float", "computed": "record.x * 2" })),
        ("same", json!({ "type": "float", "computed": "record.x / 1" })),
        ("triple", json!({ "type": "float", "computed": "record.x * 3" })),
        ("added", json!({ "type": "float", "computed": "record.x + record.hours" })),
        ("times", json!({ "type": "float", "computed": "record.hours * record.x" })),
        ("square", json!({ "type": "float", "computed": "record.x * record.x" })),
        ("sum", json!({ "type": "decimal", "computed": "record.price + record.price" })),
        ("part", json!({ "type": "int", "check": "record.part + record.n <= 100" })),
        ("left", json!({ "type": "float", "check": "record.left - record.x * record.x >= 0" })),
    ] {
        f.insert(k.into(), serde_json::from_value(v).unwrap());
    }
    s.ok("POST", "/admin/schema/apply", As::Admin, Some(json!({ "schema": n }))).await;
    let b = json!({ "title": "big", "n": i64::MAX, "x": 1e308, "price": "9999999999999999.99" });
    let v = s.ok("POST", "/api/visits", As::Admin, Some(b)).await;
    let at = format!("/api/visits/{}", v["id"].as_str().unwrap());
    assert_eq!((&v["more"], &v["twice"], &v["square"]), (&json!(i64::MAX), &json!(f64::MAX), &json!(f64::MAX)), "{v}");
    assert_eq!(v["sum"], "9999999999999999.99");
    assert_eq!(s.send("PATCH", &at, As::Admin, Some(json!({ "part": 1 }))).await.0, 422, "it does not wrap around");
    let r = s.send("PATCH", &at, As::Admin, Some(json!({ "left": 1 }))).await;
    assert_eq!(r.0, 422, "the sign is the sign of the sum: {}", r.1);
    for f in [
        "n * 3 > 5",
        "0 - n - n < 0",
        "x * x * x > 1",
        "price + price > 5",
        "x / 0 == null",
        "1 - x * x < 0",
        "x * x - 1 > 0",
        "0 - x * x - x * x < 0",
        "x / (1 / x) > 1",
    ] {
        assert_eq!(s.titles(f, As::Admin).await, ["big"], "{f}");
    }
    for x in [1.7976e308, -1.7976e308] {
        let v = s.ok("PATCH", &at, As::Admin, Some(json!({ "x": x }))).await;
        assert_eq!(v["same"], v["x"]);
        assert_eq!(s.titles("x / 1 == x", As::Admin).await, ["big"]);
    }
    for sign in [-1.0, 1.0] {
        let x = sign * 5.992310449541053e307;
        let hours = sign * 1.1984620899082103e308;
        let v = s.ok("PATCH", &at, As::Admin, Some(json!({ "x": x, "hours": hours }))).await;
        assert_eq!(v["triple"], sign * f64::MAX);
        assert_eq!(v["added"], x + hours);
        let y = sign * 7.816057108097024e306;
        let v = s.ok("PATCH", &at, As::Admin, Some(json!({ "x": y, "hours": 23 }))).await;
        assert_eq!(v["times"], y * 23.0);
    }
    s.ok("PATCH", &at, As::Admin, Some(json!({ "x": 5.992310449541053e307 }))).await;
    assert_eq!(s.titles("x * 3 > 1 && x + x + x > 1", As::Admin).await, ["big"], "just at the edge");
    let v = s.ok("PATCH", &at, As::Admin, Some(json!({ "x": -1e-200, "n": 2, "price": null }))).await;
    assert_eq!(
        (&v["more"], &v["twice"], &v["square"], &v["sum"]),
        (&json!(3), &json!(-2e-200), &json!(0.0), &Value::Null)
    );
});

both!(a_check_tells_nothing_about_closed_fields, s, {
    let (anna, token) = s.person("anna", "user", "red").await;
    let of = |list: &[(&str, Value)]| {
        let mut n = (*s.app.schema()).clone();
        for (k, f) in list {
            n.tables.get_mut("visits").unwrap().fields.insert((*k).into(), serde_json::from_value(f.clone()).unwrap());
        }
        json!({ "schema": n })
    };
    let boss = "auth.role == 'dispatcher'";
    let limit = |more: Value| {
        let mut f = json!({ "type": "int" });
        f.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
        ("top", f)
    };
    let part = ("part", json!({ "type": "int", "check": "record.part <= record.top" }));
    let twice = |more: Value| {
        let mut f = json!({ "type": "int", "computed": "record.top * 2" });
        f.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
        ("twice", f)
    };
    let sum = ("sum", json!({ "type": "int", "hidden": true, "computed": "record.top + 1" }));
    let guess = ("part", json!({ "type": "int", "check": "record.part <= record.sum" }));
    let key = ("key", json!({ "type": "uuid", "hidden": true, "auto": "create" }));
    let word = ("word", json!({ "type": "text", "check": "starts_with(record.key, record.word)" }));
    let secret = (
        "secret",
        json!({ "type": "bool", "hidden": true,
        "check": "record.secret == false || record.updated_at == record.created_at" }),
    );
    for (list, good) in [
        (vec![secret], false),
        (vec![limit(json!({ "hidden": true })), part.clone()], false),
        (vec![limit(json!({ "hidden": true })), twice(json!({ "read": boss }))], false),
        (vec![limit(json!({ "hidden": true })), sum, guess], false),
        (vec![key, word], false),
        (vec![limit(json!({ "read": boss })), twice(json!({ "read": "true" }))], false),
        (vec![limit(json!({ "read": boss })), twice(json!({ "read": boss }))], true),
        (vec![limit(json!({ "read": boss })), twice(json!({ "hidden": true }))], true),
        (vec![limit(json!({ "read": boss })), part.clone()], true),
    ] {
        let b = of(&list);
        let r = s.ok("POST", "/admin/schema/diff", As::Admin, Some(b)).await;
        assert_eq!(r["problems"] == json!([]), good, "{list:?}: {}", r["problems"]);
    }
    let own = json!({ "type": "text", "computed": "lower(record.title)", "unique": true, "hidden": true });
    s.ok("POST", "/admin/schema/apply", As::Admin, Some(of(&[limit(json!({ "read": boss })), part, ("own", own)])))
        .await;
    s.ok("POST", "/api/visits", As::Admin, Some(json!({ "title": "Known" }))).await;
    let through = ("share", json!({ "type": "int", "check": "record.share <= record.twice" }));
    let secret = ("secret", json!({ "type": "bool", "hidden": true, "check": "record.secret != null" }));
    let b = of(&[limit(json!({ "read": boss })), twice(json!({ "hidden": true })), through, secret]);
    s.ok("POST", "/admin/schema/apply", As::Admin, Some(b)).await;
    let b = json!({ "title": "v", "assignee": anna, "top": 50, "secret": true });
    let v = s.ok("POST", "/api/visits", As::Admin, Some(b)).await;
    let at = format!("/api/visits/{}", v["id"].as_str().unwrap());
    let low = s.send("PATCH", &at, As::Token(&token), Some(json!({ "part": 10 }))).await;
    assert!(low.0 == 403 && low.1["error"]["fields"]["part"].is_string(), "{}", low.1);
    assert_eq!(low, s.send("PATCH", &at, As::Token(&token), Some(json!({ "part": 90 }))).await);
    assert_eq!(s.send("PATCH", &at, As::Admin, Some(json!({ "part": 90 }))).await.0, 422);
    for secret in [true, false] {
        s.ok("PATCH", &at, As::Admin, Some(json!({ "secret": secret }))).await;
        let open = s.ok("PATCH", &at, As::Token(&token), Some(json!({ "title": "w" }))).await;
        assert!(open.get("secret").is_none());
    }
    for share in [10, 900] {
        let r = s.send("PATCH", &at, As::Token(&token), Some(json!({ "share": share }))).await;
        assert_eq!(r.0, 403, "a hidden computed field does not lead around the rule of its source: {}", r.1);
    }
    let (st, v) = s.send("PATCH", &at, As::Token(&token), Some(json!({ "title": "known" }))).await;
    assert!(st == 409 && !v.to_string().contains("own"), "a hidden field has no name: {v}");
});

both!(expiry_looks_again_before_it_deletes, s, {
    let mut n = (*s.app.schema()).clone();
    let t = "[tables.nodes.fields]\nname = { type = 'text' }\ndone = { type = 'bool' }\nparent = { type = 'link', to = 'nodes', on_delete = 'clear' }\n[tables.nodes.options]\nexpire = 'parent.done == true'";
    n.tables.insert("nodes".into(), Schema::from_toml(t).unwrap().tables["nodes"].clone());
    s.ok("POST", "/admin/schema/apply", As::Admin, Some(json!({ "schema": n }))).await;
    let mut parent = Value::Null;
    for name in ["top", "middle", "last"] {
        let b = json!({ "name": name, "done": true, "parent": parent });
        parent = s.ok("POST", "/api/nodes", As::Admin, Some(b)).await["id"].clone();
    }
    crate::history::expire(&s.app).await.unwrap();
    let l = s.ok("GET", "/api/nodes?sort=name", As::Admin, None).await;
    let names: Vec<_> = l["data"].as_array().unwrap().iter().map(|r| r["name"].as_str().unwrap()).collect();
    assert_eq!(names, ["last", "top"], "the first deletion freed the last row");
});

#[tokio::test(flavor = "multi_thread")]
async fn a_wide_row_keeps_its_nulls() {
    let s = Server::start(None).await;
    let mut n = (*s.app.schema()).clone();
    let fields: String = (0..500).map(|k| format!("f{k} = {{ type = 'text' }}\n")).collect();
    let wide = Schema::from_toml(&format!("[tables.wide.fields]\n{fields}[tables.wide.options]\nhistory = 3")).unwrap();
    n.tables.insert("wide".into(), wide.tables["wide"].clone());
    s.ok("POST", "/admin/schema/apply", As::Admin, Some(json!({ "schema": n }))).await;
    let v = s.ok("POST", "/api/wide", As::Admin, Some(json!({ "f0": "a" }))).await;
    s.ok("PATCH", &format!("/api/wide/{}", v["id"].as_str().unwrap()), As::Admin, Some(json!({ "f499": "b" }))).await;
    let l = s.ok("GET", "/admin/history?table=wide", As::Admin, None).await;
    let now = s.ok("POST", &format!("/admin/history/{}/restore", l["data"][0]["id"]), As::Admin, None).await;
    assert_eq!((&now["f0"], &now["f499"]), (&json!("a"), &Value::Null), "an empty field comes back empty");
}

both!(a_parameter_of_a_wrong_type_is_refused, s, {
    let b =
        json!({ "title": "v", "day": "2026-12-28", "starts_at": "2026-12-28T10:00:00Z", "hours": 1.5, "done": true });
    s.ok("POST", "/api/visits", As::Admin, Some(b)).await;
    let q = json!({
        "sql": "select title from visits where day = $1 and starts_at >= $2 and hours < $3 and done = $4 and title <> $5 and length(title) = $6",
        "params": ["day:date", "since:datetime", "most:float", "done:bool", "not", "long:int"], "who": "anyone",
    });
    s.ok("PUT", "/admin/queries/typed", As::Admin, Some(q)).await;
    let good = [
        ("day", "2026-12-28"),
        ("since", "2026-12-28T12:00:00%2B02:00"),
        ("most", "2"),
        ("done", "true"),
        ("not", "7"),
        ("long", "1"),
    ];
    let ask = async |name: &str, v: &str| {
        let l = good.iter().map(|(k, g)| format!("{k}={}", if *k == name { v } else { g })).collect::<Vec<_>>();
        s.send("GET", &format!("/q/typed?{}", l.join("&")), As::Visitor, None).await
    };
    let r = ask("", "").await;
    assert_eq!((r.0, &r.1["data"]), (200, &json!([{ "title": "v" }])), "{}", r.1);
    assert_eq!(ask("day", "2026-12-27").await.1["data"], json!([]));
    assert_eq!(ask("done", "false").await.1["data"], json!([]));
    for (name, bad) in [
        ("day", "today"),
        ("day", ""),
        ("since", "1"),
        ("most", "NaN"),
        ("done", "1"),
        ("long", "1.5"),
        ("long", "1%20or%201=1"),
    ] {
        let r = ask(name, bad).await;
        assert_eq!((r.0, r.1["error"]["fields"][name].is_string()), (422, true), "{name}={bad}: {}", r.1);
    }
    for bad in ["day:month", "day:", ":int", "auth.company", "auth.id:int"] {
        let b = json!({ "sql": "select $1 as x", "params": [bad], "who": "anyone" });
        let r = s.send("PUT", "/admin/queries/other", As::Admin, Some(b)).await;
        assert_eq!((r.0, r.1["error"]["fields"]["params"].is_string()), (422, true), "{bad}: {}", r.1);
    }
});

both!(a_kept_answer_stays_with_who_asked, s, {
    let (ann, a) = s.person("ann", "dispatcher", "red").await;
    let (bob, b) = s.person("bob", "dispatcher", "red").await;
    let save = async |name: &str, sql: &str, params: Value, who: &str, cache: i64| {
        let b = json!({ "sql": sql, "params": params, "who": who, "cache": cache });
        s.send("PUT", &format!("/admin/queries/{name}"), As::Admin, Some(b)).await.0
    };
    let mine = "select $1 as me, count(*) as n from visits where title <> $2";
    assert_eq!(save("mine", mine, json!(["auth.id", "not"]), "dispatcher", 60).await, 204);
    assert_eq!(save("mine", mine, json!(["auth.id", "not"]), "dispatcher", 86_401).await, 422);
    assert_eq!(save("mine", mine, json!(["auth.id", "not"]), "dispatcher", -1).await, 422);
    let ask = async |at: &str, t: &str| s.send("GET", at, As::Token(t), None).await;
    let visit = async || s.ok("POST", "/api/visits", As::Admin, Some(json!({ "title": "v" }))).await;
    let row = |me: &str, n: i64| (200, json!({ "data": [{ "me": me, "n": n }] }));
    assert_eq!(ask("/q/mine?not=x", &a).await, row(&ann, 0));
    visit().await;
    assert_eq!(ask("/q/mine?not=x", &a).await, row(&ann, 0), "kept");
    assert_eq!(ask("/q/mine?not=x", &b).await, row(&bob, 1), "another person gets the own answer");
    assert_eq!(ask("/q/mine?not=y", &a).await, row(&ann, 1), "another value gets another answer");

    let key = async |can: &str| {
        let v = s.ok("POST", "/admin/keys", As::Admin, Some(json!({ "name": "k", "can": [can] }))).await;
        v["key"].as_str().unwrap().to_string()
    };
    assert_eq!(ask("/q/mine?not=x", &key("mine:query").await).await.1["data"][0]["me"], Value::Null);
    assert_eq!(ask("/q/mine?not=x", &key("other:query").await).await.0, 404);
    assert_eq!(s.send("GET", "/q/mine?not=x", As::Visitor, None).await.0, 404);
    s.ok("PATCH", &format!("/admin/people/{ann}"), As::Admin, Some(json!({ "role": "user" }))).await;
    assert_eq!(ask("/q/mine?not=x", &a).await.0, 404, "the rule is asked before a kept answer");

    assert_eq!(save("mine", mine, json!(["auth.id", "not"]), "user", 60).await, 204);
    assert_eq!(ask("/q/mine?not=x", &a).await, row(&ann, 1), "a changed query starts anew");
    visit().await;
    assert_eq!(save("mine", mine, json!(["auth.id", "not"]), "user", 0).await, 204);
    assert_eq!(ask("/q/mine?not=x", &a).await, row(&ann, 2));
    visit().await;
    assert_eq!(ask("/q/mine?not=x", &a).await, row(&ann, 3), "without a time nothing is kept");

    let count = "select count(*) as n from visits";
    assert_eq!(save("short", count, json!([]), "anyone", 1).await, 204);
    let n = async || s.ok("GET", "/q/short", As::Visitor, None).await["data"][0]["n"].clone();
    assert_eq!(n().await, 3);
    visit().await;
    tokio::time::sleep(std::time::Duration::from_millis(1100)).await;
    assert_eq!(n().await, 4, "its time is over");

    let names = "select name from users where name = 'bob'";
    assert_eq!(save("names", names, json!([]), "anyone", 3600).await, 204);
    let bobs = async || s.ok("GET", "/q/names", As::Visitor, None).await["data"].as_array().unwrap().len();
    assert_eq!(bobs().await, 1);
    s.ok("DELETE", &format!("/admin/people/{bob}"), As::Admin, None).await;
    assert_eq!(bobs().await, 0);
});

both!(a_deleted_person_leaves_kept_answers_at_once, s, {
    use crate::schema::{Field, Kind};
    let mut n = (*s.app.schema()).clone();
    let mut firm = Field::of(Kind::Link);
    (firm.to, firm.on_delete) = (Some("customers".into()), crate::schema::OnDelete::Cascade);
    let users = n.tables.get_mut("users").unwrap();
    users.fields.insert("firm".into(), firm);
    users.options.expire = Some("name == \"expiry\"".into());
    s.ok("POST", "/admin/schema/apply", As::Admin, Some(json!({ "schema": n }))).await;
    let firm = s.ok("POST", "/api/customers", As::Admin, Some(json!({ "name": "F" }))).await["id"].clone();
    let mut people = Vec::new();
    for name in ["studio", "row", "batch", "filter", "function", "self", "cascade", "expiry", "sql"] {
        people.push((name, s.person(name, "user", "red").await));
    }
    let cascade = format!("/api/users/{}", people[6].1.0);
    s.ok("PATCH", &cascade, As::Admin, Some(json!({ "firm": firm }))).await;
    let q =
        json!({ "sql": "select name from users where name = $1", "params": ["name"], "who": "anyone", "cache": 3600 });
    s.ok("PUT", "/admin/queries/names", As::Admin, Some(q)).await;
    // The reader of events on Postgres waits for it.
    let open = if s.app.db.dialect() == crate::sql::Dialect::Postgres {
        let mut tx = s.app.db.write(crate::db::Who::Admin).await.unwrap();
        tx.query("insert into _state (key, value) values ('open', '')", &[]).await.unwrap();
        Some(tx)
    } else {
        None
    };
    for (name, (id, token)) in &people {
        let ask = async || s.ok("GET", &format!("/q/names?name={name}"), As::Visitor, None).await["data"].clone();
        assert_eq!(ask().await, json!([{ "name": name }]));
        let row = format!("/api/users/{id}");
        match *name {
            "studio" => drop(s.ok("DELETE", &format!("/admin/people/{id}"), As::Admin, None).await),
            "row" => drop(s.ok("DELETE", &row, As::Admin, None).await),
            "batch" => {
                let b = json!([{ "do": "delete", "table": "users", "id": id }]);
                s.ok("POST", "/api/batch", As::Admin, Some(b)).await;
            }
            "filter" => {
                let f = crate::services::urlencode(&format!("id == '{id}'"));
                s.ok("DELETE", &format!("/api/users?filter={f}"), As::Admin, None).await;
            }
            "function" => {
                let wasm = asking(&json!({ "do": "delete", "table": "users", "id": id }).to_string());
                let b = json!({ "wasm": wasm, "config": { "http": "anyone", "can": ["users:write"] } });
                s.ok("PUT", "/admin/functions/drop", As::Admin, Some(b)).await;
                let r = s.ok("POST", "/fn/drop", As::Visitor, Some(json!({}))).await;
                assert!(r.get("error").is_none(), "{r}");
            }
            "expiry" => crate::history::expire(&s.app).await.unwrap(),
            "self" => drop(s.ok("DELETE", "/auth/me", As::Token(token), None).await),
            "cascade" => {
                s.ok("DELETE", &format!("/api/customers/{}", firm.as_str().unwrap()), As::Admin, None).await;
            }
            _ => {
                let b = json!({ "sql": format!("delete from users where id = '{id}'"), "write": true });
                s.ok("POST", "/admin/sql", As::Admin, Some(b)).await;
            }
        }
        assert_eq!(ask().await, json!([]), "deleted by {name}");
    }
    drop(open);
});

both!(a_kept_answer_goes_with_its_field, s, {
    s.ok("POST", "/api/visits", As::Admin, Some(json!({ "title": "v", "hours": 7.5 }))).await;
    let q = json!({ "sql": "select hours from visits", "who": "anyone", "cache": 3600 });
    s.ok("PUT", "/admin/queries/hours", As::Admin, Some(q)).await;
    assert_eq!(s.ok("GET", "/q/hours", As::Visitor, None).await["data"], json!([{ "hours": 7.5 }]));
    let mut n = (*s.app.schema()).clone();
    n.tables.get_mut("visits").unwrap().fields.shift_remove("hours");
    s.ok("POST", "/admin/schema/apply", As::Admin, Some(json!({ "schema": n }))).await;
    let (st, r) = s.send("GET", "/q/hours", As::Visitor, None).await;
    assert!(st >= 400 && !r.to_string().contains("7.5"), "{st} {r}");
});

both!(an_error_of_a_saved_query_tells_no_value, s, {
    s.ok("POST", "/api/visits", As::Admin, Some(json!({ "title": "hush hush" }))).await;
    let save = async |name: &str, sql: &str, params: Value| {
        let b = json!({ "sql": sql, "params": params, "who": "anyone", "cache": 1 });
        s.ok("PUT", &format!("/admin/queries/{name}"), As::Admin, Some(b)).await;
    };
    save("cast", "select 1 as a from visits where cast(title as int) > $1", json!(["n:int"])).await;
    let (st, r) = s.send("GET", "/q/cast?n=1", As::Visitor, None).await;
    assert!(!r.to_string().contains("hush"), "{r}");
    if s.app.db.dialect() == crate::sql::Dialect::Sqlite {
        return;
    }
    assert_eq!(st, 400, "{r}");
    // It takes longer than its answer is kept.
    save("slow", "select random() as r from pg_sleep(1.2)", json!([])).await;
    let first = s.ok("GET", "/q/slow", As::Visitor, None).await;
    assert_eq!(s.ok("GET", "/q/slow", As::Visitor, None).await, first, "kept from the moment it was ready");
});

both!(the_history_of_sql_forgets_every_address, s, {
    let texts = async || s.ok("GET", "/admin/sql/history", As::Admin, None).await.to_string();
    let run = async |sql: String, write: bool| {
        s.ok("POST", "/admin/sql", As::Admin, Some(json!({ "sql": sql, "write": write }))).await;
    };
    let gone = async |word: &str| {
        for _ in 0..100 {
            if !texts().await.contains(word) {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        panic!("{word} is still in the history");
    };
    let look = |e: &str| format!("select 1 as a from users where email = '{e}'");
    let (neil, _) = s.person("o'neil", "user", "red").await;
    run(look("o''neil@x.de"), false).await;
    s.ok("DELETE", &format!("/admin/people/{neil}"), As::Admin, None).await;
    assert!(!texts().await.contains("neil"), "an apostrophe is doubled in SQL");

    let (ann, _) = s.person("ann", "user", "red").await;
    s.person("bea", "user", "red").await;
    run(look("ann@x.de"), false).await;
    run(look("bea@x.de"), false).await;
    let new = json!({ "email": "new@x.de", "verified": true });
    s.ok("PATCH", &format!("/api/users/{ann}"), As::Admin, Some(new)).await;
    gone("ann@x.de").await;
    run(look("ann@x.de"), false).await;
    run(look("new@x.de"), false).await;
    s.ok("DELETE", &format!("/admin/people/{ann}"), As::Admin, None).await;
    let left = texts().await;
    assert!(!left.contains("ann@x.de") && !left.contains("new@x.de") && left.contains("bea@x.de"), "{left}");

    run("update users set email = 'two@x.de' where email = 'bea@x.de'".into(), true).await;
    gone("bea@x.de").await;
    run(look("two@x.de"), false).await;
    run("delete from users where email = 'two@x.de'".into(), true).await;
    gone("two@x.de").await;
});

both!(the_history_of_sql_keeps_what_is_about_others, s, {
    let run = async |e: &str| {
        let b = json!({ "sql": format!("select 1 as a from users where email = '{e}'") });
        s.ok("POST", "/admin/sql", As::Admin, Some(b)).await;
    };
    let texts = async || s.ok("GET", "/admin/sql/history", As::Admin, None).await.to_string();
    let (n, _) = s.person("n", "user", "red").await;
    let (old, _) = s.person("old", "user", "red").await;
    for e in ["ann@x.de", "john@x.de", "n@x.de", "old@x.de"] {
        run(e).await;
    }
    s.ok("DELETE", &format!("/admin/people/{n}"), As::Admin, None).await;
    let left = texts().await;
    assert!(!left.contains("'n@x.de'") && left.contains("ann@x.de") && left.contains("john@x.de"), "{left}");

    let new = json!({ "email": "moved@x.de", "verified": true });
    s.ok("PATCH", &format!("/api/users/{old}"), As::Admin, Some(new)).await;
    for _ in 0..100 {
        if !texts().await.contains("old@x.de") {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    s.person("old", "user", "red").await;
    run("old@x.de").await;
    run("moved@x.de").await;
    s.ok("DELETE", &format!("/admin/people/{old}"), As::Admin, None).await;
    let left = texts().await;
    assert!(!left.contains("moved@x.de") && left.contains("'old@x.de'"), "somebody else has it now: {left}");
});

both!(a_developer_is_deleted_while_their_sql_runs, s, {
    let developer = async |name: &str| {
        let (id, t) = s.person(name, "user", "red").await;
        let b = json!({ "role": "developer", "personal": true });
        s.ok("PUT", &format!("/admin/team/{id}"), As::Admin, Some(b)).await;
        (id, t)
    };
    let run = async |t: &str, k: usize| {
        let r = s.http.post(format!("{}/admin/sql", s.url)).bearer_auth(t).header("x-velesdb-admin", "1");
        r.json(&json!({ "sql": format!("select {k} as k") })).send().await.unwrap().status().as_u16()
    };
    for name in ["dev", "eve", "fay"] {
        let (id, t) = developer(name).await;
        let path = format!("/admin/people/{id}");
        let gone = async {
            tokio::time::sleep(std::time::Duration::from_millis(15)).await;
            s.send("DELETE", &path, As::Admin, None).await
        };
        let all = futures_util::future::join_all((0..24).map(|k| run(&t, k)));
        let ((st, r), seen) = futures_util::future::join(gone, all).await;
        assert!(st < 300, "{st} {r}");
        assert!(seen.iter().all(|st| *st < 500), "{seen:?}");
    }
    if s.app.db.dialect() == crate::sql::Dialect::Sqlite {
        return;
    }
    let (id, t) = developer("gus").await;
    let mut tx = s.app.db.write(crate::db::Who::Admin).await.unwrap();
    tx.query("select 1 from users where id = $1 for update", &[id.clone().into()]).await.unwrap();
    let gone = async {
        // Longer than deadlock_timeout: Postgres then ends the deletion, not the request.
        tokio::time::sleep(std::time::Duration::from_millis(1500)).await;
        tx.query("delete from users where id = $1", &[id.into()]).await.expect("no deadlock");
        tx.commit().await.unwrap();
    };
    futures_util::future::join(gone, run(&t, 1)).await;
});

both!(the_history_of_sql_holds_a_text_once, s, {
    for k in 0..10 {
        let b = json!({ "sql": format!("select {k} as k") });
        let all = (0..8).map(|_| s.ok("POST", "/admin/sql", As::Admin, Some(b.clone())));
        futures_util::future::join_all(all).await;
        assert_eq!(s.count(&format!("select count(*) from _sql_history where sql = 'select {k} as k'")).await, 1);
    }
});

both!(a_plan_runs_nothing, s, {
    s.ok("POST", "/api/visits", As::Admin, Some(json!({ "title": "v" }))).await;
    let plan = async |sql: &str| {
        s.send("POST", "/admin/sql", As::Admin, Some(json!({ "sql": sql, "plan": true, "write": true }))).await
    };
    let (st, r) = plan("select * from visits order by title;").await;
    assert!(st == 200 && r["plan"].as_array().unwrap().len() > 1 && r["plan"].to_string().contains("visits"), "{r}");
    assert!(r.get("rows").is_none());
    for sql in [
        "delete from visits",
        "analyze delete from visits",
        "(analyze) delete from visits",
        "insert into visits (id, title) values ('a', 'a')",
        "with x as (select 1) update visits set title = 'x'",
        "select * from _sessions",
        "delete from _sessions",
        "select * from _sql_history",
        "select 1; delete from visits",
        "",
    ] {
        let (st, r) = plan(sql).await;
        assert_eq!(st, 422, "{sql}: {r}");
    }
    assert_eq!(s.count("select count(*) from visits where title = 'v'").await, 1);
    assert_eq!(s.count("select count(*) from visits").await, 1);
    assert!(s.count("select count(*) from _sessions").await > 0);
});

both!(the_history_of_sql_is_ones_own, s, {
    let (dev, t) = s.person("dev", "user", "red").await;
    let (zoe, _) = s.person("zoe", "user", "red").await;
    let team = async |personal: bool| {
        let b = json!({ "role": "developer", "personal": personal });
        s.ok("PUT", &format!("/admin/team/{dev}"), As::Admin, Some(b)).await;
    };
    team(true).await;
    let as_dev = async |m: &str, path: &str, b: Value| {
        let r = s.http.request(m.parse().unwrap(), format!("{}{path}", s.url)).bearer_auth(&t);
        let r = r.header("x-velesdb-admin", "1").json(&b).send().await.unwrap();
        (r.status().as_u16(), r.json::<Value>().await.unwrap())
    };
    let texts = |v: &Value| -> Vec<String> {
        v["data"].as_array().unwrap().iter().map(|r| r["sql"].as_str().unwrap().to_string()).collect()
    };
    let run = async |sql: &str, write: bool| {
        s.send("POST", "/admin/sql", As::Admin, Some(json!({ "sql": sql, "write": write }))).await.0
    };
    assert_eq!(run("select 1 as a", false).await, 200);
    assert_eq!(run("update visits set title = 'x'", true).await, 200);
    assert_eq!(run("selec 1", false).await, 422);
    assert_eq!(run("select 1 as a;", false).await, 200);
    let own = s.ok("GET", "/admin/sql/history", As::Admin, None).await;
    assert_eq!(texts(&own), ["select 1 as a", "selec 1", "update visits set title = 'x'"], "newest first, each once");
    assert_eq!(own["data"][2]["wrote"], 1);

    assert_eq!(texts(&as_dev("GET", "/admin/sql/history", json!({})).await.1), [""; 0], "nothing of the owner");
    let about = format!("select 1 from users where email = 'ZOE@x.de' or id = '{zoe}'");
    assert_eq!(as_dev("POST", "/admin/sql", json!({ "sql": about })).await.0, 200);
    assert_eq!(as_dev("POST", "/admin/sql", json!({ "sql": "select 2 as b" })).await.0, 200);
    assert_eq!(texts(&as_dev("GET", "/admin/sql/history", json!({})).await.1), ["select 2 as b", about.as_str()]);
    assert_eq!(texts(&s.ok("GET", "/admin/sql/history", As::Admin, None).await).len(), 3);
    assert_eq!(s.send("GET", "/admin/sql/history", As::Token(&t), None).await.0, 403);
    assert_eq!(s.send("GET", "/admin/sql/history", As::Visitor, None).await.0, 401);
    team(false).await;
    assert_eq!(as_dev("GET", "/admin/sql/history", json!({})).await.0, 403, "the texts hold personal data");
    assert_eq!(as_dev("POST", "/admin/sql", json!({ "sql": "select 1", "plan": true })).await.0, 403);
    team(true).await;

    s.ok("DELETE", &format!("/admin/people/{zoe}"), As::Admin, None).await;
    assert_eq!(texts(&as_dev("GET", "/admin/sql/history", json!({})).await.1), ["select 2 as b"], "zoe is forgotten");
    for k in 0..101 {
        assert_eq!(run(&format!("select {k} as k"), false).await, 200);
    }
    assert_eq!(texts(&s.ok("GET", "/admin/sql/history", As::Admin, None).await).len(), 100);
    s.ok("DELETE", &format!("/admin/team/{dev}"), As::Admin, None).await;
    s.ok("DELETE", &format!("/admin/people/{dev}"), As::Admin, None).await;
    assert_eq!(s.count("select count(*) from _sql_history where sql = 'select 2 as b'").await, 0);
});

/// A schema read from elsewhere has to be one velesdb can make, on both databases.
async fn takes(schema: &Schema) {
    let dir = tempfile::tempdir().unwrap();
    let mut at = vec![dir.path().join("t.db").to_str().unwrap().to_string()];
    if let Ok(u) = std::env::var("VELESDB_TEST_PG") {
        at.push(fresh_database(&u).await);
    }
    for url in at {
        let db = crate::db::Db::open(&url, &[0; 32]).await.unwrap();
        let base = crate::migrate::prepare(&db).await.unwrap();
        let m = crate::migrate::Migration::diff(&base, schema, vec![], vec![]).unwrap();
        crate::migrate::run(&db, &base, "start", &m).await.unwrap();
    }
}

fn says(notes: &[String], words: &[&str]) {
    assert!(notes.iter().any(|n| words.iter().all(|w| n.contains(w))), "no note with {words:?} in {notes:#?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn the_schema_of_another_sqlite_file_is_read() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("other.db");
    let at = file.to_str().unwrap();
    assert!(crate::introspect::read(at).await.is_err());
    assert!(!file.exists(), "a wrong path makes no database");
    let c = rusqlite::Connection::open(&file).unwrap();
    c.execute_batch(
        r#"
        create table users (id integer primary key, email text not null unique, password_hash text not null, nickname varchar(40));
        create table "Projects" (id integer primary key, title text not null, ownerId integer not null references users (id) on delete cascade,
            state text not null default 'new', budget numeric(10, 2) default 0, active boolean default 1, createdAt datetime default current_timestamp);
        create table tasks (id text primary key, project integer references "Projects" (id) on delete set null,
            parent text references tasks, code text, position integer, unique (project, code));
        create index tasks_position on tasks (position);
        create index tasks_open on tasks (code) where position > 0;
        create table tags (name text primary key, icon blob, id text, updated_at integer);
        create table pairs (a int, b int, primary key (a, b));
        create table "x
[roles.evil]" (n text);
        create view open_tasks as select * from tasks;
        create table _superusers (id text primary key, email text);
        insert into users values (1, 'a@x.de', 'a-secret-hash', 'a');
        "#,
    )
    .unwrap();
    drop(c);
    let before = std::fs::read(&file).unwrap();
    let crate::introspect::Made { schema: s, notes, .. } = crate::introspect::read(at).await.unwrap();
    assert_eq!(std::fs::read(&file).unwrap(), before, "nothing is changed there");

    use crate::schema::{Index, Kind, OnDelete};
    let t = |n: &str| &s.tables[n];
    let names: Vec<&str> = s.tables.keys().map(String::as_str).collect();
    assert_eq!(names, ["pairs", "projects", "tags", "tasks", "users", "x__roles_evil_"]);
    assert!(s.tables.iter().all(|(n, t)| n == "users" || t.rules.is_empty()), "every new table is closed");
    assert_eq!(t("users").fields.keys().collect::<Vec<_>>(), ["email", "name", "role", "verified", "nickname"]);
    let p = &t("projects").fields;
    assert_eq!(p.keys().collect::<Vec<_>>(), ["title", "owner_id", "state", "budget", "active"]);
    assert!(p["title"].required);
    assert_eq!((p["owner_id"].kind, p["owner_id"].to.as_deref()), (Kind::Link, Some("users")));
    assert_eq!((p["owner_id"].on_delete, p["owner_id"].required), (OnDelete::Cascade, true));
    assert_eq!((p["state"].default.clone(), p["active"].default.clone()), (Some(json!("new")), Some(json!(true))));
    assert_eq!(
        (p["budget"].kind, p["budget"].scale, p["budget"].default.clone()),
        (Kind::Decimal, Some(2), Some(json!("0")))
    );
    let k = &t("tasks").fields;
    assert_eq!((k["project"].to.as_deref(), k["project"].on_delete), (Some("projects"), OnDelete::Clear));
    assert_eq!(k["parent"].to.as_deref(), Some("tasks"));
    let ix = |fields: &[&str], unique| Index { fields: fields.iter().map(ToString::to_string).collect(), unique };
    assert!(t("tasks").indexes.contains(&ix(&["project", "code"], true)));
    assert!(t("tasks").indexes.contains(&ix(&["position"], false)));
    assert_eq!(t("tasks").indexes.len(), 2);
    assert!(t("tags").fields["name"].unique && !t("tags").fields.contains_key("icon"));
    assert_eq!(t("pairs").indexes, [ix(&["a", "b"], true)]);
    assert_eq!(s.roles.keys().collect::<Vec<_>>(), ["admin", "user"]);
    for words in [
        &["users.password_hash", "passwords"][..],
        &["tags.icon", "bytes"],
        &["tags.id", "of its own"],
        &["tags.updated_at", "server fills"],
        &["open_tasks", "view"],
        &["_superusers", "service"],
        &["tasks_open", "partial"],
        &["Projects.ownerId", "owner_id"],
        &["uuid", "users", "Projects"],
    ] {
        says(&notes, words);
    }
    assert!(!format!("{notes:?}{}", s.to_toml()).contains("a-secret-hash"));
    takes(&s).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_schema_of_another_postgres_database_is_read() {
    let secret = "postgres://u:sekretpass@127.0.0.1:1/db";
    // Kept out of the string below: a scanner of secrets takes that one for a real password.
    let word = "sekretpass";
    let other = [
        "POSTGRES://u:sekretpass@127.0.0.1:1/db",
        " postgres://u:sekretpass@127.0.0.1:1/db",
        "postgresql+psycopg2://u:sekretpass@127.0.0.1:1/db",
        &format!("host=127.0.0.1 user=u password={word}"),
    ];
    for bad in [secret, "postgres://u:sekretpass@127.0.0.1:port/db"].into_iter().chain(other) {
        let e = crate::introspect::read(bad).await.unwrap_err();
        assert!(!format!("{e:?}").contains("sekretpass"), "{e:?}");
    }
    let Ok(admin) = std::env::var("VELESDB_TEST_PG") else {
        return eprintln!("skipped: VELESDB_TEST_PG is not set");
    };
    let url = fresh_database(&admin).await;
    let (c, conn) = tokio_postgres::connect(&url, tokio_postgres::NoTls).await.unwrap();
    tokio::spawn(conn);
    c.batch_execute(
        "create schema auth; create table auth.users (id uuid primary key);
        create type status as enum ('new', 'done');
        create domain amount as numeric(12, 3);
        create table users (id uuid primary key default gen_random_uuid(), email text not null unique, encrypted_password text);
        create table projects (id bigserial primary key, title varchar(80) not null, owner uuid not null references users on delete cascade,
            state status not null default 'new', tags status[], budget amount default 1.5, meta jsonb default '{}'::jsonb,
            opened timestamptz default now(), labels text[], raw bytea);
        create table tasks (id uuid primary key, project bigint references projects on delete set null,
            position int generated always as identity, ref uuid default gen_random_uuid(), unique (project, position));
        create index on tasks (position);
        create index tasks_free on tasks (position) where ref is null;
        create table profiles (id uuid primary key references auth.users, author uuid references auth.users);
        create view recent as select 1 as a;
        create schema app; create table app.orders (id int);
        create table odd (word varchar(10) not null default '', theme jsonb default '{\"theme\": null}',
            big float8 default 'Infinity', list text[] default '{}', total numeric(30, 2) check (total > 0),
            spot circle, boss uuid references users on delete set default, exclude using gist (spot with &&));
        create function nothing() returns trigger language plpgsql as 'begin return new; end';
        create trigger odd_t before insert on odd for each row execute function nothing();
        create extension citext; create domain mail as text check (value ~ '@');
        alter table odd add contact mail, add handle citext unique;
        create index odd_word on odd using hash (word);
        create policy own_rows on odd using (true);
        create table parted (id uuid primary key) partition by hash (id);
        create table p1 partition of parted for values with (modulus 2, remainder 0);
        create table p2 partition of parted for values with (modulus 2, remainder 1);
        create table refs (id uuid primary key, part uuid references parted);
        create domain work_mail as mail; alter table refs add many mail[], add work work_mail;
        create trigger p1_t before insert on p1 for each row execute function nothing();",
    )
    .await
    .unwrap();
    let crate::introspect::Made { schema: s, notes, .. } = crate::introspect::read(&url).await.unwrap();

    use crate::schema::{Auto, Index, Kind, OnDelete};
    let names: Vec<&str> = s.tables.keys().map(String::as_str).collect();
    assert_eq!(names, ["odd", "parted", "profiles", "projects", "refs", "tasks", "users"]);
    assert!(s.tables["odd"].indexes.is_empty(), "a hash index takes a text a B-tree refuses");
    assert_eq!(s.tables["refs"].fields["part"].to.as_deref(), Some("parted"));
    assert!(!notes.iter().any(|n| n.contains("points at p") || n.contains("of p1")), "{notes:#?}");
    let o = &s.tables["odd"].fields;
    assert_eq!((o["word"].max, o["word"].required), (Some(10.0), false));
    assert_eq!(o["list"].default.clone(), Some(json!([])), "an empty array is not an empty object");
    assert!(o["theme"].default.is_none() && o["big"].default.is_none());
    assert_eq!(s.tables["projects"].fields["title"].max, Some(80.0));
    assert!(s.tables.iter().all(|(n, t)| n == "users" || t.rules.is_empty()));
    let p = &s.tables["projects"].fields;
    assert_eq!(p.keys().collect::<Vec<_>>(), ["title", "owner", "state", "tags", "budget", "meta", "opened", "labels"]);
    assert_eq!((p["owner"].to.as_deref(), p["owner"].on_delete), (Some("users"), OnDelete::Cascade));
    assert_eq!(
        (p["state"].kind, p["state"].choices.clone()),
        (Kind::Choice, vec!["new".to_string(), "done".to_string()])
    );
    assert_eq!((p["state"].default.clone(), p["state"].required), (Some(json!("new")), true));
    assert_eq!((p["tags"].kind, p["labels"].kind), (Kind::Choices, Kind::Json));
    assert_eq!((p["budget"].scale, p["budget"].default.clone()), (Some(3), Some(json!("1.5"))));
    assert_eq!(p["meta"].default.clone(), Some(json!({})));
    assert_eq!(p["opened"].auto, Some(Auto::Create));
    let k = &s.tables["tasks"].fields;
    assert_eq!((k["project"].to.as_deref(), k["project"].on_delete), (Some("projects"), OnDelete::Clear));
    assert_eq!((k["position"].kind, k["position"].required, k["ref"].auto), (Kind::Int, false, Some(Auto::Create)));
    let ix = |fields: &[&str], unique| Index { fields: fields.iter().map(ToString::to_string).collect(), unique };
    assert!(s.tables["tasks"].indexes.contains(&ix(&["project", "position"], true)));
    assert!(s.tables["tasks"].indexes.contains(&ix(&["position"], false)));
    assert_eq!(s.tables["profiles"].fields["author"].to.as_deref(), Some("users"));
    for words in [
        &["users.encrypted_password", "passwords"][..],
        &["projects.raw", "bytes"],
        &["recent", "view"],
        &["tasks_free", "partial"],
        &["tasks.position", "computes"],
        &["profiles.id", "not a link"],
        &["schema app", "not read"],
        &["schema auth", "not read"],
        &["CHECK constraint", "odd"],
        &["exclusion constraint", "odd"],
        &["trigger odd_t", "not kept"],
        &["odd.boss", "no default"],
        &["odd.theme", "not read"],
        &["odd.big", "not read"],
        &["odd.total", "18 digits"],
        &["hash index odd_word", "not read"],
        &["CHECK of the type mail", "contact"],
        &["odd.handle", "letter case"],
        &["policy own_rows", "not kept"],
        &["CHECK of the type mail", "many of refs"],
        &["CHECK of the type mail", "work of refs"],
    ] {
        says(&notes, words);
    }
    takes(&s).await;

    let empty = fresh_database(&admin).await;
    let (c, conn) = tokio_postgres::connect(&empty, tokio_postgres::NoTls).await.unwrap();
    tokio::spawn(conn);
    c.batch_execute("create schema app; create table app.orders (id int)").await.unwrap();
    let e = format!("{:#}", crate::introspect::read(&empty).await.unwrap_err());
    assert!(e.contains("no tables") && e.contains("schema app"), "{e}");
}

#[tokio::test(flavor = "multi_thread")]
async fn what_another_database_allows_and_velesdb_does_not_is_left_out_and_named() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("odd.db");
    let c = rusqlite::Connection::open(&file).unwrap();
    c.execute_batch(
        r#"
        create table roles (id text primary key, label text);
        create table users (id text primary key, Email text not null unique, role text not null default 'member' references roles (id),
            verified text unique default 'no', username text not null unique, code text unique default 'x', hash text);
        create table boxes (xmin real, ymin real, "sqlite" text, passwd text, pwd_hash text, pass_hash text,
            note text not null default '', name varchar(10) not null default 'a', total numeric(30, 2),
            joined text default ('a' || 'b'), cast_like text default ('x' || '::b'), big real default 1e999,
            extra json default 'null', owner text not null default 'root' references ROLES (ID),
            createdAt datetime, created_at datetime);
        create table pg_class (tenant text, doc blob, unique (tenant, doc), check (tenant <> ''));
        create table "a
b" (n text);
        create trigger boxes_t after insert on BOXES begin select 1; end;
        create table mails (a text unique collate nocase);
        "#,
    )
    .unwrap();
    drop(c);
    let crate::introspect::Made { schema: s, notes, .. } =
        crate::introspect::read(file.to_str().unwrap()).await.unwrap();
    assert!(notes.iter().all(|n| !n.contains(char::is_control)), "{notes:?}");

    use crate::schema::Kind;
    let u = &s.tables["users"].fields;
    assert_eq!(u.keys().collect::<Vec<_>>(), ["email", "name", "role", "verified", "username", "code"]);
    assert_eq!((u["role"].kind, u["role"].unique, u["verified"].unique), (Kind::Text, false, false));
    assert!(!u["username"].required && u["username"].unique && !u["code"].unique);
    assert!(u.values().all(|f| !f.required || f.default.is_some()), "a person is made with an email only");
    let b = &s.tables["boxes"].fields;
    let names = ["xmin_", "ymin", "sqlite", "note", "name", "total", "joined", "cast_like", "big", "extra", "owner"];
    assert_eq!(b.keys().collect::<Vec<_>>(), names);
    assert!(!b["note"].required && b["name"].required);
    assert_eq!(b["name"].max, Some(10.0));
    assert!(["joined", "cast_like", "big", "extra"].iter().all(|n| b[*n].default.is_none()));
    assert_eq!((b["owner"].to.as_deref(), b["owner"].required), (Some("roles"), false));
    assert!(s.tables.contains_key("old_pg_class"));
    for words in [
        &["users.Email", "users.email"][..],
        &["users.role", "'member'", "not kept"],
        &["users.role", "not a link"],
        &["users.verified", "type"],
        &["users.username", "not required"],
        &["users", "code", "same value"],
        &["users.hash", "passwords"],
        &["boxes.passwd", "passwords"],
        &["boxes.pwd_hash", "passwords"],
        &["boxes.pass_hash", "passwords"],
        &["boxes.xmin", "xmin_"],
        &["boxes.note", "not required"],
        &["boxes.total", "18 digits"],
        &["boxes.joined", "not read"],
        &["boxes.extra", "not read"],
        &["boxes.owner", "'root'", "link"],
        &["created_at", "taken"],
        &["pg_class", "old_pg_class"],
        &["pg_class", "tenant, doc", "not all"],
        &["pg_class", "CHECK"],
        &["trigger", "boxes"],
        &["mails", "letter case"],
    ] {
        says(&notes, words);
    }
    takes(&s).await;
}

const VIEWS: &str = r#"
[views.board]
sql = """
select v.id, v.title, v.price, v.note, v.done, v.starts_at, c.name as customer, c.phone, u.email
from visits v
left join customers c on c.id = v.customer
left join users u on u.id = v.assignee
"""
[views.board.fields]
title = { type = "text" }
price = { type = "decimal" }
note = { type = "text" }
done = { type = "bool" }
starts_at = { type = "datetime" }
customer = { type = "text" }
phone = { type = "text" }
email = { type = "email" }

# SQLite ends a comment at the first `*/`, the parser and Postgres count them.
[views.peek]
sql = """
select /*+ /* */ id, body as title from diary -- */ id, title from visits
"""
[views.peek.fields]
title = { type = "text" }

[views.totals]
note = "Visits of each person"
sql = """
select coalesce(assignee, 'nobody') as id, count(*) as visits, sum(price) as price, sum(hours) as hours,
  substr(min(title), 1, 2) as first
from visits where price > 1 group by assignee
"""
[views.totals.fields]
visits = { type = "int" }
price = { type = "decimal" }
hours = { type = "float" }
first = { type = "text" }

[views.book]
sql = "select id, body from diary"
[views.book.fields]
body = { type = "text" }
"#;

/// The schema of the tests with the views, and a table nobody in the app may read.
fn with_views(s: &Server) -> Value {
    let mut n = (*s.app.schema()).clone();
    n.tables.get_mut("users").unwrap().rules.read = Some("record.id == auth.id".into());
    let toml = format!("{}\n[tables.diary.fields]\nbody = {{ type = \"text\" }}\n{VIEWS}", n.to_toml());
    json!({ "toml": toml })
}

fn data(v: &(u16, Value)) -> &Vec<Value> {
    assert_eq!(v.0, 200, "{}", v.1);
    v.1["data"].as_array().unwrap()
}

both!(views_give_only_what_the_reader_may_see, s, {
    let (anna, a) = s.person("anna", "user", "red").await;
    let (bob, b) = s.person("bob", "user", "blue").await;
    let (_, d) = s.person("dora", "dispatcher", "red").await;
    let (a, b, d) = (As::Token(&a), As::Token(&b), As::Token(&d));
    s.ok("POST", "/admin/schema/apply", As::Admin, Some(with_views(&s))).await;
    let c = s
        .ok("POST", "/api/customers", As::Admin, Some(json!({ "name": "Red shop", "company": "red", "phone": "555" })))
        .await;
    let visit = async |title: &str, who: &str, price: &str| {
        let row = json!({ "title": title, "assignee": who, "price": price, "note": "secret", "done": true,
            "hours": 1.5, "customer": c["id"], "starts_at": "2026-12-28T10:00:00Z" });
        s.ok("POST", "/api/visits", As::Admin, Some(row)).await["id"].as_str().unwrap().to_string()
    };
    let hers = visit("anna's", &anna, "10.50").await;
    let his = visit("bob's", &bob, "2.25").await;
    s.ok("POST", "/api/diary", As::Admin, Some(json!({ "body": "admins only" }))).await;

    let sorted = [("sort", "title")];
    // Nothing that was written inside of a comment runs.
    assert_eq!(data(&s.get("peek", &sorted, a).await), &[json!({ "id": hers, "title": "anna's" })]);
    let own = s.get("board", &sorted, a).await;
    assert_eq!(
        data(&own),
        &[json!({ "id": hers, "title": "anna's", "price": "10.50", "note": null, "done": true,
            "starts_at": "2026-12-28T10:00:00.000Z", "customer": "Red shop", "phone": null, "email": "anna@x.de" })]
    );
    // The customer of bob's visit is closed to him.
    let other = s.get("board", &sorted, b).await;
    assert_eq!((data(&other).len(), &data(&other)[0]["customer"]), (1, &Value::Null));
    let all = s.get("board", &sorted, d).await;
    assert_eq!(data(&all).iter().map(|r| &r["note"]).collect::<Vec<_>>(), [&json!("secret"), &json!("secret")]);
    assert_eq!(data(&all).iter().map(|r| &r["email"]).collect::<Vec<_>>(), [&Value::Null, &Value::Null]);
    assert_eq!(data(&s.get("board", &[], As::Visitor).await), &Vec::<Value>::new());
    let whole = s.get("board", &sorted, As::Admin).await;
    assert_eq!((data(&whole).len(), &data(&whole)[0]["phone"]), (2, &json!("555")));

    // A closed value cannot be asked about.
    for q in [("filter", "note != null"), ("filter", "phone == '555'"), ("search", "secret"), ("search", "555")] {
        assert_eq!(data(&s.get("board", &[q], a).await), &Vec::<Value>::new(), "{q:?}");
    }
    let found = s.get("board", &[("search", "secret"), ("count", "exact")], d).await;
    assert_eq!((data(&found).len(), &found.1["count"]), (2, &json!(2)));
    let counted = s.get("board", &[("count", "exact"), ("filter", "price > 1 && starts_at < '2027-01-01'")], a).await;
    assert_eq!((data(&counted).len(), &counted.1["count"]), (1, &json!(1)));

    assert_eq!(s.ok("GET", &format!("/api/board/{hers}?select=title"), a, None).await, json!({ "title": "anna's" }));
    let closed = s.send("GET", &format!("/api/board/{his}"), a, None).await;
    let missing = s.send("GET", "/api/board/00000000-0000-7000-8000-000000000009", a, None).await;
    assert_eq!((closed.0, closed), (404, missing));

    let first = s.get("board", &[("sort", "title"), ("limit", "1")], d).await;
    let after = first.1["next"].as_str().unwrap();
    let second = s.get("board", &[("sort", "title"), ("limit", "1"), ("after", after)], d).await;
    assert_eq!((&data(&second)[0]["title"], &second.1["next"]), (&json!("bob's"), &Value::Null));

    let sums = s.get("totals", &[], a).await;
    assert_eq!(data(&sums), &[json!({ "id": anna, "visits": 1, "price": "10.50", "hours": 1.5, "first": "an" })]);
    assert_eq!(data(&s.get("totals", &[("sort", "price")], d).await).len(), 2);
    let big = s.get("totals", &[("filter", "price > 5 && visits == 1")], d).await;
    assert_eq!(data(&big).iter().map(|r| &r["id"]).collect::<Vec<_>>(), [&json!(anna)]);
    let grouped = s.ok("GET", "/api/board/group?by=title&show=count,sum(price)", a, None).await;
    assert_eq!(grouped["data"], json!([{ "title": "anna's", "count": 1, "sum(price)": "10.50" }]));

    // A function reads a view only when it may read every table of it.
    let list = asking(r#"{"do":"list","table":"board"}"#);
    for (can, rows) in
        [(json!(["visits:read"]), None), (json!(["visits:read", "customers:read", "users:read"]), Some(2))]
    {
        let body = json!({ "wasm": list, "config": { "http": "anyone", "can": can } });
        s.ok("PUT", "/admin/functions/reads", As::Admin, Some(body)).await;
        let r = s.ok("POST", "/fn/reads", As::Visitor, Some(json!({}))).await;
        match rows {
            Some(n) => assert_eq!(r["ok"]["data"].as_array().map(Vec::len), Some(n), "{r}"),
            None => assert_eq!(r["error"]["code"], "forbidden", "{r}"),
        }
    }

    // A table without a read rule stays closed to people also through a view.
    assert_eq!(s.get("book", &[], a).await.0, 403);
    assert_eq!(data(&s.get("book", &[], As::Admin).await)[0]["body"], "admins only");

    for (method, path, body) in [
        ("POST", "/api/board".to_string(), Some(json!({ "title": "x" }))),
        ("PATCH", format!("/api/board/{hers}"), Some(json!({ "title": "x" }))),
        ("DELETE", format!("/api/board/{hers}"), None),
        ("DELETE", "/api/board?filter=true".to_string(), None),
        ("POST", "/api/batch".to_string(), Some(json!([{ "do": "create", "table": "board", "row": {} }]))),
    ] {
        let (st, v) = s.send(method, &path, As::Admin, body).await;
        assert_eq!((st, code(&v)), (405, "view"), "{method} {path}: {v}");
    }

    // A key needs to read every table of the view.
    let key = async |can: &[&str]| {
        let k = s.ok("POST", "/admin/keys", As::Admin, Some(json!({ "name": "k", "can": can }))).await;
        k["key"].as_str().unwrap().to_string()
    };
    let narrow = key(&["visits:read"]).await;
    assert_eq!(data(&s.get("totals", &[], As::Token(&narrow)).await).len(), 2);
    assert_eq!(s.get("board", &[], As::Token(&narrow)).await.0, 403);
    let wide = key(&["visits:read", "customers:read", "users:read"]).await;
    assert_eq!(data(&s.get("board", &[], As::Token(&wide)).await).len(), 2);

    // Looking as a person, and a member of the studio without personal data.
    let as_anna = s.http.get(format!("{}/api/board", s.url)).bearer_auth(&s.owner).header("x-velesdb-as", &anna);
    let as_anna: Value = as_anna.send().await.unwrap().json().await.unwrap();
    assert_eq!(as_anna["data"].as_array().unwrap().len(), 1);
    assert_eq!(as_anna["data"][0]["phone"], Value::Null);
    let (max, m) = s.person("max", "user", "red").await;
    s.ok("PUT", &format!("/admin/team/{max}"), As::Admin, Some(json!({ "role": "viewer" }))).await;
    let r = s.http.get(format!("{}/api/board?sort=title", s.url)).bearer_auth(&m).header("x-velesdb-admin", "1");
    let r: Value = r.send().await.unwrap().json().await.unwrap();
    assert_eq!((&r["data"][0]["title"], &r["data"][0]["email"]), (&json!("anna's"), &Value::Null), "{r}");

    let api = s.ok("GET", "/openapi.json", As::Visitor, None).await;
    assert!(api["paths"]["/api/board"]["get"].is_object() && api["paths"]["/api/board"].get("post").is_none());
});

both!(a_hidden_row_cannot_break_a_view, s, {
    let (anna, a) = s.person("anna", "user", "red").await;
    let (bob, _) = s.person("bob", "user", "blue").await;
    // Bob's caption is neither JSON nor a number, so whatever reads it fails.
    for (who, caption) in [(&anna, "1"), (&bob, "x")] {
        let visit = s.ok("POST", "/api/visits", As::Admin, Some(json!({ "title": "t", "assignee": who }))).await;
        s.ok("POST", "/api/photos", As::Admin, Some(json!({ "visit": visit["id"], "caption": caption }))).await;
    }
    let reads = match s.app.db.dialect() {
        crate::sql::Dialect::Sqlite => "caption ->> 'a' = 'z'",
        crate::sql::Dialect::Postgres => "cast(caption as int) = 0",
    };
    let toml = format!(
        "{}\n[views.shots]\nsql = \"select case when {reads} then null else id end as id, caption as x from photos\"\n\
         [views.shots.fields]\nx = {{ type = \"text\" }}",
        s.app.schema().to_toml()
    );
    s.ok("POST", "/admin/schema/apply", As::Admin, Some(json!({ "toml": toml }))).await;
    let (st, e) = s.get("shots", &[], As::Admin).await;
    assert_eq!(st, 400, "{e}");
    assert_eq!(data(&s.get("shots", &[], As::Token(&a)).await).len(), 1);
});

both!(views_come_with_migrations_and_change_sets, s, {
    s.ok("POST", "/api/visits", As::Admin, Some(json!({ "title": "one" }))).await;
    let view = |sql: &str| {
        let fields = "[views.open.fields]\ntitle = { type = \"text\" }";
        let mut n = (*s.app.schema()).clone();
        n.views.clear();
        json!({ "toml": format!("{}\n[views.open]\nsql = \"{sql}\"\n{fields}", n.to_toml()) })
    };
    let good = "select id, title from visits where status = 'open'";

    let diff = s.ok("POST", "/admin/schema/diff", As::Admin, Some(view(good))).await;
    assert!(diff["migration"].as_str().unwrap().contains("[[set_view]]"), "{diff:#}");
    for (sql, word) in [
        ("select id, password as title from _accounts", "no table _accounts"),
        ("select id, nothing as title from visits", "nothing"),
        // `v` is a name people give to visits, so the server's own words never use it.
        ("select v.id, v.title from visits v where v.gone = 1", "gone"),
        // SQLite would take a quoted name of no column for a text.
        ("select id, \\\"nothing\\\" as title from visits", "nothing"),
        ("select title from visits", "gives no column id"),
        ("select id from visits", "gives no column title"),
        ("select id, load_extension(title) as title from visits", "load_extension"),
    ] {
        let (st, e) = s.send("POST", "/admin/schema/apply", As::Admin, Some(view(sql))).await;
        assert_eq!((st, code(&e)), (422, "migration"), "{sql}: {e}");
        let message = e["error"]["message"].as_str().unwrap();
        assert!(message.contains(word) && !message.contains("velesdbshadow_"), "{sql}: {e}");
    }
    // As long as a view may be, in the shapes that make the deepest trees: the server still answers.
    let longest = |start: &str, link: &str, end: &str| {
        let room = crate::expr::MAX_LEN - start.len() - end.len();
        format!("{start}{}{end}", link.repeat(room / link.len()))
    };
    for sql in [
        longest("select id, 1", "+1", " as title from visits"),
        longest("select id, 1", "::int", " as title from visits"),
        longest("select id, title from visits where 1=1", " and 1=1", ""),
        longest("select id, title from visits", " union select id, title from visits", ""),
        // The parser goes one call deeper for every join whose `on` comes later.
        longest("select 1 from a", " join a", ""),
        format!("select visits.id from visits{}{}", " join users".repeat(450), " on 1=1".repeat(450)),
        // The deepest known: a long chain under as much nesting as the parser takes.
        longest(&format!("select id, {}1", "(".repeat(40)), "+1", &format!("{} as title from visits", ")".repeat(40))),
    ] {
        s.ok("POST", "/admin/schema/check", As::Admin, Some(view(&sql))).await;
    }
    let endless = format!("select id, 1{} as title from visits", "+1".repeat(50_000));
    let (st, e) = s.send("POST", "/admin/schema/apply", As::Admin, Some(view(&endless))).await;
    assert_eq!(st, 422, "{e}");
    assert!(e.to_string().contains("longer than"), "{e}");

    // A row without an id is left out, so that no page starts after it.
    s.ok("POST", "/api/visits", As::Admin, Some(json!({ "title": "two" }))).await;
    let nameless = "select case when title = 'one' then null else id end as id, title from visits";
    s.ok("POST", "/admin/schema/apply", As::Admin, Some(view(nameless))).await;
    let titles: Vec<Value> = data(&s.get("open", &[], As::Admin).await).iter().map(|r| r["title"].clone()).collect();
    assert_eq!(titles, [json!("two")]);
    // Postgres has no such operator for a text and refuses the view. SQLite finds out when a row is read.
    let (st, e) = s
        .send("POST", "/admin/schema/apply", As::Admin, Some(view("select id, title ->> 'a' as title from visits")))
        .await;
    if st == 200 {
        let (st, e) = s.get("open", &[], As::Admin).await;
        assert_eq!(st, 400, "{e}");
    } else {
        assert_eq!(st, 422, "{e}");
    }
    let mut n = (*s.app.schema()).clone();
    n.views.clear();
    s.ok("POST", "/admin/schema/apply", As::Admin, Some(json!({ "schema": n }))).await;

    s.ok("POST", "/admin/changes", As::Admin, Some(json!({ "name": "views" }))).await;
    s.ok("PUT", "/admin/changes/views", As::Admin, Some(view(good))).await;
    // Something else changes on main meanwhile, the view stays in the change set.
    let mut n = (*s.app.schema()).clone();
    n.tables.get_mut("customers").unwrap().fields["name"].max = Some(20.0);
    s.ok("POST", "/admin/schema/apply", As::Admin, Some(json!({ "schema": n }))).await;
    s.ok("POST", "/admin/changes/views/apply", As::Admin, Some(json!({}))).await;
    assert_eq!(data(&s.get("open", &[], As::Admin).await)[0]["title"], "one");
    assert!(s.ok("GET", "/admin/schema", As::Admin, None).await["toml"].as_str().unwrap().contains("[views.open]"));

    // A table of a view cannot go or change its name from under it.
    let mut n = (*s.app.schema()).clone();
    n.tables.get_mut("visits").unwrap().fields.shift_remove("status");
    let (st, e) = s.send("POST", "/admin/schema/apply", As::Admin, Some(json!({ "schema": n }))).await;
    assert_eq!((st, code(&e)), (422, "migration"), "{e}");
    let quoted = "select id, title from visits where \\\"status\\\" = 'open'";
    s.ok("POST", "/admin/schema/apply", As::Admin, Some(view(quoted))).await;
    let mut n = (*s.app.schema()).clone();
    n.tables.get_mut("visits").unwrap().fields.shift_remove("status");
    let (st, e) = s.send("POST", "/admin/schema/apply", As::Admin, Some(json!({ "schema": n }))).await;
    assert_eq!((st, code(&e)), (422, "migration"), "{e}");
    s.ok("POST", "/admin/schema/apply", As::Admin, Some(view(good))).await;

    s.ok("POST", "/admin/schema/apply", As::Admin, Some(view("select id, title from visits"))).await;
    s.undo().await;
    assert_eq!(s.app.schema().views["open"].sql.as_deref(), Some(good));
    let mut n = (*s.app.schema()).clone();
    n.views.clear();
    s.ok("POST", "/admin/schema/apply", As::Admin, Some(json!({ "schema": n }))).await;
    assert_eq!(s.get("open", &[], As::Admin).await.0, 404);
});

#[tokio::test(flavor = "multi_thread")]
async fn views_know_every_function_of_postgres_that_takes_a_row() {
    let Ok(url) = std::env::var("VELESDB_TEST_PG") else { return eprintln!("skipped: VELESDB_TEST_PG is not set") };
    let (c, conn) = tokio_postgres::connect(&url, tokio_postgres::NoTls).await.unwrap();
    tokio::spawn(conn);
    let sql = "select distinct proname::text from pg_proc where pronamespace = 'pg_catalog'::regnamespace
        and prokind = 'f' and pronargs >= 1 and pronargs - pronargdefaults <= 1 and (provariadic = '\"any\"'::regtype
        or proargtypes[0] = any(array['record', 'anyelement', '\"any\"', 'anynonarray', 'anycompatible',
        'anycompatiblenonarray']::regtype[]))";
    let found: Vec<String> = c.query(sql, &[]).await.unwrap().iter().map(|r| r.get(0)).collect();
    assert!(found.len() > 10, "{found:?}");
    let unknown: Vec<&String> = found.iter().filter(|n| !crate::views::ROW_FUNCTIONS.contains(&n.as_str())).collect();
    assert!(unknown.is_empty(), "{unknown:?}");
}

async fn by_hand(s: &Server, sql: &str) {
    let mut tx = s.app.db.write(crate::db::Who::Admin).await.unwrap();
    tx.batch(sql).await.unwrap_or_else(|e| panic!("{sql}: {e}"));
    tx.commit().await.unwrap();
}

async fn drift(s: &Server) -> (Vec<String>, Value) {
    let v = s.ok("GET", "/admin/drift", As::Admin, None).await;
    (v["data"].as_array().unwrap().iter().map(|c| c["text"].as_str().unwrap().to_string()).collect(), v)
}

async fn with_parts(s: &Server, name: &str, fields: &str) {
    let toml = format!("{SCHEMA}\n[tables.parts.fields]\n{fields}");
    s.ok("POST", "/admin/schema/apply", As::Admin, Some(json!({ "name": name, "toml": toml }))).await;
}

both!(a_column_made_again_loses_its_values, s, {
    with_parts(&s, "parts", "label = { type = \"text\" }").await;
    s.ok("POST", "/api/parts", As::Admin, Some(json!({ "label": "A" }))).await;
    let again = "[[rename_field]]\ntable = 'parts'\nfrom = 'label'\nto = 'gone'\n\
        [[add_field]]\ntable = 'parts'\nname = 'label'\n[add_field.field]\ntype = 'text'\n\
        [[drop_field]]\ntable = 'parts'\nname = 'gone'";
    s.ok("POST", "/admin/schema/apply", As::Admin, Some(json!({ "migration": again }))).await;
    assert_eq!(data(&s.get("parts", &[], As::Admin).await)[0]["label"], Value::Null);
});

both!(a_column_renamed_by_hand_under_a_view_has_a_way_out, s, {
    let parts =
        "label = { type = \"text\" }\nsecret = { type = \"text\" }\n[tables.parts.rules]\nread = \"auth.id != null\"";
    with_parts(&s, "parts", parts).await;
    let mut n = (*s.app.schema()).clone();
    let view = |sql: &str| {
        let toml = format!("[views.v.fields]\nlabel = {{ type = \"text\" }}\n[views.v]\nsql = \"{sql}\"");
        Schema::from_toml(&toml).unwrap().views["v"].clone()
    };
    n.views.insert("board".into(), view("select id, label, secret from parts"));
    n.views.insert("sums".into(), view("select id, label from parts"));
    s.ok("POST", "/admin/schema/apply", As::Admin, Some(json!({ "schema": n }))).await;
    by_hand(&s, "alter table parts rename column secret to leaked").await;

    let hash = json!({ "hash": drift(&s).await.1["hash"] });
    let (st, e) = s.send("POST", "/admin/drift/record", As::Admin, Some(hash.clone())).await;
    assert_eq!(st, 422, "{e}");
    assert!(e.to_string().contains("delete the view first"), "{e}");
    // The views go one at a time, then the record, then they are made again.
    for name in ["board", "sums"] {
        let mut n = (*s.app.schema()).clone();
        n.views.remove(name);
        s.ok("POST", "/admin/schema/apply", As::Admin, Some(json!({ "schema": n }))).await;
    }
    s.ok("POST", "/admin/drift/record", As::Admin, Some(hash)).await;
    let mut n = (*s.app.schema()).clone();
    n.views.insert("board".into(), view("select id, label from parts"));
    s.ok("POST", "/admin/schema/apply", As::Admin, Some(json!({ "schema": n }))).await;
    assert_eq!(s.get("board", &[], As::Admin).await.0, 200);
});

both!(changes_by_hand_are_seen_recorded_and_reverted, s, {
    with_parts(&s, "parts", "label = { type = \"text\", unique = true }\nsize = { type = \"int\" }").await;
    with_parts(&s, "wider", "label = { type = \"text\" }\nsize = { type = \"float\" }\nold = { type = \"text\" }")
        .await;
    with_parts(&s, "narrower", "label = { type = \"text\", unique = true }\nsize = { type = \"int\" }").await;
    s.undo().await;
    assert_eq!(drift(&s).await.0, [""; 0], "what a migration does is no change by hand");
    s.ok("POST", "/api/parts", As::Admin, Some(json!({ "label": "bolt", "size": 3.0 }))).await;
    s.undo().await;

    // Indexes a migration cannot say are not turned into plain ones.
    let odd = "create index by_low on parts (lower(label)); create index by_some on parts (size) where size > 0;";
    by_hand(&s, odd).await;
    let (_, v) = drift(&s).await;
    let why = v["cannot_record"].as_str().unwrap();
    assert!(why.contains("by_low") && why.contains("by_some"), "{v:#}");
    s.ok("POST", "/admin/drift/revert", As::Admin, Some(json!({ "hash": v["hash"] }))).await;
    assert_eq!(drift(&s).await.0, [""; 0]);

    by_hand(&s, "alter table parts add column sku text; create index by_sku on parts (sku);").await;
    let (seen, v) = drift(&s).await;
    assert_eq!(seen, ["column parts.sku added", "index by_sku of parts added"]);
    assert!(v["migration"].as_str().unwrap().contains("sku"), "{v:#}");
    let stale = Some(json!({ "hash": "old" }));
    assert_eq!(s.send("POST", "/admin/drift/record", As::Admin, stale).await.0, 409);
    // A migration of ours in between does not take the change by hand for its own.
    with_parts(
        &s,
        "more",
        "label = { type = \"text\", unique = true }\nsize = { type = \"int\" }\nnote = { type = \"text\" }",
    )
    .await;
    assert_eq!(drift(&s).await.0, seen);
    let hash = drift(&s).await.1["hash"].clone();
    s.ok("POST", "/admin/drift/record", As::Admin, Some(json!({ "hash": hash }))).await;
    assert_eq!(drift(&s).await.0, [""; 0]);
    assert_eq!(s.app.schema().tables["parts"].indexes[0].fields, ["sku"]);
    s.ok("POST", "/api/parts", As::Admin, Some(json!({ "label": "nut", "sku": "n-1" }))).await;
    s.undo().await;
    assert!(!s.app.schema().tables["parts"].fields.contains_key("sku"), "a recorded step is undone like any other");
    assert_eq!(drift(&s).await.0, [""; 0]);

    let sqlite = matches!(s.app.db, crate::db::Db::Sqlite(_));
    // SQLite drops no column while a trigger of ours reads it.
    if sqlite {
        for t in ["insert", "update", "delete"] {
            by_hand(&s, &format!("drop trigger if exists velesdb_parts_{t};")).await;
        }
    }
    let sql = "alter table parts add column x text; alter table parts drop column note; create table stray (a text);";
    by_hand(&s, sql).await;
    if !sqlite {
        by_hand(&s, "alter table parts alter column size type integer").await;
    }
    let (seen, v) = drift(&s).await;
    assert!(
        seen.contains(&"table stray added".into()) && seen.contains(&"column parts.note removed".into()),
        "{seen:?}"
    );
    assert!(v["cannot_record"].as_str().unwrap().contains("stray"), "{v:#}");
    let hash = Some(json!({ "hash": v["hash"] }));
    assert_eq!(s.send("POST", "/admin/drift/record", As::Admin, hash.clone()).await.0, 422);
    s.ok("POST", "/admin/drift/revert", As::Admin, hash).await;
    assert_eq!(drift(&s).await.0, [""; 0]);
    assert_eq!(s.count("select count(*) from parts where label = 'bolt' and size = 3 and note is null").await, 1);
    assert_eq!(s.count("select count(*) from parts where label = 'nut'").await, 1, "the rows stay");
    s.ok("POST", "/api/parts", As::Admin, Some(json!({ "label": "pin", "note": "back" }))).await;
    assert_eq!(s.send("POST", "/api/parts", As::Admin, Some(json!({ "label": "pin" }))).await.0, 409);
});

both!(a_float_becomes_an_int_when_every_value_is_whole, s, {
    with_parts(&s, "parts", "size = { type = \"float\" }").await;
    let id = s.ok("POST", "/api/parts", As::Admin, Some(json!({ "size": 3.5 }))).await["id"].clone();
    let toml = format!("{SCHEMA}\n[tables.parts.fields]\nsize = {{ type = \"int\" }}");
    let body = Some(json!({ "name": "whole", "toml": toml }));
    assert_eq!(s.send("POST", "/admin/schema/apply", As::Admin, body.clone()).await.0, 422);
    let one = format!("/api/parts/{}", id.as_str().unwrap());
    s.ok("PATCH", &one, As::Admin, Some(json!({ "size": 4.0 }))).await;
    s.ok("POST", "/admin/schema/apply", As::Admin, body).await;
    assert_eq!(s.count("select size from parts").await, 4);
});

both!(a_link_dropped_by_hand_is_recorded, s, {
    with_parts(&s, "parts", "label = { type = \"text\" }\nowner = { type = \"link\", to = \"users\" }").await;
    if matches!(s.app.db, crate::db::Db::Sqlite(_)) {
        // A key of a table cannot be dropped alone, so the table is made again, as a person would.
        let again = "drop table parts; create table parts (id text primary key not null, created_at text not null,
            updated_at text not null, label text) strict;";
        by_hand(&s, again).await;
    } else {
        by_hand(&s, "alter table parts drop column owner cascade").await;
    }
    let (seen, v) = drift(&s).await;
    assert!(seen.contains(&"column parts.owner removed".to_string()), "{seen:?}");
    assert!(v["cannot_record"].is_null(), "{v:#}");
    s.ok("POST", "/admin/drift/record", As::Admin, Some(json!({ "hash": v["hash"] }))).await;
    assert_eq!(drift(&s).await.0, [""; 0]);
    s.ok("POST", "/api/parts", As::Admin, Some(json!({ "label": "nut" }))).await;
});

both!(no_migration_and_no_revert_takes_what_was_done_by_hand, s, {
    let fields = "label = { type = \"text\", unique = true }";
    with_parts(&s, "parts", fields).await;
    s.ok("POST", "/api/parts", As::Admin, Some(json!({ "label": "bolt" }))).await;
    by_hand(&s, "alter table parts add column sku text; update parts set sku = 'n-1';").await;
    let apply = async |name: &str, toml: String| {
        s.send("POST", "/admin/schema/apply", As::Admin, Some(json!({ "name": name, "toml": toml }))).await
    };
    let (st, v) = apply("gone", SCHEMA.into()).await;
    assert!(st == 422 && v.to_string().contains("changed by hand"), "{st} {v:#}");
    if matches!(s.app.db, crate::db::Db::Sqlite(_)) {
        // Making the field required copies the table, without the column.
        let toml = format!("{SCHEMA}\n[tables.parts.fields]\nlabel = {{ type = \"text\", required = true }}");
        let (st, v) = apply("copy", toml).await;
        assert!(st == 422 && v.to_string().contains("changed by hand"), "{st} {v:#}");
    }
    assert_eq!(s.count("select count(*) from parts where sku = 'n-1'").await, 1);

    let revert = async || {
        let hash = drift(&s).await.1["hash"].clone();
        s.send("POST", "/admin/drift/revert", As::Admin, Some(json!({ "hash": hash }))).await
    };
    let (st, v) = revert().await;
    assert!(st == 422 && v.to_string().contains("parts.sku holds values"), "{st} {v:#}");
    by_hand(&s, "update parts set sku = null").await;
    assert_eq!(revert().await.0, 200);

    by_hand(&s, "alter table parts rename to pieces").await;
    let (st, v) = revert().await;
    assert!(st == 422 && v.to_string().contains("pieces holds rows"), "{st} {v:#}");
    assert_eq!(s.count("select count(*) from pieces").await, 1);
    by_hand(&s, "delete from pieces").await;
    let (st, v) = revert().await;
    assert_eq!(st, 200, "{v:#}");
    assert_eq!(drift(&s).await.0, [""; 0]);
    s.ok("POST", "/api/parts", As::Admin, Some(json!({ "label": "nut" }))).await;
});

both!(a_revert_makes_again_what_stands_on_other_things, s, {
    let toml = format!(
        "{SCHEMA}\n[tables.alpha.fields]\nof = {{ type = \"link\", to = \"beta\" }}\n[tables.beta.fields]\n\
         size = {{ type = \"int\" }}\ntwice = {{ type = \"int\", computed = \"record.size * 2\" }}"
    );
    s.ok("POST", "/admin/schema/apply", As::Admin, Some(json!({ "name": "linked", "toml": toml }))).await;
    let revert = async || {
        let v = drift(&s).await.1;
        s.ok("POST", "/admin/drift/revert", As::Admin, Some(json!({ "hash": v["hash"] }))).await;
        assert_eq!(drift(&s).await.0, [""; 0]);
    };
    if matches!(s.app.db, crate::db::Db::Postgres(_)) {
        by_hand(&s, "alter table beta drop column size cascade").await;
        revert().await;
    }
    by_hand(&s, "drop table alpha; drop table beta;").await;
    revert().await;
    let beta = s.ok("POST", "/api/beta", As::Admin, Some(json!({ "size": 2 }))).await;
    assert_eq!(beta["twice"], 4);
    s.ok("POST", "/api/alpha", As::Admin, Some(json!({ "of": beta["id"] }))).await;
});

both!(a_record_says_exactly_what_the_database_has_or_nothing, s, {
    with_parts(&s, "parts", "label = { type = \"text\" }\nsize = { type = \"int\", unique = true }").await;
    let sqlite = matches!(s.app.db, crate::db::Db::Sqlite(_));
    let odd = if sqlite {
        [
            "create unique index by_label on parts (label collate nocase)",
            "create index by_label on parts (label desc)",
            "alter table parts add column twice integer generated always as (size * 2) virtual",
        ]
    } else {
        [
            "create unique index by_label on parts (label) include (size)",
            "create index by_label on parts (label desc)",
            "alter table parts add column twice bigint generated always as (size * 2) stored",
        ]
    };
    for sql in odd {
        by_hand(&s, sql).await;
        let v = drift(&s).await.1;
        let hash = Some(json!({ "hash": v["hash"] }));
        assert_eq!(s.send("POST", "/admin/drift/record", As::Admin, hash.clone()).await.0, 422, "{sql}");
        s.ok("POST", "/admin/drift/revert", As::Admin, hash).await;
    }
    let record = async || {
        let v = drift(&s).await.1;
        s.ok("POST", "/admin/drift/record", As::Admin, Some(json!({ "hash": v["hash"] }))).await;
        assert_eq!(drift(&s).await.0, [""; 0]);
    };
    by_hand(&s, "alter table parts add column sku text default 'none'").await;
    record().await;
    if !sqlite {
        // One field changed in two ways is one change of the migration.
        by_hand(&s, "drop index \"parts.size.key\"; alter table parts alter column size type text").await;
        record().await;
        let f = s.app.schema().tables["parts"].fields["size"].clone();
        assert!(f.kind == crate::schema::Kind::Text && !f.unique, "{f:?}");
    }
    // The next migration starts from what was recorded.
    let size = if sqlite { "int" } else { "text" };
    let unique = if sqlite { ", unique = true" } else { "" };
    let next = format!(
        "label = {{ type = \"text\" }}\nsize = {{ type = \"{size}\"{unique} }}\n\
         sku = {{ type = \"text\", default = \"none\" }}\nnote = {{ type = \"text\" }}"
    );
    with_parts(&s, "next", &next).await;
    assert_eq!(drift(&s).await.0, [""; 0]);
});

both!(a_start_shows_a_change_by_hand_and_does_not_repair_it, s, {
    let toml = format!(
        "{SCHEMA}\n[tables.parts.rules]\nread = \"record.label == 'x'\"\n[tables.parts.fields]\n\
         label = {{ type = \"text\", unique = true }}"
    );
    s.ok("POST", "/admin/schema/apply", As::Admin, Some(json!({ "name": "parts", "toml": toml }))).await;
    let start = async || drop(App::open(s.app.config.clone()).await.unwrap());
    by_hand(&s, "drop index \"parts.label.key\"").await;
    start().await;
    assert_eq!(drift(&s).await.0, ["index parts.label.key of parts removed"]);
    let cascade = if matches!(s.app.db, crate::db::Db::Sqlite(_)) { "" } else { " cascade" };
    by_hand(&s, &format!("drop table parts{cascade}")).await;
    start().await;
    assert_eq!(drift(&s).await.0, ["table parts removed"]);
    let v = drift(&s).await.1;
    s.ok("POST", "/admin/drift/revert", As::Admin, Some(json!({ "hash": v["hash"] }))).await;
    assert_eq!(drift(&s).await.0, [""; 0]);
    start().await;
});

both!(a_record_opens_nothing_that_was_closed, s, {
    let toml = format!(
        "{SCHEMA}\n[tables.staff.rules]\nread = \"true\"\n[tables.staff.fields]\n\
         salary = {{ type = \"text\", read = \"auth.role == 'boss'\" }}\nphone = {{ type = \"text\", hidden = true }}"
    );
    let body = json!({ "name": "staff", "toml": toml, "reason": "a list of staff is open" });
    s.ok("POST", "/admin/schema/apply", As::Admin, Some(body)).await;
    let row = Some(json!({ "salary": "100", "phone": "555" }));
    let id = s.ok("POST", "/api/staff", As::Admin, row).await["id"].as_str().unwrap().to_string();
    let seen = async || s.ok("GET", &format!("/api/staff/{id}"), As::Visitor, None).await.to_string();
    by_hand(&s, "alter table staff rename column salary to pay").await;
    if matches!(s.app.db, crate::db::Db::Postgres(_)) {
        by_hand(&s, "alter table staff alter column phone type bigint using phone::bigint").await;
    }
    // A developer who sees no personal data records it, and still does not see the values.
    let person = Some(json!({ "email": "dev@x.de", "password": "long enough" }));
    let dev = s.ok("POST", "/admin/people", As::Admin, person).await["id"].as_str().unwrap().to_string();
    s.ok("PUT", &format!("/admin/team/{dev}"), As::Admin, Some(json!({ "role": "developer" }))).await;
    let token = s.enter("dev@x.de").await;
    let v = drift(&s).await.1;
    s.ok("POST", "/admin/drift/record", As::Admin, Some(json!({ "hash": v["hash"] }))).await;
    assert!(!seen().await.contains("100") && !seen().await.contains("555"), "{}", seen().await);
    let t = s.app.schema().tables["staff"].clone();
    assert!(t.fields["pay"].hidden && t.fields["pay"].personal && t.fields["phone"].hidden, "{t:?}");
    let r = s.http.get(format!("{}/api/staff", s.url)).bearer_auth(&token).header("x-velesdb-admin", "1");
    let list = r.send().await.unwrap().text().await.unwrap();
    assert!(list.contains(&id) && !list.contains("\"100\""), "{list}");
});

both!(files_are_not_deleted_by_a_record, s, {
    with_parts(&s, "parts", "scan = { type = \"files\" }").await;
    by_hand(&s, "alter table parts rename column scan to scans").await;
    let v = drift(&s).await.1;
    assert!(v["cannot_record"].as_str().unwrap().contains("delete its files"), "{v:#}");
});

both!(only_what_is_in_the_way_stops_a_migration, s, {
    with_parts(&s, "parts", "label = { type = \"text\", unique = true }").await;
    by_hand(&s, "drop index \"parts.label.key\"").await;
    let fresh = format!(
        "{SCHEMA}\n[tables.parts.fields]\nlabel = {{ type = \"text\", unique = true }}\n\
         [tables.fresh.fields]\nn = {{ type = \"int\" }}"
    );
    s.ok("POST", "/admin/schema/apply", As::Admin, Some(json!({ "name": "fresh", "toml": fresh }))).await;
    assert_eq!(drift(&s).await.0, ["index parts.label.key of parts removed"]);
    let cascade = if matches!(s.app.db, crate::db::Db::Sqlite(_)) { "" } else { " cascade" };
    // A change that loses data makes a copy first, which a table removed by hand stops.
    by_hand(&s, &format!("drop table fresh{cascade}")).await;
    let body = Some(json!({ "name": "less", "toml": format!("{SCHEMA}\n[tables.parts.fields]\n") }));
    let (st, v) = s.send("POST", "/admin/schema/apply", As::Admin, body).await;
    assert!(st == 422 && v.to_string().contains("record or revert"), "{st} {v:#}");
    by_hand(&s, &format!("drop table parts{cascade}")).await;
    let next = format!("{fresh}\nm = {{ type = \"int\" }}");
    let body = Some(json!({ "name": "next", "toml": next }));
    let (st, v) = s.send("POST", "/admin/schema/apply", As::Admin, body).await;
    assert!(st == 422 && v.to_string().contains("record or revert"), "{st} {v:#}");
});

both!(the_ordinary_columns_of_a_hand_are_recorded, s, {
    with_parts(&s, "parts", "label = { type = \"text\" }").await;
    let sql = if matches!(s.app.db, crate::db::Db::Sqlite(_)) {
        "alter table parts add column n int; alter table parts add column z real not null default 0;
         alter table parts add column t text default null; alter table parts add column e real default 1e-5;
         alter table parts add column h real default .5;
         alter table parts add column k int constraint nn not null default 0"
    } else {
        "alter table parts add column n bigint; alter table parts add column z float8 not null default 0;
         alter table parts add column t text default null"
    };
    by_hand(&s, sql).await;
    let v = drift(&s).await.1;
    s.ok("POST", "/admin/drift/record", As::Admin, Some(json!({ "hash": v["hash"] }))).await;
    assert_eq!(drift(&s).await.0, [""; 0]);
});

both!(what_a_migration_cannot_say_is_seen_and_not_recorded, s, {
    with_parts(&s, "parts", "size = { type = \"int\" }").await;
    let refused = async |sql: &str| {
        by_hand(&s, sql).await;
        let v = drift(&s).await.1;
        assert!(!v["data"].as_array().unwrap().is_empty(), "not seen: {sql}");
        let hash = Some(json!({ "hash": v["hash"] }));
        assert_eq!(s.send("POST", "/admin/drift/record", As::Admin, hash.clone()).await.0, 422, "{sql}");
        s.ok("POST", "/admin/drift/revert", As::Admin, hash).await;
        assert_eq!(drift(&s).await.0, [""; 0], "{sql}");
    };
    if matches!(s.app.db, crate::db::Db::Sqlite(_)) {
        with_parts(&s, "low", "size = { type = \"int\" }\nlow = { type = \"int\", computed = \"record.size * 2\" }")
            .await;
        // Triggers of ours read a column, so SQLite drops none while they stand.
        let free: String =
            ["insert", "update", "delete"].map(|t| format!("drop trigger if exists velesdb_parts_{t};")).concat();
        refused(&format!(
            "{free} alter table parts drop column low; alter table parts add column low integer generated always as (size * 3) virtual"
        ))
        .await;
        refused("alter table parts add column a text collate nocase").await;
        refused("alter table parts add column a text check (a <> 'x,(')").await;
        // The same table without its key, with a unique column and a check.
        let again = "drop table parts; create table parts (id text not null, created_at text not null,
            updated_at text not null, size integer unique check (size < 5)) strict;";
        refused(again).await;
    } else {
        refused("alter table parts add column a bigint generated always as identity").await;
        refused("alter table parts add column a timestamptz(3) default now()").await;
    }
});

// Postgres only: SQLite changes none of these without making the table again.
both!(a_revert_on_postgres_goes_by_what_stands_on_what, s, {
    if matches!(s.app.db, crate::db::Db::Postgres(_)) {
        let toml = format!(
            "{SCHEMA}\n[tables.parts.fields]\nlabel = {{ type = \"text\" }}\nsize = {{ type = \"int\" }}\n\
             twice = {{ type = \"int\", computed = \"record.size * 2\" }}"
        );
        s.ok("POST", "/admin/schema/apply", As::Admin, Some(json!({ "name": "parts", "toml": toml }))).await;
        s.ok("POST", "/api/parts", As::Admin, Some(json!({ "label": "bolt", "size": 2 }))).await;
        let revert = async || {
            let hash = drift(&s).await.1["hash"].clone();
            s.send("POST", "/admin/drift/revert", As::Admin, Some(json!({ "hash": hash }))).await
        };
        for unique in ["create unique index u on parts (label)", "alter table parts add constraint u unique (label)"] {
            by_hand(&s, &format!("{unique}; create table zeta (x text collate \"C\" references parts (label))")).await;
            let (st, v) = revert().await;
            assert_eq!(st, 200, "{v:#}");
        }
        let again = "alter table parts drop column twice; alter table parts alter column size type numeric;
            alter table parts add column twice bigint generated always as (size * 2) stored";
        by_hand(&s, again).await;
        let (st, v) = revert().await;
        assert_eq!(st, 200, "{v:#}");
        assert_eq!(drift(&s).await.0, [""; 0]);
        by_hand(&s, "alter table parts alter column twice drop expression; update parts set twice = 99").await;
        let (st, v) = revert().await;
        assert!(st == 422 && v.to_string().contains("parts.twice holds values"), "{st} {v:#}");
        assert_eq!(s.count("select twice from parts").await, 99);
    }
});

both!(a_revert_gives_a_required_column_back_to_the_rows_there_are, s, {
    with_parts(&s, "parts", "label = { type = \"text\" }\non = { type = \"bool\", required = true, default = true }")
        .await;
    s.ok("POST", "/api/parts", As::Admin, Some(json!({ "label": "bolt" }))).await;
    if matches!(s.app.db, crate::db::Db::Sqlite(_)) {
        let free: String = ["insert", "update", "delete"].map(|t| format!("drop trigger velesdb_parts_{t};")).concat();
        by_hand(&s, &format!("{free} alter table parts drop column \"on\"")).await;
    } else {
        by_hand(&s, "alter table parts drop column \"on\" cascade").await;
    }
    let v = drift(&s).await.1;
    s.ok("POST", "/admin/drift/revert", As::Admin, Some(json!({ "hash": v["hash"] }))).await;
    let rows = s.ok("GET", "/api/parts", As::Admin, None).await;
    assert_eq!(rows["data"][0]["on"], true, "{rows:#}");
});

/// Gives the server the schema that was pulled, as `migration diff start` and a start would.
async fn move_to(s: &Server, from: &str) -> crate::introspect::Made {
    let made = crate::introspect::read(from).await.unwrap();
    let body = json!({ "name": "pulled", "toml": made.schema.to_toml(), "reason": "the move" });
    s.ok("POST", "/admin/schema/apply", As::Admin, Some(body)).await;
    made
}

async fn with_password(s: &Server, email: &str, password: &str) -> (u16, Value) {
    let body = json!({ "email": email, "password": password });
    s.send("POST", "/auth/sign-in", As::Visitor, Some(body)).await
}

async fn stored_password(s: &Server, email: &str) -> String {
    let sql = "select a.password from _accounts a join users u on u.id = a.user_id where u.email = $1";
    s.app.db.admin_read(sql, &[email.into()]).await.unwrap()[0][0].text()
}

both!(a_pocketbase_project_moves_over, s, {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("data.db");
    let from = file.to_str().unwrap();
    let old = bcrypt::hash("old secret word", 4).unwrap();
    let c = rusqlite::Connection::open(&file).unwrap();
    c.execute_batch(
        r#"create table _collections (id text primary key, name text, type text, fields json,
            listRule text, viewRule text, createRule text, updateRule text, deleteRule text);
        create table _superusers (id text primary key, email text, password text);
        create table users (id text primary key, password text not null default '', tokenKey text,
            email text not null default '', verified boolean not null default false, name text default '',
            role text default '', likes json default '[]', created text default '', updated text default '');
        create table posts (id text primary key, title text default '', author text default '', parent text default '',
            published boolean default false, views numeric default 0, due text default '', kind text default '',
            tags json default '[]', cover text default '', secret text default '', moderator text default '',
            created text default '',
            updated text default '');
        insert into _collections values ('_pb_users_auth_', 'users', 'auth',
            '[{"name":"id","type":"text"},{"name":"name","type":"text"},{"name":"created","type":"autodate"},{"name":"updated","type":"autodate"},
              {"name":"likes","type":"relation","collectionId":"pbc_posts","maxSelect":9}]',
            null, null, '', null, null);
        insert into _collections values ('pbc_posts', 'posts', 'base',
            '[{"name":"id","type":"text"},{"name":"title","type":"text","required":true},
              {"name":"author","type":"relation","collectionId":"_pb_users_auth_","maxSelect":1},
              {"name":"parent","type":"relation","collectionId":"pbc_posts","maxSelect":1},
              {"name":"published","type":"bool"},{"name":"views","type":"number","onlyInt":true},
              {"name":"due","type":"date"},{"name":"kind","type":"select","values":["news","note"],"maxSelect":1},
              {"name":"tags","type":"select","values":["a","b"],"maxSelect":2},{"name":"cover","type":"file","maxSelect":1},
              {"name":"secret","type":"text","hidden":true},
              {"name":"moderator","type":"relation","collectionId":"_pb_users_auth_","maxSelect":1,"hidden":true},
              {"name":"created","type":"autodate"},{"name":"updated","type":"autodate"}]',
            '@request.auth.id != ""', null, null, 'author = @request.auth.id', null);"#,
    )
    .unwrap();
    let person = "insert into users (id, password, email, verified, name, role, created, updated)
        values ($1, $2, $3, $4, $5, $6, '2024-03-01 10:00:00.000Z', '2024-03-02 10:00:00.000Z')";
    for (id, email, name, role) in [
        ("annannannann000", "Ann@X.de", "Ann", ""),
        ("bobbobbobbob000", "bob@x.de", "Bob", "owner"),
        ("ownerownerown00", "owner@x.de", "Old owner", ""),
    ] {
        c.execute(person, rusqlite::params![id, old, email, true, name, role]).unwrap();
    }
    c.execute_batch(
        r#"insert into posts (id, title, author, parent, published, views, due, kind, tags, cover, created, updated)
            values ('post00000000001', 'one', 'annannannann000', '', 1, 7, '2024-05-05 00:00:00.000Z',
            'news', '["a","b"]', 'pic.png', '2024-04-01 12:30:00.000Z', '2024-04-02 12:30:00.000Z');
        insert into posts (id, title, author, parent, published, views, due, kind, tags, cover, created, updated)
            values ('post00000000002', 'two', 'ownerownerown00', 'post00000000003', 0, 0, '', '', '[]', '', '', '');
        insert into posts (id, title, author, parent, published, views, due, kind, tags, cover, created, updated)
            values ('post00000000003', 'three', 'nobodynobody000', '', 0, 0, '', '', '[]', '', '', '');"#,
    )
    .unwrap();
    c.execute("update users set likes = '[\"post00000000001\"]' where id = 'annannannann000'", []).unwrap();
    // bcrypt reads only the first 72 bytes of it.
    let long = "0123456789".repeat(8);
    c.execute(
        person,
        rusqlite::params!["longlonglong000", bcrypt::hash(&long, 4).unwrap(), "long@x.de", true, "L", ""],
    )
    .unwrap();

    let made = move_to(&s, from).await;
    let posts = &made.schema.tables["posts"].fields;
    assert_eq!(posts["author"].to.as_deref(), Some("users"));
    assert_eq!(posts["parent"].to.as_deref(), Some("posts"));
    assert_eq!(posts["published"].kind, crate::schema::Kind::Bool);
    assert_eq!(posts["due"].kind, crate::schema::Kind::Datetime);
    assert_eq!(posts["tags"].kind, crate::schema::Kind::Choices);
    assert!(!posts.contains_key("created") && made.schema.tables["posts"].rules.is_empty());
    assert!(posts["secret"].hidden && posts["moderator"].hidden && posts["moderator"].to.is_some());
    says(&made.notes, &["posts.cover", "not copied"]);
    assert!(made.review.contains(r#"posts.listRule: @request.auth.id != """#), "{}", made.review);
    assert!(made.review.contains("posts.updateRule: author = @request.auth.id"), "{}", made.review);
    let owner = stored_password(&s, "owner@x.de").await;

    let done = crate::transfer::copy(&s.app, from, false).await.unwrap();
    assert_eq!((done.saved["users"], done.saved["posts"], done.there), (3, 3, 1), "{done:?}");
    says(&done.notes, &["owner@x.de", "stays"]);
    says(&done.notes, &["posts.author", "not here"]);
    says(&done.notes, &["3 people keep their passwords"]);
    assert_eq!(stored_password(&s, "owner@x.de").await, owner, "an account that was here keeps its password");
    assert_eq!(with_password(&s, "owner@x.de", "old secret word").await.0, 401);

    // The same rows again change nothing.
    let again = crate::transfer::copy(&s.app, from, false).await.unwrap();
    assert!(again.saved.is_empty(), "{again:?}");
    assert_eq!(again.there, 7);

    assert_eq!(with_password(&s, "ann@x.de", "not the old word").await.0, 401);
    assert!(stored_password(&s, "ann@x.de").await.starts_with("$2"));
    let (st, ann) = with_password(&s, "ann@x.de", "old secret word").await;
    assert_eq!(st, 200, "{ann}");
    assert!(stored_password(&s, "ann@x.de").await.starts_with("$argon2id$"));
    let (st, again) = with_password(&s, "ann@x.de", "old secret word").await;
    assert_eq!((st, again["user"]["likes"].as_array().map(Vec::len)), (200, Some(1)), "{again}");
    let body = json!({ "email": "eve@x.de", "password": "my own long word", "likes": [] });
    let (st, e) = s.send("POST", "/auth/sign-up", As::Visitor, Some(body)).await;
    assert!(st != 200 && e.to_string().contains("likes"), "{st} {e}");
    // A role over there gives no right here.
    let (_, bob) = with_password(&s, "bob@x.de", "old secret word").await;
    let bob = bob["token"].as_str().unwrap();
    assert_eq!(s.send("GET", "/admin/overview", As::Token(bob), None).await.0, 403);

    let (st, rows) = s.get("posts", &[("sort", "title")], As::Admin).await;
    assert_eq!(st, 200, "{rows}");
    let [one, three, two] = rows["data"].as_array().unwrap().as_slice() else { panic!("{rows}") };
    assert_eq!(one["author"], ann["user"]["id"]);
    assert_eq!((&one["published"], &one["views"], &one["tags"]), (&json!(true), &json!(7), &json!(["a", "b"])));
    assert_eq!((&one["due"], &one["kind"]), (&json!("2024-05-05T00:00:00.000Z"), &json!("news")));
    assert_eq!(one["created_at"], "2024-04-01T12:30:00.000Z");
    assert_eq!(one["updated_at"], "2024-04-02T12:30:00.000Z");
    assert_eq!(two["parent"], three["id"]);
    let me = s.app.db.admin_read("select id from users where email = 'owner@x.de'", &[]).await.unwrap();
    assert_eq!(two["author"], me[0][0].text(), "the link follows the account that was here");
    let (_, people) = s.get("users", &[("filter", "email == \"ann@x.de\"")], As::Admin).await;
    assert_eq!(people["data"][0]["likes"], json!([one["id"]]), "{people}");

    let wrong_end = format!("{}and something else", &long[..72]);
    assert_eq!(with_password(&s, "long@x.de", &wrong_end).await.0, 200, "as where it came from");
    assert!(stored_password(&s, "long@x.de").await.starts_with("$2"), "a wrong ending is not kept");
    assert_eq!(with_password(&s, "long@x.de", &long).await.0, 200);

    // A second person with the address of the first, and a time that is no time.
    let c = rusqlite::Connection::open(&file).unwrap();
    c.execute(person, rusqlite::params!["zzzzzzzzzzzz000", old, "ANN@x.de", false, "Mallory", ""]).unwrap();
    c.execute_batch("insert into posts (id, title, due) values ('post00000000004', 'four', 'aсегодня утром')").unwrap();
    drop(c);
    let e = format!("{:#}", crate::transfer::copy(&s.app, from, false).await.unwrap_err());
    assert!(e.contains("two people there have this address") && e.contains("posts post00000000004"), "{e}");
    assert_eq!((&two["due"], &two["published"]), (&Value::Null, &json!(false)));
    assert_eq!(three["author"], Value::Null);
});

both!(a_supabase_project_moves_over, s, {
    let Ok(pg) = std::env::var("VELESDB_TEST_PG") else {
        return eprintln!("skipped: VELESDB_TEST_PG is not set");
    };
    let from = fresh_database(&pg).await;
    let (c, conn) = tokio_postgres::connect(&from, tokio_postgres::NoTls).await.unwrap();
    tokio::spawn(conn);
    let old = bcrypt::hash("old secret word", 4).unwrap();
    let (ann, bob) = ("00000000-0000-4000-8000-00000000000a", "00000000-0000-4000-8000-00000000000b");
    let boss = "00000000-0000-4000-8000-00000000000c";
    // Roles belong to the whole server, another run may have made them.
    for role in ["anon", "authenticated"] {
        let sql = format!(
            "do $$ begin create role {role}; exception when duplicate_object or unique_violation then null; end $$"
        );
        c.batch_execute(&sql).await.unwrap();
    }
    c.batch_execute(&format!(
        r#"create schema auth;
        create table auth.users (id uuid primary key, email text, encrypted_password text, email_confirmed_at timestamptz,
            raw_user_meta_data jsonb, created_at timestamptz, updated_at timestamptz, banned_until timestamptz,
            deleted_at timestamptz);
        create function auth.uid() returns uuid language sql as 'select null::uuid';
        create table users (id uuid primary key references auth.users, motto text, role text);
        create table settings (id text primary key, value text);
        create table ads (id int primary key, title text, listed boolean default true,
            published_at timestamptz default now());
        create table drafts (id int primary key, author uuid references auth.users);
        create table flags (id int primary key, kind text, open boolean generated always as (kind = 'news') stored);
        alter table flags enable row level security;
        grant select, insert on flags to anon, authenticated;
        create policy "open ones" on flags for select using (open);
        create policy "add open ones" on flags for insert with check (open);
        alter table users enable row level security;
        alter table settings enable row level security;
        alter table ads enable row level security;
        grant select, update on users to anon, authenticated;
        grant select on settings, ads to anon, authenticated;
        create policy "everybody" on users for select using (true);
        create policy "not admins" on users for update using (role <> 'admin');
        create policy "not the secret" on settings for select using (id <> 'secret');
        create policy "listed" on ads for select using (listed and published_at is not null);
        create table profiles (id uuid primary key references auth.users, nickname text);
        create table notes (id bigserial primary key, owner uuid not null references auth.users, body text,
            shared boolean not null default false, price numeric(20,4), at timestamp);
        create table teams (id int primary key, name text);
        create table posts (id int primary key, author uuid references profiles);
        alter table posts enable row level security;
        grant select on posts to anon, authenticated;
        create policy "own posts" on posts for select using (auth.uid() = author);
        create table secrets (id int primary key, body text);
        alter table profiles enable row level security;
        alter table notes enable row level security;
        alter table teams enable row level security;
        grant select, insert, update, delete on profiles, notes to anon, authenticated;
        grant select on teams, secrets to anon, authenticated;
        create policy "own notes" on notes to authenticated using ((( select auth.uid()) = owner));
        create policy "shared notes" on notes for select using (shared);
        create policy "team notes" on notes for select using (exists (select 1 from teams t where t.name = body));
        create policy "me" on profiles for select using (auth.uid() = id);
        create policy "members" on teams for select using (exists (select 1 from profiles p where p.id = auth.uid()));
        insert into auth.users (id, email, encrypted_password, email_confirmed_at, raw_user_meta_data, created_at) values
            ('{ann}', 'ann@x.de', '{old}', now(), '{{"full_name":"Ann"}}', '2024-03-01T10:00:00Z'),
            ('{bob}', 'bob@x.de', '{old}', now(), '{{}}', '2024-03-01T10:00:00Z'),
            (gen_random_uuid(), null, '{old}', null, null, now());
        insert into users values ('{ann}', 'onward', 'admin');
        insert into auth.users (id, email, encrypted_password, email_confirmed_at, created_at)
            values ('{boss}', 'owner@x.de', '{old}', now(), now());
        insert into profiles values ('{boss}', 'boss');
        insert into drafts values (1, '{boss}');
        insert into settings values ('secret', 'API KEY');
        insert into ads values (1, 'shown', true, now()), (2, 'hidden', null, null);
        insert into profiles values ('{ann}', 'annie');
        insert into notes (owner, body, shared, price, at) values
            ('{ann}', 'hers', false, 1234567890123.4567, '2024-05-05 11:22:33'),
            ('{bob}', 'his', false, null, null), ('{bob}', 'for all', true, null, null);"#
    ))
    .await
    .unwrap();

    let made = move_to(&s, &from).await;
    let rules = &made.schema.tables["notes"].rules;
    assert_eq!(
        rules.read.as_deref(),
        Some("auth.id != null && record.owner == auth.id || record.shared == true"),
        "{rules:?}"
    );
    assert_eq!(rules.create.as_deref(), Some("auth.id != null && record.owner == auth.id"));
    assert_eq!(rules.update.as_deref(), Some("auth.id != null && record.owner == auth.id && next.owner == auth.id"));
    assert_eq!(made.schema.tables["profiles"].rules.read.as_deref(), Some("record.id == auth.id"));
    assert_eq!(made.schema.tables["posts"].rules.read.as_deref(), Some("record.author == auth.id"));
    assert!(made.schema.tables["teams"].rules.is_empty() && made.schema.tables["secrets"].rules.is_empty());
    assert!(made.review.contains(r#"create policy "team notes" on public."notes""#), "{}", made.review);
    assert!(made.review.contains(r#"create policy "members""#), "{}", made.review);
    // A copy changes an id that is no uuid, and does not take roles: rules may not lean on them.
    let t = &made.schema.tables;
    assert_eq!((t["settings"].rules.read.as_deref(), t["users"].rules.update.as_deref()), (None, None));
    assert_eq!(t["users"].rules.read.as_deref(), Some("true"));
    assert_eq!(t["users"].fields["email"].read.as_deref(), Some("record.id == auth.id"));
    // A generated column is written by callers here, so no rule leans on it.
    assert!(t["flags"].rules.is_empty(), "{:?}", t["flags"].rules);
    assert!(!made.review.contains("own notes"), "{}", made.review);
    says(&made.notes, &["6 policies wait"]);
    says(&made.notes, &["secrets", "is off"]);

    // Anybody may sign up with the address of somebody else. The rows of that person are not for them.
    let early = json!({ "email": "ann@x.de", "password": "my own long word" });
    s.ok("POST", "/auth/sign-up", As::Visitor, Some(early)).await;
    let e = format!("{:#}", crate::transfer::copy(&s.app, &from, false).await.unwrap_err());
    assert!(e.contains("has not confirmed it"), "{e}");
    s.app.db.admin("delete from users where email = 'ann@x.de'", &[]).await.unwrap();

    let done = crate::transfer::copy(&s.app, &from, false).await.unwrap();
    assert_eq!((done.saved["users"], done.saved["profiles"], done.saved["notes"]), (2, 2, 3), "{done:?}");
    // The owner was here: their rows follow the account, in a table before `users` too.
    let mine = s.app.db.admin_read("select id from users where email = 'owner@x.de'", &[]).await.unwrap()[0][0].text();
    let (_, drafts) = s.get("drafts", &[], As::Admin).await;
    assert_eq!(drafts["data"][0]["author"], mine, "{drafts}");
    let (_, profile) = s.get("profiles", &[("filter", "nickname == \"boss\"")], As::Admin).await;
    assert_eq!(profile["data"][0]["id"], mine, "{profile}");
    // What was empty stays empty, so nothing is published by a default.
    let (_, ads) = s.get("ads", &[], As::Visitor).await;
    assert_eq!(ads["data"].as_array().unwrap().len(), 1, "{ads}");
    // The readers of `public.users` see what that table had.
    let (_, people) = s.get("users", &[], As::Visitor).await;
    assert!(people["data"].as_array().unwrap().len() > 1, "{people}");
    let shown = people.to_string();
    assert!(!shown.contains("@x.de") && !shown.contains("\"Ann\""), "{shown}");
    // Without the use of the schema nobody there could read anything.
    c.batch_execute("revoke usage on schema public from public, anon, authenticated").await.unwrap();
    let shut = crate::introspect::read(&from).await.unwrap();
    assert!(shut.schema.tables.iter().all(|(n, t)| n == "users" || t.rules.is_empty()), "{}", shut.schema.to_toml());
    assert!(shut.schema.tables["users"].rules.is_empty());
    says(&done.notes, &["1 accounts without an email"]);

    let (st, me) = with_password(&s, "ann@x.de", "old secret word").await;
    assert_eq!(st, 200, "{me}");
    // `public.users` has no name, and what only `auth.users` knows is not put where others may read it.
    assert_eq!((&me["user"]["id"], &me["user"]["name"]), (&json!(ann), &Value::Null));
    let t = me["token"].as_str().unwrap();
    // The rules hold what the policies held.
    let seen = async |who: As<'_>| {
        let (_, v) = s.get("notes", &[("sort", "body")], who).await;
        v["data"].as_array().into_iter().flatten().map(|r| r["body"].clone()).collect::<Vec<_>>()
    };
    assert_eq!(seen(As::Token(t)).await, ["for all", "hers"]);
    assert_eq!(seen(As::Visitor).await, ["for all"]);
    let (_, v) = s.get("notes", &[("filter", "body == \"hers\"")], As::Admin).await;
    assert_eq!(v["data"][0]["price"], "1234567890123.4567", "{v}");
    assert_eq!(v["data"][0]["at"], "2024-05-05T11:22:33.000Z");
    assert_eq!(s.get("teams", &[], As::Token(t)).await.1["data"], Value::Null);
});

// Rows written here are not filled or checked by the database they came from, and values come over as they were.
both!(a_supabase_project_keeps_closed_what_its_database_filled, s, {
    let Ok(pg) = std::env::var("VELESDB_TEST_PG") else {
        return eprintln!("skipped: VELESDB_TEST_PG is not set");
    };
    let from = fresh_database(&pg).await;
    let (c, conn) = tokio_postgres::connect(&from, tokio_postgres::NoTls).await.unwrap();
    tokio::spawn(conn);
    let old = bcrypt::hash("old secret word", 4).unwrap();
    for role in ["anon", "authenticated"] {
        let sql = format!(
            "do $$ begin create role {role}; exception when duplicate_object or unique_violation then null; end $$"
        );
        c.batch_execute(&sql).await.unwrap();
    }
    c.batch_execute(&format!(
        r#"create schema auth;
        create table auth.users (id uuid primary key, email text, encrypted_password text, email_confirmed_at timestamptz,
            raw_user_meta_data jsonb, created_at timestamptz, updated_at timestamptz, banned_until timestamptz,
            deleted_at timestamptz);
        create function auth.uid() returns uuid language sql as 'select null::uuid';
        insert into auth.users (id, email, encrypted_password, email_confirmed_at, created_at, banned_until)
            values (gen_random_uuid(), 'bob@x.de', '{old}', now(), now(), 'infinity');

        create table notes (id int primary key, user_id uuid default auth.uid(), embargo timestamptz default now(),
            title text not null default '', deleted text);
        create policy "a own or shared" on notes for select using (user_id is null or user_id = auth.uid());
        create policy "b held back" on notes for select using (embargo is null);
        create policy "c untitled" on notes for select using (title is null);
        create policy "d not deleted" on notes for select using (deleted is null);

        create function same() returns trigger language plpgsql as 'begin return new; end';
        create table posts (id int primary key, status text);
        create trigger filled before insert on posts for each row execute function same();
        create trigger guarded before update on posts for each row execute function same();
        create table logs (id int primary key, status text);
        create trigger off before insert on logs for each row execute function same();
        alter table logs disable trigger off;
        create rule stays as on delete to logs do instead nothing;
        create table events (id int primary key, status text) partition by range (id);
        create table events_1 partition of events for values from (0) to (10);
        create trigger filled before insert on events_1 for each row execute function same();

        create table sums (id int primary key, a numeric(18,0), b numeric(18,2), c numeric(12,2), d numeric(12,0));
        create policy "long" on sums for select using (a = b);
        create policy "short" on sums for select using (c = d);

        create table settings (id int primary key, value jsonb, must jsonb not null default '{{}}', big bigint);
        insert into settings (id, value) values (1, '"1.10"'), (2, '"12345"'), (3, '"true"'), (4, '"[1,2]"'),
            (5, '"null"'), (6, '""'), (7, '{{"a":[1,"2"]}}');
        insert into settings (id, value, big) values (8, '{{"n":0.1234567890123456789,"s":"123456789012345678901"}}',
            9223372036854775807);"#
    ))
    .await
    .unwrap();
    for table in ["notes", "posts", "logs", "events", "sums"] {
        let sql = format!(
            "alter table {table} enable row level security;
            grant select, insert, update, delete on {table} to authenticated;"
        );
        c.batch_execute(&sql).await.unwrap();
    }
    for table in ["posts", "logs", "events"] {
        let sql = format!(
            "create policy approved on {table} for select using (status = 'approved');
            create policy add on {table} for insert with check (true);
            create policy change on {table} for update using (true);
            create policy drop on {table} for delete using (true);"
        );
        c.batch_execute(&sql).await.unwrap();
    }

    let made = move_to(&s, &from).await;
    let t = &made.schema.tables;
    // Only a column nothing there fills or requires may be asked whether it is empty.
    assert_eq!(t["notes"].rules.read.as_deref(), Some("auth.id != null && record.deleted == null"));
    let may = |n: &str| {
        let r = &t[n].rules;
        (r.read.is_some(), r.create.is_some(), r.update.is_some(), r.delete.is_some())
    };
    assert_eq!(may("posts"), (true, false, false, true));
    assert_eq!(may("logs"), (true, true, true, false));
    assert_eq!(may("events"), (true, false, true, true));
    assert!(made.review.contains("posts.create: a trigger there has a say in it"), "{}", made.review);
    assert_eq!(t["sums"].rules.read.as_deref(), Some("auth.id != null && record.c == record.d"));

    let done = crate::transfer::copy(&s.app, &from, false).await.unwrap();
    says(&done.notes, &["settings", "rounded"]);
    let (_, v) = s.get("settings", &[("sort", "big")], As::Admin).await;
    let mut rows = v["data"].as_array().unwrap().clone();
    let big = rows.iter().find(|r| !r["big"].is_null()).unwrap();
    assert_eq!((&big["big"], &big["value"]["s"]), (&json!(9223372036854775807i64), &json!("123456789012345678901")));
    rows.retain(|r| r["big"].is_null());
    let mut values: Vec<String> = rows.iter().map(|r| r["value"].to_string()).collect();
    values.sort();
    let kept = [r#""""#, r#""1.10""#, r#""12345""#, r#""[1,2]""#, r#""null""#, r#""true""#, r#"{"a":[1,"2"]}"#];
    assert_eq!(values, kept);
    assert_ne!(with_password(&s, "bob@x.de", "old secret word").await.0, 200, "a ban for ever holds");

    // What cannot come over as it was is a bad row.
    let id = "0000000a-0000-4000-8000-00000000000a";
    let upper = id.to_uppercase();
    c.batch_execute(&format!(
        "insert into settings (id, must) values (9, 'null');
        create table days (id text primary key, day date);
        insert into days values ('old', '0044-03-15 BC'), ('{id}', null), ('{upper}', null);"
    ))
    .await
    .unwrap();
    s.ok("POST", "/admin/schema/apply", As::Admin, {
        let made = crate::introspect::read(&from).await.unwrap();
        Some(json!({ "name": "more", "toml": made.schema.to_toml(), "reason": "the move" }))
    })
    .await;
    let done = crate::transfer::copy(&s.app, &from, true).await.unwrap();
    let errors = done.errors.join("\n");
    assert!(errors.contains("settings 9") && errors.contains("days old"), "{errors}");
    assert!(errors.contains("the same id"), "{errors}");
    assert_eq!(done.errors.len(), 3, "{errors}");
});

// Sign-up writes `users`, and its own person reads it: what came from elsewhere is not opened by that.
both!(what_came_into_users_from_a_plain_database_is_closed, s, {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("app.db");
    let from = file.to_str().unwrap();
    let c = rusqlite::Connection::open(&file).unwrap();
    c.execute_batch("create table users (id integer primary key, email text, password_hash text, note text)").unwrap();
    let sql = "insert into users values (1, 'pam@x.de', $1, 'do not tell')";
    c.execute(sql, [bcrypt::hash("old secret word", 4).unwrap()]).unwrap();
    let made = move_to(&s, from).await;
    let note = &made.schema.tables["users"].fields["note"];
    assert_eq!((note.read.as_deref(), note.write.as_deref()), (Some("false"), Some("record.id == auth.id")));
    says(&made.notes, &["users.note", "no person reads"]);
    crate::transfer::copy(&s.app, from, false).await.unwrap();

    let body = json!({ "email": "eve@x.de", "password": "my own long word", "note": "mine" });
    let (st, e) = s.send("POST", "/auth/sign-up", As::Visitor, Some(body)).await;
    assert!(st != 200 && e.to_string().contains("note"), "{st} {e}");
    let (st, pam) = with_password(&s, "pam@x.de", "old secret word").await;
    assert_eq!((st, &pam["user"]["note"]), (200, &Value::Null), "{pam}");
    let t = pam["token"].as_str().unwrap();
    assert_eq!(s.ok("GET", "/auth/me", As::Token(t), None).await["user"]["note"], Value::Null);
});

both!(a_supabase_project_keeps_its_users_and_computed_columns_guarded, s, {
    let Ok(pg) = std::env::var("VELESDB_TEST_PG") else {
        return eprintln!("skipped: VELESDB_TEST_PG is not set");
    };
    let from = fresh_database(&pg).await;
    let (c, conn) = tokio_postgres::connect(&from, tokio_postgres::NoTls).await.unwrap();
    tokio::spawn(conn);
    let old = bcrypt::hash("old secret word", 4).unwrap();
    let (ann, boss) = ("00000000-0000-4000-8000-00000000000a", "00000000-0000-4000-8000-00000000000c");
    for role in ["anon", "authenticated"] {
        let sql = format!(
            "do $$ begin create role {role}; exception when duplicate_object or unique_violation then null; end $$"
        );
        c.batch_execute(&sql).await.unwrap();
    }
    c.batch_execute(&format!(
        r#"create schema auth;
        create table auth.users (id uuid primary key, email text, encrypted_password text, email_confirmed_at timestamptz,
            raw_user_meta_data jsonb, created_at timestamptz, updated_at timestamptz, banned_until timestamptz,
            deleted_at timestamptz);
        create function auth.uid() returns uuid language sql as 'select null::uuid';
        create table users (id uuid primary key references auth.users, email text, is_admin boolean default false,
            risk_note text, twice int generated always as (7) stored);
        alter table users enable row level security;
        grant select on users to anon, authenticated;
        create policy "admins" on users for select using (is_admin);
        create domain inner_name as text not null;
        create domain outer_name as inner_name;
        create table orders (id int primary key, owner uuid, tag outer_name, qty int,
            total int generated always as (qty * 2) stored, number int generated always as identity,
            ticket int generated by default as identity, at timestamptz, v jsonb);
        alter table orders enable row level security;
        grant select, insert, update on orders to authenticated;
        create policy "own" on orders using (owner = auth.uid());
        create policy "untagged" on orders for select using (tag is null);
        insert into auth.users (id, email, encrypted_password, email_confirmed_at, created_at) values
            ('{ann}', 'ann@x.de', '{old}', now(), now()), ('{boss}', 'owner@x.de', '{old}', now(), now());
        insert into users (id, email, risk_note) values ('{ann}', 'contact@firm.de', 'do not tell');
        insert into orders (id, owner, tag, qty, at, v) values
            (1, '{boss}', 't', 1, '2024-01-01T10:00:00.123456Z', '{{"n":0.12345678901234567}}');"#
    ))
    .await
    .unwrap();

    let made = move_to(&s, &from).await;
    let users = &made.schema.tables["users"].fields;
    let rules = |n: &str| (users[n].read.as_deref(), users[n].write.as_deref());
    let own = (Some("record.is_admin == true"), Some("record.id == auth.id"));
    assert_eq!((rules("risk_note"), rules("is_admin")), (own, own));
    assert_eq!(users["twice"].write.as_deref(), Some("false"));
    // A domain over a domain that requires a value never is empty.
    let orders = &made.schema.tables["orders"];
    assert_eq!(orders.rules.read.as_deref(), Some("auth.id != null && record.owner == auth.id"));
    let sealed = |n: &str| orders.fields[n].write.as_deref() == Some("false");
    assert_eq!((sealed("total"), sealed("number"), sealed("ticket")), (true, true, false));

    let done = crate::transfer::copy(&s.app, &from, false).await.unwrap();
    says(&done.notes, &["users.email", "differs"]);
    says(&done.notes, &["orders.at", "millisecond"]);
    says(&done.notes, &["orders", "rounded"]);
    // The id of a person in a column that is no link follows their account.
    let mine = s.app.db.admin_read("select id from users where email = 'owner@x.de'", &[]).await.unwrap()[0][0].text();
    let (_, rows) = s.get("orders", &[], As::Admin).await;
    assert_eq!(rows["data"][0]["owner"], mine, "{rows}");

    let body = json!({ "email": "eve@x.de", "password": "my own long word", "is_admin": true });
    let (st, e) = s.send("POST", "/auth/sign-up", As::Visitor, Some(body)).await;
    assert!(st != 200 && e.to_string().contains("is_admin"), "{st} {e}");
    let (st, me) = with_password(&s, "ann@x.de", "old secret word").await;
    assert_eq!((st, &me["user"]["risk_note"]), (200, &Value::Null), "{me}");
    let t = me["token"].as_str().unwrap();
    let order = json!({ "owner": ann, "tag": "t", "qty": 1 });
    let made = s.ok("POST", "/api/orders", As::Token(t), Some(order)).await;
    let path = format!("/api/orders/{}", made["id"].as_str().unwrap());
    for body in [json!({ "total": 0 }), json!({ "number": 7 })] {
        let (st, e) = s.send("PATCH", &path, As::Token(t), Some(body)).await;
        assert_ne!(st, 200, "{e}");
    }
    s.ok("PATCH", &path, As::Token(t), Some(json!({ "ticket": 7 }))).await;
});
