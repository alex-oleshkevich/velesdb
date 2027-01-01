import { addPasskey, api, ask, av, bare, bars, btn, can, closed, code, copy, day, draw, redrawWith, edit, forget, form, get, go, grid, html, ib, icon, input, kv, label, loadSchema, many, me, mono, NEW, none, num, pane, passkey, pin, pins, post, project, query, read, save, schema, sec, setChange, setCounts, show, size, st, start, sure, sw, tag, titleOf, toast, turnTo, when } from '/studio/app.js';

export const screens = {};
const enc = encodeURIComponent;
/** A form for whoever may save it, and plain values for the others. */
const editor = (fields, ok, o = {}) => {
    if (can(o.role || 'developer')) return form(fields, ok, o);
    return kv(fields.filter((f) => f.name).map((f) => [f.label, typeof f.value === 'boolean' || f.type === 'bool' ? (f.value ? 'Yes' : 'No') : String(f.value ?? '') || (f.ph === 'Closed' && f.ph)]));
};
const device = (a) => {
    const at = (l) => l.find(([k]) => a.includes(k))?.[1];
    const app = at([['Edg/', 'Edge'], ['OPR/', 'Opera'], ['Firefox/', 'Firefox'], ['Chrome/', 'Chrome'], ['Safari/', 'Safari']]);
    const os = at([['Android', 'Android'], ['iPhone', 'iPhone'], ['iPad', 'iPad'], ['Windows', 'Windows'], ['Mac OS', 'macOS'], ['Linux', 'Linux']]);
    return [app, os].filter(Boolean).join(', ') || a.slice(0, 60) || 'Unknown';
};
const named = (v) => {
    if (!v.name?.trim()) throw { message: '', fields: { name: 'is required' } };
    if (v.name.trim() === NEW) throw { message: '', fields: { name: 'is taken by the studio' } };
};
async function totp() {
    const t = await post('/auth/totp');
    const r = await ask('Authenticator app', [html`<div class="keycard">${t.secret}</div><div class="pad"><a class="link" href="${t.uri}">Open in the app</a></div>`, { name: 'code', label: 'Code from the app', auto: 'one-time-code' }], 'Turn on', (v) => post('/auth/totp/confirm', { ticket: t.ticket, code: v.code }));
    if (r) await new Promise((ok) => show('Recovery codes, shown only once', html`<div class="keycard">${r.recovery.map((c) => html`<div>${c}</div>`)}</div><div class="end">${btn('Copy', { i: 'copy', do: 'copy', v: r.recovery.join('\n') })}</div>`).addEventListener('close', ok));
    return !!r;
}
export const second = () =>
    bare(html`<div class="entry"><h1>Your role needs a second factor</h1><div class="form" style="gap:9px">${btn('Add a passkey', { i: 'fingerprint-pattern', k: 'p', do: 'key' })}${btn('Authenticator app', { do: 'totp' })}${btn('Sign out', { k: 'g', do: 'out' })}</div></div>`, {
        key: async () => (await addPasskey('This device'), start()),
        totp: async () => (await totp()) && start(),
        out: async () => (await post('/auth/sign-out'), location.reload()),
    });

/* before the studio */
export async function entry(v) {
    const hash = new URLSearchParams(location.hash.slice(1));
    const q = new URLSearchParams(location.search);
    const box = (title, body) => html`<div class="entry"><h1>${title}</h1>${body}</div>`;
    const f = (name, fields, ok, extra) =>
        html`<form class="form" data-form="${name}" style="gap:9px">${fields.map((x) => html`<span class="in"><input name="${x[0]}" aria-label="${x[1]}" placeholder="${x[1]}" type="${x[2] || 'text'}" autocomplete="${x[3] || 'off'}" value="${x[4]}"></span><span class="bad" data-bad="${x[0]}"></span>`)}<span class="bad" data-bad=""></span>${btn(ok, { k: 'p', submit: true })}${extra}</form>`;
    const done = (r) => {
        if (r?.mfa) {
            return bare(
                box(
                    'Second factor',
                    html`${r.methods.includes('totp') && f('mfa', [['code', 'Code', 'text', 'one-time-code']], 'Continue')}${r.methods.includes('passkey') && btn('Use a passkey', { i: 'fingerprint-pattern', do: 'key' })}`,
                ),
                { mfa: async (x) => done(await post('/auth/mfa', { mfa: r.mfa, code: x.code, cookie: true })), key: async () => done(await passkey({ mfa: r.mfa })) },
            );
        }
        history.replaceState(null, '', '/studio');
        start();
    };
    if (hash.get('mfa')) return done({ mfa: hash.get('mfa'), methods: ['totp', 'passkey'] });
    const kind = location.pathname.match(/^\/auth\/(link|verify|reset)$/)?.[1];
    const token = q.get('token');
    if (kind && token) {
        const project = (await get('/admin/setup').catch(() => ({}))).name || 'velesdb';
        const finished = () => bare(box(kind === 'reset' ? 'New password saved' : 'Address confirmed', html`<span>${project}</span>`), {});
        if (kind === 'reset') return bare(box(`New password for ${project}`, f('reset', [['password', 'New password', 'password', 'new-password']], 'Save')), { reset: async (x) => (await post('/auth/reset/confirm', { token, password: x.password, cookie: true }), finished()) });
        const [title, ok] = kind === 'link' ? [`Sign in to ${project}`, 'Sign in'] : [`Confirm the address for ${project}`, 'Confirm'];
        return bare(box(title, f('use', kind === 'link' ? [] : [['password', 'Password', 'password', 'current-password']], ok)), { use: async (x) => (kind === 'link' ? done(await post('/auth/link/confirm', { token, cookie: true })) : (await post('/auth/verify', { token, password: x.password }), finished())) });
    }
    const s = await get('/admin/setup').catch(() => ({}));
    if (s.needed) {
        return bare(
            box('New project', f('setup', [['token', 'Setup token', 'text', 'off', hash.get('setup') || ''], ['name', 'Project name'], ['email', 'Email', 'email', 'username'], ['password', 'Password', 'password', 'new-password']], 'Create')),
            { setup: async (x) => (await post('/admin/setup', x), done()) },
        );
    }
    if (v) return bare(box(`Signed in to ${s.name || 'velesdb'}`, html`<span>${v.user.email || v.user.name}</span>${btn('Sign out', { do: 'out' })}`), { out: async () => (await post('/auth/sign-out'), location.reload()) });
    bare(
        box(
            s.name || 'Studio',
            f('in', [['email', 'Email', 'email', 'username'], ['password', 'Password', 'password', 'current-password']], 'Sign in', html`${btn('Use a passkey', { i: 'fingerprint-pattern', do: 'key' })}${btn('Forgot password', { k: 'g', do: 'forgot' })}`),
        ),
        {
            in: async (x) => done(await post('/auth/sign-in', { ...x, cookie: true })),
            key: async () => done(await passkey({})),
            forgot: () => ask('Forgot password', [{ name: 'email', label: 'Email', type: 'email' }], 'Send a link', (x) => post('/auth/reset', x)).then((r) => r && toast('Sent')),
        },
    );
}

/* overview */
const FINDING = { open: 'Open to everyone', personal_open: 'Personal data is open to everyone', slow: 'Slow', no_backup: 'No backup yet', no_mfa: 'No second factor' };
const findings = (l) =>
    grid(
        [
            { h: 'Finding', m: 't', v: (r) => st(FINDING[r.kind], r.level === 'danger' ? 'bad' : 'attn') },
            { h: 'Where', m: 's', v: (r) => mono(r.at + (r.action ? `, ${r.action}` : '')) },
            { h: '', r: true, m: 'e', v: (r) => (r.kind === 'slow' ? `${num(r.ms)} ms` : '') },
        ],
        l,
        { none: none('No findings'), href: (r) => (r.kind === 'open' || r.kind === 'personal_open' ? (r.kind === 'open' && r.at.startsWith('channels.') ? `#channels/${enc(r.at.slice(9))}` : `#rules/${r.at.split('.')[0]}`) : r.kind === 'no_backup' ? '#backups' : r.kind === 'no_mfa' ? '#team' : `#logs?search=${enc(r.at)}`) },
    );
const HOUR = 36e5;
screens.overview = async () => {
    const [o, a, log] = await Promise.all([get('/admin/overview'), get('/admin/advisor'), get('/admin/audit', { limit: 12 })]);
    await withNames(log.data, 'actor');
    const first = Math.floor(Date.now() / HOUR) - 23;
    const hours = [...Array(24).keys()].map((k) => {
        const at = (first + k) * HOUR;
        return o.hours.find((h) => Date.parse(h.at) === at) || { at, requests: 0, errors: 0 };
    });
    const link = (to, n, what, c) => html`<a href="#${to}" class="${c}" aria-label="${what}: ${n}">${n}</a>`;
    setCounts(o.tables);
    return {
        title: 'Today',
        main: html`<div class="panes">${pane(8, 'Requests', html`<div class="pad">${o.hours.length ? bars(hours, [{ name: 'failed', c: 'bad', v: (r) => r.errors }, { name: 'ok', c: 'blue', v: (r) => r.requests - r.errors }], (r) => new Date(r.at).toTimeString().slice(0, 5)) : none('No requests yet')}</div>`, html`<span class="faint">${num(o.requests.count)}</span>`)}${pane(
            4,
            'Server',
            kv([
                ['Database', o.database],
                ['Version', o.version],
                ['Running since', when(o.started_at)],
                ['Average', `${Math.round(o.requests.ms * 10) / 10} ms`],
                ['Failed', link('logs?status=broken', num(o.requests.errors), 'Failed requests', o.requests.errors ? 'bad' : '')],
                ['Failed jobs', link('jobs?status=failed', num(o.failed_jobs), 'Failed jobs', o.failed_jobs ? 'bad' : '')],
                ['Backup', o.backup ? when(o.backup.at) : link('backups', 'None', 'Backup', 'attn')],
            ]),
        )}${pane(6, 'Needs you', findings(a.data.slice(0, 8)))}${pane(6, 'Latest', grid([0, 1, 3, 2].map((k) => auditCols[k]), log.data))}</div>`,
    };
};
screens.advisor = async () => ({ title: 'Advisor', main: findings((await get('/admin/advisor')).data) });

/* tables */
const KINDS = ['text', 'email', 'url', 'int', 'float', 'decimal', 'bool', 'datetime', 'date', 'time', 'choice', 'choices', 'link', 'point', 'files', 'json', 'markdown', 'uuid', 'vector'];
const KICON = { text: 'text', email: 'at-sign', url: 'link', int: 'hash', float: 'hash', decimal: 'hash', bool: 'toggle-left', datetime: 'calendar', date: 'calendar', choice: 'list', choices: 'list', link: 'waypoints', point: 'map-pin', files: 'image', json: 'braces', time: 'clock', markdown: 'scroll-text', uuid: 'fingerprint-pattern', vector: 'chart-no-axes-column' };
const newTable = () =>
    ask('New table', [{ name: 'name', label: 'Name', ph: 'visits' }], 'Create', async ({ name }) => {
        if (schema().tables[name]) throw { message: '', fields: { name: 'already exists' } };
        await edit((s) => (s.tables[name] = { fields: { title: { type: 'text' } } }), null, { [name]: 'name' });
        go(`fields/${name}`);
    });
screens.tables = async () => {
    const o = await get('/admin/overview');
    setCounts(o.tables);
    const rows = Object.entries(schema().tables);
    const views = Object.entries(schema().views);
    const mark = (n) => !project.schema.tables[n] && tag('New', 'b');
    const fresh = (n) => {
        const live = project.schema.views[n];
        if (!live) return tag('New', 'b');
        return JSON.stringify(live) !== JSON.stringify(schema().views[n]) && tag('Changed', 'b');
    };
    return {
        title: 'Tables',
        acts: [can('developer') && btn('New view', { i: 'eye', do: 'newView' }), can('developer') && btn('New table', { i: 'plus', k: 'p', do: 'new' })],
        on: { new: newTable, newView: () => newView() },
        main: html`${grid(
            [
                { h: 'Name', m: 't', v: ([n]) => html`${n} ${mark(n)}` },
                { h: 'Records', r: true, m: 'e', v: ([n]) => num(project.counts[n]) },
                { h: 'Fields', r: true, v: ([, t]) => Object.keys(t.fields).length },
                ...['read', 'create', 'update', 'delete'].map((a) => ({ h: a[0].toUpperCase() + a.slice(1), v: ([, t]) => (t.rules?.[a] ? mono(t.rules[a]) : html`<span class="faint">Closed</span>`) })),
                { h: '', m: 's', v: ([, t]) => t.note },
            ],
            rows,
            { href: ([n]) => (project.schema.tables[n] ? `#data/${enc(n)}` : `#fields/${enc(n)}`) },
        )}${views.length > 0 && html`${sec('Views')}${grid(
            [
                { h: 'Name', m: 't', v: ([n]) => html`${n} ${fresh(n)}` },
                { h: 'Fields', r: true, v: ([, v]) => Object.keys(v.fields || {}).length + 1 },
                { h: 'Query', v: ([, v]) => mono(v.sql.replace(/\s+/g, ' ').trim()) },
                { h: '', m: 's', v: ([, v]) => v.note },
            ],
            views,
            { href: ([n]) => `#view/${enc(n)}` },
        )}`}`,
    };
};
/* views: read like a table, written by nobody */
const VIEW_KINDS = ['text', 'markdown', 'email', 'url', 'uuid', 'int', 'float', 'decimal', 'bool', 'datetime', 'date', 'time', 'json'];
const NAME = /^[a-z][a-z0-9_]{0,27}$/;
/** A field a line: `name type`, and the digits after the point of a decimal. */
const fieldLines = (fields = {}) => Object.entries(fields).map(([n, f]) => [n, f.type, f.scale].filter((x) => x !== undefined && x !== null).join(' ')).join('\n');
const viewForm = (name, v = {}) => [
    { name: 'name', label: 'Name', value: name, ph: 'totals' },
    { name: 'sql', label: 'SQL', type: 'area', rows: 10, value: v.sql?.trim(), ph: 'select id, title from visits' },
    { name: 'fields', label: 'Fields', type: 'area', rows: 6, value: v.lines ?? fieldLines(v.fields), ph: 'title text\nprice decimal 2' },
    { name: 'note', label: 'Description', value: v.note },
];
function toView(v, old = {}) {
    const bad = (k, m) => ({ message: '', fields: { [k]: m } });
    if (!v.sql.trim()) throw bad('sql', 'is required');
    const fields = {};
    for (const line of v.fields.split('\n').map((x) => x.trim()).filter(Boolean)) {
        const [n, type, scale, more] = line.split(/\s+/);
        if (n === 'id') throw bad('fields', 'id is always there, leave it out');
        if (!NAME.test(n) || more !== undefined) throw bad('fields', `write a name and a type: ${line}`);
        if (!VIEW_KINDS.includes(type)) throw bad('fields', `${n} takes one of ${VIEW_KINDS.join(', ')}`);
        if (Object.hasOwn(fields, n)) throw bad('fields', `${n} is written twice`);
        if (scale !== undefined && (type !== 'decimal' || !/^\d$/.test(scale))) throw bad('fields', `only a decimal takes digits after the point, 0 to 9: ${line}`);
        const note = old.fields?.[n]?.note;
        fields[n] = { type, ...(scale !== undefined && { scale: Number(scale) }), ...(note && { note }) };
    }
    return { sql: v.sql.trim(), fields, ...(v.note.trim() && { note: v.note.trim() }) };
}
/** Puts the view into the change set once the database has tried it, so that its errors stand under their field. */
async function saveView(old, v) {
    const name = v.name.trim();
    if (!NAME.test(name)) throw { message: '', fields: { name: 'is up to 28 small letters, digits and _' } };
    const { views, tables } = schema();
    if (name !== old && (views[name] || tables[name])) throw { message: '', fields: { name: 'already exists' } };
    const next = toView(v, views[old]);
    const put = (s) => {
        if (old) delete s.views[old];
        s.views[name] = next;
    };
    const draft = structuredClone(schema());
    put(draft);
    // Without a change set, the renames are those of the last one.
    const renames = project.change ? { rename_table: project.renames.table, rename_field: project.renames.field } : {};
    const tried = await post('/admin/schema/check', { schema: draft, ...renames });
    const wrong = tried.error?.split(`view ${name}: `)[1];
    if (wrong) throw { message: '', fields: { [wrong.startsWith('the query gives no column') ? 'fields' : 'sql']: wrong } };
    const at = { [`views.${name}`]: 'name', [`views.${name}.sql`]: 'sql', ...Object.fromEntries(Object.keys(next.fields).map((f) => [`views.${name}.${f}`, 'fields'])) };
    const fields = Object.fromEntries(tried.problems.filter((p) => at[p.at]).map((p) => [at[p.at], p.problem]));
    if (Object.keys(fields).length) throw { message: '', fields };
    await edit(put);
    if (tried.error) toast(tried.error, true);
    else if (!tried.problems.length) toast('Saved in the change set');
    return name;
}
/** A column named like a field of one kind of value is of that kind; SQLite answers a decimal as whole units. */
const likely = (name, values) => {
    const found = new Set(Object.values(schema().tables).map((t) => t.fields[name]).filter(Boolean).map((f) => (f.type === 'link' ? 'uuid' : f.type === 'choice' ? 'text' : f.type === 'decimal' ? `decimal ${f.scale ?? 2}` : f.type)));
    const [only] = found;
    return found.size === 1 && VIEW_KINDS.includes(only.split(' ')[0]) ? only : looks(values);
};
const newView = (start = {}) => ask('New view', viewForm('', start), 'Create', (v) => saveView('', v)).then((name) => name && go(`view/${enc(name)}/query`));
/** The type a column of an answer looks like. */
const looks = (values) => {
    const v = values.find((x) => x !== null && x !== undefined);
    if (typeof v === 'boolean') return 'bool';
    if (typeof v === 'number') return values.every((x) => x === null || Number.isInteger(x)) ? 'int' : 'float';
    if (typeof v === 'object' && v) return 'json';
    if (/^[0-9a-f]{8}-[0-9a-f-]{27}$/.test(v)) return 'uuid';
    if (/^\d{4}-\d\d-\d\dT/.test(v)) return 'datetime';
    return /^\d{4}-\d\d-\d\d$/.test(v) ? 'date' : 'text';
};
screens.view = async ([n, tab], q) => {
    const def = schema().views[n];
    if (!def) return { title: n, sec: 'data', back: 'tables', main: none('No such view') };
    const base = `view/${enc(n)}`;
    const live = project.schema.views[n];
    const tabs = [['Records', base, tab !== 'query'], ['Query', `${base}/query`, tab === 'query']];
    const head = { title: n, sec: 'data', at: base, tabs, back: 'tables' };
    if (tab === 'query') {
        if (!can('developer')) return { ...head, main: code(def.sql.trim(), 'sql') };
        const on = {
            save: async (v) => go(`view/${enc(await saveView(n, v))}/query`),
            drop: () => sure(`Delete ${n}`, 'Delete', () => edit((s) => delete s.views[n])).then((ok) => ok && go('tables')),
        };
        return { ...head, on, main: editor(viewForm(n, def), 'Save', { extra: html`${btn('Delete', { k: 'd', do: 'drop' })}<span class="sp"></span>` }) };
    }
    if (!live) return { ...head, main: none('Records come after the change is applied') };
    const fields = { id: { type: 'text' }, ...live.fields };
    const headers = q.as ? { 'x-velesdb-as': q.as } : {};
    const args = { filter: q.filter, search: q.search, sort: q.sort, after: q.after, before: q.before, limit: 50, count: 'about' };
    const keep = { filter: q.filter, search: q.search, sort: q.sort, as: q.as, after: q.after, before: q.before };
    let page = { data: [] };
    let row;
    let wrong = '';
    try {
        page = await api('GET', `/api/${enc(n)}${query(args)}`, undefined, headers);
        if (q.row) row = await api('GET', `/api/${enc(n)}/${enc(q.row)}`, undefined, headers);
    } catch (e) {
        if (![400, 403, 404].includes(e.status)) throw e;
        wrong = e.message;
    }
    const sorted = q.sort || 'id';
    const top = Object.keys(live.fields || {})[0] || 'id';
    // The id of a view may be any text, not only one of ours.
    const value = (f, v, name) => (name === 'id' && !/^[0-9a-f-]{36}$/.test(v) ? v : cell(f, v, name));
    const cols = Object.entries(fields).map(([name, f]) => ({
        h: name, sort: f.type === 'json' ? '' : name, r: RIGHT.includes(f.type), sorted: sorted === name ? 'asc' : sorted === `-${name}` ? 'desc' : '', m: name === top ? 't' : name === 'id' ? '' : 's', v: (r) => value(f, r[name], name),
    }));
    const asName = q.as && (q.as === 'visitor' ? 'visitor' : await person(q.as));
    return {
        ...head,
        detail: !!row,
        back: row ? base + query(keep) : 'tables',
        w: 380,
        side: row && html`${sec(mono(row.id), ib('x', 'Close', { href: `#${base}${query(keep)}` }))}${kv(Object.entries(fields).map(([name, f]) => [name, value(f, row[name], name)]))}`,
        on: {
            filter: (v) => turnTo({ ...v, after: '', before: '', row: '' }),
            sort: (el) => turnTo({ sort: sorted === el.dataset.v ? `-${el.dataset.v}` : el.dataset.v, after: '', before: '', row: '' }),
            next: () => turnTo({ after: page.next, before: '', row: '' }),
            prev: () => turnTo({ before: page.prev, after: '', row: '' }),
            as: () =>
                ask('See as', [{ name: 'as', label: me.personal ? 'Email of a person, or visitor' : 'Id of a person, or visitor', value: 'visitor' }], 'Show', async (v) => {
                    if (v.as === '' || v.as === 'visitor' || !me.personal) return turnTo({ as: v.as, after: '', before: '', row: '' });
                    const l = await get('/admin/people', { filter: `email == ${JSON.stringify(v.as.toLowerCase())}` });
                    if (!l.data[0]) throw { message: '', fields: { as: 'is not known' } };
                    turnTo({ as: l.data[0].id, after: '', before: '', row: '' });
                }),
            unas: () => turnTo({ as: '', after: '', before: '', row: '' }),
        },
        bar: html`<form data-form="filter" class="expr ${wrong ? 'wrong' : ''}">${icon('list-filter')}<input name="filter" aria-label="Filter" value="${q.filter}" placeholder='id != null' spellcheck="false"></form><form data-form="filter" class="in" style="width:170px;flex:none">${icon('search')}<input name="search" aria-label="Search" placeholder="Search" value="${q.search}"></form>${btn(q.as ? `As ${asName}` : 'As admin', { i: 'eye', k: q.as ? 'a' : '', do: q.as ? 'unas' : 'as' })}`,
        note: wrong && html`<div class="note bad page">${icon('circle-alert')}<span>${wrong}</span></div>`,
        main: grid(cols, page.data, { cells: true, id: (r) => r.id, at: q.row, href: (r) => `#${base}${query({ ...keep, row: r.id })}`, none: wrong ? html`` : none(q.filter || q.search ? 'No records match' : q.as ? `${asName} sees no records` : 'No records') }),
        foot: html`<span>${page.count_exact === false ? 'over ' : ''}${many(page.count, 'record')}</span><span class="sp"></span>${page.prev && btn('Previous', { do: 'prev' })}${page.next && btn('Next', { do: 'next' })}`,
    };
};
/* diagram */
const BOX = { w: 200, head: 28, row: 21, gap: 90, tall: 900 };
/**
 * A table stands right of the tables it links to, and a column that grows too tall goes on in the next one.
 * No line goes under a box: a link over more than one column runs between the columns and along a lane above them.
 */
