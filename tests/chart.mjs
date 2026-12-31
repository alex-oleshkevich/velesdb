import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';

const screens = readFileSync(new URL('../studio/screens.js', import.meta.url), 'utf8');
const part = screens.slice(screens.indexOf('/** Decimals and numbers over 53 bits'), screens.indexOf('/** The nearest point under the pointer'));
const html = (p, ...v) => p.map((s, k) => s + (k < v.length ? [v[k]].flat(9).map((x) => (x === false || x == null ? '' : x)).join('') : '')).join('');
const draw = new Function('html', 'none', `const sql = {};\n${part}\nreturn (r, chart) => { sql.chart = chart || plotOf(r); return { ...sql.chart, out: plot(r), dots: sql.dots }; };`)(html, (t) => t);

const one = draw({ columns: ['n'], rows: [[3], [1], [2]] });
assert.deepEqual(one.dots.map((p) => p.n), [3, 1, 2], 'one column of numbers keeps the order of its rows');
assert.deepEqual(one.dots.map((p) => p.name), ['Row 1', 'Row 2', 'Row 3']);
const two = draw({ columns: ['x', 'y'], rows: [[2, 5], [1, 7]] });
assert.deepEqual(two.dots.map((p) => p.n), [7, 5], 'two columns of numbers go along the first');

const long = { columns: ['team', 'n'], rows: [['a', '9007199254740993'], ['b', '1234567890123456.78']] };
const bars = draw(long);
assert.equal(bars.kind, 'bars');
for (const [, n] of long.rows) assert.ok(bars.out.includes(`<b>${n}</b>`), `${n} is shown as it came`);
assert.deepEqual(draw(long, { x: 0, y: 1, kind: 'line' }).dots.map((p) => p.text), long.rows.map((r) => r[1]));
assert.ok(draw({ columns: ['a'], rows: [] }).out.includes('No column'));
