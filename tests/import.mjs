import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
globalThis.DOMParser = class {
    parseFromString(src) {
        const node = (tag, parent) => ({ localName: tag.split(':').pop(), parentNode: parent, kids: [], attributes: [], textContent: '',
            getAttribute(n) { return this.attributes.find((a) => a.name === n)?.value ?? null; },
            getElementsByTagNameNS(_, n) { return this.kids.flatMap((k) => [...(k.localName === n ? [k] : []), ...k.getElementsByTagNameNS(_, n)]); } });
        const root = node('#', null);
        let at = root;
        for (const [, close, tag, attrs, empty, text] of src.matchAll(/<(\/?)([\w:]+)([^>]*?)(\/?)>|([^<]+)/g)) {
            if (text) { for (let n = at; n; n = n.parentNode) n.textContent += text; continue; }
            if (close) { at = at.parentNode; continue; }
            const el = node(tag, at);
            el.attributes = [...attrs.matchAll(/([\w:]+)="([^"]*)"/g)].map(([, name, value]) => ({ name, value, localName: name.split(':').pop(), prefix: name.includes(':') ? name.split(':')[0] : null }));
            at.kids.push(el);
            if (!empty) at = el;
        }
        return root;
    }
};

const zip = (files) => {
    const le = (n, size) => { const b = Buffer.alloc(size); b.writeUIntLE(n, 0, size); return b; };
    const local = [], central = [];
    let at = 0;
    for (const [name, text] of Object.entries(files)) {
        const d = Buffer.from(text), n = Buffer.from(name);
        const head = Buffer.concat([le(0x04034b50, 4), Buffer.alloc(14), le(d.length, 4), le(d.length, 4), le(n.length, 2), le(0, 2), n]);
        central.push(Buffer.concat([le(0x02014b50, 4), Buffer.alloc(16), le(d.length, 4), le(d.length, 4), le(n.length, 2), Buffer.alloc(12), le(at, 4), n]));
        local.push(head, d);
        at += head.length + d.length;
    }
    const c = Buffer.concat(central);
    return Buffer.concat([...local, c, le(0x06054b50, 4), Buffer.alloc(6), le(central.length, 2), le(c.length, 4), le(at, 4), le(0, 2)]);
};
const xlsx = (pr, cells) => new File([zip({
    'xl/workbook.xml': `<workbook>${pr}<sheets><sheet name="a" r:id="rId1"/></sheets></workbook>`,
    'xl/_rels/workbook.xml.rels': '<Relationships><Relationship Id="rId1" Target="s.xml"/></Relationships>',
    'xl/s.xml': `<worksheet><sheetData><row><c r="A1" t="inlineStr"><is><t>v</t></is></c></row><row>${cells}</row></sheetData></worksheet>`,
})], 'a.xlsx');

const screens = readFileSync(new URL('../studio/screens.js', import.meta.url), 'utf8');
const part = screens.slice(screens.indexOf('const separator = '), screens.indexOf('const from = (t, id)'));
const readTable = new Function(`const RIGHT = ['int', 'float', 'decimal'];\n${part}\nreturn readTable;`)();
const run = async (file, type) => {
    try {
        const t = await readTable(file);
        return JSON.stringify(t.rows.map((r) => t.cell({ type }, r[0])));
    } catch (e) {
        return Object.values(e.fields).join();
    }
};
const json = (v) => new File([`[{"v":${v}}]`], 'a.json');
const csv = (s) => new File([s], 'a.csv');
const num = (v) => `<c r="A2"><v>${v}</v></c>`;
const d1904 = '<workbookPr date1904="1"/>';