const arrange = (tables) => {
    const names = Object.keys(tables);
    const links = names.flatMap((t) => Object.values(tables[t].fields).flatMap((f, row) => (f.to && Object.hasOwn(tables, f.to) ? [{ from: t, to: f.to, row }] : [])));
    const depths = new Map();
    const depth = (t, path = new Set()) => {
        if (depths.has(t)) return depths.get(t);
        if (path.has(t)) return -1;
        path.add(t);
        const d = Math.max(0, ...links.filter((l) => l.from === t && l.to !== t).map((l) => depth(l.to, path) + 1));
        path.delete(t);
        depths.set(t, d);
        return d;
    };
    for (const t of names) depth(t);
    // Without a prototype: a table may be named `constructor`.
    const at = Object.create(null);
    let col = 0;
    for (const d of [...new Set(depths.values())].sort((a, b) => a - b)) {
        // Level with the tables it links to, so that fewer lines cross.
        const near = (t) => {
            const l = links.filter((l) => l.from === t && at[l.to]);
            return l.length ? l.reduce((a, l) => a + at[l.to].y, 0) / l.length : 1e9;
        };
        let y = 0;
        for (const t of names.filter((t) => depths.get(t) === d).sort((a, b) => near(a) - near(b))) {
            const h = BOX.head + Math.max(1, Object.keys(tables[t].fields).length) * BOX.row + 5;
            if (y && y + h > BOX.tall) [col, y] = [col + 1, 0];
            at[t] = { col, y, h };
            y += h + 24;
        }
        col += 1;
    }
    const far = (l) => Math.abs(at[l.from].col - at[l.to].col) > 1;
    // One lane for all the links to a table.
    const lanes = [...new Set(links.filter(far).map((l) => l.to))];
    const top = 24 + lanes.length * 10;
    // Each lane has its own way up and down, and those from the left of a gap never reach those from the right.
    const off = (k) => 10 + k * 8;
    const gap = Math.max(BOX.gap, 2 * off(lanes.length - 1) + 10);
    for (const b of Object.values(at)) Object.assign(b, { x: 24 + b.col * (BOX.w + gap), y: b.y + top });
    const lines = links.map((l) => {
        const [a, b] = [at[l.from], at[l.to]];
        const [y1, y2] = [a.y + BOX.head + (l.row + 0.5) * BOX.row, b.y + BOX.head / 2];
        // Each end leaves by the side that faces the other box. In one column both turn right.
        const [x1, s1] = b.x < a.x ? [a.x, -1] : [a.x + BOX.w, 1];
        const [x2, s2] = b.x > a.x ? [b.x, -1] : [b.x + BOX.w, 1];
        const k = lanes.indexOf(l.to);
        const d = far(l)
            ? `M${x1} ${y1}H${x1 + s1 * off(k)}V${12 + k * 10}H${x2 + s2 * off(k)}V${y2}H${x2}`
            : `M${x1} ${y1}C${x1 + s1 * 45} ${y1} ${x2 + s2 * 45} ${y2} ${x2} ${y2}`;
        return { ...l, x: x1, y: y1, d };
    });
    const max = (f) => Math.max(0, ...Object.values(at).map(f));
    return { at, lines, width: max((a) => a.x + BOX.w) + 50, height: max((a) => a.y + a.h) + 24 };
};
screens.diagram = async () => {
    const tables = schema().tables;
    const { at, lines, width, height } = arrange(tables);
    const box = ([t, def]) => html`<a href="#fields/${enc(t)}" style="left:${at[t].x}px;top:${at[t].y}px;height:${at[t].h}px"><header><span class="cut">${t}</span>${!Object.hasOwn(project.schema.tables, t) && tag('New', 'b')}</header>${Object.entries(def.fields).map(([n, f]) => html`<p title="${f.to ? `${n} to ${f.to}` : n}"><span class="cut">${n}</span><span class="faint">${f.type}</span></p>`)}</a>`;
    return {
        title: 'Diagram', sec: 'data', fill: true,
        acts: [can('developer') && btn('New table', { i: 'plus', k: 'p', do: 'new' })],
        on: { new: newTable },
        main: html`<div class="erd" style="width:${width}px;height:${height}px"><svg width="${width}" height="${height}" aria-hidden="true">${lines.map((l) => html`<path d="${l.d}"/><circle cx="${l.x}" cy="${l.y}" r="2.5"/>`)}</svg>${Object.entries(tables).map(box)}</div>`,
        foot: html`<span>${many(Object.keys(tables).length, 'table')}, ${many(lines.length, 'link')}</span>`,
    };
};

const tabs = (t, at, q = {}) => [['Records', `data/${enc(t)}`, 'data'], ['Fields', `fields/${enc(t)}`, 'fields'], ['Access', `rules/${enc(t)}`, 'rules'], ['API', `api/${enc(t)}${query({ filter: q.filter, search: q.search, sort: q.sort })}`, 'api']].map((x) => [x[0], x[1], x[2] === at]);

