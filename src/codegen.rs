use crate::schema::{Field, Kind, Schema, Table, USERS, system_field};
use serde_json::{Value, json};
use std::fmt::Write;

pub const HEAD: &str = "Made by `velesdb gen`. Changes here are lost.";

fn camel(s: &str) -> String {
    s.split('_')
        .map(|p| {
            let mut c = p.chars();
            c.next().map(|f| f.to_uppercase().collect::<String>() + c.as_str()).unwrap_or_default()
        })
        .collect()
}

/// The type of a table. The files hold some types of their own.
fn class(table: &str) -> String {
    const TAKEN: [&str; 20] = [
        "Any",
        "Bool",
        "Boolean",
        "Codable",
        "Double",
        "Int",
        "Json",
        "JsonElement",
        "JsonValue",
        "JSONValue",
        "List",
        "Long",
        "Map",
        "Option",
        "Optional",
        "Point",
        "Sendable",
        "String",
        "Tables",
        "TypedDict",
    ];
    let c = camel(table);
    if TAKEN.contains(&c.as_str()) { c + "Row" } else { c }
}

/// Words that cannot name a field.
fn reserved(lang: &str, name: &str) -> bool {
    let words = match lang {
        "rust" => {
            "abstract as async await become box break const continue crate do dyn else enum extern false final fn for gen if impl in let loop macro match mod move mut override priv pub ref return self static struct super trait true try type typeof unsafe unsized use virtual where while yield"
        }
        "python" => {
            "and as assert async await break class continue def del elif else except finally for from global if import in is lambda nonlocal not or pass raise return try while with yield"
        }
        "dart" => {
            "assert await break case catch class const continue default do else enum extends false final finally for if in is new null rethrow return super switch this throw true try var void while with yield"
        }
        _ => "",
    };
    words.split(' ').any(|w| w == name)
}

/// What callers see: hidden fields do not exist for them.
fn seen(t: &Table) -> impl Iterator<Item = (String, Field)> + '_ {
    t.all_fields().filter(|(_, f)| !f.hidden)
}

/// Fields a person may send. Those rules look at are set by administrators only.
fn sent(s: &Schema, name: &str, t: &Table) -> Vec<(String, Field)> {
    let trusted = if name == USERS { s.trusted_user_fields() } else { vec![] };
    seen(t).filter(|(n, f)| system_field(n).is_none() && !f.made_here() && !trusted.contains(n)).collect()
}

fn nullable(f: &Field) -> bool {
    !f.required || f.read.is_some()
}

fn ts_type(f: &Field) -> String {
    match f.kind {
        Kind::Int | Kind::Float => "number".into(),
        Kind::Bool => "boolean".into(),
        Kind::Json => "Json".into(),
        Kind::Choice => f.choices.iter().map(|c| json!(c).to_string()).collect::<Vec<_>>().join(" | "),
        Kind::Choices if !f.choices.is_empty() => {
            format!("({})[]", f.choices.iter().map(|c| json!(c).to_string()).collect::<Vec<_>>().join(" | "))
        }
        Kind::Choices | Kind::Files => "string[]".into(),
        Kind::Point => "Point".into(),
        Kind::Vector => "number[]".into(),
        _ => "string".into(),
    }
}

pub fn typescript(s: &Schema) -> String {
    let mut o = format!(
        "// {HEAD}\n\nexport type Json = string | number | boolean | null | Json[] | {{ [key: string]: Json }};\nexport type Point = {{ type: \"Point\"; coordinates: [number, number] }};\n"
    );
    for (n, t) in &s.tables {
        let name = class(n);
        let _ = write!(o, "\nexport interface {name} {{\n");
        for (f, d) in seen(t) {
            let _ = writeln!(o, "  {f}: {}{};", ts_type(&d), if nullable(&d) { " | null" } else { "" });
        }
        let _ = write!(o, "}}\nexport interface {name}Create {{\n  id?: string;\n");
        let own = sent(s, n, t);
        for (f, d) in &own {
            let free = !d.required || d.default.is_some();
            let _ = writeln!(
                o,
                "  {f}{}: {}{};",
                if free { "?" } else { "" },
                ts_type(d),
                if d.required { "" } else { " | null" }
            );
        }
        let _ = write!(o, "}}\nexport interface {name}Update {{\n");
        for (f, d) in &own {
            let _ = writeln!(o, "  {f}?: {}{};", ts_type(d), if d.required { "" } else { " | null" });
        }
        o.push_str("}\n");
    }
    o.push_str("\nexport interface Tables {\n");
    for n in s.tables.keys() {
        let c = class(n);
        let _ = writeln!(o, "  {n}: {{ row: {c}; create: {c}Create; update: {c}Update }};");
    }
    o.push_str("}\n");
    o
}

