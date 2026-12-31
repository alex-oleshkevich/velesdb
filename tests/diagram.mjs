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

const shop = arrange({ users: table([], 3), customers: table(['users']), visits: table(['customers', 'users', 'visits']), photos: table(['visits']), tags: table([]) });
apart(shop, 'shop');
assert.equal(shop.lines.length, 5, 'every link has a line, also to itself and to users');
assert.ok(shop.at.users.x < shop.at.customers.x && shop.at.customers.x < shop.at.visits.x && shop.at.visits.x < shop.at.photos.x, 'a table stands right of what it links to');
assert.ok(shop.lines.every((l) => !/NaN|undefined|Infinity/.test(l.d)));

const ring = arrange({ a: table(['b']), b: table(['c']), c: table(['a']) });
apart(ring, 'ring');
assert.equal(ring.lines.length, 3, 'a ring of links ends');

const many = arrange(Object.fromEntries(Array.from({ length: 60 }, (_, k) => [`t${k}`, table([], k % 7)])));
apart(many, 'many');
assert.ok(new Set(Object.values(many.at).map((a) => a.x)).size > 1 && many.height < 1000, 'a tall column goes on in the next one');

assert.equal(arrange({ users: table(['gone']) }).lines.length, 0, 'a link to no table has no line');
