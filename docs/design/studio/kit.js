const S = {};
const wide = () => innerWidth > 760;
const i = (n) => `<svg class="i" data-i="${n}" aria-hidden="true"><use href="#i-${n}"/></svg>`;
const plain = (h) => h.replace(/<[^>]*>/g, '').trim();
const esc = (t) => t.replace(/&(?!\w+;)/g, '&amp;').replace(/</g, '&lt;').replace(/>/g, '&gt;');
const KW =
    'select|from|where|join|on|left|group by|order by|limit|as|and|or|not|null|desc|asc|insert|update|delete|into|values|create|index|table|alter|add|column|set|references|with|const|let|await|async|return|if|import|export|default|new|true|false|in|record|auth|interval|using|between|for|of';
const hl = (t) =>
    esc(t).replace(
        new RegExp(`(--[^\\n]*|\\/\\/[^\\n]*)|("[^"\\n]*"|'[^'\\n]*'|\`[^\`]*\`)|\\b(${KW})\\b|\\b(\\d[\\d_.]*)\\b`, 'gi'),
        (a, c, s, k, n) => (c ? `<q>${c}</q>` : s ? `<s>${s}</s>` : k ? `<k>${k}</k>` : `<n>${n}</n>`),
    );
const x = (t) => `<span class="mono">${hl(t)}</span>`;
const code = (t, cls = '', mark = {}) =>
    `<div class="code ${cls}">${t
        .split('\n')
        .map((l, n) => `<div class="${mark[n + 1] || ''}">${(cls.includes('raw') ? esc(l) : hl(l)) || ' '}</div>`)
        .join('')}</div>`;

let seed = 7;
const rnd = () => ((seed = (seed * 16807) % 2147483647) / 2147483647);
const hue = (n) => [262, 25, 320, 60, 290, 235, 350, 45][[...n].reduce((a, c) => a + c.charCodeAt(0), 0) % 8];
const av = (n, big = '') =>
    `<span class="av ${big}" style="--u:${hue(n)}">${n
        .split(' ')
        .map((w) => w[0])
        .slice(0, 2)
        .join('')}</span>`;
const who = (n) => `<span class="who">${av(n)}${n}</span>`;
const C = { blue: 'var(--brand)', attn: 'var(--attn2)', bad: 'var(--bad)', off: 'var(--faint)', light: 'var(--brand2)', s2: 'var(--s2)', s3: 'var(--s3)', line: 'var(--line2)' };
const st = (t, c = 'off', o = '') => `<span class="st ${o}" style="--c:${C[c]}">${t}</span>`;
const tag = (t, c = '') => `<span class="tag ${c}">${t}</span>`;
const btn = (l, o = {}) =>
    `<${o.to ? `a href="#${o.to}"` : 'button'} class="btn ${o.k || ''}" data-a="${l}">${o.i ? i(o.i) : ''}${l}${o.v ? i('chevron-down') : ''}</${o.to ? 'a' : 'button'}>`;
const ib = (ic, l, to) => `<${to ? `a href="#${to}"` : 'button'} class="ib" aria-label="${l}" title="${l}" data-a="${l}">${i(ic)}</${to ? 'a' : 'button'}>`;
const sw = (on, l = 'Turn on') => `<button class="sw" role="switch" aria-label="${l}" aria-checked="${!!on}"></button>`;
const inp = (v, o = {}) =>
    `<label class="in">${o.i ? i(o.i) : ''}<input class="${o.mono ? 'mono' : ''}" aria-label="${o.l || 'Value'}" type="${o.t || 'text'}" value="${v.replace(/"/g, '&quot;')}" placeholder="${o.ph || ''}">${o.e ? i(o.e) : ''}</label>`;