/* records */
const yes = () => html`<span role="img" aria-label="Yes">${icon('check')}</span>`;
const veil = () => html`<span class="faint">Hidden</span>`;
const cell = (f, v, name, known) => {
    if (closed(f)) return veil();
    if (v === null || v === undefined) return html`<span class="faint">null</span>`;
    switch (f?.type) {
        case 'bool':
            return v ? yes() : '';
        case 'datetime':
            return when(v);
        case 'time':
            return v.replace(/:00$/, '');
        case 'uuid':
            return mono(`${v.slice(0, 8)}…${v.slice(-4)}`);
        case 'point':
            return mono(`${v.coordinates[1].toFixed(4)}, ${v.coordinates[0].toFixed(4)}`);
        case 'choice':
            return tag(v);
        case 'choices':
            return v.map((x) => tag(x));
        case 'files':
            return v.length ? html`${icon('image')} ${v.length}` : '';
        case 'json':
            return mono(JSON.stringify(v));
        case 'vector':
            return mono(`[${v.slice(0, 3).join(', ')}${v.length > 3 ? ', …' : ''}]`);
        case 'link':
            return html`<a class="link ${known?.(v) ? '' : 'mono'}" href="#data/${enc(f.to)}/${enc(v)}">${known?.(v) || `${v.slice(0, 8)}…${v.slice(-4)}`}</a>`;
        case 'text':
            return name === 'id' ? mono(`${v.slice(0, 8)}…${v.slice(-4)}`) : v;
        default:
            return v;
    }
};
const HIDDEN = Symbol();
const made = (f) => f.computed || f.auto;
const seen = (f, v) => (closed(f) ? HIDDEN : v);
const RIGHT = ['int', 'float', 'decimal'];
const allFields = (t) => ({ id: { type: 'text' }, ...t.fields, created_at: { type: 'datetime' }, updated_at: { type: 'datetime' } });
const picked = new Map();
const person = async (id) => (await label('users', [id]))(id) || id;
const linked = async (t, rows, headers) => {
    const l = Object.entries(t.fields).filter(([, f]) => f.type === 'link');
    const known = {};
    for (const to of new Set(l.map(([, f]) => f.to))) known[to] = await label(to, l.filter(([, f]) => f.to === to).flatMap(([n]) => rows.map((r) => r[n])).filter(Boolean), headers);
    return known;
};
const here = (t) => {
    const d = new Date(t);
    return new Date(d - d.getTimezoneOffset() * 6e4).toISOString().slice(0, 19).replace(/:00$/, '');
};
const field = (n, f, v, known, files) => {
    const base = { name: n, label: n };
    if (v === HIDDEN) return { ...base, off: true };
    if (made(f)) return { ...base, off: v === null || v === undefined ? 'null' : f.type === 'datetime' ? here(v).replace('T', ' ') : String(v) };
    if (f.type === 'bool') return f.required ? { ...base, type: 'bool', value: v } : { ...base, type: 'select', options: [['', ''], ['true', 'true'], ['false', 'false']], value: v ?? '' };
    if (f.type === 'choice') return { ...base, type: 'select', options: [...new Set([...(f.required ? [] : ['']), ...f.choices, v ?? f.choices[0]])], value: v };
    if (f.type === 'vector') return { ...base, type: 'area', value: v ? JSON.stringify(v) : '', ph: `[${f.dimensions} numbers]` };
    if (f.type === 'json') return { ...base, type: 'area', value: v === null || v === undefined ? '' : JSON.stringify(v, null, 2) };
    if (f.type === 'choices' && f.choices?.length) return { ...base, type: 'many', options: f.choices, value: f.choices.filter((x) => v?.includes(x)).join(', ') };
    if (f.type === 'choices' || f.type === 'files') return { ...base, value: (v || []).join(', '), type: f.type === 'files' ? 'files' : 'text', files };
    if (f.type === 'link') return { ...base, value: v, to: f.to, about: known?.[f.to]?.(v), ph: f.to };
    if (f.type === 'datetime') return { ...base, type: 'datetime-local', step: 1, value: Number.isNaN(Date.parse(v)) ? '' : here(v) };
    if (f.type === 'point') return { ...base, value: v ? v.coordinates.toReversed().join(', ') : '', ph: 'latitude, longitude' };
    if (f.type === 'markdown') return { ...base, type: 'area', rows: 10, value: v };
    if (f.type === 'time') return { ...base, type: 'time', step: 1, value: v };
    if (f.type === 'text' && /\n|.{61}/.test(v || '')) return { ...base, type: 'area', value: v };
    return { ...base, type: f.type === 'date' ? 'date' : f.type === 'email' ? 'email' : 'text', value: v, };
};
const parse = (f, v) => {
    if (typeof v === 'boolean') return v;
    if (v === '') return f.type === 'choices' || f.type === 'files' ? [] : null;
    if (f.type === 'int' && /^-?\d+$/.test(v) && !Number.isSafeInteger(Number(v))) throw { message: '', fields: { [f.name]: 'is too large for a browser, set it through the API' } };
    if (f.type === 'int' || f.type === 'float') return Number.isNaN(Number(v)) ? v : Number(v);
    if (f.type === 'bool') return v === 'true';
    if (f.type === 'choices' || f.type === 'files') return v.split(',').map((x) => x.trim()).filter(Boolean);
    if (f.type === 'point') return v.split(',').map(Number).reverse();
    if (f.type === 'datetime' && /T\d\d:\d\d(:\d\d)?$/.test(v)) return new Date(v).toISOString();
    if (f.type === 'json' || f.type === 'vector') {
        try {
            return JSON.parse(v);
        } catch {
            throw { message: '', fields: { [f.name]: f.type === 'json' ? 'must be JSON' : 'must be a list like [0.1, 0.2]' } };
        }
    }
    return v;
};
const values = (t, form, old) => {
    const row = {};
    const lf = (s) => String(s).replace(/\r\n?/g, '\n');
    for (const [n, f] of Object.entries(t.fields)) {
        if (!(n in form) || (old && closed(f))) continue;
        if (old && lf(form[n]) === lf(field(n, f, old[n]).value ?? '')) continue;
        const v = parse({ ...f, name: n }, typeof form[n] === 'string' ? lf(form[n]) : form[n]);
        if (JSON.stringify(v) !== JSON.stringify(old ? (old[n] ?? null) : null) && !(v !== null && !old && Array.isArray(v) && !v.length)) row[n] = v;
    }
    return row;
};
const csvCell = (v) => {
    let s = v === null || v === undefined ? '' : typeof v === 'object' ? JSON.stringify(v) : String(v);
    // A spreadsheet runs such a text as a formula, and in Europe it also cuts cells at `;`, inside quotes too.
    // The import takes the marks away again.
    if (Number.isNaN(Number(s))) s = s.replace(/(^|[;\t\r\n])("*)(?='*[=+@-])/g, "$1$2'");
    return /[",;\t\r\n]/.test(s) ? `"${s.replace(/"/g, '""')}"` : s;
};
/** Excel in most of Europe writes `;` between cells and a comma in numbers. */
const separator = (src) => {
    const head = src.split('\n', 1)[0].replace(/"[^"]*"/g, '');
    return [',', ';', '\t'].map((s) => [head.split(s).length, s]).sort((a, b) => b[0] - a[0])[0][1];
};
/** A number of a file as it was written: `Number` would round a long one. */
class Exact {
    constructor(s) {
        this.s = s;
    }
    toString() {
        return this.s;
    }
    toJSON() {
        return JSON.rawJSON ? JSON.rawJSON(this.s) : this.s;
    }
}
const written = (_, v, c) => (typeof v === 'number' && c?.source && c.source !== String(v) ? new Exact(c.source) : v);
// Told by the digits: `Number` makes a whole number of 9007199254740991.1.
const whole = (s) => {
    const m = /^[+-]?\d+(?:\.(\d*?)0*)?(?:e([+-]?\d+))?$/i.exec(s);
    return !!m && (m[1] || '').length <= Number(m[2] || 0) && Number.isSafeInteger(Number(s));
};
const typedCell = (f, s, comma, sheet) => {
    if (s === '') return null;
    s = s.replace(/(^|[;\t\r\n])("*)'(?='*[=+@-])/g, '$1$2');
    const t = f?.type;
    if (sheet && /^\d+(\.\d+)?$/.test(s) && ['date', 'datetime', 'time'].includes(t)) {
        // Excel counts days from 1900 or 1904 and keeps no time zone.
        const d = new Date(Math.round((Number(s) - sheet) * 86400) * 1000).toISOString();
        return t === 'date' ? d.slice(0, 10) : t === 'time' ? d.slice(11, 19) : new Date(d.slice(0, 19)).toISOString();
    }
    if (sheet && t === 'decimal' && Math.abs(Number(s) - Number(Number(s).toFixed(f.scale ?? 2))) < 1e-9) return Number(s).toFixed(f.scale ?? 2);
    if (RIGHT.includes(t)) {
        const n = comma && /^-?[\d. ]*,\d+$/.test(s) ? s.replace(/[. ]/g, '').replace(',', '.') : s;
        if (t === 'int') return whole(n.trim()) ? Number(n) : /^-?[1-9]\d*$/.test(n) ? new Exact(n) : n;
        return t === 'float' && n.trim() && !Number.isNaN(Number(n)) ? Number(n) : n;
    }
    if (t === 'bool') return { true: true, false: false }[s.toLowerCase()] ?? s;
    if (t === 'point' && /^\s*-?[\d.]+\s*,\s*-?[\d.]+\s*$/.test(s)) return s.split(',').map(Number).reverse();
    if (!['json', 'choices', 'files', 'point', 'vector'].includes(t)) return s;
    try {
        return JSON.parse(s);
    } catch {
        return t === 'choices' || t === 'files' ? s.split(/[,;]/).map((x) => x.trim()).filter(Boolean) : s;
    }
};
function parseCsv(src, sep) {
    const rows = [];
    let row = [];
    let c = '';
    let q = false;
    for (let k = 0; k < src.length; k++) {
        const x = src[k];
        if (q && x === '"' && src[k + 1] === '"') (c += '"'), k++;
        else if (x === '"') q = q ? false : c === '' ? true : ((c += x), false);
        else if (x === sep && !q) row.push(c), (c = '');
        else if (x === '\n' && !q) row.push(c.replace(/\r$/, '')), rows.push(row), (row = []), (c = '');
        else c += x;
    }
    if (q) throw { message: '', fields: { file: 'has a quote that never closes' } };
    if (c || row.length) row.push(c), rows.push(row);
    return rows.filter((r) => r.length > 1 || r[0]);
}
/** The first sheet of an Excel file as rows of texts. */
async function readXlsx(file) {
    const b = new DataView(await file.arrayBuffer());
    let e = b.byteLength - 22;
    while (e >= 0 && b.getUint32(e, true) !== 0x06054b50) e--;
    const parts = new Map();
    for (let n = e < 0 ? 0 : b.getUint16(e + 10, true), k = n && b.getUint32(e + 16, true); n > 0; n--) {
        const len = b.getUint16(k + 28, true);
        parts.set(new TextDecoder().decode(new Uint8Array(b.buffer, k + 46, len)), { packed: b.getUint16(k + 10, true) === 8, size: b.getUint32(k + 20, true), at: b.getUint32(k + 42, true) });
        k += 46 + len + b.getUint16(k + 30, true) + b.getUint16(k + 32, true);
    }
    const all = (x, name) => [...(x?.getElementsByTagNameNS('*', name) || [])];
    const xml = async (name) => {
        const p = parts.get(name);
        if (!p) return null;
        const from = p.at + 30 + b.getUint16(p.at + 26, true) + b.getUint16(p.at + 28, true);
        const s = new Blob([new Uint8Array(b.buffer, from, p.size)]).stream();
        return new DOMParser().parseFromString(await new Response(p.packed ? s.pipeThrough(new DecompressionStream('deflate-raw')) : s).text(), 'application/xml');
    };
    const book = await xml('xl/workbook.xml');
    const sheet = all(book, 'sheet')[0];
    const id = sheet && [...sheet.attributes].find((a) => a.localName === 'id' && a.prefix)?.value;
    const path = all(await xml('xl/_rels/workbook.xml.rels'), 'Relationship').find((r) => r.getAttribute('Id') === id)?.getAttribute('Target');
    const main = path && (await xml(path.startsWith('/') ? path.slice(1) : `xl/${path}`));
    if (!main) throw { message: 'The file is not an Excel workbook', fields: {} };
    const text = (x) => all(x, 't').filter((t) => t.parentNode.localName !== 'rPh').map((t) => t.textContent).join('');
    const shared = all(await xml('xl/sharedStrings.xml'), 'si').map(text);
    const rows = all(main, 'row').map((r) => {
        const row = [];
        for (const c of all(r, 'c')) {
            const at = [...(c.getAttribute('r') || '').replace(/\d+$/, '')].reduce((n, x) => n * 26 + x.charCodeAt(0) - 64, 0) - 1;
            const v = all(c, 'v')[0]?.textContent ?? '';
            const t = c.getAttribute('t');
            if (t === 'e') throw { message: '', fields: { file: `has an error in cell ${c.getAttribute('r')}: ${v}` } };
            row[at < 0 ? row.length : at] = t === 's' ? shared[v] : t === 'inlineStr' ? text(c) : t === 'b' ? (v === '1' ? 'true' : 'false') : v;
        }
        return Array.from(row, (x) => x ?? '');
    }).filter((r) => r.some(Boolean));
    // Day 0 of the workbook, in days before 1970.
    rows.epoch = ['1', 'true'].includes(all(book, 'workbookPr')[0]?.getAttribute('date1904')) ? 24107 : 25569;
    return rows;
}
/** Columns and rows of a file, and what turns a cell into a value of a field. */
async function readTable(file) {
    const bad = (m) => ({ message: '', fields: { file: m } });
    const as = (rows, cell) => ({ names: rows[0]?.map((n) => String(n).trim()) || [], rows: rows.slice(1), cell });
    if (/\.xlsx$/i.test(file.name)) {
        const rows = await readXlsx(file);
        return as(rows, (f, s) => typedCell(f, s, false, rows.epoch));
    }
    const text = (await file.text()).replace(/^\ufeff/, '');
    if (!/\.(geo)?json$/i.test(file.name)) {
        const sep = separator(text);
        return as(parseCsv(text, sep), (f, s) => typedCell(f, s, sep !== ','));
    }
    let l;
    try {
        l = JSON.parse(text, written);
    } catch {
        throw bad('is not JSON');
    }
    if (l?.type === 'FeatureCollection') {
        const list = l.features || [];
        const taken = list.some((f) => f.id !== undefined) ? /^(properties\.)*(id|geometry)$/ : /^(properties\.)*geometry$/;
        const own = (f) => Object.fromEntries(Object.entries(f.properties ?? {}).map(([n, v]) => [taken.test(n) ? `properties.${n}` : n, v]));
        l = list.map((f) => ({ ...(f.id === undefined ? {} : { id: f.id }), ...own(f), geometry: f.geometry }));
    }
    if (!Array.isArray(l) || l.some((r) => !r || typeof r !== 'object' || Array.isArray(r))) throw bad('must hold a list of objects or GeoJSON features');
    const names = [...new Set(l.flatMap(Object.keys))];
    return { names, rows: l.map((r) => names.map((n) => r[n])), cell: (f, v) => (!(v instanceof Exact) ? v : f?.type === 'decimal' && !/e/i.test(v.s) ? v.s : f?.type === 'int' && whole(v.s) ? Number(v.s) : v) };
}
const from = (t, id) => {
    const back = Object.entries(project.schema.tables).flatMap(([n, d]) => Object.entries(d.fields).filter(([, f]) => f.to === t).map(([f]) => [n, f]));
    return back.length ? html`${sec('Linked from')}${back.map(([n, f]) => html`<a class="set" href="#data/${enc(n)}?filter=${enc(`${f} == "${id}"`)}"><span>${n}</span><span class="faint">${f}</span>${icon('chevron-right')}</a>`)}` : none('No table links here');
};
screens.data = async ([t, id], q) => {
    const def = project.schema.tables[t];
    if (!def) return project.draft?.tables[t] ? (go(`fields/${enc(t)}`), null) : { title: t, sec: 'data', main: none('No such table') };
    const fields = allFields(def);
    const base = `data/${enc(t)}`;
    const keep = query({ filter: q.filter, search: q.search, sort: q.sort, as: q.as, after: q.after, before: q.before });
    const headers = q.as ? { 'x-velesdb-as': q.as } : {};
    const args = { filter: q.filter, search: q.search, sort: q.sort, after: q.after, before: q.before, limit: 50, count: 'about' };
    let page = { data: [] };
    let wrong = '';
    try {
        page = await api('GET', `/api/${enc(t)}${query(args)}`, undefined, headers);
    } catch (e) {
        if (e.status !== 400 && e.status !== 403) throw e;
        wrong = e.message;
    }
    if (!wrong && !q.filter && !q.search && !q.as && page.count_exact !== false) project.counts[t] = page.count;
    const known = await linked(def, page.data, headers);
    // A selection is what is on the screen: another page, filter or order starts a new one.
    if (picked.get('at') !== t + keep) picked.clear(), picked.set('at', t + keep), picked.set('ids', new Set());
    const check = picked.get('ids');
    const sorted = q.sort || '-created_at';
    const top = titleOf(t) || 'id';
    const under = Object.keys(def.fields).filter((n) => n !== top).slice(0, 8);
    const cols = Object.entries(fields).filter(([n]) => n !== 'updated_at').map(([n, f]) => ({
        h: n, sort: closed(f) || ['json', 'choices', 'files', 'point', 'vector'].includes(f.type) ? '' : n, r: RIGHT.includes(f.type),
        sorted: sorted === n ? 'asc' : sorted === `-${n}` ? 'desc' : '', m: n === top ? 't' : under.includes(n) ? 's' : '', small: (r) => ((r[n] ?? null) !== null || (closed(f) && n !== top) ? cell(f, r[n], n, known[f.to]) : n === top ? cell(fields.id, r.id, 'id') : ''), v: (r) => (f.hidden && !(n in r) ? '' : cell(f, r[n], n, known[f.to])),
    }));
    let side;
    const on = {
        filter: (v) => turnTo({ ...v, after: '', before: '' }),
        sort: (el) => turnTo({ sort: sorted === el.dataset.v ? `-${el.dataset.v}` : el.dataset.v, after: '', before: '' }),
        next: () => turnTo({ after: page.next, before: '' }),
        prev: () => turnTo({ before: page.prev, after: '' }),
        check: (el) => (check.has(el.dataset.v) ? check.delete(el.dataset.v) : check.add(el.dataset.v), draw()),
        checkAll: () => (page.data.every((r) => check.has(r.id)) ? check.clear() : page.data.forEach((r) => check.add(r.id)), draw()),
        uncheck: () => (check.clear(), draw()),
        dropMany: () => sure(`Delete ${check.size} records`, 'Delete', () => post('/api/batch', [...check].map((x) => ({ do: 'delete', table: t, id: x })))).then((ok) => ok && (check.clear(), toast('Deleted'), draw())),
        changeMany: () =>
            ask(`Change ${check.size} records`, [{ name: 'field', label: 'Field', type: 'select', options: Object.keys(def.fields).filter((n) => !closed(def.fields[n])) }, { name: 'value', label: 'Value' }], 'Save', (v) =>
                post('/api/batch', [...check].map((x) => ({ do: 'update', table: t, id: x, row: { [v.field]: parse({ ...def.fields[v.field], name: 'value' }, v.value) } }))),
            ).then((ok) => ok && (check.clear(), draw())),
        as: () =>
            ask('See as', [{ name: 'as', label: me.personal ? 'Email of a person, or visitor' : 'Id of a person, or visitor', value: q.as ? '' : 'visitor' }], 'Show', async (v) => {
                if (v.as === '' || v.as === 'visitor' || !me.personal) return turnTo({ as: v.as });
                const l = await get('/admin/people', { filter: `email == ${JSON.stringify(v.as.toLowerCase())}` });
                if (!l.data[0]) throw { message: '', fields: { as: 'is not known' } };
                turnTo({ as: l.data[0].id });
            }),
        unas: () => turnTo({ as: '' }),
        export: async () => {
            const n = Object.keys(fields).filter((k) => !closed(fields[k]));
            const point = n.find((k) => fields[k].type === 'point');
            const personal = n.some((k) => fields[k].personal);
            let format;
            const ok = await ask('Export', [{ name: 'format', label: 'Format', type: 'select', options: ['CSV', 'JSON', ...(point ? ['GeoJSON'] : [])] }, ...(personal ? [{ name: 'reason', label: 'Why you need personal data' }] : [])], 'Export', async (v) => {
                format = v.format;
                if (personal) await post(`/admin/export/${enc(t)}`, { reason: v.reason });
                return true;
            });
            if (!ok) return;
            const all = [];
            let after;
            do {
                const p = await api('GET', `/api/${enc(t)}${query({ filter: q.filter, search: q.search, sort: q.sort, after, limit: 1000 })}`, undefined, headers);
                all.push(...p.data);
                after = p.next;
                toast(`${num(all.length)} records`);
            } while (after);
            const only = (r) => Object.fromEntries(n.map((k) => [k, r[k]]));
            if (format === 'JSON') return save(`${t}.json`, JSON.stringify(all.map(only), null, 2) + '\n', 'application/json');
            if (format === 'GeoJSON') {
                const feature = ({ id, [point]: geometry, ...properties }) => ({ type: 'Feature', id, geometry: geometry ?? null, properties });
                return save(`${t}.geojson`, JSON.stringify({ type: 'FeatureCollection', features: all.map((r) => feature(only(r))) }) + '\n', 'application/geo+json');
            }
            save(`${t}.csv`, [n, ...all.map((r) => n.map((k) => r[k]))].map((r) => r.map(csvCell).join(',')).join('\n') + '\n', 'text/csv');
        },
        import: async () => {
            let file;
            const read = [html`<label class="field"><span>CSV, Excel, JSON or GeoJSON file</span><input type="file" name="file" accept=".csv,.tsv,.xlsx,.json,.geojson" required><span class="bad" data-bad="file"></span></label>`];
            const got = await ask('Import', read, 'Next', async (v) => {
                file = await readTable(v.file);
                if (!file.rows.length) throw { message: '', fields: { file: 'has no rows' } };
                return true;
            });
            if (!got) return;
            const into = ['id', ...Object.keys(def.fields).filter((n) => !made(def.fields[n]) && !closed(def.fields[n]))];
            const plain = (x) => x.toLowerCase().replace(/[^\p{L}\d]+/gu, '_');
            const guess = (n, k) => {
                if (n === 'geometry') return into.find((x) => def.fields[x]?.type === 'point') || '';
                // An id of another system is no id here.
                if (n === 'id' && file.rows.some((r) => r[k] && !/^[0-9a-f-]{36}$/i.test(r[k]))) return '';
                return into.find((x) => x === plain(n)) || '';
            };
            const keys = into.filter((n) => n === 'id' || def.fields[n].unique);
            const columns = file.names.map((n, k) => ({ name: `c${k}`, label: n || `Column ${k + 1}`, type: 'select', options: [['', 'Skip'], ...into.map((x) => [x, x])], value: guess(n, k) }));
            await ask(`Import ${many(file.rows.length, 'row')}`, [...columns, { name: 'key', label: 'Update records with the same', type: 'select', options: keys, value: 'id' }, { name: 'skip', label: 'Skip bad rows', type: 'bool', value: false }], 'Import', async (v) => {
                const to = file.names.map((_, k) => v[`c${k}`]);
                const twice = to.findIndex((x, k) => x && to.indexOf(x) < k);
                if (twice >= 0) throw { message: '', fields: { [`c${twice}`]: 'is taken by another column' } };
                if (!to.some(Boolean)) throw { message: 'Choose a field for a column', fields: {} };
                if (v.key !== 'id' && !to.includes(v.key)) throw { message: '', fields: { key: 'is not in the file' } };
                const rows = file.rows.map((r) => Object.fromEntries(to.map((n, k) => [n, n && r[k] !== undefined ? file.cell(fields[n], r[k]) : undefined]).filter(([n, x]) => n && x !== undefined)));
                const why = (e) => Object.entries(e.fields).map((x) => x.join(' ')).join(', ') || e.message;
                const run = async (o) => {
                    let saved = 0;
                    const errors = [];
                    for (let k = 0; k < rows.length; k += 500) {
                        const r = await post(`/admin/import/${enc(t)}`, { rows: rows.slice(k, k + 500), key: v.key, ...o }).catch((e) => {
                            if (saved) e.message = `${num(saved)} saved, then: ${e.message}`;
                            throw e;
                        });
                        saved += r.saved;
                        errors.push(...r.errors.map((e) => [k + e.row, why(e)]));
                        if (errors.length && !o.check && !o.skip_bad) break;
                    }
                    return { saved, errors };
                };
                // All rows are tried before the first is saved: a file is not left half in the table.
                if (!v.skip) {
                    const { errors } = await run({ check: true });
                    if (errors.length) throw { message: 'Nothing is saved', fields: Object.fromEntries(errors.slice(0, 5).map(([k, w]) => [`Row ${k}:`, w])) };
                }
                const { saved, errors } = await run({ skip_bad: v.skip });
                // Not after `ask`, which ends early when its window is closed. A redraw removes open dialogs, so it goes first.
                setTimeout(async () => {
                    await draw();
                    if (errors.length) show(`${num(saved)} saved, ${num(rows.length - saved)} not`, grid([{ h: 'Row', m: 's', v: (e) => num(e[0]) }, { h: 'Error', m: 't', v: (e) => e[1] }], errors.slice(0, 100)));
                    else toast(`${num(saved)} saved`);
                });
                return true;
            });
        },
        pin: () => (pin(t), draw()),
    };
    if (id === NEW) {
        side = html`${sec('New record', ib('x', 'Close', { href: `#${base}${keep}` }))}${form(Object.entries(def.fields).filter(([, f]) => !made(f)).map(([n, f]) => field(n, f, f.default)), 'Create')}`;
        on.save = async (v) => {
            const r = await post(`/api/${enc(t)}`, values(def, v));
            toast('Created');
            go(`${base}/${r.id}${keep}`);
        };
    } else if (id) {
        const r = await api('GET', `/api/${enc(t)}/${enc(id)}`, undefined, headers);
        const own = await linked(def, [r], headers);
        const known = r[titleOf(t)] || r.email;
        const info = new Map();
        if (Object.values(def.fields).some((f) => f.type === 'files')) for (const x of (await get('/admin/files', { record: id })).data) info.set(x.id, x);
        const files = Object.entries(def.fields).filter(([, f]) => f.type === 'files').flatMap(([n]) => (r[n] || []).map((x) => [n, x]));
        const view = q.view || 'fields';
        side = html`${sec(html`<span class="cut">${known || mono(id)}</span>`, ib('copy', 'Copy id', { do: 'copy', v: id }), ib('x', 'Close', { href: `#${base}${keep}` }))}<div class="tabs" style="padding:6px 6px 6px 0">${[['fields', 'Fields'], ['related', 'Related'], ...(def.options?.history ? [['history', 'History']] : []), ['json', 'JSON']].map(([k, l]) => html`<a class="${view === k ? 'on' : ''}" href="#${base}/${enc(id)}${query({ ...q, view: k })}">${l}</a>`)}</div>
${view === 'json' ? code(JSON.stringify(r, null, 2), 'json') : view === 'history' ? await versions(t, r) : view === 'related' ? html`${files.length > 0 && sec('Files')}${files.map(([n, x]) => html`<a class="set" href="/files/${enc(x)}" target="_blank" rel="noopener"><span>${info.get(x)?.name || mono(x.slice(0, 13))}</span><span class="faint">${n}</span></a>`)}${from(t, id)}` : can('developer') && !q.as ? form(Object.entries(def.fields).map(([n, f]) => field(n, f, seen(f, r[n]), own, info)), 'Save', { extra: html`${btn('Delete', { k: 'd', do: 'drop' })}<span class="sp"></span>` }) : kv(Object.entries(fields).map(([n, f]) => [n, cell(f, r[n], n, own[f.to])]))}`;
        on.save = async (v) => {
            const row = values(def, v, r);
            if (!Object.keys(row).length) return toast('No changes');
            try {
                await api('PATCH', `/api/${enc(t)}/${enc(id)}`, row, { 'if-match': `"${r.updated_at}"` });
            } catch (e) {
                if (e.code !== 'changed') throw e;
                toast('Somebody changed this record. Check it and save again', true);
                return redrawWith(Object.keys(row));
            }
            toast('Saved');
            forget();
            draw();
        };
        on.restore = back;
        on.drop = () => sure(`Delete ${known || id}`, 'Delete', () => api('DELETE', `/api/${enc(t)}/${enc(id)}`)).then((ok) => ok && (toast('Deleted'), go(base + keep)));
    }
    const asName = q.as && (q.as === 'visitor' ? 'visitor' : await person(q.as));
    return {
        title: t, sec: 'data', at: base, tabs: tabs(t, 'data', q), detail: !!id, back: id ? base + keep : 'tables', w: 380, side, on,
        acts: [can('developer') && !q.as && btn('Import', { i: 'upload', do: 'import' }), btn('Export', { i: 'download', do: 'export' }), btn(pins().includes(t) ? 'Unpin' : 'Pin', { i: 'pin', do: 'pin' }), (def.options?.trash || def.options?.history) && t !== 'users' && btn('Trash', { i: 'trash-2', href: `#trash/${enc(t)}` }), can('developer') && !q.as && t !== 'users' && btn('New', { i: 'plus', k: 'p', href: `#${base}/${NEW}${keep}` })],
        bar: check.size
            ? html`<b>${check.size} selected</b>${can('developer') && html`${btn('Change', { i: 'pencil', do: 'changeMany' })}${btn('Delete', { i: 'trash-2', k: 'd', do: 'dropMany' })}`}${btn('Cancel', { k: 'g', do: 'uncheck' })}`
            : html`<form data-form="filter" class="expr ${wrong ? 'wrong' : ''}">${icon('list-filter')}<input name="filter" aria-label="Filter" value="${q.filter}" placeholder='status == "open"' spellcheck="false"></form><form data-form="filter" class="in" style="width:170px;flex:none">${icon('search')}<input name="search" aria-label="Search" placeholder="Search" value="${q.search}"></form>${btn(q.as ? `As ${asName}` : 'As admin', { i: 'eye', k: q.as ? 'a' : '', do: q.as ? 'unas' : 'as' })}`,
        note: wrong && html`<div class="note bad page">${icon('circle-alert')}<span>${wrong}</span></div>`,
        main: grid(cols, page.data, { cells: true, check: can('developer') && check, id: (r) => r.id, at: id, href: (r) => `#${base}/${enc(r.id)}${keep}`, none: wrong ? html`` : none(q.filter || q.search ? 'No records match' : q.as ? `${asName} sees no records` : 'No records yet', can('developer') && !q.as && t !== 'users' && !q.filter && btn('New', { i: 'plus', href: `#${base}/${NEW}` })) }),
        foot: html`<span>${page.count_exact === false ? 'over ' : ''}${many(page.count, 'record')}</span><span class="sp"></span>${page.prev && btn('Previous', { do: 'prev' })}${page.next && btn('Next', { do: 'next' })}`,
    };
};

/* fields */
const back = (el) =>
    post(`/admin/history/${el.dataset.v}/restore`).then(() => (toast('Restored'), forget(), draw()), (e) => toast(Object.entries(e.fields || {}).map((x) => x.join(' ')).join(', ') || e.message, true));
const actor = (w) => (!w ? 'server' : /^[0-9a-f-]{36}$/.test(w) ? html`<a class="link" href="#people/${enc(w)}">${mono(w.slice(0, 13))}</a>` : w);
async function versions(t, r) {
    const l = (await get('/admin/history', { table: t, record: r.id })).data;
    await label('users', l.map((h) => h.who)).then((f) => l.forEach((h) => (h.name = f(h.who))));
    const fields = project.schema.tables[t].fields;
    let now = r;
    return l.length ? l.map((h) => {
        const diff = h.was ? Object.keys(fields).filter((n) => n in h.was && JSON.stringify(h.was[n]) !== JSON.stringify(now[n] ?? null)) : [];
        const after = now;
        now = { ...now, ...h.was };
        return html`${sec(html`${{ insert: 'Created', update: 'Changed', delete: 'Deleted' }[h.action]} <span class="faint">${when(h.at)} ${h.name || actor(h.who)}</span>`, h.was && diff.length > 0 && can('developer') && btn('Restore', { i: 'undo-2', k: 'g', do: 'restore', v: h.id }))}${kv(diff.map((n) => [n, closed(fields[n]) ? veil() : html`<s class="faint">${cell(fields[n], h.was[n], n)}</s> ${cell(fields[n], after[n], n)}`]))}`;
    }) : none('No versions yet');
}
screens.trash = async ([t], q) => {
    const def = project.schema.tables[t];
    if (!def) return { title: t, sec: 'data', main: none('No such table') };
    const l = await get('/admin/history', { table: t, trash: true, before: q.before });
    await label('users', l.data.map((h) => h.who)).then((f) => l.data.forEach((h) => (h.name = f(h.who))));
    const top = titleOf(t);
    return {
        title: 'Trash', sec: 'data', at: `data/${enc(t)}`, back: `data/${enc(t)}`,
        on: { restore: back, next: () => turnTo({ before: l.next }) },
        main: grid([{ h: t, m: 't', v: (h) => (top && h.was?.[top]) || mono(h.record) }, { h: 'Deleted', m: 's', v: (h) => when(h.at) }, { h: 'Who', v: (h) => h.name || actor(h.who) }, { h: '', r: true, m: 'e', v: (h) => can('developer') && btn('Restore', { i: 'undo-2', do: 'restore', v: h.id }) }], l.data, { none: none('Trash is empty') }),
        foot: l.next && html`<span class="sp"></span>${btn('Next', { do: 'next' })}`,
    };
};
const state = (t, n) => {
    const a = project.schema.tables[t]?.fields[n];
    const b = schema().tables[t]?.fields[n];
    if (!project.draft || JSON.stringify(a) === JSON.stringify(b)) return '';
    return a ? tag('Changed', 'b') : tag('New', 'b');
};
addEventListener('hashchange', () => (screens.fields.typed = null));
const toField = (v, old = {}) => {
    const f = { ...old, type: v.type };
    const set = (k, x) => (x === '' || x === null || x === undefined || x === false || (Array.isArray(x) && !x.length) ? delete f[k] : (f[k] = x));
    for (const k of ['required', 'unique', 'hidden', 'personal']) set(k, v[k]);
    for (const k of ['note', 'read', 'write', 'pattern', 'check', 'computed']) set(k, v[k]?.trim());
    set('auto', ['create', 'update'].includes(v.fill) ? v.fill : '');
    for (const k of ['min', 'max']) set(k, v[k] === '' || v[k] === undefined ? '' : Number(v[k]));
    set('scale', v.type === 'decimal' && v.scale !== '' ? Number(v.scale ?? 2) : '');
    set('dimensions', v.type === 'vector' ? Number(v.dimensions) : '');
    set('choices', ['choice', 'choices'].includes(v.type) ? (v.choices || '').split(',').map((x) => x.trim()).filter(Boolean) : []);
    set('to', v.type === 'link' ? v.to : '');
    set('on_delete', v.type === 'link' && v.on_delete !== 'block' ? v.on_delete : '');
    // Some types have no input for it: then it stays, unless the type or the way to fill the field is another now.
    if (v.default === undefined ? v.type !== old.type || v.fill : v.default === '') delete f.default;
    else if (v.default !== undefined) f.default = parse({ type: v.type, name: 'default' }, v.default);
    return f;
};
screens.fields = async ([t, n]) => {
    const def = schema().tables[t];
    if (!def) return { title: t, sec: 'data', main: none('No such table') };
    const base = `fields/${enc(t)}`;
    const o = def.options || {};
    const f = n && n !== NEW ? def.fields[n] : { type: 'text' };
    const [at, typed] = screens.fields.typed || [];
    const was = (k, v) => (at === `${t}.${n}` && k in typed ? typed[k] : v);
    const kind = was('type', f?.type);
    const on = {
        kind: (el) => ((screens.fields.typed = [`${t}.${n}`, read(el.closest('form'))]), draw()),
        save: async (v) => {
            const next = toField({ ...v, type: kind }, n === NEW ? {} : f);
            const name = v.name.trim();
            if (name !== n && def.fields[name]) throw { message: '', fields: { name: 'already exists' } };
            await edit(
                (s) => {
                    const l = Object.entries(s.tables[t].fields);
                    const k = l.findIndex(([x]) => x === n);
                    if (k < 0) l.push([name, next]);
                    else l[k] = [name, next];
                    s.tables[t].fields = Object.fromEntries(l);
                    if (n !== NEW && name !== n) for (const i of s.tables[t].indexes || []) i.fields = i.fields.map((x) => (x === n ? name : x));
                },
                n !== NEW && name !== n ? { table: t, from: n, to: name } : null,
                { [`${t}.${name}.default`]: 'default', [`${t}.${name}`]: /^[a-z][a-z0-9_]{0,27}$/.test(name) ? 'type' : 'name', [`${t}.${name}.read`]: 'read', [`${t}.${name}.write`]: 'write', [`${t}.${name}.pattern`]: 'pattern', [`${t}.${name}.check`]: 'check', [`${t}.${name}.computed`]: 'computed' },
            );
            go(base);
        },
        drop: () => sure(`Delete ${t}.${n}`, 'Delete', () => edit((s) => delete s.tables[t].fields[n])).then((ok) => ok && go(base)),
        dropTable: () => sure(`Delete ${t}`, 'Delete', () => edit((s) => delete s.tables[t])).then((ok) => ok && go('tables')),
        renameTable: () =>
            ask('Rename table', [{ name: 'name', label: 'Name', value: t }], 'Rename', async (v) => {
                if (v.name === t) return;
                if (schema().tables[v.name]) throw { message: '', fields: { name: 'already exists' } };
                await edit((s) => {
                    s.tables[v.name] = s.tables[t];
                    delete s.tables[t];
                    for (const x of Object.values(s.tables)) for (const y of Object.values(x.fields)) if (y.to === t) y.to = v.name;
                }, { from: t, to: v.name }, { [v.name]: 'name' });
                go(`fields/${enc(v.name)}`);
            }),
        index: () =>
            ask('New index', [{ name: 'fields', label: 'Fields', ph: 'customer, starts_at' }, { name: 'unique', label: 'Unique', type: 'bool' }], 'Add', (v) =>
                edit((s) => (s.tables[t].indexes ??= []).push({ fields: v.fields.split(',').map((x) => x.trim()).filter(Boolean), unique: v.unique })),
            ).then((ok) => ok && draw()),
        options: () =>
            ask('Options', [
                { name: 'search', label: 'Full-text search in', value: (o.search || []).join(', '), ph: 'title, note' },
                { name: 'trash', label: 'Keep deleted records, days', type: 'number', value: o.trash },
                { name: 'history', label: 'Keep old versions, days', type: 'number', value: o.history },
                { name: 'expire', label: 'Delete records when', value: o.expire, ph: 'status == "done" && created_at < ago("90d")' },
            ].filter((x) => t !== 'users' || x.name !== 'trash'), 'Save', (v) => {
                const next = Object.fromEntries(Object.entries({ search: list(v.search), trash: Number(v.trash) || 0, history: Number(v.history) || 0, expire: v.expire.trim() }).filter(([, x]) => (Array.isArray(x) ? x.length : x)));
                return edit((s) => (s.tables[t].options = next), null, Object.fromEntries(['search', 'trash', 'history', 'expire'].map((k) => [`${t}.options.${k}`, k])));
            }).then((ok) => ok && draw()),
        dropIndex: (el) => sure(`Delete the index on ${def.indexes[el.dataset.v].fields.join(', ')}`, 'Delete', () => edit((s) => s.tables[t].indexes.splice(el.dataset.v, 1))).then((ok) => ok && draw()),
    };
    const lim = ['text', 'markdown', 'int', 'float', 'decimal', 'choices', 'files'].includes(kind);
    const fills = [['', 'Sent by the caller'], ...(['text', 'int', 'float', 'decimal', 'bool'].includes(kind) ? [['computed', 'Computed']] : []), ...(['datetime', 'uuid'].includes(kind) ? [['create', 'Set on create']] : []), ...(kind === 'datetime' ? [['update', 'Set on every change']] : [])];
    const fill = fills.some(([k]) => k === was('fill')) ? was('fill') : f && (f.computed ? 'computed' : f.auto) || '';
    const own = !fill;
    // The choice changes which inputs there are.
    const again = (name, label, options, value) => html`<label class="field"><span>${label}</span><span class="in"><select name="${name}" data-change="kind">${options.map(([k, l]) => html`<option value="${k}" ${k === value ? html`selected` : ''}>${l}</option>`)}</select></span><span class="bad" data-bad="${name}"></span></label>`;
    const side = n && f && html`${sec(n === NEW ? 'New field' : n, ib('x', 'Close', { href: `#${base}` }))}${editor(
        [
            { name: 'name', label: 'Name', value: was('name', n === NEW ? '' : n) },
            again('type', 'Type', KINDS.map((k) => [k, k]), kind),
            ...(kind === 'link' ? [{ name: 'to', label: 'Table', type: 'select', options: Object.keys(schema().tables), value: was('to', f.to) }, { name: 'on_delete', label: 'When it is deleted', type: 'select', options: [['block', 'Refuse'], ['clear', 'Clear the link'], ['cascade', 'Delete this record too']], value: was('on_delete', f.on_delete) }] : []),
            ...(['choice', 'choices'].includes(kind) ? [{ name: 'choices', label: 'Values', value: was('choices', f.choices?.join(', ')), ph: 'open, done' }] : []),
            ...(kind === 'decimal' ? [{ name: 'scale', label: 'Digits after the point', type: 'number', value: was('scale', f.scale ?? 2) }] : []),
            ...(kind === 'vector' ? [{ name: 'dimensions', label: 'Dimensions', type: 'number', value: was('dimensions', f.dimensions), ph: '1536' }] : []),
            ...(fills.length > 1 ? [again('fill', 'Value', fills, fill)] : []),
            ...(fill === 'computed' ? [{ name: 'computed', label: 'Expression', value: was('computed', f.computed), ph: 'record.price * record.count' }] : []),
            ...(lim && own ? [{ name: 'min', label: 'Min', type: 'number', step: 'any', value: was('min', f.min) }, { name: 'max', label: 'Max', type: 'number', step: 'any', value: was('max', f.max) }] : []),
            ...(!own || ['point', 'files', 'link'].includes(kind) ? [] : [{ name: 'default', label: 'Default', value: was('default', f.default === undefined ? '' : Array.isArray(f.default) && kind !== 'vector' ? f.default.join(', ') : typeof f.default === 'object' ? JSON.stringify(f.default) : String(f.default)) }]),
            ...(own && ['text', 'markdown', 'email', 'url'].includes(kind) ? [{ name: 'pattern', label: 'Pattern', value: was('pattern', f.pattern), ph: '[A-Z]{2}\\d+' }] : []),
            ...(own ? [{ name: 'check', label: 'Check', value: was('check', f.check), ph: 'record.ends_at > record.starts_at' }] : []),
            ...(fill === 'computed' ? [] : [{ name: 'required', label: 'Required', type: 'bool', value: was('required', f.required) }]),
            ...(['json', 'choices', 'point', 'files', 'vector'].includes(kind) ? [] : [{ name: 'unique', label: 'Unique', type: 'bool', value: was('unique', f.unique) }]),
            { name: 'hidden', label: 'Hidden', type: 'bool', value: was('hidden', f.hidden) },
            { name: 'personal', label: 'Personal data', type: 'bool', value: was('personal', f.personal) },
            { name: 'read', label: 'Read rule', value: was('read', f.read), ph: 'auth.role == "admin"' },
            ...(own ? [{ name: 'write', label: 'Write rule', value: was('write', f.write), ph: 'auth.role == "admin"' }] : []),
            { name: 'note', label: 'Description', value: was('note', f.note) },
        ],
        'Save',
        { extra: n !== NEW && html`${btn('Delete', { k: 'd', do: 'drop' })}<span class="sp"></span>` },
    )}`;
    return {
        title: t, sec: 'data', at: `data/${enc(t)}`, tabs: tabs(t, 'fields'), detail: !!side, back: side ? base : 'tables', side, on, w: 340,
        acts: can('developer') ? [t !== 'users' && btn('Rename', { i: 'pencil', do: 'renameTable' }), t !== 'users' && btn('Delete', { i: 'trash-2', k: 'd', do: 'dropTable' }), btn('New field', { i: 'plus', k: 'p', href: `#${base}/${NEW}` })] : [],
        main: html`${grid(
            [
                { h: 'Name', m: 't', v: ([k, x]) => html`${icon(KICON[x.type])} ${k} ${state(t, k)}` },
                { h: 'Type', m: 's', v: ([, x]) => (x.to || x.dimensions ? html`${x.type} <span class="faint">${x.to || x.dimensions}</span>` : x.type) },
                { h: 'Default', v: ([, x]) => (x.computed ? mono(`= ${x.computed}`) : x.auto ? `on ${x.auto}` : x.default !== undefined && mono(JSON.stringify(x.default))) },
                { h: 'Options', m: 'e', v: ([, x]) => ['required', 'unique', 'hidden', 'personal'].filter((k) => x[k]).map((k) => tag(k)) },
                { h: 'Read', v: ([, x]) => x.read && mono(x.read) },
                { h: 'Write', v: ([, x]) => x.write && mono(x.write) },
                { h: 'Description', v: ([, x]) => x.note },
            ],
            Object.entries(def.fields),
            { href: ([k]) => `#${base}/${enc(k)}`, id: ([k]) => k, at: n },
        )}${sec('Indexes', can('developer') && btn('Add', { i: 'plus', k: 'g', do: 'index' }))}${grid(
            [{ h: 'Fields', m: 't', v: (x) => mono(x.fields.join(', ')) }, { h: '', m: 's', v: (x) => x.unique && tag('unique') }, { h: '', r: true, m: 'e', v: (x, k) => can('developer') && ib('trash-2', 'Delete index', { do: 'dropIndex', v: k }) }],
            def.indexes || [],
            { none: html`` },
        )}${sec('Options', can('developer') && btn('Edit', { i: 'pencil', k: 'g', do: 'options' }))}${kv([['Full-text search', o.search ? mono(o.search.join(', ')) : 'Off'], ...(t === 'users' ? [] : [['Trash', o.trash ? many(o.trash, 'day') : 'Off']]), ['History', o.history ? many(o.history, 'day') : 'Off'], ['Delete when', o.expire ? mono(o.expire) : 'Never']])}`,
    };
};

/* rules */
const ACTS = ['read', 'create', 'update', 'delete'];
const roleCols = ACTS.map((a, k) => ({ h: a[0].toUpperCase() + a.slice(1), m: k ? '' : 's', v: (r) => cellWord(r[a]), small: (r) => ACTS.filter((x) => r[x] !== 'never').map((x) => (r[x] === 'some' ? `${x} by rule` : x)).join(', ') || 'No access' }));
const cellWord = (v) => (v === 'always' ? yes() : v === 'some' ? 'By rule' : html`<span class="faint">No</span>`);
screens.rules = async ([t]) => {
    const def = schema().tables[t];
    if (!def) return { title: t, sec: 'data', main: none('No such table') };
    const m = (await get('/admin/access')).tables.find((x) => x.table === t);
    const rules = def.rules || {};
    return {
        title: t, sec: 'data', at: `data/${enc(t)}`, tabs: tabs(t, 'rules'), back: 'tables', w: 400,
        acts: [btn('Explain', { i: 'search', do: 'explain' }), btn('Policies', { i: 'shield', href: '#policies' }), can('developer') && m?.roles.some((r) => ACTS.some((a) => r[a] !== 'never')) && btn('Close access', { i: 'lock', k: 'd', do: 'close' })],
        on: {
            save: async (v) => {
                const next = Object.fromEntries(Object.entries(v).filter(([, x]) => x.trim()));
                await edit((s) => (s.tables[t].rules = next), null, Object.fromEntries(ACTS.map((a) => [`${t}.rules.${a}`, a])));
                toast('Saved');
                draw();
            },
            close: () =>
                ask(`Close ${t} to everyone`, [{ name: 'reason', label: 'Reason' }], 'Close access', (v) => post('/admin/access/close', { table: t, reason: v.reason }), { danger: true }).then(async (r) => r && (toast(`${t} is closed`), await loadSchema(), draw())),
            explain: () =>
                ask('Explain a rule', [{ name: 'id', label: 'Record id' }, { name: 'do', label: 'Action', type: 'select', options: ['read', 'create', 'update', 'delete'] }, { name: 'email', label: me.personal ? 'Email of a person, empty for a visitor' : 'Id of a person, empty for a visitor' }], 'Explain', async (v) => {
                    let user = me.personal ? null : v.email || null;
                    if (v.email && me.personal) {
                        const l = await get('/admin/people', { filter: `email == ${JSON.stringify(v.email.toLowerCase())}` });
                        if (!l.data[0]) throw { message: '', fields: { email: 'is not known' } };
                        user = l.data[0].id;
                    }
                    return post('/admin/rules/explain', { table: t, id: v.id, do: v.do, user });
                }).then((r) => {
                    const tree = (x, d) => html`<div class="set" style="padding-left:${14 + d * 16}px"><span class="mono" style="white-space:normal">${x.rule || 'No rule'}</span>${st(x.value === true ? 'Yes' : x.value === false ? 'No' : 'Unknown', x.value === true ? 'blue' : 'bad')}</div>${x.parts.map((p) => tree(p, d + 1))}`;
                    if (r) show('Explain a rule', tree(r, 0));
                }),
        },
        main: editor(['read', 'create', 'update', 'delete'].map((a) => ({ name: a, label: a[0].toUpperCase() + a.slice(1), type: 'area', rows: 3, value: rules[a], ph: 'Closed' })), 'Save'),
        side: html`${sec('Access by role')}${grid(
            [{ h: 'Role', m: 't', v: (r) => r.role || 'visitor' }, ...roleCols],
            m?.roles || [],
            { none: none('Applied after the change') },
        )}`,
    };
};
screens.policies = async () => ({ title: 'Policies', sec: 'data', at: 'tables', back: 'tables', main: code((await get('/admin/rules/sql')).sql, 'sql') });
const did = (v) => (v === null ? html`<span class="faint">Unknown</span>` : v ? html`<b class="attn">${typeof v === 'number' ? num(v) : 'Yes'}</b>` : html`<span class="faint">No</span>`);
screens.access = async () => {
    const m = await get('/admin/access');
    return {
        title: 'Access',
        acts: [can('developer') && btn('Try as a visitor', { i: 'flask-conical', do: 'probe' })],
        on: { probe: async () => show('Visitor', grid([{ h: 'Table', m: 't', v: (r) => r.table }, { h: 'Rows read', m: 's', v: (r) => did(r.read), small: (r) => ACTS.map((a) => (r[a] === null ? `${a} unknown` : r[a] && (r[a] === true ? a : `${a} ${num(r[a])}`))).filter(Boolean).join(', ') || 'Nothing' }, ...ACTS.slice(1).map((a) => ({ h: a[0].toUpperCase() + a.slice(1), v: (r) => did(r[a]) }))], (await post('/admin/access/probe', {})).data)) },
        main: html`<div class="even">${m.tables.map((t) => html`${sec(html`<a href="#rules/${enc(t.table)}">${t.table}</a>`)}${grid([{ h: 'Role', m: 't', v: (r) => r.role || 'visitor' }, ...roleCols], t.roles)}`)}${m.channels.map((c) => html`${sec(html`<a href="#channels/${enc(c.channel)}">${c.channel}</a>`, tag('Channel'))}${grid([{ h: 'Role', m: 't', v: (r) => r.role || 'visitor' }, { h: 'Listen', m: 's', v: (r) => cellWord(r.listen), small: (r) => ['listen', 'say'].filter((a) => r[a] !== 'never').map((a) => (a === 'say' ? 'send' : a) + (r[a] === 'some' ? ' by rule' : '')).join(', ') || 'No access' }, { h: 'Send', v: (r) => cellWord(r.say) }], c.roles)}`)}</div>`,
    };
};
screens.roles = async ([n]) => {
    const roles = schema().roles;
    const r = roles[n];
    return {
        title: 'Roles', detail: !!n, back: n && 'roles', at: 'roles',
        acts: [can('developer') && btn('New role', { i: 'plus', k: 'p', href: `#roles/${NEW}` })],
        on: {
            save: async (v) => {
                if (n === NEW) named(v);
                if (n === NEW && roles[v.name]) throw { message: '', fields: { name: 'already exists' } };
                await edit((s) => (s.roles[n === NEW ? v.name : n] = { can: v.can.split(',').map((x) => x.trim()).filter(Boolean), mfa: v.mfa }), null, { [`roles.${v.name}`]: 'name' });
                go('roles');
            },
            drop: () => sure(`Delete ${n}`, 'Delete', () => edit((s) => delete s.roles[n])).then((ok) => ok && go('roles')),
        },
        main: grid([{ h: 'Role', m: 't', v: ([k]) => k }, { h: 'Permissions', m: 's', v: ([, x]) => mono((x.can || []).join(', ')) }, { h: 'Two-factor', m: 'e', v: ([, x]) => x.mfa && icon('check') }], Object.entries(roles), { href: ([k]) => `#roles/${enc(k)}`, id: ([k]) => k, at: n }),
        side: n && html`${sec(n === NEW ? 'New role' : n, ib('x', 'Close', { href: '#roles' }))}${editor([...(n === NEW ? [{ name: 'name', label: 'Name' }] : []), { name: 'can', label: 'Permissions', type: 'area', value: (r?.can || []).join(', '), ph: 'visits:create' }, { name: 'mfa', label: 'Require two-factor', type: 'bool', value: r?.mfa }], 'Save', { extra: n !== NEW && html`${btn('Delete', { k: 'd', do: 'drop' })}<span class="sp"></span>` })}`,
    };
};
screens.channels = async ([n]) => {
    const all = schema().channels;
    const fresh = n === NEW;
    const c = fresh ? can('developer') && {} : all[n];
    if (n && !c) return { title: n, sec: 'data', at: 'channels', back: 'channels', main: none('No such channel') };
    const rule = (x) => (x ? mono(x) : html`<span class="faint">Closed</span>`);
    return {
        title: 'Channels', sec: 'data', at: 'channels', detail: !!n, back: n ? 'channels' : 'tables', w: 400,
        acts: [can('developer') && btn('New channel', { i: 'plus', k: 'p', href: `#channels/${NEW}` })],
        on: {
            save: async (v) => {
                if (fresh) named(v);
                const name = fresh ? v.name.trim() : n;
                if (fresh && all[name]) throw { message: '', fields: { name: 'already exists' } };
                const next = Object.fromEntries(['listen', 'say'].map((k) => [k, v[k].trim()]).filter(([, x]) => x));
                await edit((s) => (s.channels[name] = next), null, { [`channels.${name}`]: 'name', [`channels.${name}.listen`]: 'listen', [`channels.${name}.say`]: 'say' });
                go('channels');
            },
            drop: () => sure(`Delete ${n}`, 'Delete', () => edit((s) => delete s.channels[n])).then((ok) => ok && go('channels')),
        },
        main: grid([{ h: 'Channel', m: 't', v: ([k]) => html`${k} ${!project.schema.channels[k] && tag('New', 'b')}` }, { h: 'Listen', m: 's', v: ([, x]) => rule(x.listen), small: ([, x]) => html`Listen ${rule(x.listen)}, send ${rule(x.say)}` }, { h: 'Send', v: ([, x]) => rule(x.say) }], Object.entries(all), { href: ([k]) => `#channels/${enc(k)}`, id: ([k]) => k, at: n }),
        side: n && html`${sec(fresh ? 'New channel' : n, ib('x', 'Close', { href: '#channels' }))}${editor([...(fresh ? [{ name: 'name', label: 'Name', ph: 'room' }] : []), { name: 'listen', label: 'Listen rule', type: 'area', rows: 3, value: c.listen, ph: 'Closed' }, { name: 'say', label: 'Send rule', type: 'area', rows: 3, value: c.say, ph: 'Closed' }], 'Save', { extra: !fresh && html`${btn('Delete', { k: 'd', do: 'drop' })}<span class="sp"></span>` })}`,
    };
};
screens.api = async ([t], q) => {
    const lang = q.lang || 'js';
    const base = location.origin;
    const ask = Object.entries({ filter: q.filter, search: q.search, sort: q.sort }).filter(([, v]) => v);
    const list = [...ask.map(([k, v]) => `${k}: ${JSON.stringify(v)}`), 'limit: 20'].join(', ');
    const text = {
        js: `import { createClient, filter } from "./velesdb/client";\n\nconst db = createClient("${base}");\n\nconst page = await db.from("${t}").list({ ${list} });\nconst row = await db.from("${t}").get(id);\nconst made = await db.from("${t}").create({ });\nawait db.from("${t}").update(id, { });\nawait db.from("${t}").delete(id);\n\nconst stop = db.from("${t}").listen({}, (change) => { });\n`,
        curl: `curl -G ${base}/api/${t} \\\n${ask.map(([k, v]) => `  --data-urlencode '${k}=${v.replaceAll("'", "'\\''")}' \\\n`).join('')}  -d limit=20 \\\n  -H "Authorization: Bearer $TOKEN"\n\ncurl -X POST ${base}/api/${t} \\\n  -H "Authorization: Bearer $TOKEN" \\\n  -H "Content-Type: application/json" \\\n  -d '{}'\n`,
    }[lang];
    const types = await get('/admin/codegen/ts');
    const name = t.split('_').map((x) => x[0].toUpperCase() + x.slice(1)).join('');
    const own = types.split(/\n(?=export )/).filter((b) => new RegExp(`^export interface ${name}(Create|Update)? `).test(b)).join('\n');
    return {
        title: t, sec: 'data', at: `data/${enc(t)}`, tabs: tabs(t, 'api'), back: 'tables', w: 420,
        acts: [btn('OpenAPI', { i: 'download', href: '/openapi.json' })],
        on: { lang: (el) => turnTo({ lang: el.dataset.v }) },
        bar: html`<div class="tabs" style="margin:0">${[['js', 'TypeScript'], ['curl', 'curl']].map(([k, l]) => html`<button class="${k === lang ? 'on' : ''}" data-do="lang" data-v="${k}">${l}</button>`)}</div><span class="sp"></span>${ib('copy', 'Copy', { do: 'copy', v: text })}`,
        main: code(text, lang === 'js' ? 'code' : 'sh'),
        side: html`${sec('Types', ib('copy', 'Copy', { do: 'copy', v: own }))}${code(own)}`,
    };
};