pub fn client(types: &str) -> String {
    let import = format!("import type {{ Json, Tables }} from {};\n", json!(types));
    format!("// {HEAD}\n{import}{}", include_str!("client.ts"))
}

/// The same pattern for JavaScript, or `None` when it would mean something else there.
fn js_pattern(p: &str) -> Option<String> {
    let mut out = String::new();
    let mut class = false;
    let mut it = p.chars().peekable();
    while let Some(c) = it.next() {
        match (c, it.peek().copied()) {
            ('\\', Some('d')) => out += "\\p{Nd}",
            ('\\', Some(n)) if "^$\\.*+?()[]{}|/ntr".contains(n) => out.extend(['\\', n]),
            ('\\', Some(n)) if n.is_ascii_punctuation() && n != '<' && n != '>' => {
                _ = write!(out, "\\x{:02x}", n as u32)
            }
            ('\\', _) | ('[', _) if class || c == '\\' => return None,
            ('&' | '-' | '~', Some(n)) if class && n == c => return None,
            ('(', Some('?')) if !class && it.clone().nth(1) != Some(':') => return None,
            ('.', _) if !class => {
                out += "[^\\n]";
                continue;
            }
            _ => {
                class = c == '[' || class && c != ']';
                out.push(c);
                continue;
            }
        }
        it.next();
    }
    Some(out)
}

