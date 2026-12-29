// node check.mjs [shots]: about 2 minutes; proves that every screen exists on a phone with everything the desktop has
import fs from 'node:fs';
import { createRequire } from 'node:module';
const { chromium } = createRequire((process.env.CHAT || '/home/alex/.t3/projects/chat/') + 'package.json')('playwright');
const url = new URL('../studio.html', import.meta.url).href;
const shots = process.argv[2];
const b = await chromium.launch();
const bad = [];
const open = async (w, h) => {
    const p = await b.newPage({ viewport: { width: w, height: h }, deviceScaleFactor: 1.5, hasTouch: w < 500 });
    p.on('pageerror', (e) => bad.push(`${w}: ${e.message}`));
    await p.goto(url);
    await p.evaluate(() => document.fonts.ready);
    return p;
};
const go = (p, id) => p.evaluate((h) => { document.querySelector('dialog')?.close(); location.hash = h; }, id).then(() => p.waitForTimeout(40));
const desk = await open(1440, 900);
const small = await open(1100, 760);
const phone = await open(390, 844);
const ids = await desk.evaluate('Object.keys(S)');
const seen = () => {
    const vis = (e) => e.getClientRects().length > 0 && getComputedStyle(e).visibility !== 'hidden';
    return [...(document.querySelector('.pop') || document).querySelectorAll('[data-a]')].filter(vis).map((e) => e.dataset.a);
};
const probe = (small) => {
    const out = [];
    const vis = (e) => e.getClientRects().length > 0;
    const name = (e) => (e.getAttribute('aria-label') || e.textContent).trim().slice(0, 40);
    if (document.documentElement.scrollWidth > innerWidth) out.push('page is wider than the window');
    for (const e of document.querySelectorAll('.main,.side,.split,.pop,.head')) {
        if (vis(e) && !e.matches('.detail .main') && !(innerWidth > 760 && (e.matches('.head') || e.querySelector('.cells'))) && e.scrollWidth > e.clientWidth + 1 && !e.querySelector('.erd')) out.push(`sideways: ${e.className} ${e.scrollWidth}>${e.clientWidth} ${[...e.querySelectorAll('*')].filter((q) => q.getBoundingClientRect().right > e.getBoundingClientRect().right + 1 && !q.closest('.scroll,.tabs,.code,.shelf')).slice(0, 2).map((q) => q.outerHTML.slice(0, 90)).join(' ')}`);
    }
    for (const e of document.querySelectorAll('.map,.erd,.chart,.list')) {
        const r = e.getBoundingClientRect();
        if (vis(e) && (r.height < 30 || r.width < 30 || e.parentElement.clientHeight < 30)) out.push(`collapsed: ${e.className}`);
    }
    for (const e of document.querySelectorAll('.side .tabs')) if (vis(e) && e.getBoundingClientRect().top > 160) out.push('tabs are not on top');
    const top = document.querySelector('.detail .side > *');
    if (top && vis(top) && !document.querySelector('dialog[open],.veil')) {
        const r = top.getBoundingClientRect();
        const hit = document.elementFromPoint(r.left + 20, r.top + r.height / 2);
        if (hit && !hit.closest('.side')) out.push(`panel is covered by ${hit.tagName}`);
    }
    for (const u of document.querySelectorAll('use')) if (!document.getElementById(u.getAttribute('href').slice(1))) out.push(`no icon ${u.getAttribute('href')}`);
    if (/undefined|NaN|\[object/.test(document.body.innerText)) out.push('broken text');
    for (const e of document.querySelectorAll('.btn,.ib,.tabs > *,.in')) {
        const r = e.getBoundingClientRect();
        if (vis(e) && e.closest('.sec,.head,.set,.note,.kv,.end') && r.right > innerWidth + 1 && !e.closest('.tabs,.bar,.scroll,.shelf,.erd')) out.push(`off the edge: ${name(e)}`);
    }
    if (small) {
        for (const l of document.querySelectorAll('.list')) {
            if (!vis(l) || !l.querySelector('.mrow')) continue;
            const hidden = [...l.querySelectorAll('thead th')].filter((t) => t.textContent.trim()).length - [...l.querySelector('.mrow').querySelectorAll('b,small > span')].length;
            const row = l.querySelector('.mrow');
            if (hidden > 2 && !row.querySelector('[data-row]') && !row.matches('a')) out.push(`columns lost: ${l.querySelector('thead').textContent.trim().slice(0, 50)}`);
        }
        if (!document.body.matches('.bare,.detail') && !((now.panel || document.querySelector('.count')) && document.querySelector('.names small'))) out.push('the header does not say where you are');
        for (const e of document.querySelectorAll('a,button,label.in')) {
            const r = e.getBoundingClientRect();
            if (vis(e) && r.height < 43.5 && !e.closest('.erd') && !e.matches('.link,.kv a,.row > a:has(.pic),.set a:not(.btn,.ib)')) out.push(`small target ${Math.round(r.height)}px: ${name(e)}`);
        }
    }
    return [...new Set(out)];
};
for (const id of ids) {
    await go(desk, id);
    await go(phone, id);
    await go(small, id);
    for (const e of await small.evaluate(probe, false)) bad.push(`1100px ${id}: ${e}`);
    for (const e of await desk.evaluate(probe, false)) bad.push(`desktop ${id}: ${e}`);
    for (const e of await phone.evaluate(probe, true)) bad.push(`phone ${id}: ${e}`);
    const want = await desk.evaluate(seen);
    const have = await phone.evaluate(seen);
    if (shots) {
        await desk.screenshot({ path: `${shots}/d-${id}.png` });
        await phone.screenshot({ path: `${shots}/m-${id}.png` });
    }
    await phone.mouse.move(195, 700);
    const rest = phone.locator('[data-rest]');
    if (!(await phone.locator('.veil').count()) && (await rest.count()) && (await rest.isVisible())) {
        await rest.click();
        have.push(...(await phone.evaluate(seen)));
    }
    const detail = await phone.evaluate("document.body.classList.contains('detail')");
    const lost = [...new Set(want)].filter((a) => !have.includes(a));
    if (!detail && lost.length) bad.push(`phone ${id}: no ${lost.join(', ')}`);
    if (detail && !(await desk.locator('.veil').count())) {
        const inSide = await desk.evaluate(() => [...document.querySelectorAll('.side [data-a]')].map((e) => e.dataset.a));
        const gone = [...new Set(inSide)].filter((a) => !have.includes(a));
        if (gone.length) bad.push(`phone ${id}: no ${gone.join(', ')}`);
    }
}
// walk the phone by its own links only
const from = { overview: null };
const queue = ['overview'];
const menus = new Set();
while (queue.length) {
    const id = queue.shift();
    await go(phone, id);
    const links = [];
    const panel = await phone.evaluate('!!now.panel');
    const grab = async () => links.push(...(await phone.evaluate(() => [...document.querySelectorAll('a[href^="#"]')].filter((e) => e.getClientRects().length).map((e) => e.getAttribute('href').slice(1)))));
    await grab();
    for (const q of ['[data-ctx]', ...(menus.has(panel) ? [] : ['[data-all]']), '[data-rest]', '.mrow [data-row]']) {
        const e = phone.locator(q).first();
        if ((await phone.locator(q).count()) && (await e.isVisible()) && !(await phone.locator('.veil').count())) {
            await e.click();
            await grab();
            for (let n = 0; q === '[data-all]' && n < (await phone.locator('dialog [data-sec]').count()); n++) {
                await phone.locator('dialog [data-sec]').nth(n).click();
                await grab();
                await phone.locator('dialog [data-all]').click();
            }
            if (q === '[data-all]') menus.add(panel);
            await phone.evaluate("document.querySelector('dialog').close()");
        }
    }
    for (const l of links) if (!(l in from)) { from[l] = id; queue.push(l); }
}
const depth = (id) => (from[id] === null ? 0 : 1 + depth(from[id]));
const hidden = ids.filter((id) => !(id in from) && !['states', 'setup'].includes(id));
if (hidden.length) bad.push(`phone cannot reach: ${hidden.join(', ')}`);
for (const l of Object.keys(from)) if (!ids.includes(l)) bad.push(`dead link #${l} on ${from[l]}`);
// features.md must point at real screens
const md = new URL('../../features.md', import.meta.url);
if (fs.existsSync(md)) {
    const t = fs.readFileSync(md, 'utf8');
    const used = new Set([...t.matchAll(/studio\.html#([a-z_]+)/g)].map((m) => m[1]));
    for (const u of used) if (!ids.includes(u)) bad.push(`features.md: no screen ${u}`);
    const idle = ids.filter((id) => !used.has(id));
    if (idle.length) bad.push(`features.md never mentions: ${idle.join(', ')}`);
}
await b.close();
console.log(`${ids.length} screens, reachable on a phone ${Object.keys(from).length}, deepest ${Math.max(...Object.keys(from).map(depth))} taps`);
console.log(bad.length ? bad.join('\n') : 'all good');
process.exit(bad.length ? 1 : 0);
