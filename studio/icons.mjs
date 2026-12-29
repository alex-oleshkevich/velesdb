// node studio/icons.mjs <lucide-react folder>: collects the icons the studio names into icons.svg
import fs from 'node:fs';
const here = new URL('.', import.meta.url);
const dir = `${process.argv[2]}/dist/esm/icons/`;
const src = ['app.js', 'screens.js'].map((f) => fs.readFileSync(new URL(f, here), 'utf8')).join('\n');
const used = [...new Set([...src.matchAll(/'([a-z][a-z0-9]*(?:-[a-z0-9]+)*)'/g)].map((m) => m[1]))].filter((n) => fs.existsSync(`${dir}${n}.mjs`));
const one = (n) => {
    const read = (f) => fs.readFileSync(`${dir}${f}.mjs`, 'utf8');
    const alias = read(n).match(/from '\.\/([a-z0-9-]+)\.mjs'/);
    const node = new Function(`return ${read(alias ? alias[1] : n).match(/__iconData = (\{[\s\S]*?\n\});/)[1]}`)().node;
    return `<symbol id="i-${n}" viewBox="0 0 24 24">${node.map(([t, { key, ...a }]) => `<${t} ${Object.entries(a).map(([k, v]) => `${k}="${v}"`).join(' ')}/>`).join('')}</symbol>`;
};
fs.writeFileSync(new URL('icons.svg', here), `<svg xmlns="http://www.w3.org/2000/svg">${used.map(one).join('')}</svg>\n`);
console.log(`${used.length} icons`);