pub fn zod(s: &Schema) -> String {
    let mut o = format!(
        "// {HEAD}\nimport {{ z }} from \"zod\";\n\nconst point = z.object({{ type: z.literal(\"Point\"), coordinates: z.tuple([z.number().min(-180).max(180), z.number().min(-90).max(90)]) }});
/** A pattern this JavaScript does not know is left to the server. */
const fits = (p: string) => {{
  try {{
    const r = new RegExp(p, \"u\");
    return (s: string) => r.test(s);
  }} catch {{
    return () => true;
  }}
}};\n"
    );
    let quoted = |f: &Field| f.choices.iter().map(|c| json!(c).to_string()).collect::<Vec<_>>().join(", ");
    for (n, t) in &s.tables {
        let _ = write!(o, "\nexport const {n}Create = z.object({{\n");
        for (f, d) in sent(s, n, t) {
            let limits = |o: &mut String| {
                if let Some(m) = d.min {
                    let _ = write!(o, ".min({m})");
                }
                if let Some(m) = d.max {
                    let _ = write!(o, ".max({m})");
                }
            };
            let mut z = match d.kind {
                Kind::Int => "z.number().int()".into(),
                Kind::Float => "z.number()".into(),
                Kind::Bool => "z.boolean()".into(),
                Kind::Email => "z.string().email()".into(),
                Kind::Url => "z.string().url()".into(),
                Kind::Datetime => "z.string().datetime({ offset: true })".into(),
                Kind::Date => "z.string().date()".into(),
                Kind::Decimal => format!("z.string().regex(/^-?\\d+(\\.\\d{{1,{}}})?$/)", d.scale().max(1)),
                Kind::Json => "z.any()".into(),
                Kind::Choice => format!("z.enum([{}])", quoted(&d)),
                Kind::Choices if !d.choices.is_empty() => format!("z.array(z.enum([{}]))", quoted(&d)),
                Kind::Choices | Kind::Files => "z.array(z.string())".into(),
                Kind::Point => "point".into(),
                Kind::Vector => format!("z.array(z.number()).length({})", d.dimensions.unwrap_or_default()),
                Kind::Link | Kind::Uuid => "z.string().uuid()".into(),
                Kind::Time => "z.string().regex(/^([01]\\d|2[0-3]):[0-5]\\d(:[0-5]\\d)?$/)".into(),
                Kind::Text | Kind::Markdown => {
                    if d.required && d.min.is_none() { "z.string().min(1)" } else { "z.string()" }.into()
                }
            };
            if matches!(d.kind, Kind::Int | Kind::Float | Kind::Text | Kind::Markdown | Kind::Choices | Kind::Files) {
                limits(&mut z);
            }
            if let Some(p) = d.pattern.as_deref().and_then(js_pattern) {
                let _ = write!(z, ".refine(fits({}))", json!(format!("^(?:{p})$")));
            }
            if !d.required {
                z += ".nullable()";
            }
            if !d.required || d.default.is_some() {
                z += ".optional()";
            }
            let _ = writeln!(o, "  {f}: {z},");
        }
        let _ = write!(o, "}});\nexport const {n}Update = {n}Create.partial();\n");
    }
    o
}

/// Types for the server side: names of the language, one struct per table.
pub fn structs(s: &Schema, lang: &str) -> Option<String> {
    let mut o = String::new();
    let mark = if lang == "python" { "#" } else { "//" };
    let _ = writeln!(o, "{mark} {HEAD}");
    let kind = |f: &Field| -> &'static str {
        let list = matches!(f.kind, Kind::Choices | Kind::Files);
        match (lang, f.kind) {
            ("rust", Kind::Int) => "i64",
            ("rust", Kind::Float) => "f64",
            ("rust", Kind::Bool) => "bool",
            ("rust", Kind::Json | Kind::Point) => "serde_json::Value",
            ("rust", Kind::Vector) => "Vec<f64>",
            ("rust", _) => {
                if list {
                    "Vec<String>"
                } else {
                    "String"
                }
            }
            ("go", Kind::Int) => "int64",
            ("go", Kind::Float) => "float64",
            ("go", Kind::Bool) => "bool",
            ("go", Kind::Json | Kind::Point) => "json.RawMessage",
            ("go", Kind::Vector) => "[]float64",
            ("go", _) => {
                if list {
                    "[]string"
                } else {
                    "string"
                }
            }
            ("python", Kind::Int) => "int",
            ("python", Kind::Float) => "float",
            ("python", Kind::Bool) => "bool",
            ("python", Kind::Json | Kind::Point) => "Any",
            ("python", Kind::Vector) => "list[float]",
            ("python", _) => {
                if list {
                    "list[str]"
                } else {
                    "str"
                }
            }
            ("kotlin", Kind::Int) => "Long",
            ("kotlin", Kind::Float) => "Double",
            ("kotlin", Kind::Bool) => "Boolean",
            ("kotlin", Kind::Json | Kind::Point) => "JsonElement",
            ("kotlin", Kind::Vector) => "List<Double>",
            ("kotlin", _) => {
                if list {
                    "List<String>"
                } else {
                    "String"
                }
            }
            ("swift", Kind::Int) => "Int64",
            ("swift", Kind::Float) => "Double",
            ("swift", Kind::Bool) => "Bool",
            ("swift", Kind::Json | Kind::Point) => "JSONValue",
            ("swift", Kind::Vector) => "[Double]",
            ("swift", _) => {
                if list {
                    "[String]"
                } else {
                    "String"
                }
            }
            (_, Kind::Int) => "int",
            (_, Kind::Float) => "double",
            (_, Kind::Bool) => "bool",
            (_, Kind::Json | Kind::Point) => "Object",
            (_, Kind::Vector) => "List<double>",
            _ => {
                if list {
                    "List<String>"
                } else {
                    "String"
                }
            }
        }
    };
    o.push_str(match lang {
        "rust" => "use serde::{Deserialize, Serialize};\n",
        "go" => "package velesdb\n\nimport \"encoding/json\"\n\nvar _ json.RawMessage\n",
        "python" => "from typing import Any, Optional, TypedDict\n",
        "kotlin" => "import kotlinx.serialization.Serializable\nimport kotlinx.serialization.json.JsonElement\n",
        "swift" => "import Foundation\n\npublic enum JSONValue: Codable, Sendable {\n  case string(String), number(Double), bool(Bool), object([String: JSONValue]), array([JSONValue]), null\n  public init(from d: Decoder) throws {\n    let c = try d.singleValueContainer()\n    if c.decodeNil() { self = .null } else if let v = try? c.decode(Bool.self) { self = .bool(v) }\n    else if let v = try? c.decode(Double.self) { self = .number(v) } else if let v = try? c.decode(String.self) { self = .string(v) }\n    else if let v = try? c.decode([JSONValue].self) { self = .array(v) } else { self = .object(try c.decode([String: JSONValue].self)) }\n  }\n  public func encode(to e: Encoder) throws {\n    var c = e.singleValueContainer()\n    switch self {\n    case .string(let v): try c.encode(v)\n    case .number(let v): try c.encode(v)\n    case .bool(let v): try c.encode(v)\n    case .object(let v): try c.encode(v)\n    case .array(let v): try c.encode(v)\n    case .null: try c.encodeNil()\n    }\n  }\n}\n",
        "dart" => "",
        _ => return None,
    });
    for (n, t) in &s.tables {
        let name = class(n);
        let fields: Vec<(String, Field)> = seen(t).collect();
        // A class cannot have a field named `from`, the other form of the same type can.
        let functional = lang == "python" && fields.iter().any(|(f, _)| reserved(lang, f));
        let id = |f: &str| if reserved(lang, f) { format!("{f}_") } else { f.to_string() };
        let _ = match lang {
            "rust" => write!(o, "\n#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]\npub struct {name} {{\n"),
            "go" => write!(o, "\ntype {name} struct {{\n"),
            "python" if functional => write!(o, "\n\n{name} = TypedDict(\"{name}\", {{\n"),
            "python" => write!(o, "\n\nclass {name}(TypedDict):\n"),
            "kotlin" => write!(o, "\n@Serializable\ndata class {name}(\n"),
            "swift" => write!(o, "\npublic struct {name}: Codable, Sendable {{\n"),
            _ => write!(o, "\nclass {name} {{\n"),
        };
        for (f, d) in &fields {
            let (k, opt) = (kind(d), nullable(d));
            let _ = match lang {
                "rust" => {
                    let (head, id) = match f.as_str() {
                        // These stay words even with `r#`.
                        "crate" | "self" | "super" => (format!("    #[serde(rename = \"{f}\")]\n"), format!("{f}_")),
                        _ if reserved(lang, f) => (String::new(), format!("r#{f}")),
                        _ => (String::new(), f.clone()),
                    };
                    if opt {
                        writeln!(o, "{head}    pub {id}: Option<{k}>,")
                    } else {
                        writeln!(o, "{head}    pub {id}: {k},")
                    }
                }
                "go" => writeln!(
                    o,
                    "\t{} {}{k} `json:\"{f}\"`",
                    camel(f),
                    if opt && !k.starts_with('[') && !k.starts_with("json") { "*" } else { "" }
                ),
                "python" if functional => {
                    if opt {
                        writeln!(o, "    \"{f}\": Optional[{k}],")
                    } else {
                        writeln!(o, "    \"{f}\": {k},")
                    }
                }
                "python" => {
                    if opt {
                        writeln!(o, "    {f}: Optional[{k}]")
                    } else {
                        writeln!(o, "    {f}: {k}")
                    }
                }
                "kotlin" => writeln!(o, "    val `{f}`: {k}{},", if opt { "? = null" } else { "" }),
                "swift" => writeln!(o, "  public var `{f}`: {k}{}", if opt { "?" } else { "" }),
                _ => writeln!(o, "  final {k}{} {};", if opt { "?" } else { "" }, id(f)),
            };
        }
        match lang {
            "python" if functional => o.push_str("})\n"),
            "python" => {}
            "kotlin" => o.push_str(")\n"),
            "dart" => {
                let args: Vec<String> = fields
                    .iter()
                    .map(|(f, d)| format!("{}this.{}", if nullable(d) { "" } else { "required " }, id(f)))
                    .collect();
                let _ = write!(
                    o,
                    "  const {name}({{{}}});\n  factory {name}.fromJson(Map<String, dynamic> j) => {name}(\n",
                    args.join(", ")
                );
                for (f, d) in &fields {
                    let q = if nullable(d) { "?" } else { "" };
                    let _ = match kind(d) {
                        "List<String>" => writeln!(o, "    {}: (j['{f}'] as List{q}){q}.cast<String>(),", id(f)),
                        "List<double>" => writeln!(
                            o,
                            "    {}: (j['{f}'] as List{q}){q}.map((n) => (n as num).toDouble()).toList(),",
                            id(f)
                        ),
                        "double" => writeln!(o, "    {}: (j['{f}'] as num{q}){q}.toDouble(),", id(f)),
                        k => writeln!(o, "    {}: j['{f}'] as {k}{q},", id(f)),
                    };
                }
                o.push_str("  );\n}\n");
            }
            _ => o.push_str("}\n"),
        }
    }
    Some(o)
}