/* changes */
const kept = (t, r) => (r.backup ? `${t}, backup ${r.backup}` : t);
const wider = (l) => grid([{ h: 'Place', m: 't', v: (w) => w.table }, { h: 'Action', m: 's', v: (w) => w.action }, { h: 'Role', m: 's', v: (w) => w.role || html`<b class="attn">visitor</b>` }, { h: 'Before', v: (w) => cellWord(w.was) }, { h: 'After', m: 'e', v: (w) => (w.open ? html`<b class="attn">${cellWord(w.now)}</b>` : cellWord(w.now)) }], l);
/* What was changed in the database past the migrations, shown where the next one is applied. */
async function driftNote() {
    const d = await get('/admin/drift');
    if (!d.data.length) return { note: '', on: {} };
    const list = d.data.map((c) => html`<div>${c.text}</div>`);
    const tables = [...new Set(d.data.map((c) => c.table))].join(', ');
    const done = (word) => async (r) => r && (toast(word), await loadSchema(), draw());
    return {
        note: html`<div class="note">${icon('circle-alert')}<span><div>${tables} changed outside migrations</div>${list}${d.cannot_record && d.cannot_record.split('\n').map((l) => html`<div class="faint">Cannot record ${l}</div>`)}</span><span class="sp"></span>${can('owner') && btn('Revert', { do: 'revert' })}${can('developer') && d.migration && btn('Record', { do: 'record' })}</div>`,
        on: {
            record: () => ask('Record as a migration', [code(d.migration, 'toml'), d.data.some((c) => c.kind === 'column' && c.change === 'added') && lack('An added column is recorded as hidden and personal: a change set opens it')], 'Record', () => post('/admin/drift/record', { hash: d.hash })).then(done('Recorded')),
            revert: () => ask('Revert the changes by hand', [kv(d.data.map((c) => [c.table, c.text])), lack('What was added is dropped, what was removed comes back empty. A revert refuses to drop values')], 'Revert', () => post('/admin/drift/revert', { hash: d.hash }), { danger: true }).then(done('Reverted')),
        },
    };
}
screens.changes = async ([n]) => {
    if (!n) {
        const [l, m, drift] = await Promise.all([get('/admin/changes'), get('/admin/migrations'), driftNote()]);
        const open = l.data.filter((c) => c.status === 'open');
        return {
            title: 'Changes',
            acts: [can('developer') && m.data.length > 0 && btn('Undo last', { i: 'undo-2', do: 'undo' })],
            note: drift.note,
            on: { ...drift.on, undo: () => ask(`Undo ${m.data[0].name}`, [code(m.data[0].body, 'toml')], 'Undo', () => post('/admin/migrations/undo', { name: m.data[0].name }), { danger: true }).then(async (r) => r && (toast(kept('Undone', r)), await loadSchema(), draw())) },
            main: html`${sec('Open')}${grid([{ h: 'Name', m: 't', v: (c) => c.name }, { h: 'Description', m: 's', v: (c) => c.title }, { h: 'Updated', m: 'e', r: true, v: (c) => when(c.updated_at) }], open, { href: (c) => `#changes/${c.name}` })}${sec('Applied')}${grid(
                [{ h: 'Migration', m: 't', v: (x) => mono(x.name) }, { h: 'Applied', m: 's', v: (x) => when(x.at) }, { h: 'Took', r: true, m: 'e', v: (x) => `${num(x.took_ms)} ms` }],
                m.data,
                { href: (x) => `#migration/${enc(x.name)}` },
            )}`,
        };
    }
    const [c, drift] = await Promise.all([get(`/admin/changes/${enc(n)}`), driftNote()]);
    const mine = project.change === n;
    const ready = c.status === 'open' && !c.problems.length && !c.conflicts.length && !c.empty;
    const opens = c.wider.some((w) => w.open && w.now === 'always');
    return {
        title: n, sec: 'data', at: 'changes', back: 'changes', w: 420,
        acts: c.status === 'open' && can('developer') ? [btn(mine ? 'Stop editing' : 'Edit', { i: 'pencil', do: 'use' }), btn('Discard', { i: 'trash-2', k: 'd', do: 'drop' }), ready && btn('Check', { i: 'flask-conical', do: 'check' }), ready && btn('Apply', { i: 'check', k: 'p', do: 'apply' })] : [],
        on: {
            ...drift.on,
            use: async () => (setChange(mine ? '' : n), await loadSchema(), draw()),
            drop: () => sure(`Discard ${n}`, 'Discard', () => api('DELETE', `/admin/changes/${enc(n)}`)).then(async (ok) => ok && (mine && setChange(''), await loadSchema(), go('changes'))),
            check: async () => {
                const r = await post('/admin/schema/check', { migration: c.migration });
                show('Check', html`${r.error ? html`<div class="note bad"><span>${r.error}</span></div>` : kv([['Writes wait', r.unmeasured ? `Not measured: ${r.unmeasured}` : `${num(r.took_ms)} ms`]])}${code((r.sql || []).join('\n'), 'sql')}`);
            },
            apply: () =>
                ask(`Apply ${n}`, opens ? [{ name: 'reason', label: 'Why is it open to everyone' }] : [], 'Apply', (v) => post(`/admin/changes/${enc(n)}/apply`, { reason: v.reason || '', hash: c.hash })).then(
                    async (r) => r && (mine && setChange(''), await loadSchema(), toast(kept(`Applied in ${num(r.took_ms)} ms`, r)), go('changes')),
                ),
        },
        note: html`${drift.note}${c.conflicts.length ? html`<div class="note bad">${icon('circle-alert')}<span>Also changed on main: ${c.conflicts.join(', ')}</span></div>` : c.problems.length ? html`<div class="note bad">${icon('circle-alert')}<span>${c.problems.map((p) => html`<div>${p.at}: ${p.problem}</div>`)}</span></div>` : opens ? html`<div class="note">${icon('shield-alert')}<span>Opens access to everyone</span></div>` : ''}`,
        main: c.empty ? none('No changes') : code(c.migration, 'toml', (l) => (/^\[?\[?drop_/.test(l) ? 'del' : '')),
        side: c.wider.length + c.narrower.length > 0 && html`${c.wider.length > 0 && html`${sec('More access')}${wider(c.wider)}`}${c.narrower.length > 0 && html`${sec('Less access')}${wider(c.narrower)}`}`,
    };
};
screens.migration = async ([n]) => {
    const m = (await get('/admin/migrations')).data.find((x) => x.name === n);
    return { title: n, sec: 'data', at: 'changes', back: 'changes', acts: [btn('Copy', { i: 'copy', do: 'copy', v: m?.body })], main: m ? code(m.body, 'toml') : none('Not found') };
};

/* sql and queries */
const sheet = (r) =>
    r.rows.length
        ? html`<div class="sql-out"><table><thead><tr>${r.columns.map((c) => html`<th>${c}</th>`)}</tr></thead><tbody>${r.rows.map((x) => html`<tr>${x.map((v) => html`<td class="cut">${v === null ? html`<span class="faint">null</span>` : typeof v === 'object' ? JSON.stringify(v) : String(v)}</td>`)}</tr>`)}</tbody></table></div>`
        : none('No rows');
const sql = { text: '', result: null, plan: null, error: '', chart: null };
/** Decimals and numbers over 53 bits come as text. */
const amount = (v) => (typeof v === 'number' ? v : typeof v === 'string' && /^-?\d+(\.\d+)?$/.test(v) ? Number(v) : NaN);
const isDay = (v) => typeof v === 'string' && /^\d{4}-\d\d-\d\d(T|$)/.test(v);
const column = (r, k, fits) => r.rows.some((x) => x[k] !== null) && r.rows.every((x) => x[k] === null || fits(x[k]));
const isAmount = (v) => !Number.isNaN(amount(v));
/** Along the order of the rows, not a column. */
const ROW = -1;
/** What to draw first: numbers along the first column that is not a number. */
function plotOf(r) {
    const cols = r.columns.map((_, k) => k);
    const nums = cols.filter((k) => column(r, k, isAmount));
    const x = cols.find((k) => !nums.includes(k)) ?? (nums.length > 1 ? 0 : ROW);
    return { x, y: nums.find((k) => k !== x) ?? nums[0], kind: r.rows.length > 1 && (x === ROW || column(r, x, isDay) || nums.includes(x)) ? 'line' : 'bars' };
}
const asText = (v) => (v === null ? 'null' : typeof v === 'object' ? JSON.stringify(v) : String(v));
const brief = (n) => n.toLocaleString('en', Math.abs(n) >= 10000 ? { notation: 'compact', maximumFractionDigits: 2 } : { maximumSignificantDigits: 6 });
function ticks(lo, hi) {
    const raw = (hi - lo || 1) / 4;
    const ten = 10 ** Math.floor(Math.log10(raw));
    const step = [1, 2, 5, 10].map((k) => k * ten).find((k) => k >= raw);
    const from = Math.floor(lo / step);
    return Array.from({ length: Math.max(1, Math.ceil(hi / step) - from) + 1 }, (_, k) => (from + k) * step);
}
const choice = (name, label, options, value) => html`<label class="row"><span class="faint">${label}</span><span class="in"><select data-change="plot" data-v="${name}" aria-label="${label}">${options.map(([k, l]) => html`<option value="${k}" ${k === value ? html`selected` : ''}>${l}</option>`)}</select></span></label>`;
function plot(r) {
    const nums = r.columns.map((c, k) => [k, c]).filter(([k]) => column(r, k, isAmount));
    if (!nums.length) return none('No column with numbers');
    const { x, y, kind } = sql.chart;
    const list = r.rows.map((v, k) => ({ name: x === ROW ? `Row ${k + 1}` : asText(v[x]), at: v[x], text: asText(v[y]), n: v[y] === null ? null : amount(v[y]) }));
    const values = list.map((p) => p.n).filter((n) => n !== null);
    const [lo, hi] = [Math.min(0, ...values), Math.max(0, ...values)];
    const tools = html`<div class="row wrap plot-by">${choice('kind', 'Chart', [['bars', 'Bars'], ['line', 'Line']], kind)}${choice('x', 'By', [[ROW, 'Row'], ...r.columns.map((c, k) => [k, c])], x)}${choice('y', 'Value', nums, y)}</div>`;
    if (kind === 'bars') {
        const wide = hi - lo || 1;
        return html`${tools}<div class="hbars">${list.map((p) => html`<span class="cut" title="${p.name}">${p.name}</span><div>${p.n !== null && html`<i style="left:${((Math.min(0, p.n) - lo) / wide) * 100}%;width:${(Math.abs(p.n) / wide) * 100}%"></i>`}</div><b>${p.text}</b>`)}</div>`;
    }
    const scale = column(r, x, isDay) ? (v) => Date.parse(v) : column(r, x, isAmount) ? amount : null;
    const dots = list.map((p, k) => ({ ...p, u: scale ? scale(p.at) : k })).filter((p) => p.at !== null || !scale);
    if (scale) dots.sort((a, b) => a.u - b.u);
    const marks = ticks(lo, hi);
    const [low, high, from, to] = [marks[0], marks.at(-1), dots[0].u, dots.at(-1).u];
    for (const p of dots) Object.assign(p, { l: to === from ? 50 : ((p.u - from) / (to - from)) * 100, b: p.n === null ? null : ((p.n - low) / (high - low)) * 100 });
    sql.dots = dots.filter((p) => p.n !== null);
    // A point without neighbours is a line of no length with a round end.
    const path = dots.map((p, k) => (p.n === null ? '' : `${k && dots[k - 1].n !== null ? 'L' : 'M'}${p.l} ${100 - p.b}h0`)).join('');
    return html`${tools}<div class="pad"><div class="chart plot">${marks.map((m) => html`<u style="bottom:${((m - low) / (high - low)) * 100}%"><span>${brief(m)}</span></u>`)}<svg viewBox="0 0 100 100" preserveAspectRatio="none" role="img" aria-label="${r.columns[y]} by ${r.columns[x] ?? 'row'}"><path d="${path}"/></svg><em hidden></em><output hidden></output></div><div class="xs"><span>${dots[0].name}</span><span>${dots.length > 1 && dots.at(-1).name}</span></div></div>`;
}
/** The nearest point under the pointer. */
function follow(box) {
    const [line, tip] = [box.querySelector('em'), box.querySelector('output')];
    const hide = () => (line.hidden = tip.hidden = true);
    const to = (e) => {
        const r = box.getBoundingClientRect();
        const at = ((e.clientX - r.left) / r.width) * 100;
        const p = sql.dots.reduce((a, b) => (Math.abs(b.l - at) < Math.abs(a.l - at) ? b : a));
        line.hidden = tip.hidden = false;
        line.style.left = `${p.l}%`;
        tip.textContent = `${p.name}: ${p.text}`;
        tip.style.left = `${Math.max(0, Math.min((p.l / 100) * r.width - tip.offsetWidth / 2, r.width - tip.offsetWidth))}px`;
    };
    box.addEventListener('pointermove', to);
    box.addEventListener('pointerdown', to);
    box.addEventListener('pointerleave', hide);
}
screens.sql = async () => {
    const past = (await get('/admin/sql/history')).data;
    const r = sql.result;
    const view = (chart) => () => ((sql.chart = chart ? sql.last || plotOf(r) : null), draw());
    const shown = sql.error
        ? html`<div class="note bad"><span>${sql.error}</span></div>`
        : sql.plan
          ? html`${sec('Plan')}${code(sql.plan.join('\n'), 'sql')}`
          : r && html`${sec('Result', html`<span class="tabs"><button type="button" class="${sql.chart ? '' : 'on'}" data-do="table">Table</button><button type="button" class="${sql.chart ? 'on' : ''}" data-do="chart">Chart</button></span>`)}${sql.chart ? plot(r) : sheet(r)}`;
    return {
        title: 'SQL', w: 280,
        acts: [btn('Plan', { i: 'gauge', do: 'plan' }), can('developer') && btn('Save as view', { i: 'eye', do: 'asView' }), can('owner') && btn('Run and change data', { i: 'pencil', do: 'write' }), btn('Run', { i: 'play', k: 'p', do: 'run' })],
        on: {
            asView: () => {
                const columns = sql.result?.columns || [];
                const lines = columns.map((c, k) => [c, likely(c, sql.result.rows.map((x) => x[k]))]).filter(([c]) => c !== 'id').map((x) => x.join(' ')).join('\n');
                newView({ sql: sql.text.trim().replace(/;$/, ''), lines });
            },
            run: () => runSql({}),
            plan: () => runSql({ plan: true }),
            write: () => ask('Run and change data', [code(sql.text, 'sql')], 'Run', () => runSql({ write: true }), { danger: true }),
            table: view(false),
            chart: view(true),
            plot: (el) => {
                sql.chart = sql.last = { ...sql.chart, [el.dataset.v]: el.dataset.v === 'kind' ? el.value : Number(el.value) };
                draw();
            },
            past: (el) => {
                Object.assign(sql, { text: past[el.dataset.v].sql, result: null, plan: null, error: '' });
                draw().then(() => document.querySelector('.sqlbox textarea').focus());
            },
        },
        main: html`<div class="sqlbox"><textarea aria-label="SQL" spellcheck="false" placeholder="select * from users limit 20">\n${sql.text}</textarea></div>${shown}`,
        side: html`${sec('History')}${past.length ? past.map((p, k) => html`<button type="button" class="past" data-do="past" data-v="${k}" title="${p.sql}"><span class="mono">${p.sql.slice(0, 200)}</span>${p.wrote > 0 && icon('pencil')}<span class="faint">${when(p.at)}</span></button>`) : none('No queries yet')}`,
        foot: (r || sql.plan) && html`${r && html`<span>${num(r.rows.length)}${r.more ? '+' : ''} rows</span>`}<span>${Math.round((r || sql).ms * 10) / 10} ms</span>`,
        ready() {
            const t = document.querySelector('.sqlbox textarea');
            t.addEventListener('input', () => (sql.text = t.value));
            t.addEventListener('keydown', (e) => (e.ctrlKey || e.metaKey) && e.key === 'Enter' && runSql({}));
            const box = document.querySelector('.plot');
            if (box && sql.dots.length) follow(box);
        },
    };
};
async function runSql(how) {
    Object.assign(sql, { error: '', result: null, plan: null, chart: null, last: null });
    try {
        const r = await post('/admin/sql', { sql: sql.text, ...how });
        Object.assign(sql, how.plan ? { plan: r.plan, ms: r.ms } : { result: r });
    } catch (e) {
        sql.error = e.message;
    }
    draw();
}
/** A list with a side form for one thing: used by everything that is a name and a few fields. */
const book = (key, o) => async ([n], q) => {
    const list = (await get(o.path)).data;
    const it = n && n !== NEW ? list.find((x) => x[o.id] === n) : {};
    return {
        title: o.title, detail: !!n, back: n && key, at: key, w: o.w || 380,
        acts: [o.add !== false && can(o.role || 'developer') && btn(o.new, { i: 'plus', k: 'p', href: `#${key}/${NEW}` })],
        on: {
            save: async (v) => {
                if (n === NEW && 'name' in v) named(v);
                const r = await o.save(v, it, n === NEW);
                toast('Saved');
                if (r?.once) {
                    await new Promise((ok) => show('Shown only once', html`<div class="keycard">${r.once}</div><div class="end">${btn('Copy', { i: 'copy', do: 'copy', v: r.once })}</div>`).addEventListener('close', ok));
                }
                go(key);
            },
            drop: () => sure(`Delete ${it[o.name || o.id]}`, 'Delete', () => api('DELETE', `${o.path}/${enc(n)}`)).then((ok) => ok && go(key)),
            ...o.on?.(it, n),
        },
        main: grid(o.cols, list, { href: (r) => `#${key}/${enc(r[o.id])}`, id: (r) => r[o.id], at: n }),
        side: n && it && html`${sec(n === NEW ? o.new : it[o.name || o.id], ib('x', 'Close', { href: `#${key}` }))}${n === NEW || o.change !== false ? editor(o.fields(it, n === NEW), 'Save', { role: o.role, extra: n !== NEW && html`${o.extra?.(it)}${btn('Delete', { k: 'd', do: 'drop' })}<span class="sp"></span>` }) : html`${o.view(it)}${can(o.role || 'developer') && !o.gone?.(it) && html`<div class="end">${btn('Delete', { k: 'd', do: 'drop' })}</div>`}`}`,
    };
};
const list = (s) => s.split(/[,\n]/).map((x) => x.trim()).filter(Boolean);
screens.queries = book('queries', {
    title: 'Queries', new: 'New query', path: '/admin/queries', id: 'name', w: 460,
    cols: [{ h: 'Name', m: 't', v: (r) => r.name }, { h: 'Address', v: (r) => mono(`/q/${r.name}`) }, { h: 'Who', m: 's', v: (r) => r.who }, { h: 'Cache', v: (r) => r.cache > 0 && `${num(r.cache)} s` }, { h: 'Description', m: 's', v: (r) => r.note }, { h: 'Updated', r: true, m: 'e', v: (r) => when(r.updated_at) }],
    fields: (r, fresh) => [...(fresh ? [{ name: 'name', label: 'Name', ph: 'nearby_visits' }] : []), { name: 'sql', label: 'SQL', type: 'area', rows: 10, value: r.sql }, { name: 'params', label: 'Parameters in the order of $1, $2', value: JSON.parse(r.params || '[]').join(', '), ph: 'auth.id, day:date, city:text' }, { name: 'who', label: 'Who can call it', type: 'select', options: [...new Set(['key', 'user', 'anyone', ...Object.keys(schema().roles)])], value: r.who }, { name: 'cache', label: 'Keep an answer, seconds', type: 'number', value: r.cache || 0 }, html`<div class="note">${icon('circle-alert')}<span>Deleted rows stay in a kept answer until its time ends</span></div>`, { name: 'note', label: 'Description', value: r.note }],
    save: (v, it) => api('PUT', `/admin/queries/${enc(it.name || v.name)}`, { sql: v.sql, params: list(v.params), who: v.who, note: v.note, cache: Number(v.cache) }),
});