for (const [name, file, type, want] of [
    ['a long whole number', json('9007199254740993'), 'int', '[9007199254740993]'],
    ['the same, for the server to refuse', json('9007199254740993.0'), 'int', '[9007199254740993.0]'],
    ['a whole number with a point', json('12.0'), 'int', '[12]'],
    ['a whole number with an exponent', json('1.0e3'), 'int', '[1000]'],
    ['one with a fraction and an exponent', csv('v\n1.20e3'), 'int', '[1200]'],
    ['a fraction that rounds to a whole number', json('9007199254740991.1'), 'int', '[9007199254740991.1]'],
    ['a fraction that rounds to zero', json('1e-400'), 'int', '[1e-400]'],
    ['a fraction in CSV', csv('v\n9007199254740991.1'), 'int', '["9007199254740991.1"]'],
    ['a whole number of Excel', xlsx('', num('1.0E+3')), 'int', '[1000]'],
    ['a long decimal', json('1234567890123456.78'), 'decimal', '["1234567890123456.78"]'],
    ['a long number in a float', json('9007199254740993'), 'float', '[9007199254740993]'],
    ['numbers inside json', json('{"a":9007199254740993}'), 'json', '[{"a":9007199254740993}]'],
    ['a text of digits', json('"12"'), 'text', '["12"]'],
    ['a long whole number in CSV', csv('v\n9007199254740993'), 'int', '[9007199254740993]'],
    ['an ordinary one in CSV', csv('v\n12'), 'int', '[12]'],
    ['a long one with zeros in front', csv('v\n0009007199254740993'), 'int', '["0009007199254740993"]'],
    ['a date of 1900', xlsx('', num(45000)), 'date', '["2023-03-15"]'],
    ['a date of 1904', xlsx(d1904, num(43538)), 'date', '["2023-03-15"]'],
    ['a time of 1904', xlsx(d1904, num(0.75)), 'time', '["18:00:00"]'],
    ['an error cell', xlsx('', '<c r="B3" t="e"><v>#DIV/0!</v></c>'), 'int', 'has an error in cell B3: #DIV/0!'],
    ['an open quote', csv('title\n"first\nsecond'), 'text', 'has a quote that never closes'],
    ['a closed quote', csv('title\n"first\nsecond"'), 'text', '["first\\nsecond"]'],
]) assert.equal(await run(file, type), want, name);

const feature = {
    type: 'Feature', id: '108996c8-53cc-4bc8-ac92-b146dd83d9d5', geometry: null,
    properties: { id: '0d2f6901-bbc4-4dcf-aa2f-2331f335af0e', geometry: 'lot', 'properties.id': 'external' },
};
const plain = { type: 'Feature', geometry: null, properties: { id: feature.properties.id, title: 'a' } };
assert.deepEqual((await readTable(new File([JSON.stringify({ type: 'FeatureCollection', features: [plain] })], 'a.geojson'))).names, ['id', 'title', 'geometry']);
const geo = await readTable(new File([JSON.stringify({ type: 'FeatureCollection', features: [feature] })], 'a.geojson'));
assert.deepEqual(Object.fromEntries(geo.names.map((n, k) => [n, geo.rows[0][k]])), {
    id: feature.id, geometry: null, 'properties.id': feature.properties.id, 'properties.geometry': 'lot', 'properties.properties.id': 'external',
});

const cut = (from, to) => screens.slice(screens.indexOf(from), screens.indexOf(to));
const toField = new Function(`${cut('const parse = ', 'const values = ')}\n${cut('const toField = ', 'screens.fields = ')}\nreturn toField;`)();
for (const [name, form, old, want] of [
    ['a default without an input stays', { type: 'vector', dimensions: '2' }, { type: 'vector', dimensions: 2, default: [1, 2] }, [1, 2]],
    ['the same for a point', { type: 'point' }, { type: 'point', default: [1, 2] }, [1, 2]],
    ['a changed one', { type: 'vector', dimensions: '2', default: '[3, 4]' }, { type: 'vector', dimensions: 2, default: [1, 2] }, [3, 4]],
    ['a cleared one', { type: 'vector', dimensions: '2', default: '' }, { type: 'vector', dimensions: 2, default: [1, 2] }, undefined],
    ['another type', { type: 'point' }, { type: 'text', default: 'a' }, undefined],
    ['a computed field', { type: 'text', fill: 'computed', computed: 'record.a' }, { type: 'text', default: 'a' }, undefined],
]) assert.deepEqual(toField(form, old).default, want, name);