fn json_schema(f: &Field) -> Value {
    let mut v = match f.kind {
        Kind::Int => json!({ "type": "integer", "format": "int64" }),
        Kind::Float => json!({ "type": "number" }),
        Kind::Bool => json!({ "type": "boolean" }),
        Kind::Json => return json!({}),
        Kind::Choice => json!({ "type": "string", "enum": f.choices }),
        Kind::Choices if !f.choices.is_empty() => {
            json!({ "type": "array", "items": { "type": "string", "enum": f.choices } })
        }
        Kind::Choices | Kind::Files => json!({ "type": "array", "items": { "type": "string" } }),
        Kind::Point => json!({ "$ref": "#/components/schemas/Point" }),
        Kind::Vector => {
            let n = f.dimensions;
            json!({ "type": "array", "items": { "type": "number", "format": "float" }, "minItems": n, "maxItems": n })
        }
        Kind::Email => json!({ "type": "string", "format": "email" }),
        Kind::Url => json!({ "type": "string", "format": "uri" }),
        Kind::Datetime => json!({ "type": "string", "format": "date-time" }),
        Kind::Date => json!({ "type": "string", "format": "date" }),
        Kind::Link | Kind::Uuid => json!({ "type": "string", "format": "uuid" }),
        Kind::Time => json!({ "type": "string", "pattern": "^([01]\\d|2[0-3]):[0-5]\\d(:[0-5]\\d)?$" }),
        Kind::Decimal => json!({ "type": "string", "format": "decimal" }),
        Kind::Text | Kind::Markdown => json!({ "type": "string" }),
    };
    if let Some(p) = &f.pattern {
        v["pattern"] = format!("^(?:{p})$").into();
    }
    if !f.note.is_empty() {
        v["description"] = f.note.clone().into();
    }
    if nullable(f) {
        v = json!({ "anyOf": [v, { "type": "null" }] });
    }
    v
}