/* people */
screens.people = async ([id], q) => {
    const keep = query({ search: q.search, after: q.after, before: q.before });
    const l = await get('/admin/people', { search: q.search, after: q.after, before: q.before, limit: 50 });
    const roles = Object.keys(schema().roles);
    const extra = Object.entries(project.schema.tables.users.fields).filter(([n]) => !['email', 'name', 'role', 'verified'].includes(n));
    const on = {
        seek: (v) => turnTo({ search: v.search, after: '', before: '' }),
        next: () => turnTo({ after: l.next, before: '' }),
        prev: () => turnTo({ before: l.prev, after: '' }),
    };
    const uf = project.schema.tables.users.fields;
    const fields = (u, fresh) => [{ name: 'email', label: 'Email', type: 'email', value: u.email, off: !fresh && closed(uf.email) }, { name: 'name', label: 'Name', value: u.name, off: !fresh && closed(uf.name) }, { name: 'role', label: 'Role', type: 'select', options: [...new Set([...roles, u.role || 'user'])], value: u.role || 'user' }, ...(fresh ? [{ name: 'password', label: 'Password', type: 'password', auto: 'new-password' }, { name: 'invite', label: 'Send an invitation', type: 'bool', value: true }] : [{ name: 'verified', label: 'Address confirmed', type: 'bool', value: u.verified }]), ...extra.map(([n, f]) => field(n, f, fresh ? u[n] : seen(f, u[n])))];
    const row = (v) => ({ ...values(project.schema.tables.users, v), role: v.role });
    let side;
    if (id === NEW) {
        side = html`${sec('New user', ib('x', 'Close', { href: `#people${keep}` }))}${form(fields({}, true), 'Create')}`;
        on.save = async (v) => (await post('/admin/people', { ...row(v), password: v.password, invite: v.invite }), toast('Created'), go(`people${keep}`));
    } else if (id) {
        const p = await get(`/admin/people/${enc(id)}`);
        const view = q.view || 'profile';
        const banned = p.account?.banned_until && new Date(p.account.banned_until) > new Date();
        side = html`${sec(p.user.name || p.user.email || id, ib('x', 'Close', { href: `#people${keep}` }))}<div class="tabs" style="padding:6px 6px 6px 0">${[['profile', 'Profile'], ['sessions', 'Sessions'], ['related', 'Related']].map(([k, l]) => html`<a class="${view === k ? 'on' : ''}" href="#people/${enc(id)}${query({ ...q, view: k })}">${l}</a>`)}</div>${view === 'profile' && html`${kv([['Id', mono(id.slice(0, 13))], ['Created', when(p.user.created_at)], ['Last seen', when(p.account?.last_seen)], ['Two-factor', [p.account?.totp ? tag('App') : '', p.passkeys.length ? tag('Passkey') : '']], ...(p.identities.length ? [['Accounts', p.identities.map((x) => tag(x.provider))]] : []), ...(banned ? [['Blocked until', html`<span class="bad">${when(p.account.banned_until)}</span>`]] : [])])}`}
${view === 'profile' && html`${can('developer') && html`<div class="row wrap" style="padding:8px 14px">${btn(banned ? 'Unblock' : 'Block', { i: 'ban', do: 'ban' })}${btn('Sign out', { i: 'log-out', do: 'out' })}${can('owner') && btn('Enter as', { i: 'log-in', do: 'enter' })}${can('owner') && p.user.email && btn('Password link', { i: 'link', do: 'link' })}</div>${form(fields(p.user), 'Save', { extra: html`${btn('Delete', { k: 'd', do: 'drop' })}<span class="sp"></span>` })}`}`}
${view === 'related' && from('users', id)}
${view === 'sessions' && grid([{ h: 'Device', m: 't', v: (s) => device(s.agent) }, { h: 'Address', m: 's', v: (s) => s.ip }, { h: 'Seen', r: true, m: 'e', v: (s) => when(s.seen_at) }], p.sessions, { none: none('No sessions') })}`;
        const at = `/admin/people/${enc(id)}`;
        on.save = async (v) => {
            const r = values(project.schema.tables.users, v, p.user);
            await api('PATCH', at, r);
            toast('Saved');
            draw();
        };
        const ban = (t) => api('PATCH', at, { banned_until: t });
        on.ban = () => (banned ? ban(null) : sure(`Block ${p.user.email || id}`, 'Block', () => ban(new Date(Date.now() + 100 * 365 * 864e5).toISOString()))).then(() => draw());
        on.link = async () => {
            const r = await post(`${at}/link`);
            show('Link to set a password, for one day', html`<div class="keycard">${r.url}</div><div class="end">${btn('Copy', { i: 'copy', do: 'copy', v: r.url })}</div>`);
        };
        on.out = async () => (await post(`${at}/sign-out`), toast('Signed out everywhere'), draw());
        on.enter = () =>
            ask('Enter as this person', [{ name: 'reason', label: 'Reason' }], 'Enter', (v) => post(`${at}/enter`, v)).then((r) => r && show('Token for one hour', html`<div class="keycard">${r.token}</div><div class="end">${btn('Copy', { i: 'copy', do: 'copy', v: r.token })}</div>`));
        on.drop = () => sure(`Delete ${p.user.email || id}`, 'Delete', () => api('DELETE', at)).then((ok) => ok && go(`people${keep}`));
    }
    return {
        title: 'Users', at: 'people', detail: !!id, back: id && `people${keep}`, on, side, w: 380,
        acts: [can('developer') && btn('New user', { i: 'plus', k: 'p', href: `#people/${NEW}${keep}` })],
        bar: html`<form data-form="seek" class="expr">${icon('search')}<input name="search" aria-label="Search" placeholder="Name or email" value="${q.search}"></form>`,
        main: grid(
            [
                { h: 'User', m: 't', v: (r) => html`<span class="who">${av(r.name || r.email)}${r.name || r.email || r.id}</span>` },
                { h: 'Email', m: 's', v: (r) => html`${closed(uf.email) ? veil() : r.email} ${r.email && !r.verified && tag('Unconfirmed')}` },
                { h: 'Role', m: 'e', v: (r) => tag(r.role) },
                { h: 'Studio', v: (r) => r.account?.studio },
                { h: 'Two-factor', v: (r) => (r.account?.totp || r.account?.passkeys ? icon('check') : '') },
                { h: 'Last seen', r: true, v: (r) => (r.account?.banned_until && new Date(r.account.banned_until) > new Date() ? st('Blocked', 'bad') : when(r.account?.last_seen)) },
            ],
            l.data,
            { href: (r) => `#people/${r.id}${keep}`, id: (r) => r.id, at: id, none: none('No users match') },
        ),
        foot: html`<span>${l.count_exact === false ? 'over ' : ''}${many(l.count, 'user')}</span><span class="sp"></span>${l.prev && btn('Previous', { do: 'prev' })}${l.next && btn('Next', { do: 'next' })}`,
    };
};

