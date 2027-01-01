import { screens, entry, second } from '/studio/screens.js';

const HTML = Symbol('html');
const esc = (s) => String(s).replace(/[&<>"']/g, (c) => `&#${c.charCodeAt(0)};`);
const out = (v) => (v === null || v === undefined || v === false || v === true ? '' : Array.isArray(v) ? v.map(out).join('') : v[HTML] !== undefined ? v[HTML] : esc(v));
/** Everything put into it is escaped, unless it was made by `html` itself. */
export const html = (p, ...v) => ({ [HTML]: p.reduce((a, s, k) => a + s + (k < v.length ? out(v[k]) : ''), '') });
export const icon = (n) => html`<svg class="i" aria-hidden="true"><use href="#i-${n}"/></svg>`;

export class Refused extends Error {
    constructor(status, e) {
        super(e?.message || 'The server does not answer');
        Object.assign(this, { status, code: e?.code, fields: e?.fields || {} });
    }
}
/** A number of JavaScript holds 53 bits, the server 64: what does not fit stays a string. */
const exact = (_, v, c) => (Number.isInteger(v) && !Number.isSafeInteger(v) && /^-?\d+$/.test(c?.source) ? c.source : v);
export async function api(method, path, body, headers = {}) {
    const form = body instanceof FormData;
    let res;
    try {
        res = await fetch(path, {
            method,
            headers: { 'x-velesdb-admin': '1', ...(body !== undefined && !form ? { 'content-type': 'application/json' } : {}), ...headers },
            body: body === undefined ? undefined : form ? body : JSON.stringify(body),
        });
    } catch {
        throw new Refused(0);
    }
    const text = await res.text();
    let data = null;
    try {
        data = text ? JSON.parse(text, exact) : null;
    } catch {
        data = text;
    }
    if (res.ok) return data;
    const e = new Refused(res.status, data?.error);
    if (e.code === 'sudo' && (await prove())) return api(method, path, body, headers);
    if (e.code === 'sign_in' && me.user) {
        me.user = null;
        location.reload();
    }
    throw e;
}
export const get = (path, q) => api('GET', path + query(q));
export const post = (path, body = {}) => api('POST', path, body);
export const query = (q = {}) => {
    const p = new URLSearchParams(Object.entries(q).filter(([, v]) => v !== undefined && v !== null && v !== ''));
    return p.size ? `?${p}` : '';
};

export const me = { user: null, admin: null, personal: false };
export const closed = (f) => !!f?.personal && !me.personal;
/** Things by names that people choose. On a usual object `constructor` would always be there. */
const named = (o) => Object.assign(Object.create(null), o);
const shapes = (o = {}) => named(Object.fromEntries(Object.entries(o).map(([n, t]) => [n, { ...t, fields: named(t.fields) }])));
const byName = (s) => ({ ...s, roles: named(s.roles), channels: named(s.channels), tables: shapes(s.tables), views: shapes(s.views) });
export const setCounts = (tables) => (project.counts = named(Object.fromEntries(tables.map((t) => [t.name, t.rows]))));
/** What several screens need: the live schema and the change set being edited. */
export const project = { name: '', schema: null, change: localStorage.change || '', draft: null, renames: { table: [], field: [] }, counts: named() };
export const can = (role) => ['viewer', 'developer', 'owner'].indexOf(me.admin) >= ['viewer', 'developer', 'owner'].indexOf(role);

export async function loadSchema() {
    project.schema = byName((await get('/admin/schema')).schema);
    for (const t of Object.keys(project.schema.tables)) project.counts[t] ??= 0;
    project.draft = null;
    if (project.change) {
        try {
            const c = await get(`/admin/changes/${project.change}`);
            if (c.status !== 'open') throw 0;
            project.draft = byName(c.own);
            project.renames = c.renames;
            project.pending = c;
        } catch {
            setChange('');
        }
    }
}
export function setChange(name) {
    project.change = name;
    if (!name) Object.assign(project, { draft: null, pending: null, renames: { table: [], field: [] } });
    if (name) localStorage.change = name;
    else delete localStorage.change;
}
/** Every edit of the schema goes into a change set; the first one opens it. `spots`: a place in the schema to the field that shows its problem. */
let editing = Promise.resolve();
export const edit = (...a) => (editing = editing.catch(() => {}).then(() => editNow(...a)));
async function editNow(fn, rename, spots = {}) {
    const opened = !project.change;
    spots = named(spots);
    if (opened) {
        const name = `change-${Math.random().toString(36).slice(2, 6)}`;
        await post('/admin/changes', { name });
        setChange(name);
        await loadSchema();
    }
    const next = structuredClone(project.draft);
    fn(next);
    const renames = structuredClone(project.renames);
    if (rename) {
        const list = renames[rename.table ? 'field' : 'table'];
        const old = list.find((r) => r.to === rename.from && r.table === rename.table);
        // Tables are renamed first, so fields go by the new name of their table.
        const live = renames.table.find((r) => r.to === rename.table)?.from ?? rename.table;
        const base = rename.table ? project.schema.tables[live]?.fields[rename.from] : project.schema.tables[rename.from];
        if (old) old.to = rename.to;
        else if (base) list.push(rename);
        if (old && old.from === old.to) list.splice(list.indexOf(old), 1);
        if (!rename.table) for (const r of renames.field) if (r.table === rename.from) r.table = rename.to;
    }
    const put = async (schema, r) => {
        const seen = { updated_at: project.pending.updated_at };
        const c = await api('PUT', `/admin/changes/${project.change}`, { schema, rename_table: r.table, rename_field: r.field, ...seen }).catch(async (e) => {
            if (e.code !== 'changed' && e.status !== 404) throw e;
            await loadSchema();
            throw { message: 'Somebody else edited this change set. It is loaded again, save once more', fields: {} };
        });
        Object.assign(project, { draft: byName(c.own), renames: c.renames, pending: c });
        return c;
    };
    const old = [project.draft, project.renames];
    const c = await put(next, renames);
    const fields = Object.fromEntries(c.problems.filter((p) => spots[p.at]).map((p) => [spots[p.at], p.problem]));
    if (Object.keys(fields).length) {
        if (opened) await api('DELETE', `/admin/changes/${project.change}`).then(() => setChange(''));
        else await put(...old);
        throw { message: '', fields };
    }
    if (c.problems.length) toast(`${c.problems[0].at}: ${c.problems[0].problem}`, true);
}
/** The field by which people know a row. */
export const titleOf = (t) => {
    const l = Object.entries(project.schema.tables[t]?.fields || {}).filter(([, f]) => f.type === 'text' && !f.hidden);
    return (l.find(([n]) => n === 'name' || n === 'title') || l[0])?.[0];
};
const names = new Map();
/** Names of rows by their ids. Rows out of reach keep the id. */
export async function label(t, ids, headers) {
    const f = titleOf(t);
    const key = (id) => `${headers?.['x-velesdb-as'] || ''} ${id}`;
    const ask = [...new Set(ids)].filter((id) => /^[0-9a-f-]{36}$/.test(id) && !names.has(key(id)));
    if (f && ask.length) {
        const select = t === 'users' ? `id,email,${f}` : `id,${f}`;
        const l = await api('GET', `/api/${encodeURIComponent(t)}${query({ filter: `id in ${JSON.stringify(ask)}`, select, limit: 100 })}`, undefined, headers).catch(() => ({ data: [] }));
        for (const r of l.data) names.set(key(r.id), r[f] || r.email);
    }
    return (id) => names.get(key(id));
}
export const forget = () => names.clear();
export const schema = () => project.draft || project.schema;

/* pieces */
export const btn = (label, o = {}) =>
    o.href
        ? html`<a class="btn ${o.k}" href="${o.href}">${o.i && icon(o.i)}${label}</a>`
        : html`<button type="${o.submit ? 'submit' : 'button'}" class="btn ${o.k}" data-do="${o.do}" data-v="${o.v}">${o.i && icon(o.i)}${label}</button>`;
export const ib = (ic, label, o = {}) =>
    o.href ? html`<a class="ib ${o.k}" href="${o.href}" aria-label="${label}" title="${label}">${icon(ic)}</a>` : html`<button type="button" class="ib ${o.k}" aria-label="${label}" title="${label}" data-do="${o.do}" data-v="${o.v}">${icon(ic)}</button>`;
const COLOR = { blue: 'var(--brand)', attn: 'var(--attn2)', bad: 'var(--bad)', off: 'var(--faint)', light: 'var(--brand2)' };
export const st = (t, c = 'off') => html`<span class="st" style="--c:${COLOR[c]}">${t}</span>`;
export const tag = (t, c = '') => html`<span class="tag ${c}">${t}</span>`;
export const av = (n) => html`<span class="av" style="--u:${[262, 25, 320, 60, 290, 235, 350, 45][[...(n || '?')].reduce((a, c) => a + c.charCodeAt(0), 0) % 8]}">${(n || '?').split(/[ @.]/).filter(Boolean).slice(0, 2).map((w) => w[0].toUpperCase()).join('')}</span>`;
export const sec = (t, ...a) => html`<div class="sec"><span>${t}</span><span class="sp"></span>${a}</div>`;
export const pane = (s, t, body, ...a) => html`<section class="pane" style="--s:${s}"><header><span>${t}</span><span class="sp"></span>${a}</header>${body}</section>`;
export const kv = (rows) => html`<div class="kv lines">${rows.map(([a, b]) => html`<div>${a}</div><div>${b ?? ''}</div>`)}</div>`;
export const sw = (on, o = {}) => html`<button type="button" class="sw" role="switch" aria-label="${o.label}" aria-checked="${on ? 'true' : 'false'}" data-do="${o.do}" data-v="${o.v}" data-name="${o.name}"></button>`;
export const none = (t, b) => html`<div class="void">${t}${b}</div>`;
export const mono = (t) => html`<span class="mono">${t}</span>`;
const STR = `"(?:[^"\\\n]|\\.)*"|'[^'\n]*'`;
const words = (skip, w, flags = 'g', num = '\\b\\d[\\d_.]*\\b') => new RegExp(`(${skip})|(${STR})|(${w})|(${num})`, flags);
/** Groups: comment, string, word, number. */
const LANG = {
    sql: words('--[^\\n]*', '\\b(?:select|from|where|join|on|left|group by|order by|limit|as|and|or|not|null|desc|asc|insert|update|delete|into|values|create|index|table|alter|add|column|references|policy|using|with|check|grant|to|for|true|false|in|has)\\b', 'gi'),
    toml: words('#[^\\n]*', '^\\[+[^\\]]*\\]+|\\b(?:true|false)\\b'),
    json: words('(?!)', '\\b(?:true|false|null)\\b'),
    code: words('//[^\\n]*|#(?!\\[)[^\\n]*', '(?<!\\.)\\b(?:import|from|export|const|let|var|val|await|async|function|return|new|interface|type|class|struct|enum|union|extends|implements|if|else|for|in|of|true|false|null|None|use|pub|fn|impl|package|func|data|public|private|static|final|required|factory|def)\\b'),
    sh: words('(?!)', '^(?:curl|velesdb|claude)\\b', 'g', '(?!)'),
};
export const code = (t, lang = 'code', mark) =>
    html`<div class="code">${String(t).replace(/\n$/, '').split('\n').map((l) => {
        const parts = [];
        let at = 0;
        for (const m of l.matchAll(LANG[lang])) {
            parts.push(l.slice(at, m.index), m[1] ? html`<q>${m[0]}</q>` : m[2] ? html`<s>${m[0]}</s>` : m[3] ? html`<k>${m[0]}</k>` : html`<n>${m[0]}</n>`);
            at = m.index + m[0].length;
        }
        return html`<div class="${mark?.(l)}">${parts}${l.slice(at)}${l ? '' : ' '}</div>`;
    })}</div>`;
const every = (o, rows) => rows.every((r) => o.check.has(o.id(r)));
/** cols: { h, m: t|s|e place on a phone, r: right, v: row => value } */
export const grid = (cols, rows, o = {}) =>
    rows.length === 0
        ? o.none || none('Nothing here yet')
        : html`<div class="list ${o.cells ? 'cells' : ''}"><table><thead><tr>${o.check && html`<th style="width:30px"><button type="button" class="cb ${every(o, rows) ? 'on' : ''}" aria-label="Select all" data-do="checkAll">${every(o, rows) && icon('check')}</button></th>`}${cols.map((c) => html`<th class="${c.r ? 'r' : ''} ${c.sorted ? 'sorted' : ''}"><span>${c.sort ? html`<button type="button" data-do="sort" data-v="${c.sort}">${c.h}${c.sorted && icon(c.sorted === 'desc' ? 'arrow-down' : 'arrow-up')}</button>` : c.h}</span></th>`)}</tr></thead><tbody>${rows.map((r, k) => html`<tr class="${o.at !== undefined && o.at === o.id?.(r) ? 'sel' : ''}" ${o.href ? html`data-href="${o.href(r)}" tabindex="0"` : ''}>${o.check && html`<td><button type="button" class="cb ${o.check.has(o.id(r)) ? 'on' : ''}" aria-label="Select" data-do="check" data-v="${o.id(r)}">${o.check.has(o.id(r)) && icon('check')}</button></td>`}${cols.map((c) => html`<td class="${c.r ? 'r' : ''} cut">${c.v(r, k)}</td>`)}</tr>`)}</tbody></table>${rows.map((r, k) => {
              // The row is a link itself, and a link cannot hold another one.
              const flat = (h) => (o.href ? { [HTML]: out(h).replace(/<a\b[^>]*>/g, '<span>').replace(/<\/a>/g, '</span>') } : h);
              const at = (m) => cols.filter((c) => c.m === m).map((c) => html`<span>${flat((c.small || c.v)(r, k))}</span>`);
              const inner = html`<div class="txt"><b>${at('t')}</b><small>${at('s')}</small></div>${at('e')}`;
              return o.href ? html`<a class="mrow" href="${o.href(r)}">${inner}</a>` : html`<div class="mrow">${inner}</div>`;
          })}</div>`;
export const bars = (rows, series, label) => {
    const top = Math.max(2, ...rows.map((r) => series.reduce((a, s) => a + (s.v(r) || 0), 0)));
    const ten = 10 ** Math.floor(Math.log10(top));
    const max = [1, 2, 4, 6, 8, 10].map((k) => k * ten).find((x) => x >= top);
    const show = (n) => (n >= 1000 ? `${Math.round(n / 100) / 10}K` : Math.round(n));
    return html`<div class="chart">${[1, 0.5].map((f) => html`<u style="bottom:${f * 100}%"><span>${show(max * f)}</span></u>`)}${rows.map((r) => html`<div title="${label(r)}: ${series.map((s) => `${s.name} ${s.v(r)}`).join(', ')}">${series.map((s) => (s.v(r) ? html`<i style="height:${(s.v(r) / max) * 100}%;background:${COLOR[s.c]}"></i>` : ''))}</div>`)}</div><div class="xs"><span>${rows[0] && label(rows[0])}</span><span>${rows.length > 1 && label(rows.at(-1))}</span></div>`;
};
export const when = (t) => {
    if (!t) return '';
    const d = new Date(t);
    const s = (Date.now() - d) / 1000;
    const text = Math.abs(s) < 60 ? 'now' : s > 0 && s < 3600 ? `${Math.floor(s / 60)} min` : d.toDateString() === new Date().toDateString() ? d.toTimeString().slice(0, 5) : d.toLocaleDateString('en', { month: 'short', day: 'numeric', ...(d.getFullYear() === new Date().getFullYear() ? {} : { year: 'numeric' }) });
    return html`<time datetime="${t}" title="${d.toLocaleString()}">${text}</time>`;
};
export const day = (d) => new Date(`${d}T00:00`).toLocaleDateString('en', { month: 'short', day: 'numeric' });
export const many = (n, one) => `${num(n)} ${one}${n === 1 ? '' : 's'}`;
export const size = (n) => (n > 1e9 ? `${(n / 1e9).toFixed(1)} GB` : n > 1e6 ? `${(n / 1e6).toFixed(1)} MB` : n > 1e3 ? `${Math.round(n / 1e3)} KB` : `${n || 0} B`);
export const num = (n) => Number(n || 0).toLocaleString('en');

const chip = (id, f) => html`<span class="chip" data-id="${id}"><a href="/files/${encodeURIComponent(id)}" target="_blank" rel="noopener">${/^image\/(?!svg)/.test(f?.mime) ? html`<img src="/files/${encodeURIComponent(id)}" alt="">` : icon('file')}<span class="cut">${f?.name || id}</span></a>${ib('x', `Remove ${f?.name || id}`, { do: 'unfile', v: id })}</span>`;
/* forms: { name, label, type, value, options, ph, required } */
export const input = (f) => {
    const v = f.value ?? '';
    if (f.off) return html`<label class="field"><span>${f.label}</span><span class="in"><input value="${f.off === true ? 'Hidden' : f.off}" disabled></span></label>`;
    if (f.type === 'bool') return html`<label class="set"><span>${f.label}</span>${sw(v === true, { label: f.label, name: f.name, do: 'flip' })}</label>`;
    const box =
        f.type === 'select'
            ? html`<span class="in"><select name="${f.name}" aria-label="${f.label}">${f.options.map((o) => {
                  const [val, text] = Array.isArray(o) ? o : [o, o];
                  return html`<option value="${val}" ${String(val) === String(v) ? html`selected` : ''}>${text}</option>`;
              })}</select></span>`
            : f.type === 'many'
              ? html`<span class="many">${f.options.map((o) => html`<label><input type="checkbox" data-many="${f.name}" value="${o}" ${v.includes(o) ? html`checked` : ''}><span>${o}</span></label>`)}</span>`
            : f.type === 'area'
              ? html`<textarea class="in" name="${f.name}" placeholder="${f.ph}" rows="${f.rows || 4}" spellcheck="false">\n${v}</textarea>`
            : f.type === 'files'
              ? html`<input type="hidden" name="${f.name}" value="${v}"><span class="chips" data-files="${f.name}">${v.split(', ').filter(Boolean).map((id) => chip(id, f.files?.get(id)))}</span><input type="file" multiple data-up="${f.name}" aria-label="Upload to ${f.label}">`
              : html`<span class="in"><input name="${f.name}" type="${f.type || 'text'}" value="${v}" placeholder="${f.ph}" autocomplete="${f.auto || 'off'}" ${f.to ? html`data-to="${f.to}" list="to-${f.name}"` : ''} ${f.step ? html`step="${f.step}"` : ''}></span>${f.to && html`<datalist id="to-${f.name}"></datalist><span class="faint about">${f.about}</span>`}`;
    const tagName = ['many', 'files'].includes(f.type) ? 'div' : 'label';
    return html`<${html([tagName])} class="field" ${f.when ? html`data-when="${f.when}"` : ''}><span>${f.label}</span>${box}<span class="bad" data-bad="${f.name}"></span></${html([tagName])}>`;
};
/** Shows a field with `when: 'name=value'` only next to that choice. A disabled input is not sent. */
const fit = (form) =>
    form.querySelectorAll('[data-when]').forEach((x) => {
        const [name, want] = x.dataset.when.split('=');
        x.hidden = !want.split('|').includes(form.elements[name].value);
        x.querySelectorAll('input,select,textarea').forEach((i) => (i.disabled = x.hidden));
    });
export const read = (form) => {
    const o = Object.fromEntries(new FormData(form));
    form.querySelectorAll('.sw[data-name]').forEach((s) => s.dataset.name && (o[s.dataset.name] = s.getAttribute('aria-checked') === 'true'));
    form.querySelectorAll('[data-many]').forEach((x) => (o[x.dataset.many] = [o[x.dataset.many], x.checked && x.value].filter(Boolean).join(', ')));
    return o;
};
export function complain(form, e) {
    form.querySelectorAll('[data-bad]').forEach((b) => (b.textContent = ''));
    const rest = [];
    for (const [k, v] of Object.entries(e.fields || {})) {
        const at = form.querySelector(`[data-bad="${CSS.escape(k)}"]`);
        if (at) at.textContent = v[0].toUpperCase() + v.slice(1);
        else rest.push(`${k} ${v}`);
    }
    const all = form.querySelector('[data-bad=""]');
    const m = e.code === 'invalid' || (Object.keys(e.fields || {}).length && !rest.length) ? '' : e.message || '';
    if (all) all.textContent = [m && m[0].toUpperCase() + m.slice(1), ...rest].filter(Boolean).join('\n');
    [...form.querySelectorAll('[data-bad]')].find((b) => b.textContent)?.closest('.field, .bad').scrollIntoView({ block: 'nearest' });
}
export const form = (fields, ok, o = {}) =>
    html`<form class="form" data-form="${o.name || 'save'}"><div>${fields.map((f) => (f[HTML] !== undefined ? f : input(f)))}</div><div class="bad" data-bad=""></div><div class="end">${o.extra}${btn(ok, { submit: true, k: o.danger ? 'd p' : 'p' })}</div></form>`;

/** A dialog that gives what `send` returns, or nothing when closed. */
export function ask(title, fields, ok, send, o = {}) {
    return new Promise((done) => {
        const d = document.createElement('dialog');
        d.innerHTML = out(html`${sec(title, ib('x', 'Close', { do: 'shut' }))}${form(fields, ok, o)}`);
        document.body.append(d);
        let result;
        fit(d.querySelector('form'));
        d.addEventListener('change', (e) => fit(e.target.form));
        d.addEventListener('submit', async (e) => {
            e.preventDefault();
            e.stopPropagation();
            const b = e.target.querySelector('.btn.p');
            b.disabled = true;
            complain(e.target, {});
            try {
                result = (await send(read(e.target))) ?? true;
                d.close();
            } catch (x) {
                complain(e.target, x);
                if (!d.isConnected) toast(x.message || 'Not saved', true);
            }
            b.disabled = false;
        });
        d.addEventListener('click', (e) => (e.target === d || e.target.closest('[data-do="shut"]')) && d.close());
        d.addEventListener('close', () => (d.remove(), done(result)));
        d.showModal();
        d.querySelector('input,textarea,select')?.focus();
    });
}
export const show = (title, body) => {
    const d = document.createElement('dialog');
    d.innerHTML = out(html`${sec(title, ib('x', 'Close', { do: 'shut' }))}${body}`);
    document.body.append(d);
    d.addEventListener('click', (e) => (e.target === d || e.target.closest('[data-do="shut"],a')) && d.close());
    d.addEventListener('close', () => d.remove());
    d.showModal();
    return d;
};
export const sure = (title, ok, send) => ask(title, [], ok, send, { danger: true });
export function toast(t, bad) {
    document.querySelector('.toast')?.remove();
    const d = document.createElement('div');
    d.className = `toast ${bad ? 'bad' : ''}`;
    d.setAttribute('role', bad ? 'alert' : 'status');
    d.textContent = t;
    // Not in the body: drawing a page replaces all of it.
    document.documentElement.append(d);
    setTimeout(() => d.remove(), bad ? 6000 : 2500);
}
export const copy = (t) => navigator.clipboard.writeText(t).then(() => toast('Copied'));
export const save = (name, text, type = 'text/plain') => {
    const a = document.createElement('a');
    a.href = URL.createObjectURL(new Blob([text], { type }));
    a.download = name;
    a.click();
    setTimeout(() => URL.revokeObjectURL(a.href), 1000);
};

let proving;
/** Asks to prove who sits there again, once for all requests that wait. */
function prove() {
    proving ??= (async () => {
        const passkeys = (await get('/auth/passkeys').catch(() => ({ data: [] }))).data.length > 0;
        if (passkeys) {
            try {
                await passkey({ sudo: true });
                return true;
            } catch {
                /* the password is still there */
            }
        }
        return ask('Confirm it is you', [{ name: 'password', label: 'Password', type: 'password', auto: 'current-password' }, { name: 'code', label: 'Code, if two-factor is on', auto: 'one-time-code' }], 'Confirm', (v) =>
            post('/auth/sudo', v).then(() => true),
        );
    })().finally(() => (proving = undefined));
    return proving;
}
const b64 = (b) => btoa(String.fromCharCode(...new Uint8Array(b))).replace(/\+/g, '-').replace(/\//g, '_').replace(/=+$/, '');
const bytes = (s) => Uint8Array.from(atob(s.replace(/-/g, '+').replace(/_/g, '/')), (c) => c.charCodeAt(0));
export async function passkey(extra) {
    const o = await post('/auth/passkey/options');
    const c = await navigator.credentials.get({ publicKey: { ...o, challenge: bytes(o.challenge) } });
    return post('/auth/passkey', { id: b64(c.rawId), client_data: b64(c.response.clientDataJSON), auth_data: b64(c.response.authenticatorData), signature: b64(c.response.signature), cookie: true, ...extra });
}
export async function addPasskey(name) {
    const o = await post('/auth/passkeys/options');
    const c = await navigator.credentials.create({
        publicKey: { ...o, challenge: bytes(o.challenge), user: { ...o.user, id: bytes(o.user.id) }, excludeCredentials: o.excludeCredentials.map((k) => ({ ...k, id: bytes(k.id) })) },
    });
    return post('/auth/passkeys/add', { name, client_data: b64(c.response.clientDataJSON), attestation: b64(c.response.attestationObject) });
}

/* shell */
const NAV = [
    ['overview', 'Overview', 'house', [['', [['overview', 'Today', 'activity'], ['advisor', 'Advisor', 'shield-alert']]]]],
    ['data', 'Data', 'database', null],
    ['files', 'Files', 'folder', [['', [['files', 'All files', 'folder']]]]],
    ['people', 'People', 'users', [['', [['people', 'Users', 'user'], ['access', 'Access', 'shield'], ['roles', 'Roles', 'users']]]]],
    ['traffic', 'Analytics', 'chart-no-axes-column', [['', [['traffic', 'Traffic', 'globe'], ['funnel', 'Funnels', 'funnel'], ['retention', 'Retention', 'repeat']]]]],
    ['templates', 'Mail', 'mail', [['', [['templates', 'Templates', 'layout-template'], ['inbox', 'Sent', 'send'], ['stops', 'Blocked', 'ban']]]]],
    ['functions', 'Functions', 'zap', [['', [['functions', 'All functions', 'zap'], ['jobs', 'Queue', 'list'], ['webhooks', 'Webhooks', 'webhook'], ['flags', 'Flags', 'flag'], ['secrets', 'Secrets', 'lock']]]]],
    ['ask', 'AI', 'sparkles', [['', [['ask', 'Ask', 'message-circle']]]]],
    ['logs', 'Logs', 'scroll-text', [['', [['logs', 'Requests', 'arrow-down-up'], ['live', 'Live events', 'radio'], ['audit', 'Audit', 'eye']]]]],
    ['settings', 'Settings', 'settings', [['', [['settings', 'Project', 'settings'], ['keys', 'API keys', 'key'], ['logins', 'Database logins', 'database'], ['backups', 'Backups', 'archive'], ['tools', 'Developer tools', 'terminal'], ['team', 'Studio team', 'users'], ['account', 'My account', 'user']]]]],
];
/** The same server as a panel: instances instead of data. */
const PANEL = [
    ['instances', 'Instances', 'server', [['', [['instances', 'All instances', 'server']]]]],
    ['team', 'Team', 'users', [['', [['team', 'Team', 'users']]]]],
    ['audit', 'Audit', 'eye', [['', [['audit', 'Audit', 'eye'], ['logs', 'Requests', 'arrow-down-up']]]]],
    ['settings', 'Settings', 'settings', [['', [['settings', 'Panel', 'settings'], ['backups', 'Backups', 'archive'], ['account', 'My account', 'user']]]]],
];
const NEED = { inbox: 'developer', stops: 'developer', secrets: 'developer', sql: 'developer', ask: 'developer' };
const alone = (n) => inside(n).flatMap(([, l]) => l).length < 2;
const nav = () => (project.panel ? PANEL : NAV).filter((n) => !n[3] || inside(n)[0][1].length);
export const pins = () => JSON.parse(localStorage.pins || '[]');
export const pin = (t) => (localStorage.pins = JSON.stringify(pins().includes(t) ? pins().filter((x) => x !== t) : [...pins(), t]));
const tableLink = (t) => [`data/${encodeURIComponent(t)}`, t, t === 'users' ? 'lock' : 'table', project.counts[t]];
const viewLink = (v) => [`view/${encodeURIComponent(v)}`, v, 'eye'];
const dataNav = () => [
    ['', [['tables', 'All tables', 'layers'], ['diagram', 'Diagram', 'waypoints'], ['sql', 'SQL', 'terminal'], ['queries', 'Queries', 'braces'], ['channels', 'Channels', 'radio'], ['changes', 'Changes', 'file-diff']]],
    ...[['Pinned', pins().filter((t) => schema().tables[t]).map(tableLink)]].filter(([, l]) => l.length),
    ['Tables', Object.keys(schema().tables).filter((t) => !pins().includes(t)).map(tableLink)],
    ...[['Views', Object.keys(schema().views).map(viewLink)]].filter(([, l]) => l.length),
];
const inside = (n) => (n[3] || dataNav()).map(([h, l]) => [h, l.filter(([k]) => can(NEED[k] || 'viewer') && (k !== 'sql' || me.personal) && (k !== 'logins' || project.postgres))]);
const dock = () => (project.panel ? PANEL.map((n) => n[0]) : ['overview', 'data', 'people', 'logs']);
let cur = {};
let turn = 0;

function place() {
    const [path, q = ''] = location.hash.slice(1).split('?');
    const parts = path.split('/').map((x) => {
        try {
            return decodeURIComponent(x);
        } catch {
            return x;
        }
    });
    return { key: parts[0] || nav()[0][0], parts: parts.slice(1), q: Object.fromEntries(new URLSearchParams(q)), path: path || nav()[0][0] };
}
let sent;
/** The address of a form for a new thing. No name can be this, while `new` is a fine name of a table or a role. */
export const NEW = '+';
export const go = (hash) => {
    // The answer to a form came after its reader had left.
    if (sent !== undefined && sent !== location.hash) return;
    cur.dirty = false;
    visit(hash);
};
const visit = (hash) => (location.hash === `#${hash}` ? draw() : (location.hash = hash));
/** Changes the query of the address and keeps the rest. */
export const turnTo = (q) => {
    const p = place();
    visit(p.path + query({ ...p.q, ...q }));
};
const links = (n, at) => inside(n).map(([h, items]) => html`${h && html`<h3>${h}</h3>`}${items.map(([k, l, ic, c]) => html`<a class="it ${at === k ? 'on' : ''}" href="#${k}">${icon(ic)}<span>${l}</span>${c !== undefined && html`<em>${num(c)}</em>`}</a>`)}`);

const absent = () => ({ title: 'Not found', main: none('No such page') });
const editForm = () => document.querySelector('#sheet .form[data-form]');
/** What was typed and not saved survives drawing the same page again. */
function typed() {
    const f = editForm();
    if (!cur.dirty || !f) return () => {};
    const was = read(f);
    if (cur.only) for (const k of Object.keys(was)) if (!cur.only.includes(k)) delete was[k];
    const chips = [...f.querySelectorAll('[data-files]')].filter((x) => x.dataset.files in was).map((x) => [x.dataset.files, x.innerHTML]);
    return () => {
        const g = editForm();
        if (!g) return;
        for (const [k, v] of Object.entries(was)) if (g.elements[k] && !(v instanceof File)) g.elements[k].value = v;
        for (const s of g.querySelectorAll('.sw[data-name]')) if (s.dataset.name in was) s.setAttribute('aria-checked', was[s.dataset.name] === true);
        for (const x of g.querySelectorAll('[data-many]')) if (x.dataset.many in was) x.checked = was[x.dataset.many].split(', ').includes(x.value);
        for (const [k, h] of chips) if (g.querySelector(`[data-files="${CSS.escape(k)}"]`)) g.querySelector(`[data-files="${CSS.escape(k)}"]`).innerHTML = h;
        cur.dirty = true;
    };
}
/** Draws the page again and puts back only these fields: the others may have been changed by somebody else. */
export const redrawWith = (names) => {
    cur.dirty = true;
    cur.only = names;
    return draw();
};
let opened;
export async function draw(moved) {
    // The answer to a form came after its reader had left.
    if (!moved && sent !== undefined && sent !== location.hash) return;
    const mine = ++turn;
    const p = place();
    const f = screens[p.key] || absent;
    document.body.classList.add('loading');
    let s;
    try {
        if (!can(NEED[p.key] || 'viewer')) throw new Refused(403, { message: `This needs the studio role ${NEED[p.key]}` });
        s = await f(p.parts, p.q);
    } catch (e) {
        if (!(e instanceof Refused)) console.error(e);
        s = { title: e.status === 404 ? 'Not found' : e.status === 403 ? 'No access' : 'Error', main: none(e.message, btn('Try again', { do: 'again' })) };
    }
    if (mine !== turn || !s) return;
    const same = cur.path === p.path;
    const scroll = same ? document.querySelector('.main')?.scrollTop : 0;
    s.on = { again: draw, ...s.on };
    const refill = same ? typed() : () => {};
    cur = { ...s, path: p.path, hash: location.hash };
    const at = s.at || p.path;
    const own = nav().find((n) => inside(n).some(([, l]) => l.some((x) => x[0] === at))) || nav().find((n) => n[0] === s.sec) || nav()[0];
    const waiting = project.pending ? project.pending.migration.match(/^\[\[/gm)?.length || 0 : 0;
    document.title = `${s.title} | ${project.name}`;
    document.body.className = s.detail ? 'detail' : '';
    const acts = (s.acts || []).filter(Boolean);
    document.body.innerHTML = out(html`
<div id="top"><a class="pick" href="#${nav()[0][0]}"><span class="logo">${project.name[0]?.toUpperCase()}</span><b>${project.name}</b></a>${!project.panel && html`<a class="pick" href="#changes">${icon('git-branch')}${project.change || 'main'}</a>`}
<button class="find" data-do="find">${icon('search')}<span class="sp" style="text-align:left">Search</span><kbd>Ctrl K</kbd></button>
${project.change && html`<a class="btn" href="#changes/${project.change}" style="background:var(--bg)">${icon('file-diff')}Changes ${waiting}</a>`}<button class="ib" data-do="theme" aria-label="Theme">${icon('moon')}</button><a class="ib" href="#account" aria-label="My account">${av(me.user.name || me.user.email)}</a></div>
<nav id="nav" aria-label="Sections">${nav().map((n) => html`<a href="#${n[0] === 'data' ? 'tables' : n[0]}" class="${n === own ? 'on' : ''}">${icon(n[2])}<span>${n[1]}</span></a>`)}${own[0] === 'data' ? html`<label class="in seek">${icon('search')}<input aria-label="Find a table" placeholder="Find a table"></label>` : !alone(own) && html`<span class="seek"></span>`}${!alone(own) && html`<div id="ctx">${links(own, at)}</div>`}</nav>
<main id="sheet"><header class="head">${s.back && html`<a class="ib phone" href="#${s.back}" aria-label="Back" style="margin-left:-12px">${icon('chevron-left')}</a>`}<button class="title" data-do="section"><span class="names"><h1>${s.title}</h1><small class="phone">${project.name}</small></span>${!alone(own) && html`<span class="phone">${icon('chevron-down')}</span>`}</button>${s.tabs && html`<nav class="tabs" aria-label="Views">${s.tabs.map(([l, to, on]) => html`<a href="#${to}" class="${on ? 'on' : ''}" ${on ? html`aria-current="page"` : ''}>${l}</a>`)}</nav>`}<span class="sp desk"></span>${acts.map((a) => html`<span class="desk">${a}</span>`)}${project.change && html`<a class="ib phone count" href="#changes/${project.change}" aria-label="Changes">${icon('file-diff')}<em>${waiting}</em></a>`}<button class="ib phone" data-do="find" aria-label="Search">${icon('search')}</button>${acts.length > 0 && html`<button class="ib phone" data-do="more" aria-label="Actions">${icon('ellipsis')}</button>`}</header>
${s.note}${s.bar && html`<div class="bar">${s.bar}</div>`}<div class="split"><div class="main ${s.fill && 'fill'}">${s.main}</div>${s.side && html`<aside class="side" style="--side:${s.w || 340}px">${s.side}</aside>`}</div>${s.foot && html`<footer class="foot">${s.foot}</footer>`}</main>
<nav id="dock" aria-label="Main">${dock().map((k) => nav().find((n) => n[0] === k)).map((n) => html`<a href="#${n[0] === 'data' ? 'tables' : n[0]}" class="${n === own ? 'on' : ''}">${icon(n[2])}${n[1]}</a>`)}${!project.panel && html`<button data-do="menu" class="${dock().includes(own[0]) ? '' : 'on'}">${icon('menu')}${dock().includes(own[0]) ? 'More' : own[1]}</button>`}</nav>`);
    if (scroll) document.querySelector('.main').scrollTop = scroll;
    cur.own = own;
    cur.links = links(own, at);
    refill();
    if (!same && p.parts.at(-1) === NEW && innerWidth > 760) editForm()?.querySelector('input,textarea,select')?.focus();
    if (opened === 'side') document.querySelector('.side')?.querySelector('input,select,textarea,.tabs a')?.focus();
    else if (opened) [...document.querySelectorAll('tr[data-href]')].find((r) => r.dataset.href === opened)?.focus();
    opened = undefined;
    s.ready?.();
}

const shellActs = {
    theme() {
        const r = document.documentElement;
        localStorage.theme = r.dataset.theme = r.dataset.theme === 'dark' ? 'light' : 'dark';
    },
    section: () => innerWidth <= 760 && !alone(cur.own) && show(cur.own[1], cur.links),
    menu: () => show(project.name, html`<button class="it" data-do="find">${icon('search')}<span>Search</span></button>${nav().map((n) => html`<a class="it" href="#${n[0] === 'data' ? 'tables' : n[0]}">${icon(n[2])}<span>${n[1]}</span></a>`)}<button class="it" data-do="theme">${icon('moon')}<span>Theme</span></button>`),
    more: () => show('Actions', html`<div class="end" style="display:grid;justify-content:stretch;border:0">${cur.acts.filter(Boolean)}</div>`),
    find,
    flip: (el) => (el.setAttribute('aria-checked', el.getAttribute('aria-checked') !== 'true'), touched(el)),
    unfile: (el) => {
        const box = el.closest('form').elements[el.closest('[data-files]').dataset.files];
        box.value = box.value.split(', ').filter((x) => x !== el.dataset.v).join(', ');
        touched(el);
        el.closest('.chip').remove();
    },
    copy: (el) => copy(el.dataset.v),
};
function find() {
    document.querySelectorAll('dialog').forEach((d) => d.close());
    const all = nav().flatMap((n) => inside(n).flatMap(([h, l]) => l.map(([k, t, ic]) => ({ k, t, ic, h: h || n[1] }))));
    const fields = project.panel ? [] : Object.entries(schema().tables).flatMap(([t, d]) => Object.keys(d.fields).map((f) => ({ k: `fields/${t}/${f}`, t: `${t}.${f}`, ic: 'text', h: 'Fields' })));
    const list = (q) => {
        const at = (x) => x.t.toLowerCase().indexOf(q.toLowerCase());
        const hit = [...all, ...fields].filter((x) => at(x) >= 0).sort((x, y) => (at(x) > 0) - (at(y) > 0)).slice(0, 12);
        return html`${hit.map((x) => html`<a class="it" href="#${x.k}">${icon(x.ic)}<span>${x.t}</span><em>${x.h}</em></a>`)}${q && !project.panel && html`<a class="it" href="#people?search=${encodeURIComponent(q)}">${icon('users')}<span>${q}</span><em>In users</em></a>`}`;
    };
    const d = show('Search', html`<div class="field"><span class="in">${icon('search')}<input aria-label="Search" placeholder="Table, field, page"></span></div><div class="hits">${list('')}</div>`);
    const box = d.querySelector('input');
    box.focus();
    box.addEventListener('input', () => (d.querySelector('.hits').innerHTML = out(list(box.value))));
    box.addEventListener('keydown', (e) => e.key === 'Enter' && d.querySelector('.hits a')?.click());
}

addEventListener('click', async (e) => {
    const el = e.target.closest('[data-do]');
    if (el?.dataset.do) {
        const f = cur.on?.[el.dataset.do] || shellActs[el.dataset.do];
        if (!f) return;
        if (el.tagName !== 'A') e.preventDefault();
        if (el.dataset.busy) return;
        el.dataset.busy = 1;
        try {
            await f(el, e);
        } catch (x) {
            if (!x.fields) console.error(x);
            toast([x.message, ...Object.entries(x.fields || {}).map(([k, v]) => `${k} ${v}`)].filter(Boolean).join(', '), true);
        }
        delete el.dataset.busy;
        return;
    }
    const row = e.target.closest('tr[data-href]');
    if (row && !e.target.closest('a,button,input')) location.hash = row.dataset.href;
});
addEventListener('submit', async (e) => {
    const f = e.target.closest('[data-form]');
    if (!f) return;
    e.preventDefault();
    const b = f.querySelector('.btn.p');
    if (b) b.disabled = true;
    sent = location.hash;
    const at = cur;
    const dirty = at.dirty;
    at.dirty = false;
    complain(f, {});
    try {
        await at.on[f.dataset.form](read(f), f);
    } catch (x) {
        at.dirty = dirty;
        if (!x.fields) console.error(x);
        complain(f, x);
    }
    sent = undefined;
    if (b) b.disabled = false;
});
async function upload(from) {
    const box = from.closest('form').elements[from.dataset.up];
    try {
        for (const file of from.files) {
            const d = new FormData();
            d.append('file', file);
            const { data } = await api('POST', '/files', d);
            box.value = [box.value, ...data.map((x) => x.id)].filter(Boolean).join(', ');
            from.closest('.field').querySelector('[data-files]').insertAdjacentHTML('beforeend', out(data.map((x) => chip(x.id, x))));
        }
        touched(from);
        from.value = '';
    } catch (x) {
        complain(from.closest('form'), { fields: { [from.dataset.up]: x.message } });
    }
}
function touched(el) {
    if (el.closest('#sheet .form[data-form]')) cur.dirty = true;
}
addEventListener('beforeunload', (e) => cur.dirty && e.preventDefault());
addEventListener('change', (e) => {
    touched(e.target);
    if (e.target.dataset?.up) upload(e.target);
    const n = e.target.dataset?.change;
    if (n) Promise.resolve(cur.on[n](e.target)).catch((x) => toast(x.message, true));
});
let looking;
addEventListener('input', (e) => {
    touched(e.target);
    const { to } = e.target.dataset;
    if (to) {
        const about = e.target.closest('.field').querySelector('.about');
        about.textContent = '';
        clearTimeout(looking);
        looking = setTimeout(async () => {
            const l = await get(`/api/${encodeURIComponent(to)}`, { search: e.target.value, limit: 8 }).catch(() => ({ data: [] }));
            const f = titleOf(to);
            e.target.list?.replaceChildren(...l.data.map((r) => new Option(r[f] || r.email || r.id, r.id)));
            about.textContent = (await label(to, [e.target.value]))(e.target.value) || '';
        }, 200);
    }
    if (e.target.closest('.seek')) document.querySelectorAll('#ctx a').forEach((a) => (a.hidden = !a.textContent.toLowerCase().includes(e.target.value.toLowerCase())));
});
addEventListener('keydown', (e) => {
    if ((e.ctrlKey || e.metaKey) && e.key === 'k' && me.user) {
        e.preventDefault();
        find();
    }
    if (e.key === 'Enter' && e.target.matches('tr[data-href]')) {
        opened = 'side';
        location.hash = e.target.dataset.href;
    }
    if (e.key === 'Escape' && cur.back && !document.querySelector('dialog[open]')) {
        opened = location.hash;
        visit(cur.back);
    }
});
addEventListener('hashchange', async () => {
    document.querySelectorAll('dialog').forEach((d) => d.close());
    if (!me.user) return;
    if (cur.dirty && location.hash !== cur.hash) {
        const to = location.hash;
        const left = await sure('Leave without saving', 'Leave', async () => {});
        if (location.hash !== to) return;
        if (!left) return history.replaceState(null, '', cur.hash || '#');
        cur.dirty = false;
    }
    draw(true);
});

export function bare(body, on) {
    cur = { on };
    document.body.className = 'bare';
    document.body.innerHTML = out(html`<main id="sheet">${body}</main>`);
    [...document.querySelectorAll('input')].find((x) => !x.value)?.focus();
}
export async function start() {
    const v = await get('/auth/me').catch(() => null);
    if (!v?.admin || location.pathname.startsWith('/auth/')) return entry(v);
    Object.assign(me, v);
    try {
        const o = await get('/admin/overview');
        project.name = o.name;
        project.panel = o.panel;
        project.postgres = o.database === 'PostgreSQL';
        setCounts(o.tables);
        await loadSchema();
    } catch (e) {
        if (e.code === 'mfa') return second();
        return bare(html`<div class="entry"><h1>${e.message}</h1>${btn('Try again', { do: 'again' })}</div>`, { again: start });
    }
    draw();
}
document.documentElement.dataset.theme = localStorage.theme || (matchMedia('(prefers-color-scheme: dark)').matches ? 'dark' : 'light');
const sprite = document.createElement('div');
sprite.hidden = true;
sprite.innerHTML = await fetch('/studio/icons.svg').then((r) => r.text());
document.documentElement.append(sprite);
start();