fn list_query() -> Vec<Value> {
    ["filter", "search", "sort", "select", "after", "before", "count"]
        .iter()
        .map(|p| json!({ "name": p, "in": "query", "schema": { "type": "string" } }))
        .chain(
            ["limit", "page", "offset"]
                .iter()
                .map(|p| json!({ "name": p, "in": "query", "schema": { "type": "integer" } })),
        )
        .collect()
}

pub fn openapi(s: &Schema, name: &str, url: &str) -> Value {
    let mut schemas = json!({
        "Point": { "type": "object", "required": ["type", "coordinates"], "properties": {
            "type": { "const": "Point" }, "coordinates": { "type": "array", "items": { "type": "number" }, "minItems": 2, "maxItems": 2 } } },
        "Error": { "type": "object", "properties": { "error": { "type": "object", "properties": {
            "code": { "type": "string" }, "message": { "type": "string" }, "fields": { "type": "object", "additionalProperties": { "type": "string" } } } } } },
    });
    let mut paths = json!({});
    let body = |r: &str| json!({ "content": { "application/json": { "schema": { "$ref": format!("#/components/schemas/{r}") } } } });
    let err = json!({ "description": "Error", "content": { "application/json": { "schema": { "$ref": "#/components/schemas/Error" } } } });
    for (n, t) in &s.tables {
        let c = class(n);
        let own = sent(s, n, t);
        let props = |l: &[(String, Field)]| -> Value {
            l.iter().map(|(n, f)| (n.clone(), json_schema(f))).collect::<serde_json::Map<_, _>>().into()
        };
        let all: Vec<(String, Field)> = seen(t).collect();
        let need: Vec<&String> =
            own.iter().filter(|(_, f)| f.required && f.default.is_none()).map(|(n, _)| n).collect();
        schemas[&c] = json!({ "type": "object", "required": all.iter().map(|f| &f.0).collect::<Vec<_>>(), "properties": props(&all) });
        schemas[format!("{c}Create")] =
            json!({ "type": "object", "required": need, "properties": props(&own), "additionalProperties": false });
        schemas[format!("{c}Update")] =
            json!({ "type": "object", "properties": props(&own), "additionalProperties": false });
        let query = list_query();
        let row = |code: &str| {
            let mut r = body(&c);
            r["description"] = "The row".into();
            json!({ code: r, "default": err })
        };
        let id = json!([{ "name": "id", "in": "path", "required": true, "schema": { "type": "string" } }]);
        paths[format!("/api/{n}")] = json!({
            "get": { "operationId": format!("list_{n}"), "tags": [n], "parameters": query, "responses": { "200": { "description": "Rows",
                "content": { "application/json": { "schema": { "type": "object", "properties": {
                    "data": { "type": "array", "items": { "$ref": format!("#/components/schemas/{c}") } },
                    "next": { "type": ["string", "null"] }, "prev": { "type": ["string", "null"] }, "count": { "type": "integer" } } } } } }, "default": err } },
            "post": { "operationId": format!("create_{n}"), "tags": [n], "requestBody": body(&format!("{c}Create")), "responses": row("201") },
        });
        paths[format!("/api/{n}/{{id}}")] = json!({
            "parameters": id,
            "get": { "operationId": format!("get_{n}"), "tags": [n], "responses": row("200") },
            "patch": { "operationId": format!("update_{n}"), "tags": [n], "requestBody": body(&format!("{c}Update")), "responses": row("200") },
            "put": { "operationId": format!("upsert_{n}"), "tags": [n], "requestBody": body(&format!("{c}Create")), "responses": row("200") },
            "delete": { "operationId": format!("delete_{n}"), "tags": [n], "responses": { "204": { "description": "Deleted" }, "default": err } },
        });
    }
    // A view is only read.
    for (n, t) in &s.views {
        let c = class(n);
        let all: Vec<(String, Field)> = seen(t).collect();
        // A rule of a table can leave any field of a view empty.
        let props: serde_json::Map<_, _> =
            all.iter().map(|(f, d)| (f.clone(), json_schema(&Field { required: f == "id", ..d.clone() }))).collect();
        schemas[&c] =
            json!({ "type": "object", "required": all.iter().map(|f| &f.0).collect::<Vec<_>>(), "properties": props });
        let row = json!({ "$ref": format!("#/components/schemas/{c}") });
        paths[format!("/api/{n}")] = json!({
            "get": { "operationId": format!("list_{n}"), "tags": [n], "parameters": list_query(), "responses": { "200": { "description": "Rows",
                "content": { "application/json": { "schema": { "type": "object", "properties": {
                    "data": { "type": "array", "items": row },
                    "next": { "type": ["string", "null"] }, "prev": { "type": ["string", "null"] }, "count": { "type": "integer" } } } } } }, "default": err } },
        });
        paths[format!("/api/{n}/{{id}}")] = json!({
            "parameters": [{ "name": "id", "in": "path", "required": true, "schema": { "type": "string" } }],
            "get": { "operationId": format!("get_{n}"), "tags": [n], "responses": { "200": { "description": "The row",
                "content": { "application/json": { "schema": row } } }, "default": err } },
        });
    }
    json!({
        "openapi": "3.1.0", "info": { "title": name, "version": env!("CARGO_PKG_VERSION") }, "servers": [{ "url": url }],
        "security": [{ "token": [] }], "paths": paths,
        "components": { "schemas": schemas, "securitySchemes": { "token": { "type": "http", "scheme": "bearer" } } },
    })
}