/* files */
screens.files = async (_, q) => {
    const f = await get('/admin/files', { search: q.search, before: q.before });
    return {
        title: 'Files',
        acts: [can('developer') && btn('Upload', { i: 'upload', k: 'p', do: 'up' })],
        on: {
            up: () =>
                ask('Upload', [html`<label class="field"><span>File</span><input type="file" name="file" required></label>`], 'Upload', (v) => {
                    const d = new FormData();
                    d.append('file', v.file);
                    return api('POST', '/files', d);
                }).then((ok) => ok && draw()),
            seek: (v) => turnTo({ search: v.search, before: '' }),
            newest: () => turnTo({ before: '' }),
            older: () => turnTo({ before: f.next }),
            drop: (el) => sure(`Delete ${f.data.find((r) => r.id === el.dataset.v).name || 'the file'}`, 'Delete', () => api('DELETE', `/files/${el.dataset.v}`)).then((ok) => ok && draw()),
            link: async (el) => copy((await post(`/files/${el.dataset.v}/link`, { minutes: 60 })).url),
        },
        main: grid(
            [
                { h: 'Name', m: 't', v: (r) => (r.name === null ? veil() : html`<a class="link" href="/files/${r.id}" target="_blank" rel="noopener">${r.name}</a>`) },
                { h: 'Type', m: 's', v: (r) => r.mime.split(';')[0] },
                { h: 'Record', v: (r) => r.record_id && html`<a class="link" href="#data/${enc(r.table_name)}/${enc(r.record_id)}">${r.table_name}.${r.field}</a>` },
                { h: 'Size', r: true, m: 's', v: (r) => size(r.size) },
                { h: 'Added', r: true, v: (r) => when(r.created_at) },
                { h: '', r: true, m: 'e', v: (r) => can('developer') && html`${ib('link', 'Copy a link for one hour', { do: 'link', v: r.id })}${!r.record_id && ib('trash-2', `Delete ${r.name}`, { do: 'drop', v: r.id })}` },
            ],
            f.data,
            { none: none(q.search ? 'No files match' : 'No files yet') },
        ),
        bar: html`<form data-form="seek" class="expr">${icon('search')}<input name="search" aria-label="Search" placeholder="Name" value="${q.search}"></form>`,
        foot: html`<span>${many(f.count, 'file')}</span><span>${size(f.size)}</span><span class="sp"></span>${q.before && btn('Newest', { do: 'newest' })}${f.next && btn('Older', { do: 'older' })}`,
    };
};

/* analytics */
const DAYS = [7, 30, 90];
const span = (q) => html`<div class="tabs" style="margin:0">${DAYS.map((d) => html`<button class="${(+q.days || 30) === d ? 'on' : ''}" data-do="days" data-v="${d}">${d} days</button>`)}</div>`;
const days = { days: (el) => turnTo({ days: el.dataset.v }) };
const rank = (l, by) => {
    const max = Math.max(1, ...l.map((x) => x[by]));
    return l.length ? html`<div class="rank">${l.slice(0, 12).map((x) => html`<div><i style="width:${(x[by] / max) * 100}%"></i><span title="${x.key}">${x.key}</span><b>${num(x[by])}</b></div>`)}</div>` : none('No data yet');
};
const off = async () => !(await get('/admin/settings')).settings.analytics && none('Analytics is off', can('owner') && btn('Settings', { href: '#settings' }));
screens.traffic = async (_, q) => {
    const a = await get('/admin/analytics', { days: q.days || 30 });
    const shut = !a.days.length && (await off());
    if (shut) return { title: 'Traffic', main: shut };
    const every = [...Array(+q.days || 30).keys()].map((k) => new Date(Date.now() - ((+q.days || 30) - 1 - k) * 864e5).toISOString().slice(0, 10));
    if (a.days.length) a.days = every.map((key) => a.days.find((d) => d.key === key) || { key, visitors: 0 });
    return {
        title: 'Traffic', on: days, bar: span(q),
        main: html`<div class="panes">${pane(12, 'Visitors', html`<div class="pad">${a.days.length ? bars(a.days, [{ name: 'visitors', c: 'blue', v: (r) => r.visitors }], (r) => day(r.key)) : none('No data yet')}</div>`, html`<span class="faint">${num(a.days.reduce((s, d) => s + d.visitors, 0))}</span>`)}${pane(4, 'Pages', rank(a.paths, 'visitors'))}${pane(4, 'Sources', rank(a.referrers, 'visitors'))}${pane(4, 'Events', rank(a.events, 'events'))}</div>`,
    };
};
screens.funnel = async (_, q) => {
    const shut = await off();
    if (shut) return { title: 'Funnels', main: shut };
    const steps = q.steps ? q.steps.split(',') : [];
    const f = steps.length > 1 ? await post('/admin/analytics/funnel', { steps, days: +q.days || 30, within: 24 * 7 }) : { data: [] };
    const top = f.data[0]?.people || 1;
    return {
        title: 'Funnels', on: { ...days, steps: (v) => turnTo({ steps: list(v.steps).join(',') }) },
        bar: html`<form data-form="steps" class="expr">${icon('funnel')}<input name="steps" aria-label="Steps" placeholder="page, sign_up, order" value="${steps.join(', ')}"></form>${span(q)}`,
        main: f.data.length ? html`<div class="steps">${f.data.map((s) => html`<div><div class="tower"><i style="height:${(s.people / top) * 100}%;--p:${(s.people / top) * 100}%"></i></div><b>${s.step}</b><span class="m">${num(s.people)}, ${Math.round((s.people / top) * 100)}%</span></div>`)}</div>` : none('Name two or more events'),
    };
};
screens.retention = async () => {
    const r = (await get('/admin/analytics/retention', { days: 56 })).data;
    const weeks = [...new Set(r.map((x) => x.week))];
    const shut = !weeks.length && (await off());
    if (shut) return { title: 'Retention', main: shut };
    const span = [...Array(Math.max(0, ...r.map((x) => x.after)) + 1).keys()];
    const age = (w) => Math.floor((Date.now() - new Date(w)) / 6048e5);
    const at = (w, k) => r.find((x) => x.week === w && x.after === k)?.people || 0;
    return {
        title: 'Retention',
        main: weeks.length ? html`<div class="scroll"><table class="heat"><thead><tr><th>Week</th><th class="r">People</th>${span.map((k) => html`<th>${k}</th>`)}</tr></thead><tbody>${weeks.map((w) => html`<tr><td>${day(w)}</td><td class="r">${num(at(w, 0))}</td>${span.map((k) => (k > age(w) ? html`<td></td>` : html`<td style="background:color-mix(in oklab, var(--brand) ${Math.round((at(w, k) / (at(w, 0) || 1)) * 55)}%, var(--bg))">${Math.round((at(w, k) / (at(w, 0) || 1)) * 100)}%</td>`))}</tr>`)}</tbody></table></div>` : none('No data yet'),
    };
};

/* mail */
screens.templates = async ([n]) => {
    const l = (await get('/admin/templates')).data;
    const t = n && n !== NEW ? await get(`/admin/templates/${enc(n)}`) : { subject: '', text: '', html: '' };
    const own = l.find((x) => x.name === n)?.updated_at;
    return {
        title: 'Templates', at: 'templates', detail: !!n, back: n && 'templates', w: 520,
        acts: [can('developer') && btn('New template', { i: 'plus', k: 'p', href: `#templates/${NEW}` })],
        on: {
            save: async (v) => (n === NEW && named(v), await api('PUT', `/admin/templates/${enc(n === NEW ? v.name : n)}`, v), toast('Saved'), go('templates')),
            drop: () => sure(`Delete ${n}`, 'Delete', () => api('DELETE', `/admin/templates/${enc(n)}`)).then((ok) => ok && go('templates')),
            preview: async (el) => {
                const v = read(el.closest('form'));
                const m = await post(`/admin/templates/x/preview`, { ...v, params: JSON.parse(v.params || '{}') });
                const d = show(m.subject, html`<div class="pre">${m.text}</div>${m.html && html`<iframe sandbox title="Letter" style="width:100%;height:320px;border:0;background:#fff"></iframe>`}`);
                if (m.html) d.querySelector('iframe').srcdoc = m.html;
            },
            send: (el) => {
                const v = read(el.closest('form'));
                ask('Send a test', [{ name: 'to', label: 'To', value: me.user.email }], 'Send', (x) => post('/admin/send', { to: x.to, template: n, params: JSON.parse(v.params || '{}') })).then((ok) => ok && toast('Sent'));
            },
        },
        main: grid([{ h: 'Name', m: 't', v: (r) => r.name }, { h: 'Subject', m: 's', v: (r) => r.subject }, { h: 'Updated', r: true, m: 'e', v: (r) => when(r.updated_at) }], l, { href: (r) => `#templates/${enc(r.name)}`, id: (r) => r.name, at: n }),
        side: n && html`${sec(n === NEW ? 'New template' : n, ib('x', 'Close', { href: '#templates' }))}${editor(
            [...(n === NEW ? [{ name: 'name', label: 'Name' }] : []), { name: 'subject', label: 'Subject', value: t.subject }, { name: 'text', label: 'Text', type: 'area', rows: 8, value: t.text }, { name: 'html', label: 'HTML', type: 'area', rows: 8, value: t.html }, { name: 'params', label: 'Test parameters', type: 'area', rows: 3, value: '{"link": "https://example.com", "code": "123456", "minutes": 15}' }],
            'Save',
            { role: KEYED.includes(n) ? 'owner' : 'developer', extra: html`${own && btn('Delete', { k: 'd', do: 'drop' })}<span class="sp"></span>${btn('Preview', { do: 'preview' })}${n !== NEW && btn('Send a test', { do: 'send' })}` },
        )}`,
    };
};
/** Letters with a link that signs their reader in. */
const KEYED = ['link', 'verify', 'reset', 'invite'];
const MAILST = { sent: 'blue', queued: 'off', failed: 'bad', suppressed: 'attn' };
const withNames = (rows, k) => label('users', rows.flatMap((r) => [r[k], r.target]).filter(Boolean)).then((f) => rows.forEach((r) => Object.assign(r, { who: f(r[k]), about: f(r.target) })));
/** A page of a log with search, a state and older rows. */
const log = (key, o) => async ([id], q) => {
    const l = await get(o.path, { search: q.search, status: q.status, before: q.before });
    if (o.who) await withNames(l.data, o.who);
    const it = id && l.data.find((x) => String(x.id) === id);
    const keep = query(q);
    return {
        title: o.title, at: key, detail: !!it, back: it && key + keep, w: 420,
        on: { seek: (v) => turnTo({ ...v, before: '' }), newest: () => turnTo({ before: '' }), pick: (el) => turnTo({ status: el.value, before: '' }), older: () => turnTo({ before: l.next }), ...o.on?.(it) },
        bar: html`<form data-form="seek" class="expr">${icon('search')}<input name="search" aria-label="Search" placeholder="Search" value="${q.search}"></form>${o.states && html`<span class="in" style="width:130px;flex:none"><select data-change="pick" aria-label="State">${[['', 'All'], ...o.states].map(([v, t]) => html`<option value="${v}" ${v === (q.status || '') ? html`selected` : ''}>${t}</option>`)}</select></span>`}`,
        main: grid(o.cols, l.data, { href: (r) => `#${key}/${r.id}${keep}`, id: (r) => String(r.id), at: id }),
        side: it && html`${sec(o.head(it), ib('x', 'Close', { href: `#${key}${keep}` }))}${o.view(it)}`,
        foot: html`<span>${many(l.data.length, 'row')}</span><span class="sp"></span>${q.before && btn('Newest', { do: 'newest' })}${l.next && btn('Older', { do: 'older' })}`,
    };
};
screens.inbox = log('inbox', {
    title: 'Sent', path: '/admin/inbox', states: [['queued', 'Queued'], ['sent', 'Sent'], ['failed', 'Failed'], ['suppressed', 'Blocked']],
    cols: [{ h: 'To', m: 't', v: (r) => r.recipient ?? veil() }, { h: 'Subject', m: 's', v: (r) => r.subject ?? (me.personal ? '' : veil()) }, { h: 'Channel', v: (r) => r.channel }, { h: 'State', m: 'e', v: (r) => st(r.status, MAILST[r.status]) }, { h: 'When', r: true, v: (r) => when(r.at) }],
    head: (r) => r.subject || r.recipient || r.template,
    view: (r) => html`${kv([['To', r.recipient ?? veil()], ['State', st(r.status, MAILST[r.status])], ['Template', r.template], ['Tries', r.tries], ...(r.error ? [['Error', html`<span class="bad">${r.error}</span>`]] : [])])}${r.body && html`<div class="pre">${r.body}</div>`}`,
});

