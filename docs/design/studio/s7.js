/* developer tools: terminal, generators, MCP and skill, migrations, backup target, row policies */
const DEV = [['Command line', 'cli'], ['Generators', 'codegen'], ['MCP and skill', 'mcp']];
const mo = (t) => `<span class="mono">${t}</span>`;
S.cli = {
    sec: 'settings', at: 'cli', title: 'Developer tools', tabs: DEV, acts: [['New token', { k: 'p', i: 'key', to: 'keynew' }]],
    main: () => `<div class="panes">${pane(6, 'Install', code('curl -fsSL https://get.velesdb.example | sh\nbrew install velesdb\nnpm install -D velesdb', 'plain raw'), ib('copy', 'Copy'))}${pane(6, 'Link this project', code('velesdb login https://studio.fieldwork.app\nvelesdb link fieldwork\nvelesdb config pull', 'plain raw'), ib('copy', 'Copy'))}</div>` +
        sec('Commands', btn('Reference', { k: 'g', i: 'external-link' })) +
        grid([['Command', { m: 't' }], ['Description', { m: 's' }]], [
            ['velesdb dev', 'Local server, live reload', 'This computer', ''],
            ['velesdb migration new | diff | check | apply | undo', 'Migrations', 'Schema', '3, they differ'],
            ['velesdb changes list | open | apply', 'Change sets', 'Schema', '4, needs a person'],
            ['velesdb gen types | client | openapi | zod', 'Generate code', 'Files here', '3, files are old'],
            ['velesdb rules test | explain', 'Test access rules', 'Nothing', '1, a test failed'],
            ['velesdb backup create | list | check | restore', 'Backups', 'Data', ''],
            ['velesdb functions new | push | logs', 'Functions', 'Functions', ''],
            ['velesdb db shell | query | seed | reset', 'Database shell', 'Data', ''],
            ['velesdb mcp', 'MCP server', 'Change sets only', ''],
            ['velesdb skill add | update', 'Agent skill', 'Files here', ''],
            ['velesdb instance create | list | open | update', 'Instances', 'Panel', ''],
        ].map((r) => [mo(r[0]), `<span class="m">${r[1]}</span>`])),
    w: 300,
    side: () => side('Sessions', '', [['Alex, ThinkPad', 'now'], ['Dana, MacBook', '2 h ago'], ['GitHub Actions', '12:20']].map(([a, b]) => set(`<span class="row">${i(a.startsWith('Git') ? 'bot' : 'laptop')}${a}</span>`, `<span class="row"><span class="m">${b}</span>${ib('log-out', 'Sign out')}</span>`)).join('') + sec('CI') + code('velesdb migration check\nvelesdb gen --check\nvelesdb rules test\nvelesdb changes apply add-routes', 'plain raw')),
};
S.codegen = {
    sec: 'settings', at: 'cli', title: 'Developer tools', tabs: DEV, acts: [['Download all', { k: 'p', i: 'download' }]],
    main: () => grid([['Generator', { m: 't' }], ['Command', { m: 's' }], ['Output', {}], ['Updated', { r: 1 }], ['', { r: 1, m: 'e' }]], [
        ['TypeScript types', 'gen types ts', 'src/db.types.ts', 'Today 12:20', 1],
        ['TypeScript client', 'gen client ts', 'src/db.ts', 'Today 12:20', 1],
        ['Zod schemas', 'gen zod', 'src/db.zod.ts', 'Dec 17', 0],
        ['React hooks', 'gen hooks', 'src/db.hooks.ts', 'Today 12:20', 1],
        ['Dart client', 'gen client dart', 'lib/db.dart', 'Today 12:20', 1],
        ['Swift client', 'gen client swift', 'Sources/Db.swift', '', 2],
        ['Rust, Go, Python, Kotlin types', 'gen types rust', '', '', 2],
        ['OpenAPI 3.1', 'gen openapi', 'openapi.json', 'Today 12:20', 1],
        ['Seed data', 'gen seed', 'seed.toml', 'Dec 8', 1],
        ['Function', 'functions new', 'functions/', '', 2],
        ['Custom template', 'gen from template.jinja', 'Anywhere', '', 2],
    ].map((r) => [r[0], mo(`velesdb ${r[1]}`), r[2] && `<span class="mono m">${r[2]}</span>`, r[3], r[4] === 1 ? st('Up to date', 'off') : r[4] ? btn('Download') : st('Outdated', 'attn')])) + sec('Settings') + set('Regenerate on change', sw(1, 'Regenerate')) + set('Exclude', inp('invoices.meta', { mono: 1 })),
    side: () => side('src/db.types.ts', ib('copy', 'Copy'), code('export type Visit = {\n  id: Id<"visits">;\n  title: string;\n  status: "new" | "planned" | "on_site"\n    | "late" | "done";\n  customer: Id<"customers">;\n  assignee: Id<"users"> | null;\n  starts_at: Date;\n  location: Point | null;\n  price: Decimal;\n  photos: File[];\n};\n\nexport type VisitCreate = {\n  title: string;\n  customer: Id<"customers">;\n  status?: Visit["status"];\n};', 'plain')),
    w: 420,
};
const TOOLS = [
    ['schema_read', 'Tables, fields, links, rules', 'Nothing', 0], ['docs_search', 'Documentation', 'Nothing', 0], ['rows_read', 'Rows, by access rules', 'Nothing', 0],
    ['rules_explain', 'Explain access', 'Nothing', 0], ['logs_read', 'Failed requests', 'Nothing', 0], ['advisor_read', 'Advisor findings', 'Nothing', 0],
    ['change_open', 'Open a change set', 'Change set', 0], ['schema_change', 'Tables, fields, indexes, rules', 'Change set', 0], ['function_write', 'Functions and templates', 'Change set', 0],
    ['tests_run', 'Run tests', 'Change set', 0], ['types_generate', 'Generate types', 'Local files', 0], ['change_apply', 'Apply to main', 'main', 1], ['backup_create', 'Create a backup', 'Backups', 0],
];
S.mcp = {
    sec: 'settings', at: 'cli', title: 'Developer tools', tabs: DEV, acts: [['Agents', { i: 'bot', to: 'agents' }], ['Connect an agent', { k: 'p', i: 'plus', to: 'agent' }]],
    main: () => sec('Connect', btn('Claude Code', { v: 1 })) + code('velesdb mcp add claude-code\nvelesdb skill add', 'plain raw') + sec('Tools', '<span class="m num" style="font-weight:400">13</span>') +
        grid([['Tool', { m: 't' }], ['Description', { m: 's' }], ['Access', { m: 's' }], ['On', { r: 1, m: 'e' }]], TOOLS.map((t) => [mo(t[0]), `<span class="m">${t[1]}</span>`, t[3] ? '<span class="attn">Needs approval</span>' : t[2] === 'Nothing' ? 'Read' : t[2], sw(1, t[0])])),
    side: () => side('Skill', btn('Update', { i: 'refresh-cw' }), kv([['Folder', x('.agents/skills/velesdb')], ['Updated', 'Today 12:20']], 'lines') + sec('Files') + ['SKILL.md', 'references/rules.md', 'references/schema.md', 'references/migrations.md', 'references/errors.md'].map((a) => set(mo(a), '')).join('')),
    w: 400,
};
S.migration = {
    sec: 'data', at: 'changes', title: 'visits_price_decimal', back: 'applied', acts: [['Download', { i: 'download' }], ['Undo', { i: 'undo-2', to: 'confirm' }]],
    main: () => sec('Migration', btn('TOML', { v: 1 }), ib('copy', 'Copy')) + code('[[change_field]]\ntable = "visits"\nname = "price"\ntype = { decimal = 2 }\n\n[[raw]]\nwhy = "Round what was a float"\nsqlite = "update visits set price = round(price, 2)"\npostgres = "update visits set price = round(price::numeric, 2)"\n\n[undo]\nkeeps_data = false\n\n[[undo.change_field]]\ntable = "visits"\nname = "price"\ntype = "number"') + sec('Environments') + grid([['Environment', { m: 't' }], ['State', { m: 'e' }], ['When', { m: 's' }], ['Duration', { r: 1 }]], [['main', st('Applied', 'off'), 'Dec 17, 09:12', '640 ms'], ['Staging', st('Applied', 'off'), 'Dec 16, 17:40', '610 ms'], ['add-routes', st('Applied', 'off'), 'Dec 28, 12:10', '9 ms'], ['new-prices', st('Applied', 'off'), 'Dec 24, 10:02', '620 ms']]),
    side: () => side('Details', '', kv([['By', who('Alex O')], ['Change set', 'prices'], ['Rows changed', '12,102'], ['Write lock', '640 ms'], ['Backup', 'Dec 17, 09:11'], ['File', `<span class="mono">20261217_0912.toml</span>`], ['Undo', '<span class="attn">Loses precision</span>']], 'lines')),
};
S.backupto = {
    ...S.backups, detail: 1, back: 'backups', w: 420, foot: '',
    side: () => side('Destination', '', `<div class="row wrap" style="padding:10px 14px">${['Amazon S3', 'Cloudflare R2', 'Backblaze B2', 'MinIO', 'Hetzner', 'Other', 'A disk'].map((t, k) => btn(t, { k: k ? 'g' : '' })).join('')}</div>` + kv([['Endpoint', inp('https://s3.eu-central-1.amazonaws.com', { mono: 1 })], ['Region', inp('eu-central-1', { mono: 1 })], ['Bucket', inp('fieldwork-backup', { mono: 1 })], ['Folder', inp('fieldwork/', { mono: 1 })], ['Key', inp('AKIA…81QF', { mono: 1 })], ['Secret', inp('••••••••', { mono: 1 })]], 'box') + set('Path-style URLs', sw(0, 'Path style')) + sec('Checks', btn('Test', { i: 'refresh-cw' })) + ['Read and write', 'Multipart upload', 'Overwrite blocked', 'Delete blocked', 'Lifecycle rule'].map((a) => set(`<span class="row">${i('check')}${a}</span>`, '')).join('') + set('Second destination', pick('None')), btn('Cancel') + btn('Save', { k: 'p' }), 'backups'),
};
S.rls = {
    sec: 'data', at: 'visits', title: 'visits', tabs: TT, tab: 'access', back: 'access', acts: [['Rules', { i: 'chevron-left', to: 'access' }], ['Test as a person', { k: 'p', i: 'user' }]],
    main: () => sec('Policies', btn('Postgres', { v: 1 }), ib('copy', 'Copy')) + code('alter table visits enable row level security;\n\ncreate policy visits_read on visits for select\n  using ((select auth.id()) is not null);\n\ncreate policy visits_create on visits for insert\n  with check ((select auth.can(\'visits:create\')));\n\ncreate policy visits_update on visits for update\n  using (assignee = (select auth.id())\n    or (select auth.role()) in (\'owner\', \'dispatcher\'))\n  with check (assignee = (select auth.id())\n    or (select auth.role()) in (\'owner\', \'dispatcher\'));\n\ncreate policy visits_delete on visits for delete\n  using ((select auth.role()) = \'owner\'\n    and (select auth.sudo(\'10 min\')));\n\ncreate trigger visits_update_next before update on visits\n  for each row execute function auth.visits_update_next();\n\ngrant select (id, title, status, customer, assignee, price)\n  on visits to app;') + sec('Custom policies', btn('Add', { i: 'plus', k: 'g' })) + `<div class="set"><span class="m">None</span></div>`,
    side: () => side('Checks', '', [['RLS enabled', '13 of 13'], ['No BYPASSRLS', ''], ['security_invoker views', '2 of 2'], ['Matches SQLite', '2,400 tests']].map(([a, b]) => set(`<span class="row">${i('check')}${a}</span>`, `<span class="m">${b}</span>`)).join('') + sec('Direct connections', btn('New', { i: 'plus', k: 'g' })) + grid([['Login', { m: 't' }], ['Identity', { m: 's' }], ['', { r: 1, m: 'e' }]], [[x('dana_bi'), 'Dana Roth, dispatcher', more()], [x('metabase'), 'Role accountant', more()]])),
    w: 400,
};
