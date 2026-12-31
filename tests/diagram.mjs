import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';

const screens = readFileSync(new URL('../studio/screens.js', import.meta.url), 'utf8');
const part = screens.slice(screens.indexOf('/* diagram */'), screens.indexOf('screens.diagram ='));
const arrange = new Function(`${part}\nreturn arrange;`)();

const table = (links, more = 0) => ({ fields: Object.fromEntries([...links.map((to) => [`${to}_id`, { type: 'link', to }]), ...Array.from({ length: more }, (_, k) => [`f${k}`, { type: 'text' }])]) });
const apart = ({ at }, note) => {
    const all = Object.entries(at);
    for (const [a, p] of all) for (const [b, q] of all) if (a < b) assert.ok(p.x !== q.x || p.y + p.h <= q.y || q.y + q.h <= p.y, `${note}: ${a} lies on ${b}`);
};

/** Points along every line, to see that none goes under a table. */
const points = (d) => {
    const out = [];
    let x, y;
    for (const [, c, args] of d.matchAll(/([MCHV])([^MCHV]*)/g)) {
        const n = args.trim().split(/\s+/).map(Number);
        const [px, py] = [x, y];
        if (c === 'M') [x, y] = n;
        else if (c === 'H') x = n[0];
        else if (c === 'V') y = n[0];
        else [x, y] = [n[4], n[5]];
        if (c !== 'M')
            for (let t = 0; t <= 1; t += 0.01) {
                const at = (a, b, e, f) => (c === 'C' ? (1 - t) ** 3 * a + 3 * (1 - t) ** 2 * t * b + 3 * (1 - t) * t * t * e + t ** 3 * f : a + (f - a) * t);
                out.push([at(px, n[0], n[2], x), at(py, n[1], n[3], y)]);
            }
    }
    return out;
};
const clear = ({ at, lines }, note) => {
    for (const l of lines)
        for (const [x, y] of points(l.d))
            for (const [t, b] of Object.entries(at)) assert.ok(!(x > b.x + 1 && x < b.x + 200 - 1 && y > b.y + 1 && y < b.y + b.h - 1), `${note}: ${l.from} to ${l.to} goes under ${t}`);
};

/** The straight parts of a line, each as the axis it runs along, where it is, and from where to where. */
const straight = (d) => {
    const out = [];
    let x, y;
    for (const [, c, args] of d.matchAll(/([MCHV])([^MCHV]*)/g)) {
        const n = args.trim().split(/\s+/).map(Number);
        if (c === 'H') out.push(['h', y, Math.min(x, n[0]), Math.max(x, n[0])]);
        if (c === 'V') out.push(['v', x, Math.min(y, n[0]), Math.max(y, n[0])]);
        if (c === 'H') x = n[0];
        else if (c === 'V') y = n[0];
        else [x, y] = n.slice(-2);
    }
    return out;
};
/** Two lines to different tables never run along each other: they would read as one. */
const separate = ({ lines }, note) => {
    for (const [k, a] of lines.entries())
        for (const b of lines.slice(k + 1).filter((b) => b.to !== a.to))
            for (const [axis, at, from, to] of straight(a.d))
                for (const [axis2, at2, from2, to2] of straight(b.d)) assert.ok(axis !== axis2 || Math.abs(at - at2) >= 4 || Math.min(to, to2) - Math.max(from, from2) <= 0, `${note}: ${a.from} to ${a.to} runs along ${b.from} to ${b.to}`);
};

const shop = arrange({ users: table([], 3), customers: table(['users']), visits: table(['customers', 'users', 'visits']), photos: table(['visits']), tags: table([]) });
apart(shop, 'shop');
clear(shop, 'shop');
assert.equal(shop.lines.length, 5, 'every link has a line, also to itself and to users');
assert.ok(shop.at.users.x < shop.at.customers.x && shop.at.customers.x < shop.at.visits.x && shop.at.visits.x < shop.at.photos.x, 'a table stands right of what it links to');
assert.ok(shop.lines.every((l) => !/NaN|undefined|Infinity/.test(l.d)));

const ring = arrange({ a: table(['b']), b: table(['c']), c: table(['a']) });
apart(ring, 'ring');
clear(ring, 'ring');
assert.equal(ring.lines.length, 3, 'a ring of links ends');

const many = arrange(Object.fromEntries(Array.from({ length: 60 }, (_, k) => [`t${k}`, table([], k % 7)])));
apart(many, 'many');
clear(many, 'many');
assert.ok(new Set(Object.values(many.at).map((a) => a.x)).size > 1 && many.height < 1000, 'a tall column goes on in the next one');

const far = arrange({ users: table([], 3), customers: table(['users']), visits: table(['customers', 'users', 'visits']), photos: table(['visits', 'users']) });
clear(far, 'far');
assert.equal(far.lines.length, 6);

const wide = arrange({ users: table([]), ...Object.fromEntries(Array.from({ length: 14 }, (_, k) => [`t${k}`, table(['users'], 5)])) });
apart(wide, 'wide');
clear(wide, 'wide');

assert.equal(arrange({ users: table(['gone', 'constructor']) }).lines.length, 0, 'a link to no table has no line');
const odd = arrange({ undefined: table([], 2), constructor: table([], 1), a: table(['constructor'], 3) });
assert.equal(odd.lines.length, 1, 'a table named as a word of JavaScript gets only its own links');
assert.ok(!odd.lines[0].d.includes('NaN'));

// Found by a review: a stub from the left and one from the right of a gap met at one height. The server gives tables by name.
const names = (p, n) => Array.from({ length: n }, (_, k) => `${p}${k + 1}`);
const byName = (tables) => Object.fromEntries(Object.entries(tables).sort(([a], [b]) => (a < b ? -1 : 1)));
const gap = arrange(byName({
    users: table([], 4),
    ...Object.fromEntries(names('base', 7).map((n) => [n, { fields: {} }])),
    ...Object.fromEntries(names('mid', 3).map((n) => [n, table(['base1'])])),
    orders: table(['base7']),
    picks: { fields: { ...table(['mid1'], 9).fields, base6_id: { type: 'link', to: 'base6' } } },
    audit: table(['picks', ...names('base', 5), 'orders']),
}));
separate(gap, 'gap');
clear(gap, 'gap');

let seed = 1;
const dice = (n) => (seed = (seed * 48271) % 2147483647) % n;
for (let run = 0; run < 100; run++) {
    const all = names('r', 2 + dice(40));
    const any = arrange(Object.fromEntries(all.map((n) => [n, table([...new Set(Array.from({ length: dice(4) }, () => all[dice(all.length)]))], dice(8))])));
    apart(any, `run ${run}`);
    clear(any, `run ${run}`);
    separate(any, `run ${run}`);
}