screens.stops = async () => ({
    title: 'Blocked',
    on: { drop: (el) => sure(`Allow ${el.dataset.v}`, 'Allow', () => api('DELETE', `/admin/stops/${enc(el.dataset.v)}`)).then((ok) => ok && draw()) },
    main: grid([{ h: 'Address', m: 't', v: (r) => r.recipient ?? veil() }, { h: 'Reason', m: 's', v: (r) => r.reason ?? (me.personal ? '' : veil()) }, { h: 'When', r: true, v: (r) => when(r.at) }, { h: '', r: true, m: 'e', v: (r) => r.recipient && btn('Allow', { do: 'drop', v: r.recipient }) }], (await get('/admin/stops')).data, { none: none('No blocked addresses') }),
});

/* functions */
screens.functions = book('functions', {
    title: 'Functions', new: 'New function', path: '/admin/functions', id: 'name', w: 420,
    cols: [{ h: 'Name', m: 't', v: (r) => r.name }, { h: 'Events', m: 's', v: (r) => mono(r.config.on.join(', ')) }, { h: 'HTTP', v: (r) => r.config.http }, { h: 'Schedule', v: (r) => r.config.cron && mono(r.config.cron) }, { h: 'Version', r: true, v: (r) => r.version }, { h: 'Updated', r: true, m: 'e', v: (r) => when(r.updated_at) }],
    fields: (r, fresh) => {
        const c = r.config || { on: [], can: [], secrets: [] };
        return [...(fresh ? [{ name: 'name', label: 'Name' }] : []), html`<label class="field"><span>WASM module</span><input type="file" name="file" accept=".wasm"><span class="bad" data-bad="wasm"></span></label>`, { name: 'on', label: 'Events', value: c.on.join(', '), ph: 'visits.update' }, { name: 'http', label: 'HTTP access', type: 'select', options: [['', 'Off'], 'user', 'anyone', ...Object.keys(schema().roles)], value: c.http || '' }, { name: 'cron', label: 'Schedule, UTC', value: c.cron, ph: '0 9 * * 1-5' }, { name: 'can', label: 'Permissions', type: 'area', rows: 3, value: c.can.join(', '), ph: 'visits:read, mail:send' }, { name: 'secrets', label: 'Secrets', value: c.secrets.join(', ') }];
    },
    save: async (v, it) => {
        if (!v.file?.size && !it.name) throw { message: '', fields: { wasm: 'choose a file' } };
        const b = new Uint8Array(await v.file.arrayBuffer());
        let s = '';
        for (let k = 0; k < b.length; k += 32768) s += String.fromCharCode(...b.subarray(k, k + 32768));
        return api('PUT', `/admin/functions/${enc(it.name || v.name)}`, { wasm: btoa(s), config: { on: list(v.on), http: v.http || null, cron: v.cron || null, can: list(v.can), secrets: list(v.secrets) } });
    },
    extra: () => btn('Run', { i: 'play', do: 'run' }),
    on: (it) => ({ run: () => ask(`Run ${it.name}`, [{ name: 'input', label: 'Input', type: 'area', value: '{}' }], 'Run', (v) => post(`/admin/functions/${enc(it.name)}/run`, JSON.parse(v.input))).then((r) => r && show('Result', code(JSON.stringify(r, null, 2), 'json'))) }),
});
const JOBST = { ready: 'off', running: 'blue', done: 'blue', failed: 'bad' };
screens.jobs = log('jobs', {
    title: 'Queue', path: '/admin/jobs', states: [['ready', 'Waiting'], ['running', 'Running'], ['done', 'Done'], ['failed', 'Failed']],
    cols: [{ h: 'Job', m: 't', v: (r) => r.kind }, { h: 'Payload', m: 's', v: (r) => (r.payload === null ? veil() : mono(r.payload.slice(0, 80))) }, { h: 'Tries', r: true, v: (r) => `${r.tries}/${r.max_tries}` }, { h: 'State', m: 'e', v: (r) => st(r.status, JOBST[r.status]) }, { h: 'Run at', r: true, v: (r) => when(r.run_at) }],
    head: (r) => `${r.kind} ${r.id}`,
    on: (it) => ({ retry: async () => (await post(`/admin/jobs/${it.id}/retry`), toast('Queued'), draw()) }),
    view: (r) => html`${kv([['State', st(r.status, JOBST[r.status])], ['Tries', `${r.tries}/${r.max_tries}`], ['Created', when(r.created_at)], ['Done', when(r.done_at)], ...(r.error ? [['Error', html`<span class="bad">${r.error}</span>`]] : [])])}${r.payload !== null && code(JSON.stringify(JSON.parse(r.payload), null, 2), 'json')}${r.status === 'failed' && can('developer') && html`<div class="end">${btn('Retry', { k: 'p', do: 'retry' })}</div>`}`,
});
screens.webhooks = book('webhooks', {
    title: 'Webhooks', new: 'New webhook', path: '/admin/webhooks', id: 'id', name: 'url', change: false,
    cols: [{ h: 'Address', m: 't', v: (r) => r.url }, { h: 'Events', m: 's', v: (r) => mono(JSON.parse(r.events).join(', ')) }, { h: 'Created', r: true, m: 'e', v: (r) => when(r.created_at) }],
    fields: () => [{ name: 'url', label: 'Address', ph: 'https://' }, { name: 'events', label: 'Events', ph: 'visits.update, customers.*' }],
    view: (r) => html`${kv([['Address', r.url], ['Events', mono(JSON.parse(r.events).join(', '))]])}<a class="set" href="#inbox?search=${enc(r.url)}"><span>Deliveries</span>${icon('chevron-right')}</a>`,
    save: async (v) => ({ once: (await post('/admin/webhooks', { url: v.url, events: list(v.events) })).secret }),
});
screens.flags = book('flags', {
    title: 'Flags', new: 'New flag', path: '/admin/flags', id: 'name',
    cols: [{ h: 'Name', m: 't', v: (r) => r.name }, { h: 'Rule', m: 's', v: (r) => mono(r.rule) }, { h: 'Description', v: (r) => r.note }, { h: 'State', m: 'e', v: (r) => (r.enabled ? st('On', 'blue') : st('Off')) }],
    fields: (r, fresh) => [...(fresh ? [{ name: 'name', label: 'Name' }] : []), { name: 'rule', label: 'Who gets it', type: 'area', rows: 3, value: r.rule || 'true' }, { name: 'note', label: 'Description', value: r.note }, { name: 'enabled', label: 'On', type: 'bool', value: !!r.enabled }],
    save: (v, it) => api('PUT', `/admin/flags/${enc(it.name || v.name)}`, { rule: v.rule, note: v.note, enabled: v.enabled }),
});
screens.secrets = async () => {
    const l = (await get('/admin/secrets')).data;
    const put = (n) => ask(n ? `Replace ${n}` : 'New secret', [...(n ? [] : [{ name: 'name', label: 'Name' }]), { name: 'value', label: 'Value', type: 'password' }], 'Save', (v) => (n || named(v), api('PUT', `/admin/secrets/${enc(n || v.name)}`, { value: v.value }))).then((ok) => ok && draw());
    return {
        title: 'Secrets',
        acts: [can('owner') && btn('New secret', { i: 'plus', k: 'p', do: 'new' })],
        on: { new: () => put(), change: (el) => put(el.dataset.v), drop: (el) => sure(`Delete ${el.dataset.v}`, 'Delete', () => api('DELETE', `/admin/secrets/${enc(el.dataset.v)}`)).then((ok) => ok && draw()) },
        main: grid([{ h: 'Name', m: 't', v: (n) => mono(n) }, { h: '', r: true, m: 'e', v: (n) => can('owner') && html`${ib('pencil', 'Replace', { do: 'change', v: n })}${ib('trash-2', 'Delete', { do: 'drop', v: n })}` }], l),
    };
};

/* ai */
const talk = [];
screens.ask = async () => ({
    title: 'Ask',
    on: { say: async (v) => (v.text.trim() && (talk.push({ q: v.text, a: (await post('/admin/ask', { text: v.text })).text }), draw())) },
    main: html`<div class="say">${talk.map((t) => html`<div class="ask">${t.q}</div><div>${t.a}</div>`)}</div>`,
    foot: false,
    bar: html`<form data-form="say" class="expr">${icon('message-circle')}<input name="text" aria-label="Question" placeholder="Ask about the schema"><span class="bad" data-bad=""></span></form>`,
});

/* logs */
const auditCols = [{ h: 'What', m: 't', v: (r) => r.action }, { h: 'Target', m: 's', v: (r) => r.about || mono(r.target.slice(0, 40)) }, { h: 'When', r: true, m: 'e', v: (r) => when(r.at) }, { h: 'Who', v: (r) => r.who || mono(r.actor.slice(0, 13)) }];
screens.logs = log('logs', {
    title: 'Requests', path: '/admin/logs', who: 'user_id', states: [['errors', 'Refused'], ['broken', 'Failed'], ['functions', 'Functions']],
    cols: [{ h: 'Status', m: 'e', v: (r) => (r.status ? st(r.status, r.status >= 500 ? 'bad' : r.status >= 400 ? 'attn' : 'blue') : '') }, { h: 'Method', m: 's', v: (r) => mono(r.method) }, { h: 'Path', m: 't', v: (r) => mono(r.path) }, { h: 'Who', v: (r) => r.who || (r.user_id && mono(r.user_id.slice(0, 13))) }, { h: 'Time', r: true, m: 's', v: (r) => (r.method === 'LOG' ? (me.personal ? r.detail : veil()) : `${Math.round(r.ms * 10) / 10} ms`) }, { h: 'When', r: true, v: (r) => when(r.at) }],
    head: (r) => mono(r.path),
    view: (r) => html`${kv([['Status', r.status], ['Method', r.method], ['Time', `${Math.round(r.ms * 10) / 10} ms`], ['When', new Date(r.at).toLocaleString()], ['Who', r.user_id && html`<a class="link" href="#people/${enc(r.user_id)}">${r.who || mono(r.user_id)}</a>`]])}${r.detail && html`<div class="pre">${r.detail}</div>`}`,
});
screens.audit = log('audit', {
    title: 'Audit', path: '/admin/audit', who: 'actor', cols: [0, 1, 3, 2].map((k) => auditCols[k]),
    head: (r) => r.action,
    view: (r) => html`${kv([['Target', r.about ? html`<a class="link" href="#people/${enc(r.target)}">${r.about}</a>` : mono(r.target)], ['Who', html`<a class="link" href="#people/${enc(r.actor)}">${r.who || mono(r.actor)}</a>`], ['When', new Date(r.at).toLocaleString()]])}${r.detail && r.detail !== '{}' && code(JSON.stringify(JSON.parse(r.detail), null, 2), 'json')}`,
});
const live = { rows: [], stop: null, tables: '' };
screens.live = async () => {
    const all = Object.keys(project.schema.tables);
    live.stop?.();
    const c = new AbortController();
    live.stop = () => c.abort();
    addEventListener('hashchange', live.stop, { once: true });
    const cols = [{ h: 'Table', m: 't', v: (r) => r.table }, { h: 'Action', m: 's', v: (r) => tag(r.action, r.action === 'delete' ? 'r' : 'b') }, { h: 'Record', m: 's', v: (r) => html`<a class="link mono" href="#data/${enc(r.table)}/${enc(r.id)}">${r.id.slice(0, 13)}</a>` }, { h: 'When', r: true, m: 'e', v: (r) => new Date(r.at).toTimeString().slice(0, 8) }];
    const say = (text) => {
        const d = document.querySelector('#live-state');
        if (d) d.textContent = text;
    };
    const listen = async (mark) => {
        const res = await fetch(`/events${query({ sub: JSON.stringify(all.slice(0, 50).map((table) => ({ table }))) })}`, { headers: { 'x-velesdb-admin': '1', ...(mark.id ? { 'last-event-id': mark.id } : {}) }, signal: c.signal });
        if (!res.ok) throw new Error(((await res.json().catch(() => null))?.error?.message) || `Status ${res.status}`);
        say('Listening');
        const r = res.body.pipeThrough(new TextDecoderStream()).getReader();
        let rest = '';
        for (;;) {
            const { value, done } = await r.read();
            if (done) throw new Error('The connection ended');
            const parts = (rest + value).split('\n\n');
            rest = parts.pop();
            let fresh = false;
            for (const p of parts) {
                mark.id = p.match(/^id: ?(.*)$/m)?.[1] ?? mark.id;
                if (!/^event: ?change$/m.test(p)) continue;
                live.rows.unshift({ ...JSON.parse(p.match(/^data: ?(.*)$/m)[1]), at: Date.now() });
                fresh = true;
            }
            live.rows.length = Math.min(live.rows.length, 200);
            const box = document.querySelector('.main');
            if (fresh && location.hash.startsWith('#live') && box) {
                const d = document.createElement('div');
                paint(d, grid(cols, live.rows));
                box.replaceChildren(...d.childNodes);
            }
        }
    };
    (async () => {
        const mark = {};
        while (!c.signal.aborted) {
            await listen(mark).catch((e) => !c.signal.aborted && say(`${e.message}, connecting again`));
            await new Promise((ok) => setTimeout(ok, 3000));
        }
    })();
    return { title: 'Live events', main: grid(cols, live.rows, { none: none('No changes yet') }), foot: html`<span id="live-state">Connecting</span>${all.length > 50 && html`<span class="attn">First 50 tables of ${all.length}</span>`}` };
};
const paint = (el, h) => (el.innerHTML = Object.getOwnPropertySymbols(h).map((s) => h[s])[0]);

/* panel */
let waking;
const wake = () => {
    if (!location.hash.startsWith('#instances')) return;
    if (document.querySelector('dialog[open]')) waking = setTimeout(wake, 2000);
    else draw();
};
const HOSTS = (h) => (h === 'docker' ? 'Docker' : `Uncloud, ${h}`);
const newInstance = (l) => [
    { name: 'name', label: 'Name', ph: 'shop' },
    { name: 'host', label: 'Host', type: 'select', options: l.hosts.map((h) => [h, HOSTS(h)]) },
    { name: 'machine', label: 'Machine', ph: 'any', when: `host=${l.hosts.filter((h) => h !== 'docker').join('|')}` },
    { name: 'address', label: 'Address', ph: l.address },
    { name: 'database', label: 'Database', type: 'select', options: [['sqlite', 'SQLite'], ['postgres', 'New Postgres'], ...(l.postgres ? [['shared', `New database on ${l.postgres}`]] : []), ['existing', 'Existing Postgres']] },
    { name: 'database_url', label: 'Postgres address', ph: 'postgres://user:password@host/name', when: 'database=existing' },
    ...limitFields(),
    { name: 'image', label: 'Image', ph: l.image },
    { name: 'origins', label: 'Allowed origins', ph: 'https://app.example.com' },
    { name: 'file_limit_mb', label: 'File limit, MB', type: 'number', value: 50 },
    { name: 'sign_up', label: 'Sign-up', type: 'bool', value: true },
    { name: 'analytics', label: 'Analytics', type: 'bool', value: false },
    { name: 'example', label: 'Example table', type: 'bool', value: false },
];
const limitsOf = ({ memory_mb, cpus, disk_mb }) => Object.fromEntries(Object.entries({ memory_mb, cpus, disk_mb }).map(([k, v]) => [k, v ? Number(v) : null]));
// `now` has what the panel set: `compose.yaml` rules the rest, and 0 is no limit.
const limitFields = (now) => [['memory_mb', 'Memory limit, MB'], ['cpus', 'CPU limit'], ['disk_mb', 'Disk limit, MB']].map(([name, label]) => ({ name, label, type: 'number', ph: now && now[name] == null && name !== 'disk_mb' ? 'as in compose.yaml' : 'none', value: now?.[name] || '', ...(name === 'cpus' && { step: 'any' }) }));
const limit = (label, n, say) => (n == null ? [] : [[label, n ? say(n) : 'none']]);
const makeInstance = ({ memory_mb, cpus, disk_mb, origins, file_limit_mb, sign_up, analytics, ...v }) =>
    post('/panel/instances', {
        ...v,
        ...limitsOf({ memory_mb, cpus, disk_mb }),
        settings: { origins: list(origins), file_limit_mb: Number(file_limit_mb), sign_up, analytics },
    });