pub fn by_name(s: &Schema, what: &str, name: &str, url: &str) -> Option<String> {
    Some(match what {
        "types" | "ts" => typescript(s),
        "client" => client("./types"),
        "zod" => zod(s),
        "openapi" => serde_json::to_string_pretty(&openapi(s, name, url)).expect("plain data") + "\n",
        "seed" => serde_json::to_string_pretty(&seed(s, 5)).expect("plain data") + "\n",
        "schema" => s.to_toml(),
        "function" => include_str!("../examples/function/src/lib.rs").into(),
        lang => structs(s, lang)?,
    })
}

/// Rows that fit the schema, the same ones every time.
pub fn seed(s: &Schema, per_table: usize) -> Vec<(String, serde_json::Map<String, Value>)> {
    let id = |t: &str, n: usize| {
        let h = crate::crypto::derive(b"seed", &format!("{t} {n}"));
        uuid::Builder::from_custom_bytes(h[..16].try_into().expect("16 bytes")).into_uuid().to_string()
    };
    // Tables that others link to come first.
    let mut order: Vec<&String> = Vec::new();
    while order.len() < s.tables.len() {
        let ready = |t: &Table| {
            t.fields.values().filter(|f| f.required).filter_map(|f| f.to.as_ref()).all(|to| order.contains(&to))
        };
        let next: Vec<&String> =
            s.tables.iter().filter(|(n, t)| !order.contains(n) && ready(t)).map(|(n, _)| n).collect();
        if next.is_empty() {
            break;
        }
        order.extend(next);
    }
    let mut out = Vec::new();
    for tn in order.iter().filter(|n| **n != USERS) {
        for n in 0..per_table {
            let mut row = serde_json::Map::new();
            row.insert("id".into(), id(tn, n).into());
            // ponytail: values do not follow a `pattern` or a `check`, such a table needs a seed written by hand.
            for (name, f) in s.tables[*tn].fields.iter().filter(|(_, f)| !f.made_here()) {
                let small = f.min.unwrap_or(0.0).max(0.0) as i64 + n as i64;
                let top = f.max.map_or(small, |m| small.min(m as i64));
                let v: Value = match f.kind {
                    Kind::Text | Kind::Markdown => {
                        let t = format!("{} {}", camel(name), n + 1);
                        f.max.map_or(t.clone(), |m| t.chars().take(m as usize).collect()).into()
                    }
                    Kind::Email => format!("person{}@example.com", n + 1).into(),
                    Kind::Url => format!("https://example.com/{}", n + 1).into(),
                    Kind::Int => top.into(),
                    Kind::Float => (top as f64).into(),
                    Kind::Decimal => crate::value::unscaled(top * 10i64.pow(f.scale()), f.scale()).into(),
                    Kind::Bool => (n % 2 == 0).into(),
                    Kind::Datetime => crate::value::iso(1_798_761_600_000 + n as i64 * 3_600_000).into(),
                    Kind::Date => crate::value::iso(1_798_761_600_000 + n as i64 * 86_400_000)[..10].into(),
                    Kind::Time => format!("{:02}:00:00", n % 24).into(),
                    Kind::Uuid => id(name, n).into(),
                    Kind::Json => json!({ "n": n }),
                    Kind::Choice => f.choices[n % f.choices.len()].clone().into(),
                    Kind::Choices => f.choices.iter().take(1).cloned().collect::<Vec<_>>().into(),
                    Kind::Point => {
                        json!({ "type": "Point", "coordinates": [13.40 + n as f64 / 100.0, 52.52 - n as f64 / 100.0] })
                    }
                    Kind::Link => match &f.to {
                        Some(to)
                            if to != USERS
                                && order.iter().position(|t| *t == to) < order.iter().position(|t| t == tn) =>
                        {
                            id(to, n).into()
                        }
                        _ => continue,
                    },
                    Kind::Files => continue,
                    Kind::Vector => {
                        (0..f.dimensions.unwrap_or_default() as usize).map(|k| ((n + k) % 8) as f64 / 8.0).collect()
                    }
                };
                row.insert(name.clone(), v);
            }
            out.push(((*tn).clone(), row));
        }
    }
    out
}