const pick = (v, ic) => `<button class="in">${ic ? i(ic) : ''}<span>${v}</span>${i('chevron-down')}</button>`;
const kv = (rows, cls = '') => `<div class="kv ${cls}">${rows.map(([a, b]) => `<div>${a}</div><div>${b}</div>`).join('')}</div>`;
const set = (l, c) => `<div class="set"><span>${l}</span>${c}</div>`;
const sec = (t, ...a) => `<div class="sec"><span>${t}</span><span class="sp"></span>${a.join('')}</div>`;
const pane = (s, t, body, ...a) => `<section class="pane" style="--s:${s}"><header><span>${t}</span><span class="sp"></span>${a.join('')}</header>${body}</section>`;
const meter = (p, c = 'blue') => `<span class="meter"><i style="width:${p}%;--c:${C[c]}"></i></span>`;
const more = () => ib('ellipsis', 'More');
const cb = (on) => `<span class="cb ${on ? 'on' : ''}">${on ? i('check') : ''}</span>`;

const hist = (n, f) => `<span class="sum">${Array.from({ length: n }, (_, k) => `<i style="height:${Math.round(20 + 80 * (f ? f(k / n) : rnd()))}%"></i>`).join('')}</span>`;
const parts = (...p) => `<span class="sum split-bar">${p.map(([w, c]) => `<i style="flex:${w};background:${C[c]}"></i>`).join('')}</span>`;
const says = (t) => `<span class="sum">${t}</span>`;