/** The proxy of Uncloud drops requests while a service comes or goes. */
const instances = () => get('/panel/instances').catch((e) => (e.status ? Promise.reject(e) : new Promise((ok) => setTimeout(ok, 1500)).then(() => get('/panel/instances'))));
const STEPS = [['containers', 'Containers'], ['answer', 'First answer']];
const steps = (r) => {
    const at = STEPS.findIndex(([k]) => k === r.step);
    return kv(STEPS.map(([, name], n) => [name, n < at ? st('Done', 'blue') : n > at ? st('Waiting') : r.busy ? st('Now', 'light') : st('Failed', 'bad')]));
};
const DOING = { start: 'Starting', restart: 'Restarting', stop: 'Stopping', remove: 'Removing', limits: 'Applying' };
const lack = (text) => html`<div class="note">${icon('circle-alert')}<span>${text}</span></div>`;
screens.instances = async ([id]) => {
    const l = await instances();
    const it = l.data.find((x) => x.id === id);
    clearTimeout(waking);
    if (l.data.some((r) => r.busy)) waking = setTimeout(wake, 2000);
    const state = (r) => (r.busy ? st(DOING[r.busy], 'light') : r.state ? st('Running', 'blue') : r.error ? st(r.wanted ? 'No answer' : 'Failed', 'bad') : r.wanted ? st('No answer', 'bad') : st('Stopped'));
    const back = (r) => r.state && (r.state.backup ? when(r.state.backup.at) : html`<span class="attn">None</span>`);
    const run = (act) => async () => (await post(`/panel/instances/${id}/${act}`), draw());
    // The disk limit holds nothing back: the panel only says that it is passed.
    const taken = (r) => {
        const most = r.limits?.disk_mb;
        return most ? html`<span class="${r.state.size > most * 1e6 ? 'bad' : ''}">${size(r.state.size)} of ${size(most * 1e6)}</span>` : size(r.state.size);
    };
    return {
        title: 'Instances', at: 'instances', detail: !!it, back: it && 'instances', w: 360,
        acts: [can('owner') && btn('Postgres server', { i: 'database', do: 'postgres' }), can('owner') && btn('Add a server', { i: 'link', do: 'join' }), can('owner') && btn('New instance', { i: 'plus', k: 'p', do: 'new' })],
        on: {
            new: () => ask('New instance', newInstance(l), 'Create', makeInstance).then((r) => r && go(`instances/${r.id}`)),
            join: () => ask('Add a server', [{ name: 'name', label: 'Name' }, { name: 'url', label: 'Address', ph: 'https://' }, { name: 'code', label: 'Code from velesdb panel code', type: 'password' }], 'Add', (v) => post('/panel/instances', v)).then((r) => r && go(`instances/${r.id}`)),
            postgres: () => ask('Postgres server', [...(l.postgres ? [kv([['Now', mono(l.postgres)]])] : []), ...(l.vectors ? [lack(l.vectors)] : []), { name: 'url', label: 'Address with an administrator', type: 'password', ph: 'postgres://postgres:password@host:5432' }], 'Save', (v) => {
                if (!v.url.trim()) throw { message: '', fields: { url: 'is required' } };
                return post('/panel/postgres', v);
            }, { extra: l.postgres && html`${btn('Forget', { k: 'd', do: 'forget' })}<span class="sp"></span>` }).then(async (r) => r && (await draw(), r.vectors && show('Postgres server', lack(r.vectors)))),
            forget: async (el) => (await post('/panel/postgres', { url: '' }), el.closest('dialog').close(), draw()),
            open: async (el) => {
                const tab = open('', '_blank');
                if (!tab) throw { message: 'The browser blocked the new tab', fields: {} };
                // The opened server must not reach back into this page.
                tab.opener = null;
                try {
                    tab.location = (await post(`/panel/instances/${el.dataset.v}/open`)).url;
                } catch (e) {
                    tab.close();
                    throw e;
                }
            },
            start: run('start'),
            stop: () => sure(`Stop ${it.name}`, 'Stop', () => post(`/panel/instances/${id}/stop`)).then((ok) => ok && draw()),
            restart: run('restart'),
            limits: () => {
                // Only what was changed goes out: another owner may have set the rest meanwhile.
                const changed = (v) => Object.fromEntries(Object.entries(v).filter(([k, x]) => x !== String(it.limits[k] || '')).map(([k, x]) => [k, Number(x || 0)]));
                const note = it.wanted ? [lack('A change of memory or CPU restarts it')] : [];
                return ask(`Limits of ${it.name}`, [...note, ...limitFields(it.limits)], 'Apply', (v) => post(`/panel/instances/${id}/limits`, changed(v))).then((ok) => ok && draw());
            },
            drop: () => sure(`Remove ${it.name}`, 'Remove', () => api('DELETE', `/panel/instances/${id}`)).then(async (r) => {
                    if (!r) return;
                    if (r.folder) await new Promise((ok) => show('Data kept', kv([...(r.database ? [['Database', mono(r.database)]] : []), ['Volumes', mono(r.volumes.join('\n'))], ['Folder', mono(r.folder)]])).addEventListener('close', ok));
                    go('instances');
                }),
        },
        main: grid(
            [
                { h: 'Name', m: 't', v: (r) => r.name },
                { h: 'State', m: 'e', v: state },
                { h: 'Host', v: (r) => r.host && HOSTS(r.host) },
                { h: 'Database', v: (r) => r.database },
                { h: 'Address', m: 's', v: (r) => mono(r.url.replace(/^https?:\/\//, '')), small: (r) => html`${r.state?.size != null && html`${taken(r)}, `}${mono(r.url.replace(/^https?:\/\//, ''))}` },
                { h: 'Requests', r: true, v: (r) => r.state && num(r.state.requests) },
                { h: 'Failed', r: true, v: (r) => r.state && html`<span class="${r.state.errors ? 'bad' : ''}">${num(r.state.errors)}</span>` },
                { h: 'Size', r: true, v: (r) => r.state?.size != null && taken(r) },
                { h: 'Backup', v: back },
                { h: 'Version', v: (r) => r.state && html`<span class="${r.state.version === l.version ? '' : 'attn'}">${r.state.version}</span>` },
                { h: '', r: true, v: (r) => r.state && btn('Open', { i: 'external-link', do: 'open', v: r.id }) },
            ],
            l.data,
            { href: (r) => `#instances/${r.id}`, id: (r) => r.id, at: id, none: none('No instances yet', can('owner') && btn('New instance', { i: 'plus', do: 'new' })) },
        ),
        side: it && html`${sec(it.name, ib('x', 'Close', { href: '#instances' }))}<div class="row wrap" style="padding:10px 14px">${it.state && btn('Open', { i: 'external-link', k: 'p', do: 'open', v: it.id })}${it.host && !it.busy && can('developer') && (it.wanted ? html`${btn('Restart', { i: 'rotate-cw', do: 'restart' })}${btn('Stop', { i: 'square', do: 'stop' })}` : btn('Start', { i: 'play', do: 'start' }))}${it.limits && !it.busy && can('owner') && btn('Limits', { do: 'limits' })}</div>${kv([
            ['State', state(it)],
            ['Address', it.url],
            ...(it.host ? [['Host', HOSTS(it.host)], ['Database', it.database]] : []),
            ...(it.port ? [['Port', it.port]] : []),
            ...limit('Memory limit', it.limits?.memory_mb, (n) => `${num(n)} MB`),
            ...limit('CPU limit', it.limits?.cpus, num),
            ...limit('Disk limit', it.limits?.disk_mb, (n) => size(n * 1e6)),
            ...(it.state ? [['Project', it.state.name], ['Version', it.state.version], ['Requests, 24 h', num(it.state.requests)], ['Failed, 24 h', num(it.state.errors)], ['Failed jobs', num(it.state.failed_jobs)], ['Users', num(it.state.people)], ...(it.state.size != null ? [['Size', taken(it)]] : []), ['Backup', back(it)]] : []),
            ['Added', when(it.created_at)],
        ])}${it.step && (it.busy || !it.state) && html`${sec('Start')}${steps(it)}`}${it.error && html`${sec('Error')}<div class="pre bad">${it.error}</div>`}${can('owner') && !it.busy && html`<div class="end">${btn('Remove', { k: 'd', do: 'drop' })}</div>`}`,
    };
};

/* settings */
screens.settings = async () => {
    const v = await get('/admin/settings');
    const s = v.settings;
    const all = [
        { name: 'name', label: 'Name', value: s.name },
        { name: 'app_url', label: 'App address, for links in letters', value: s.app_url, ph: 'https://app.example.com' },
        { name: 'origins', label: 'Allowed origins', value: s.origins.join(', '), ph: 'https://app.example.com' },
        { name: 'sign_up', label: 'Sign-up', type: 'bool', value: s.sign_up },
        { name: 'password', label: 'Password', type: 'bool', value: s.password },
        { name: 'link', label: 'Email link', type: 'bool', value: s.link },
        { name: 'passkey', label: 'Passkeys', type: 'bool', value: s.passkey },
        { name: 'verify_email', label: 'Require a confirmed address', type: 'bool', value: s.verify_email },
        { name: 'mail_domains', label: 'Allowed mail domains', value: s.mail_domains.join(', '), ph: 'example.com' },
        { name: 'session_days', label: 'Session, days', type: 'number', value: s.session_days },
        { name: 'idle_days', label: 'Sign out when idle, days', type: 'number', value: s.idle_days },
        { name: 'file_limit_mb', label: 'File limit, MB', type: 'number', value: s.file_limit_mb },
        { name: 'file_quota_mb', label: 'Quota per person, MB', type: 'number', value: s.file_quota_mb || '', ph: 'none' },
        { name: 'requests_address', label: 'Requests a minute, one address', type: 'number', value: s.requests_address },
        { name: 'requests_person', label: 'Requests a minute, one person', type: 'number', value: s.requests_person },
        { name: 'requests_key', label: 'Requests a minute, one key', type: 'number', value: s.requests_key },
        { name: 'requests_table', label: 'Requests a minute to a table', value: s.requests_table.join(', '), ph: 'photos:60' },
        { name: 'log_days', label: 'Keep request logs, days', type: 'number', value: s.log_days },
        { name: 'event_days', label: 'Keep changes for reconnecting, days', type: 'number', value: s.event_days },
        { name: 'track_days', label: 'Keep analytics, days', type: 'number', value: s.track_days },
        { name: 'backup_hour', label: 'Daily backup at, UTC', type: 'select', options: [['', 'Off'], ...[...Array(24).keys()].map((h) => [h, `${String(h).padStart(2, '0')}:00`])], value: s.backup_hour ?? '' },
        { name: 'backup_keep', label: 'Keep backups', type: 'number', value: s.backup_keep },
        { name: 'analytics', label: 'Analytics', type: 'bool', value: s.analytics },
        { name: 'ai', label: 'AI', type: 'bool', value: s.ai },
        { name: 'read_only', label: 'Read only', type: 'bool', value: s.read_only },
        { name: 'closed', label: 'Closed for maintenance, message', value: s.closed },
    ];
    const HEAD = { sign_up: 'Sign-in', session_days: 'Sessions', file_limit_mb: 'Limits', backup_hour: 'Backups', analytics: 'Services', read_only: 'Maintenance' };
    const f = all.filter((x) => !project.panel || !['app_url', 'origins', 'mail_domains', 'file_limit_mb', 'file_quota_mb', 'requests_address', 'requests_person', 'requests_key', 'requests_table', 'event_days', 'track_days', 'analytics', 'ai', 'read_only'].includes(x.name)).flatMap((x) => (HEAD[x.name] ? [sec(HEAD[x.name]), x] : [x]));
    return {
        title: project.panel ? 'Panel' : 'Project',
        on: {
            save: async (x) => {
                const b = {};
                for (const [k, y] of Object.entries(x)) {
                    const n = k === 'backup_hour' ? (y === '' ? null : Number(y)) : Array.isArray(s[k]) ? list(y) : typeof s[k] === 'number' ? Number(y) : y;
                    if (JSON.stringify(n) !== JSON.stringify(s[k])) b[k] = n;
                }
                if (Object.keys(b).length) await api('PATCH', '/admin/settings', b);
                project.name = x.name;
                toast('Saved');
                draw();
            },
        },
        main: html`<div class="formbox">${editor(f, 'Save', { role: 'owner' })}</div>`,
        side: html`${sec('Services')}${kv([['Address', v.public_url], ['Files', v.services.files], ['Backups', v.services.backups], ...Object.entries(v.services.couriers).map(([k, x]) => [{ mail: 'Mail', sms: 'SMS', push: 'Push', webhook: 'Webhooks' }[k], x]), ['Providers', v.providers.join(', ')]])}`,
    };
};
screens.keys = book('keys', {
    title: 'API keys', new: 'New key', path: '/admin/keys', id: 'id', name: 'name', role: 'owner', change: false, gone: (r) => r.revoked_at,
    cols: [{ h: 'Name', m: 't', v: (r) => r.name }, { h: 'Key', v: (r) => mono(`${r.hint}…`) }, { h: 'Permissions', m: 's', v: (r) => mono(r.can.join(', ')) }, { h: 'From', v: (r) => mono(r.nets.join(', ')) }, { h: 'Last used', v: (r) => when(r.used_at) }, { h: 'State', m: 'e', v: (r) => (r.revoked_at ? st('Revoked') : r.expires_at && new Date(r.expires_at) < new Date() ? st('Expired') : st('Active', 'blue')) }],
    fields: () => [{ name: 'name', label: 'Name' }, { name: 'can', label: 'Permissions', type: 'area', rows: 3, ph: 'visits:read, visits:write' }, { name: 'days', label: 'Expires in days', type: 'number' }, { name: 'nets', label: 'Allowed addresses', ph: '10.0.0.0/8, 203.0.113.7' }],
    view: (r) => kv([['Permissions', mono(r.can.join(', '))], ['Allowed addresses', r.nets.length ? mono(r.nets.join(', ')) : 'Any'], ['Created', when(r.created_at)], ['Last used', when(r.used_at)], ['Expires', when(r.expires_at)], ['Revoked', when(r.revoked_at)]]),
    save: async (v) => ({ once: (await post('/admin/keys', { name: v.name, can: list(v.can), days: v.days ? Number(v.days) : null, nets: list(v.nets || '') })).key }),
});
screens.logins = book('logins', {
    title: 'Database logins', new: 'New login', path: '/admin/logins', id: 'login', name: 'name', role: 'owner', change: false,
    cols: [{ h: 'Name', m: 't', v: (r) => r.name }, { h: 'Login', m: 's', v: (r) => mono(r.login) }, { h: 'Sees as', m: 'e', v: (r) => (r.role ? tag(r.role) : html`<a class="link mono" href="#people/${enc(r.user_id)}">${r.user_id.slice(0, 13)}</a>`) }, { h: 'Created', r: true, v: (r) => when(r.created_at) }],
    fields: () => [{ name: 'name', label: 'Name', ph: 'Metabase' }, { name: 'role', label: 'Role', type: 'select', options: [['', 'None'], ...Object.keys(project.schema.roles)] }, { name: 'user', label: 'Or a person', to: 'users', ph: 'users' }],
    view: (r) => kv([['Login', mono(r.login)], ['Sees as', r.role || html`<a class="link mono" href="#people/${enc(r.user_id)}">${r.user_id}</a>`], ['Schema', mono('velesdb_data')], ['Rights', 'read'], ['Created', when(r.created_at)]]),
    save: async (v) => ({ once: (await post('/admin/logins', { name: v.name, role: v.role || null, user: v.role ? null : v.user || null })).url }),
});
screens.backups = async () => {
    const b = await get('/admin/backups');
    return {
        title: 'Backups',
        acts: [can('owner') && btn('Recovery key', { i: 'key', do: 'key' }), can('developer') && btn('Back up now', { i: 'archive', k: 'p', do: 'make' })],
        on: {
            make: async () => (toast('Working'), await post('/admin/backups'), toast('Done'), draw()),
            key: async () => {
                const k = (await get('/admin/backups/key')).key;
                show('Recovery key', html`<div class="keycard">${k}</div><div class="end">${btn('Copy', { i: 'copy', do: 'copy', v: k })}</div>`);
            },
            check: async (el) => {
                toast('Restoring a copy');
                const r = await post(`/admin/backups/${enc(el.dataset.v)}/check`);
                show(el.dataset.v, kv(Object.entries(r.rows).filter(([t, n]) => n && !t.startsWith('_')).map(([t, n]) => [t, num(n)]).concat([['Files', num(r.files)]])));
            },
            drop: (el) => sure(`Delete ${el.dataset.v}`, 'Delete', () => api('DELETE', `/admin/backups/${enc(el.dataset.v)}`)).then((ok) => ok && draw()),
        },
        main: grid(
            [{ h: 'Backup', m: 't', v: (r) => mono(r.name) }, { h: 'Size', r: true, m: 's', v: (r) => size(r.size) }, { h: '', r: true, m: 'e', v: (r) => html`${can('developer') && btn('Check', { do: 'check', v: r.name })} ${can('owner') && ib('trash-2', 'Delete', { do: 'drop', v: r.name })}` }],
            b.data,
        ),
    };
};
const LANGS = [['ts', 'TypeScript types', 'types.ts'], ['client', 'TypeScript client', 'client.ts'], ['zod', 'Zod', 'zod.ts'], ['openapi', 'OpenAPI', 'openapi.json'], ['schema', 'Schema', 'schema.toml'], ['rust', 'Rust', 'types.rs'], ['go', 'Go', 'types.go'], ['python', 'Python', 'types.py'], ['kotlin', 'Kotlin', 'Types.kt'], ['swift', 'Swift', 'Types.swift'], ['dart', 'Dart', 'types.dart'], ['function', 'Function in Rust', 'lib.rs']];
const SHELL = `velesdb login ${location.origin}\nvelesdb status\nvelesdb migration pull\nvelesdb migration diff name\nvelesdb gen ts --out types.ts\nvelesdb skill add\nclaude mcp add velesdb -- velesdb mcp`;
screens.tools = async ([w = 'ts']) => {
    const text = await get(`/admin/codegen/${enc(w)}`);
    const body = typeof text === 'string' ? text : JSON.stringify(text, null, 2);
    const l = LANGS.find((x) => x[0] === w);
    return {
        title: 'Developer tools', at: 'tools',
        acts: [btn('Copy', { i: 'copy', do: 'copy', v: body }), btn('Download', { i: 'download', k: 'p', do: 'get' })],
        on: { get: () => save(l[2], body) },
        main: code(body, { schema: 'toml', openapi: 'json' }[w]),
        w: 340,
        side: html`${sec('Generate')}${LANGS.map((x) => html`<a class="set" style="${x[0] === w ? 'background:var(--soft)' : ''}" href="#tools/${x[0]}"><span>${x[1]}</span></a>`)}${sec('Command line', ib('copy', 'Copy', { do: 'copy', v: SHELL }))}${code(SHELL, 'sh')}`,
    };
};
screens.team = async () => {
    const l = (await get('/admin/team')).data;
    const ROLES = ['viewer', 'developer', 'owner'];
    return {
        title: 'Studio team',
        acts: [can('owner') && btn('Add', { i: 'plus', k: 'p', do: 'add' })],
        on: {
            add: () =>
                ask('Add to the team', [{ name: 'email', label: 'Email', type: 'email' }, { name: 'role', label: 'Role', type: 'select', options: ROLES, value: 'developer' }, { name: 'personal', label: 'Personal data', type: 'bool', value: false }], 'Add', async (v) => {
                    const p = await get('/admin/people', { filter: `email == ${JSON.stringify(v.email.toLowerCase())}` });
                    const id = p.data[0]?.id || (await post('/admin/people', { email: v.email, invite: true })).id;
                    await api('PUT', `/admin/team/${id}`, { role: v.role, personal: v.personal });
                }).then((ok) => ok && draw()),
            role: (el) => api('PUT', `/admin/team/${el.dataset.v}`, { role: el.value }).then(() => toast('Saved')).finally(draw),
            personal: (el) => api('PUT', `/admin/team/${el.dataset.v}`, { role: l.find((r) => r.id === el.dataset.v).role, personal: el.getAttribute('aria-checked') !== 'true' }).then(() => toast('Saved')).finally(draw),
            drop: (el) => sure(`Remove ${l.find((r) => r.id === el.dataset.v).email} from the team`, 'Remove', () => api('DELETE', `/admin/team/${el.dataset.v}`)).then((ok) => ok && draw()),
        },
        main: grid(
            [
                { h: 'Person', m: 't', v: (r) => html`<span class="who">${av(r.name || r.email)}${r.name || r.email}</span>` },
                { h: 'Email', m: 's', v: (r) => r.email },
                { h: 'Last seen', v: (r) => when(r.last_seen) },
                { h: 'Personal data', m: 'e', v: (r) => (can('owner') && r.role !== 'owner' ? sw(r.personal, { label: 'Personal data', do: 'personal', v: r.id }) : r.personal && yes()), small: (r) => (r.personal || can('owner')) && html`<span class="under">Personal${can('owner') && r.role !== 'owner' ? sw(r.personal, { label: 'Personal data', do: 'personal', v: r.id }) : yes()}</span>` },
                { h: 'Role', m: 'e', v: (r) => (can('owner') ? html`<span class="in" style="width:120px"><select data-change="role" data-v="${r.id}" aria-label="Role">${ROLES.map((x) => html`<option ${x === r.role ? html`selected` : ''}>${x}</option>`)}</select></span>` : r.role) },
                { h: '', r: true, m: 'e', v: (r) => can('owner') && ib('trash-2', 'Remove', { do: 'drop', v: r.id }) },
            ],
            l,
        ),
    };
};
screens.account = async () => {
    const [s, k, m] = await Promise.all([get('/auth/sessions'), get('/auth/passkeys'), get('/auth/me')]);
    const at = (el) => el.dataset.v;
    return {
        title: 'My account',
        acts: [btn('Sign out', { i: 'log-out', do: 'out' })],
        on: {
            out: async () => (await post('/auth/sign-out'), location.replace('/studio')),
            end: async (el) => (await api('DELETE', `/auth/sessions/${at(el)}`), draw()),
            all: () => sure('Sign out everywhere', 'Sign out', () => post('/auth/sign-out', { everywhere: true })).then((ok) => ok && location.replace('/studio')),
            password: () => ask('Change password', [{ name: 'old', label: 'Current password', type: 'password', auto: 'current-password' }, { name: 'new', label: 'New password', type: 'password', auto: 'new-password' }], 'Save', (v) => post('/auth/password', v)).then((ok) => ok && toast('Saved')),
            key: () => ask('New passkey', [{ name: 'name', label: 'Name', value: 'This device' }], 'Continue', (v) => addPasskey(v.name)).then((ok) => ok && draw()),
            unkey: (el) => sure(`Delete ${k.data.find((r) => r.id === at(el)).name}`, 'Delete', () => api('DELETE', `/auth/passkeys/${at(el)}`)).then((ok) => ok && draw()),
            verify: async () => (await post('/auth/verify'), toast('Sent')),
            totp: async () => (await totp()) && draw(),
            untotp: () => sure('Turn off the authenticator app', 'Turn off', () => api('DELETE', '/auth/totp')).then((ok) => ok && draw()),
        },
        main: html`${kv([['Email', m.user.email], ['Studio role', m.admin]])}<div class="row wrap" style="padding:10px 14px">${m.user.email && !m.user.verified && btn('Confirm the address', { do: 'verify' })}${btn('Change password', { do: 'password' })}${m.totp ? btn('Turn off the authenticator app', { do: 'untotp' }) : btn('Authenticator app', { do: 'totp' })}</div>
${sec('Passkeys', btn('Add', { i: 'plus', k: 'g', do: 'key' }))}${grid([{ h: 'Name', m: 't', v: (r) => r.name }, { h: 'Added', m: 's', v: (r) => when(r.created_at) }, { h: 'Last used', v: (r) => when(r.used_at) }, { h: '', r: true, m: 'e', v: (r) => ib('trash-2', 'Delete', { do: 'unkey', v: r.id }) }], k.data, { none: none('No passkeys') })}
${sec('Sessions', btn('Sign out everywhere', { k: 'g', do: 'all' }))}${grid([{ h: 'Device', m: 't', v: (r) => html`${device(r.agent)} ${r.current && tag('This one', 'b')} ${r.admin && tag('Administrator', 'a')}` }, { h: 'Address', m: 's', v: (r) => r.ip }, { h: 'Signed in', v: (r) => when(r.created_at) }, { h: 'Seen', m: 's', v: (r) => when(r.seen_at) }, { h: '', r: true, m: 'e', v: (r) => !r.current && ib('x', 'Sign out', { do: 'end', v: r.id }) }], s.data)}`,
    };
};
