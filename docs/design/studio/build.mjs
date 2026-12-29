// node build.mjs: puts css, screens, fonts and icons into ../studio.html
import fs from 'node:fs';
const chat = process.env.CHAT || '/home/alex/.t3/projects/chat/';
const here = new URL('.', import.meta.url);
const js = ['kit.js', 's1.js', 's2.js', 's3.js', 's4.js', 's5.js', 's6.js', 's7.js'].map((f) => fs.readFileSync(new URL(f, here), 'utf8')).join('\n') + '\ndraw();';
const css = fs.readFileSync(new URL('ui.css', here), 'utf8');
const font = (n, f) => `@font-face{font-family:${n};font-weight:100 900;src:url(data:font/woff2;base64,${fs.readFileSync(`${chat}public/fonts/${f}-latin-wght-normal.woff2`).toString('base64')})}`;
const dir = `${chat}node_modules/lucide-react/dist/esm/icons/`;
const used = [...new Set([...js.matchAll(/'([a-z][a-z0-9]*(?:-[a-z0-9]+)*)'/g)].map((m) => m[1]))].filter((n) => fs.existsSync(`${dir}${n}.mjs`));
const icons = await Promise.all(used.map(async (n) => {
    const read = (f) => fs.readFileSync(`${dir}${f}.mjs`, 'utf8');
    const alias = read(n).match(/from '\.\/([a-z0-9-]+)\.mjs'/);
    const src = read(alias ? alias[1] : n).match(/__iconData = (\{[\s\S]*?\n\});/);
    if (!src) throw new Error(`no icon ${n}`);
    return `<symbol id="i-${n}" viewBox="0 0 24 24">${new Function(`return ${src[1]}`)().node.map(([t, { key, ...a }]) => `<${t} ${Object.entries(a).map(([k, v]) => `${k}="${v}"`).join(' ')}/>`).join('')}</symbol>`;
}));
const html = `<!DOCTYPE html><html lang="en" data-theme="light"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1,viewport-fit=cover"><title>Studio</title><style>${font('Geist', 'geist')}${font('JB', 'jetbrains-mono')}${css}</style></head><body></body><svg id="icons" hidden>${icons.join('')}</svg><script>${js.replace(/<\/script/g, '<\\/script')}</script></html>`;
fs.writeFileSync(new URL('../studio.html', here), html);
console.log(`studio.html ${Math.round(html.length / 1024)} KB, ${used.length} icons`);