const unlink = (h) => h.replace(/<a ([^>]*?)href="#/g, '<button $1data-href="#').replace(/<\/a>/g, '</button>');

// col: [label, {i, m: t|s|e|l, r, sum, w}] where m is the place of the value in a phone row
function grid(cols, rows, o = {}) {
    cols = cols.map((c) => (Array.isArray(c) ? { h: c[0], ...c[1] } : { h: c }));
    const name = (c, v) => (c.lb || (c.r && /^[\d,.K]+$/.test(plain(String(v)))) ? `<span class="faint">${c.h.toLowerCase()}</span> ${v}` : v);
    const at = (r, m) => cols.map((c, k) => (c.m === m && r.c[k] !== '' ? name(c, r.c[k]) : '')).filter(Boolean);
    const extra = !o.whole && cols.some((c) => !c.m && c.h);
    rows = rows.map((r) => (Array.isArray(r) ? { c: r } : r));
    const shown = cols.filter((c) => !c.ph);
    return `<div class="list ${o.cells ? 'cells' : ''}"><table><thead><tr>${o.check ? `<th style="width:30px">${cb()}</th>` : ''}${shown
        .map((c) => `<th class="${c.r ? 'r' : ''} ${c.wx ? 'wx' : ''}" style="${c.w ? `width:${c.w}` : ''}"><span>${c.i ? i(c.i) : ''}${c.h}</span>${c.sum || (o.sums ? says('&nbsp;') : '')}</th>`)
        .join('')}</tr></thead><tbody>${rows
        .map(
            (r) =>
                `<tr class="${r.sel ? 'sel' : ''}" ${r.to ? `data-href="#${r.to}"` : ''}>${o.check ? `<td>${cb(r.on)}</td>` : ''}${r.c.map((v, k) => (cols[k].ph ? '' : `<td class="${cols[k].r ? 'r' : ''} ${cols[k].wx ? 'wx' : ''}">${v}</td>`)).join('')}</tr>`,
        )
        .join('')}</tbody></table>${rows
        .map((r) => {
            const t = r.to && !extra ? 'a' : 'div';
            const l = at(r, 'l')[0];
            const e = at(r, 'e');
            return `<${t} class="mrow" ${r.to && !extra ? `href="#${r.to}"` : ''}>${l ? `<span class="lead">${l}</span>` : ''}<${extra ? 'button data-row' : 'div'} class="txt"><b>${at(r, 't').join(' ')}</b><small>${at(r, 's')
                .map((v) => `<span>${v}</span>`)
                .join('')}</small></${extra ? 'button' : 'div'}>${extra ? `<template>${kv(cols.map((c, k) => [c.h, r.c[k]]).filter((p) => p[0] && (plain(String(p[1])) || /<(svg|button|span class="(meter|sum))/.test(p[1]))), 'lines')}${r.to ? `<div class="end"><a class="btn p" href="#${r.to}">Open</a></div>` : ''}</template>` : ''}${e.map((v) => `<span>${t === 'a' ? unlink(String(v)) : v}</span>`).join('')}</${t}>`;
        })
        .join('')}</div>`;
}

// stacked columns; series [[color, values]]
function bars(series, max, unit = '', labels = [], h) {
    const n = series[0][1].length;
    return `<div class="chart" style="${h ? `--ch:${h}px` : ''}">${[1, 0.5].map((f) => `<u style="bottom:${f * 100}%"><span>${unit}${max * f >= 1000 ? (max * f) / 1000 + 'K' : max * f}</span></u>`).join('')}${Array.from(
        { length: n },
        (_, k) => `<div title="${series.map((s) => s[2] + ' ' + s[1][k]).join(', ')}">${series
            .map(([c, v]) => (v[k] ? `<i style="height:${(v[k] / max) * 100}%;background:${C[c]}"></i>` : ''))
            .reverse()
            .join('')}</div>`,
    ).join('')}</div><div class="xs">${labels.map((l) => `<span>${l}</span>`).join('')}</div>`;
}
function lines(series, max, unit, labels, h) {
    const p = (v) => v.map((y, k) => `${k ? 'L' : 'M'}${(k / (v.length - 1)) * 100} ${100 - (y / max) * 100}`).join('');
    return `<div class="chart" style="${h ? `--ch:${h}px` : ''}">${[1, 0.5].map((f) => `<u style="bottom:${f * 100}%"><span>${max * f}${unit}</span></u>`).join('')}<svg viewBox="0 0 100 100" preserveAspectRatio="none">${series
        .map(([c, v]) => `<path d="${p(v)}" fill="none" stroke="${C[c]}" stroke-width="2" stroke-linejoin="round" vector-effect="non-scaling-stroke"/>`)
        .join('')}</svg></div><div class="xs">${labels.map((l) => `<span>${l}</span>`).join('')}</div>`;
}
const day = (n, base, amp) => Array.from({ length: n }, (_, k) => Math.round(base + amp * Math.max(0, Math.sin((((k / n) * 24 + 13) % 24 - 6) * 0.23)) * (0.85 + rnd() * 0.3)));

function city(w, h, step = 46, pins = '', view = `0 0 ${w} ${h}`) {
    const keep = seed;
    seed = 41;
    const P = (a, b) => {
        const s = Math.sin(a * 12.9 + b * 78.2) * 43758.5;
        const t = Math.sin(a * 39.3 + b * 11.1) * 24634.6;
        const X = a * step + (s - Math.floor(s) - 0.5) * step * 0.34 - 60;
        const Y = b * step * 0.8 + (t - Math.floor(t) - 0.5) * step * 0.3 - 80;
        return [X + Y * 0.22, Y - X * 0.12 + w * 0.06];
    };
    let d = '';
    for (let a = -3; a < w / step + 4; a++)
        for (let b = -1; b < h / (step * 0.8) + 5; b++) {
            const q = [P(a, b), P(a + 1, b), P(a + 1, b + 1), P(a, b + 1)];
            const cx = q.reduce((t, p) => t + p[0], 0) / 4;
            const cy = q.reduce((t, p) => t + p[1], 0) / 4;
            const g = (e) => (e % 4 === 0 ? 5 : 1.6);
            const pts = q.map(([X, Y], k) => {
                const dx = X < cx ? g(a) : g(a + 1);
                const dy = Y < cy ? g(b) : g(b + 1);
                return `${(X + (X < cx ? dx : -dx)).toFixed(1)},${(Y + (Y < cy ? dy : -dy)).toFixed(1)}`;
            });
            const park = Math.hypot(cx - w * 0.3, (cy - h * 0.42) * 1.8) < w * 0.09 || Math.hypot(cx - w * 0.83, cy - h * 0.8) < w * 0.06;
            d += `<polygon points="${pts.join(' ')}" fill="var(--${park ? 'park' : 'block'})"/>`;
        }
    seed = keep;
    const r = `M-20 ${h * 0.3}C${w * 0.12} ${h * 0.16} ${w * 0.2} ${h * 0.3} ${w * 0.34} ${h * 0.24}S${w * 0.5} ${h * 0.5} ${w * 0.62} ${h * 0.55}S${w * 0.82} ${h * 0.62} ${w + 20} ${h * 0.92}`;
    return `<svg viewBox="${view}" preserveAspectRatio="xMidYMid slice"><rect width="${w}" height="${h}" fill="var(--land)"/>${d}<path d="${r}" stroke="var(--land)" stroke-width="${step * 0.62}" fill="none"/><path d="${r}" stroke="var(--water)" stroke-width="${step * 0.4}" fill="none"/>${pins}</svg>`;
}
const pin = (X, Y, n, c = 'blue') =>
    n
        ? `<circle cx="${X}" cy="${Y}" r="${10 + Math.sqrt(n) * 1.3}" fill="${C[c]}" stroke="var(--bg)" stroke-width="2"/><text x="${X}" y="${Y + 4}" text-anchor="middle" style="fill:var(--bg);font-weight:600">${n}</text>`
        : `<circle cx="${X}" cy="${Y}" r="6" fill="${C[c]}" stroke="var(--bg)" stroke-width="2"/>`;

const PICS = [
    ['#c9d2e4', '<rect x="30" y="16" width="40" height="58" rx="5" fill="#f7f8fb"/><circle cx="50" cy="40" r="10" fill="#8c9bbd"/><path d="M38 74v26M50 74v26M62 74v26" stroke="#b9744a" stroke-width="4"/>'],
    ['#dcd3c8', '<path d="M18 30h64v44H18z" fill="#f8f6f2"/><path d="M26 30v44M36 30v44M46 30v44M56 30v44M66 30v44M76 30v44" stroke="#cfc5b8" stroke-width="3"/>'],
    ['#3d4354', '<circle cx="50" cy="50" r="27" fill="#eef0f5"/><path d="M50 50 64 36" stroke="#c9302c" stroke-width="4"/><path d="M29 62a24 24 0 1 1 42 0" stroke="#8a93a8" stroke-width="3" fill="none"/>'],
    ['#b7bdc9', '<path d="M0 36h52a12 12 0 0 1 12 12v52" stroke="#8a5a3c" stroke-width="13" fill="none"/><path d="M42 26v20M54 60h20" stroke="#6d4329" stroke-width="7"/>'],
    ['#e2e4ea', '<rect x="24" y="26" width="52" height="50" rx="6" fill="#59637c"/><rect x="32" y="36" width="36" height="13" rx="2" fill="#dfe6d8"/><path d="M36 60h28" stroke="#aeb6c8" stroke-width="4"/>'],
    ['#8d8478', '<path d="M0 66h100v34H0z" fill="#5a6f94"/><path d="M12 0v66M84 0v66" stroke="#6e665b" stroke-width="8"/><path d="M12 24h72" stroke="#b9744a" stroke-width="5"/>'],
];
const pic = (n, w = 20, h = w) => `<span class="pic" style="width:${typeof w === 'number' ? w + 'px' : w};height:${typeof h === 'number' ? h + 'px' : h}"><svg viewBox="0 0 100 100" preserveAspectRatio="xMidYMid slice"><rect width="100" height="100" fill="${PICS[n % 6][0]}"/>${PICS[n % 6][1]}</svg></span>`;

// [key, label, count, route, icon]
const TABLES = [
    ['contracts', 'contracts', '1,122'],
    ['customers', 'customers', '3,204'],
    ['devices', 'devices', '0'],
    ['invoices', 'invoices', '8,911'],
    ['messages', 'messages', '96K'],
    ['parts', 'parts', '862'],
    ['photos', 'photos', '41K'],
    ['payments', 'payments', '1,930'],
    ['teams', 'teams', '14'],
    ['visits', 'visits', '12K'],
];
const NAV = [
    ['overview', 'Overview', 'house', 'overview', [['', [['overview', 'Today', '', 'overview', 'activity'], ['advisor', 'Advisor', '9', 'advisor', 'shield-alert'], ['alerts', 'Alerts', '6', 'alerts', 'bell'], ['usage', 'Usage', '', 'usage', 'gauge']]]]],
    ['data', 'Data', 'database', 'tables', [
        ['', [['tables', 'All tables', '', 'tables', 'layers'], ['sql', 'SQL', '', 'sql', 'terminal'], ['diagram', 'Diagram', '', 'diagram', 'waypoints'], ['changes', 'Changes', '4', 'changes', 'file-diff']]],
        ['Pinned', [['visits', 'visits', '12K', 'records', 'table'], ['customers', 'customers', '3,204', 'records', 'table']]],
        ['Tables', TABLES.filter((t) => !['visits', 'customers'].includes(t[0])).map((t) => [...t, t[0] === 'devices' ? 'empty' : 'records', 'table']), 'newtable'],
        ['System', [['users', 'users', '3,418', 'fields', 'lock']]],
        ['Views', [['by_day', 'visits_by_day', '365', 'records', 'eye'], ['revenue', 'revenue_by_month', '24', 'records', 'eye']]],
        ['Queries', [['nearby', 'nearby_visits', '', 'query', 'braces'], ['load', 'team_load', '', 'query', 'braces']], 'query'],
    ]],
    ['files', 'Files', 'folder', 'files', [['Buckets', [['photos', 'visit-photos', '14 GB', 'files', 'image'], ['docs', 'documents', '3.1 GB', 'files', 'file-text'], ['avatars', 'avatars', '210 MB', 'files', 'users'], ['exports', 'exports', '1.2 GB', 'files', 'archive']], 'bucket'], ['', [['bucket', 'Bucket settings', '', 'bucket', 'sliders-horizontal']]]]],
    ['people', 'People', 'users', 'people', [['', [['people', 'Users', '3,418', 'people', 'user'], ['roles', 'Roles', '5', 'roles', 'shield']]], ['Signing in', [['signin', 'Auth providers', '', 'signin', 'log-in'], ['provider', 'Clerk and OIDC', '', 'provider', 'plug'], ['protection', 'Security', '', 'protection', 'fingerprint-pattern'], ['screens', 'Login pages', '', 'screens', 'smartphone']]]]],
    ['stats', 'Analytics', 'chart-no-axes-column', 'traffic', [['', [['traffic', 'Traffic', '', 'traffic', 'globe'], ['events', 'Events', '13', 'events', 'mouse-pointer-2'], ['funnel', 'Funnels', '2', 'funnel', 'funnel'], ['retention', 'Retention', '', 'retention', 'repeat'], ['groups', 'Groups', '6', 'groups', 'users'], ['boards', 'Boards', '5', 'boards', 'layout-dashboard'], ['tracking', 'Tracking', '', 'tracking', 'sliders-horizontal']]]]],
    ['mail', 'Mail', 'mail', 'mail', [['', [['mail', 'Templates', '11', 'mail', 'layout-template'], ['sent', 'Sent', '', 'sent', 'send'], ['senders', 'Sending', '', 'senders', 'at-sign'], ['blocked', 'Blocked', '38', 'blocked', 'ban']]]]],
    ['functions', 'Functions', 'zap', 'functions', [['', [['functions', 'All functions', '9', 'functions', 'zap'], ['jobs', 'Queue', '27', 'jobs', 'list'], ['schedule', 'Schedule', '7', 'schedule', 'calendar'], ['webhooks', 'Webhooks', '4', 'webhooks', 'webhook'], ['component', 'Components', '3', 'components', 'box'], ['flags', 'Flags', '5', 'flags', 'flag'], ['secrets', 'Secrets', '8', 'secrets', 'lock']]], ['Scripts', ['notify_customer', 'price_visit', 'plan_route', 'sync_datev', 'stripe_hook'].map((f) => [f, f, '', 'function', 'file-code'])]]],
    ['ai', 'AI', 'sparkles', 'assistant', [['', [['assistant', 'Ask', '', 'assistant', 'message-circle'], ['agents', 'Agents', '1', 'agents', 'bot'], ['vectors', 'Search', '', 'vectors', 'search'], ['models', 'Models', '', 'models', 'cpu'], ['prompts', 'Prompts', '6', 'prompts', 'text']]]]],
    ['logs', 'Logs', 'scroll-text', 'requests', [['', [['requests', 'Requests', '', 'requests', 'arrow-down-up'], ['live', 'Live events', '', 'live', 'radio'], ['audit', 'Audit', '', 'audit', 'eye']]]]],
    ['settings', 'Settings', 'settings', 'project', [['', [['project', 'Project', '', 'project', 'settings'], ['keys', 'API keys', '5', 'keys', 'key'], ['server', 'Server', '', 'server', 'server'], ['backups', 'Backups', '', 'backups', 'archive'], ['cli', 'Developer tools', '', 'cli', 'terminal'], ['team', 'Studio team', '4', 'team', 'users'], ['account', 'My account', '', 'account', 'user']]]]],
];
const PNAV = [
    ['inst', 'Instances', 'layers', 'instances', [['', INST_NAV()]]],
    ['hosts', 'Servers', 'server', 'hosts', [['', [['hosts', 'All servers', '3', 'hosts', 'server']]]]],
    ['upd', 'Updates', 'download', 'updates', [['', [['updates', 'Waiting', '9', 'updates', 'download']]]]],
    ['pteam', 'People', 'users', 'pteam', [['', [['pteam', 'People', '5', 'pteam', 'users']]]]],
    ['pact', 'Activity', 'scroll-text', 'pactivity', [['', [['pactivity', 'Activity', '', 'pactivity', 'scroll-text']]]]],
    ['pset', 'Settings', 'settings', 'panelset', [['', [['panelset', 'Panel', '', 'panelset', 'settings']]]]],
];
function INST_NAV() {
    return [['instances', 'All instances', '10', 'instances', 'layers'], ...['Fieldwork', 'Fieldwork staging', 'Clay studio', 'Chat', 'Bike routes', 'Recipes', 'Prices bot', 'Old shop', 'Clinic demo', 'Office at home'].map((n) => [n, n, '', 'instance', 'box'])];
}
let now;
const nav = () => (now?.panel ? PNAV : NAV);
const phoneTabs = () => (now?.panel ? ['inst', 'hosts', 'upd', 'pteam'] : ['overview', 'data', 'people', 'logs']);
const secOf = (k) => nav().find((n) => n[0] === k);
const tabsOf = (list, on) => list.map(([l, r, c]) => `<${S[r] ? `a href="#${r}"` : 'button'} class="${r === on ? 'on' : ''}" ${r === on ? 'aria-current="page"' : ''}>${l}${c ? `<span class="faint">${c}</span>` : ''}</${S[r] ? 'a' : 'button'}>`).join('');
const TT = [['Records', 'records'], ['Fields', 'fields', '19'], ['Access', 'access'], ['API', 'api'], ['Options', 'options']];

const side = (title, acts, body, foot = '', back) =>
    `<div class="sec">${back ? `<a class="ib phone" href="#${back}" aria-label="Back">${i('chevron-left')}</a>` : ''}<h2 style="font-size:inherit;overflow:hidden;text-overflow:ellipsis">${title}</h2><span class="sp"></span>${acts}${back ? `<a class="ib desk" href="#${back}" aria-label="Close">${i('x')}</a>` : ''}</div>${body}${foot ? `<div class="end">${foot}</div>` : ''}`;

function ctx(sec, at, phone) {
    const link = phone ? 'it' : '';
    return secOf(sec)[4]
        .map(
            ([h, items, add]) =>
                (h ? `<h3>${h}${add && !phone ? `<a href="#${add}" aria-label="Add" style="height:16px;padding:0">${i('plus')}</a>` : ''}</h3>` : '') +
                items.map(([k, l, c, to, ic]) => `<a class="${link} ${k === at ? 'on' : ''}" href="#${to}">${i(ic)}<span>${l}</span>${c ? `<em>${c}</em>` : ''}</a>`).join('') +
                (add && phone ? `<a class="it" href="#${add}">${i('plus')}<span>${add === 'newtable' ? 'New table' : add === 'bucket' ? 'New bucket' : 'New query'}</span></a>` : ''),
        )
        .join('');
}
const WAITS = { overview: 4, data: 4, functions: 3, ai: 1 };
const allMenu = () =>
    `<a class="it" href="#search">${i('search')}<span>Search</span></a>${now.panel ? '' : `<a class="it" href="#instances">${i('layers')}<span>All instances</span></a>`}${nav().map(([k, l, ic]) => `<button class="it" data-sec="${k}">${i(ic)}<span>${l}</span><em>${WAITS[k] ? tag(WAITS[k], 'a') : ''}</em>${i('chevron-right')}</button>`).join('')}<button class="it" data-theme-flip>${i('moon')}<span>Theme</span></button>`;

const SPRITE = document.getElementById('icons').outerHTML;
function draw() {
    const id = location.hash.slice(1) || 'overview';
    const s = S[id] || S.overview;
    now = { id, ...s };
    seed = 7;
    const v = (k) => (typeof s[k] === 'function' ? s[k]() : s[k] || '');
    document.title = `${plain(s.title || id)} | Studio`;
    document.body.className = `${s.bare ? 'bare' : ''} ${s.detail ? 'detail' : ''}`;
    const acts = s.acts || [];
    const main = acts.find((a) => a[1]?.k?.startsWith('p'));
    const rest = acts.filter((a) => a !== main);
    document.body.innerHTML = `
<div id="top">${s.panel ? `<a class="pick" href="#instances"><span class="logo">V</span><b>Panel</b></a>` : `<a class="pick" href="#instances" title="All instances">${i('layers')}</a><a class="pick" href="#overview">${mk('Fieldwork')}<b>Fieldwork</b></a><a class="pick" href="#changes">${i('git-branch')}main${i('chevrons-up-down')}</a>`}
<a class="find" href="#search">${i('search')}<span class="sp">Search</span><kbd>Ctrl K</kbd></a>
${s.panel ? '' : `<a class="btn" href="#changes" style="background:var(--bg)">${i('file-diff')}Changes 4</a>`}<button class="ib" data-theme-flip aria-label="Theme">${i('moon')}</button><a class="ib" href="#account" aria-label="My account">${av('Alex O')}</a></div>
<nav id="nav" aria-label="Sections">${nav().map(([k, l, ic, to]) => `<a href="#${to}" class="${k === s.sec ? 'on' : ''}">${i(ic)}<span>${l}</span>${k === 'overview' ? '<span class="dot"></span>' : k === 'ai' ? '<span class="dot"></span>' : ''}</a>`).join('')}${s.sec === 'data' ? `<label class="in seek">${i('search')}<input aria-label="Find a table" placeholder="Find a table"></label>` : '<span class="seek"></span>'}<div id="ctx">${s.sec ? ctx(s.sec, s.at) : ''}</div></nav>
<main id="sheet">${
        s.bare
            ? v('main')
            : `<header class="head">${s.back ? `<a class="ib phone" href="#${s.back}" aria-label="Back" style="margin-left:-12px">${i('chevron-left')}</a>` : ''}<button class="title" data-ctx><span class="names"><h1>${s.title}</h1><small class="phone">${s.panel ? `${i('layers')}Panel` : `${i('git-branch')}Fieldwork, main`}</small></span><span class="phone">${i('chevron-down')}</span></button>${s.tabs ? `<nav class="tabs" aria-label="Views">${tabsOf(s.tabs, s.tab || id)}</nav>` : ''}<span class="sp desk"></span>${rest.filter((a) => !a[1]?.ph).map((a) => `<span class="desk">${btn(...a)}</span>`).join('')}${s.panel ? '' : `<a class="ib phone count" href="#changes" aria-label="4 changes">${i('file-diff')}<em>4</em></a>`}${main ? (main[1].i === 'plus' ? btn(...main) : `<span class="desk">${btn(...main)}</span>`) : ''}${rest.length ? `<button class="ib phone" data-rest aria-label="More">${i('ellipsis')}</button>` : ''}</header>
${v('note')}${s.bar ? `<div class="bar">${v('bar')}</div>` : ''}
<div class="split">${s.main ? `<div class="main ${s.fill ? 'fill' : ''}">${v('main')}</div>` : ''}${s.side ? `<aside class="side" style="${s.w ? `--side:${s.w}px` : ''}">${v('side')}</aside>` : ''}</div>${v('under')}${main && main[1].i !== 'plus' ? `<div class="end go phone">${btn(...main)}</div>` : ''}${s.foot ? `<footer class="foot">${v('foot')}</footer>` : ''}`
    }${v('over')}</main>
<nav id="dock" aria-label="Main">${phoneTabs()
        .map((k) => secOf(k))
        .map(([k, l, ic, to]) => `<a href="#${to}" class="${k === s.sec ? 'on' : ''}">${i(ic)}${l}${k === 'overview' ? '<span class="dot"></span>' : ''}</a>`)
        .join('')}<button data-all class="${s.sec && !phoneTabs().includes(s.sec) ? 'on' : ''}">${i('menu')}${s.sec && !phoneTabs().includes(s.sec) ? secOf(s.sec)[1] : 'More'}</button></nav><dialog></dialog>${SPRITE}`;
    if (s.row !== undefined) document.querySelectorAll('.main tbody tr')[s.row]?.classList.add('sel');
}
function sheet(html) {
    const d = document.querySelector('dialog');
    d.innerHTML = html;
    if (!d.open) d.showModal();
}
function flip() {
    const r = document.documentElement;
    r.dataset.theme = r.dataset.theme === 'dark' ? 'light' : 'dark';
}
addEventListener('click', (e) => {
    const t = e.target;
    if (t.matches('dialog')) return t.close();
    const g = (q) => t.closest(q);
    if (g('[data-theme-flip]')) return flip();
    if (g('[data-ctx]') && !wide()) return sheet(now.sec ? ctx(now.sec, now.at, true) : allMenu());
    if (g('[data-row]')) return sheet(g('.mrow').querySelector('template').innerHTML);
    if (g('[data-all]')) return sheet(allMenu());
    if (g('[data-sec]')) return (document.querySelector('dialog').innerHTML = `<button class="it" data-all>${i('chevron-left')}<span>All sections</span></button>${ctx(g('[data-sec]').dataset.sec, '', true)}`);
    if (g('[data-rest]')) return sheet((now.acts || []).filter((a) => !a[1]?.k?.startsWith('p')).map(([l, o = {}]) => `<${o.to ? `a href="#${o.to}"` : 'button'} class="it ${o.k === 'd' ? 'bad' : ''}" data-a="${l}">${i(o.i || 'chevron-right')}<span>${l}</span></${o.to ? 'a' : 'button'}>`).join(''));
    const s = g('.sw');
    if (s) e.preventDefault();
    if (s) return s.setAttribute('aria-checked', s.getAttribute('aria-checked') !== 'true');
    const go = g('button[data-href]');
    if (go) {
        e.preventDefault();
        return (location.hash = go.dataset.href);
    }
    const h = g('[data-href]');
    if (h && !g('a,button')) location.hash = h.dataset.href;
    if (g('dialog a')) document.querySelector('dialog').close();
});
addEventListener('input', (e) => {
    if (e.target.closest('.seek')) document.querySelectorAll('#ctx a').forEach((a) => (a.hidden = !a.textContent.includes(e.target.value)));
});
addEventListener('keydown', (e) => {
    if ((e.ctrlKey || e.metaKey) && e.key === 'k') {
        e.preventDefault();
        location.hash = 'search';
    }
    if (e.key === 'Escape' && now.back) location.hash = now.back;
});
addEventListener('hashchange', draw);
matchMedia('(max-width: 760px)').addEventListener('change', draw);