/// Fills a Jinja template of the user with the schema.
pub fn from_template(s: &Schema, src: &str) -> anyhow::Result<String> {
    let mut env = minijinja::Environment::new();
    env.add_filter("camel", |s: String| camel(&s));
    Ok(env.render_str(src, minijinja::value::Serde(json!(s)))?)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn schema() -> Schema {
        Schema::from_toml(
            r#"
[tables.visits.fields]
title = { type = "text", required = true, max = 20 }
status = { type = "choice", choices = ["open", "done"], required = true, default = "open" }
secret = { type = "text", hidden = true }
customer = { type = "link", to = "customers", required = true }
price = { type = "decimal" }
[tables.customers.fields]
name = { type = "text", required = true }
"#,
        )
        .unwrap()
    }

    #[test]
    fn hidden_fields_are_nowhere() {
        let s = schema();
        let all = [
            typescript(&s),
            zod(&s),
            openapi(&s, "x", "y").to_string(),
            structs(&s, "rust").unwrap(),
            structs(&s, "dart").unwrap(),
        ];
        assert!(all.iter().all(|t| !t.contains("secret") && t.contains("title")));
        let ts = &all[0];
        assert!(ts.contains("status?: \"open\" | \"done\";") && ts.contains("price: string | null;"), "{ts}");
        assert!(ts.contains("title: string;"));
    }

    #[test]
    fn a_pattern_goes_to_javascript_only_when_it_means_the_same() {
        for (from, to) in [
            ("[A-Z]{2}\\d+", Some("[A-Z]{2}\\p{Nd}+")),
            ("\\\\d", Some("\\\\d")),
            ("(?:a|b)\\-\\.[(?]", Some("(?:a|b)\\x2d\\.[(?]")),
            ("a.[.]", Some("a[^\\n][.]")),
            ("\\<a", None),
            ("(?i)abc", None),
            ("(?P<x>a)", None),
            ("\\w+", None),
            ("\\pL", None),
            ("[[:alpha:]]", None),
            ("[a-z&&b]", None),
        ] {
            assert_eq!(js_pattern(from).as_deref(), to, "{from}");
        }
        let s = "[tables.t.fields]\na = { type = \"text\", pattern = \"a.\" }\nb = { type = \"text\", pattern = \"(?i)b\" }";
        let z = zod(&Schema::from_toml(s).unwrap());
        assert!(
            z.contains(r#"a: z.string().refine(fits("^(?:a[^\\n])$"))"#) && z.contains("b: z.string().nullable()"),
            "{z}"
        );
    }

    #[test]
    fn words_of_the_language_stay_usable() {
        let s = Schema::from_toml("[tables.visits.fields]\nclass = { type = \"text\", required = true }\ntype = { type = \"text\", required = true }").unwrap();
        let of = |l: &str| structs(&s, l).unwrap();
        assert!(of("rust").contains("pub r#type: String"));
        assert!(of("python").contains("\"class\": str"));
        let dart = of("dart");
        assert!(dart.contains("required this.class_") && dart.contains("    class_: j['class'] as String,"), "{dart}");
    }

    #[test]
    fn seed_rows_pass_the_checks_and_come_in_order() {
        let s = schema();
        let rows = seed(&s, 3);
        assert_eq!(rows[0].0, "customers");
        assert_eq!(rows, seed(&s, 3));
        for (t, r) in &rows {
            for (n, v) in r.iter().filter(|(n, _)| *n != "id") {
                crate::value::check(&s.tables[t].fields[n], v).unwrap_or_else(|e| panic!("{t}.{n} {e}"));
            }
        }
        assert_eq!(rows[3].1["customer"], rows[0].1["id"]);
    }
}
