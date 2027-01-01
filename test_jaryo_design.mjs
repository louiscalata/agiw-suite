import test from 'node:test';
import assert from 'node:assert/strict';
import { spawn, spawnSync } from 'node:child_process';
import { EventEmitter } from 'node:events';
import { PassThrough } from 'node:stream';
import * as fs from 'node:fs';
import { chmodSync, existsSync, lstatSync, readFileSync, realpathSync, symlinkSync } from 'node:fs';
import { mkdtemp, rm } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import * as path from 'node:path';
import { basename, dirname, join } from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';
import { runInNewContext } from 'node:vm';
import { applyTheme, escapeHtml, nextIndex, pipelineMarkup, readThemeChoice } from './jaryo/behavior.mjs';
import { checkKit, contrastRatio } from './jaryo/contract.mjs';
import { parseArgs, run } from './jaryo/cli.mjs';
import { installKit, KIT_FILES, kitRoot } from './jaryo/install.mjs';
import { frameMessage, handleMessage, readFrames, serveMcp } from './jaryo/mcp.mjs';
import { resolveTheme } from './jaryo/theme.mjs';

const kit = kitRoot();
const repo = basename(kit) === 'jaryo' ? dirname(kit) : dirname(fileURLToPath(import.meta.url));

test('black and white contrast and the theme resolver stay strict', () => {
  assert.ok(contrastRatio('#000000', '#ffffff') >= 7);
  assert.equal(resolveTheme('system', true).resolved, 'light');
  assert.equal(resolveTheme('system', false).resolved, 'dark');
  assert.equal(resolveTheme('light', false).resolved, 'light');
  assert.equal(resolveTheme('graphite', true).mode, 'system');
  assert.equal(readThemeChoice('?theme=dark', 'light'), 'dark');
  assert.equal(readThemeChoice('', 'light'), 'light');
  assert.equal(readThemeChoice('?theme=graphite', 'dark'), 'dark');
  assert.equal(readThemeChoice('', null), 'system');
  const doc = { documentElement: { dataset: {} } };
  assert.equal(applyTheme(doc, 'light', false).resolved, 'light');
  assert.equal(doc.documentElement.dataset.theme, 'light');
  assert.equal(doc.documentElement.dataset.themeChoice, 'light');
});

test('station keys wrap, and pipeline text is escaped', () => {
  assert.equal(nextIndex(0, 4, 'ArrowRight'), 1);
  assert.equal(nextIndex(0, 4, 'ArrowLeft'), 3);
  assert.equal(nextIndex(3, 4, 'ArrowDown'), 0);
  assert.equal(nextIndex(2, 4, 'Home'), 0);
  assert.equal(nextIndex(2, 4, 'End'), 3);
  assert.equal(nextIndex(0, 4, 'Enter'), null);
  assert.equal(nextIndex(-1, 4, 'Home'), null);
  assert.equal(escapeHtml(`<a&b>"'`), '&lt;a&amp;b&gt;&quot;&#39;');
  const view = pipelineMarkup({
    name: 'Sample <lane>',
    note: 'Specimen',
    acceptance: 'Blocked',
    stations: [
      { id: 'ingress', name: 'Ingress', word: 'HOLDING', detail: 'Waiting' },
      { id: 'evidence', name: 'Evidence', word: 'BLOCKED', detail: 'Review' },
    ],
  });
  assert.match(view.strip, /role="toolbar"/);
  assert.match(view.strip, /Ingress/);
  assert.match(view.strip, /Evidence/);
  assert.match(view.strip, /aria-pressed="true"/);
  assert.match(view.detail, /id="jk-station-detail"/);
  assert.equal(view.name, 'Sample <lane>');
  assert.match(pipelineMarkup({ name: 'Sample <lane>', stations: [] }).strip, /Empty/);
  assert.match(pipelineMarkup({ stations: [{ id: 'a', name: '<b>', word: 'W', detail: 'D' }] }).strip, /&lt;b&gt;/);
});

test('the kit files agree', () => {
  const problems = checkKit(kitRoot());
  assert.deepEqual(problems, []);
});

test('check and help exit 0', () => {
  const lines = [];
  return run(['check'], { stdout: (line) => lines.push(line), stderr: (line) => lines.push(line) }).then((code) => {
    assert.equal(code, 0);
    assert.deepEqual(lines, ['ok']);
    assert.equal(parseArgs(['demo', '--port', '8731']).opts.port, '8731');
  });
});

test('contrast audit runs through links and its library stays quiet on import', async () => {
  const linkDir = await mkdtemp(join(tmpdir(), 'jaryo-contrast-'));
  try {
    const link = join(linkDir, 'linked kit');
    symlinkSync(kit, link, 'junction');
    const entry = join(kit, 'contrast-cli.mjs');
    const aliases = [join(link, 'contrast-cli.mjs')];
    if (process.platform !== 'win32') {
      const fileLink = join(linkDir, 'linked contrast.mjs');
      symlinkSync(entry, fileLink, 'file');
      aliases.push(fileLink);
    }
    const options = { cwd: linkDir, encoding: 'utf8' };
    const direct = spawnSync(process.execPath, [entry], options);
    assert.equal(direct.status, 0, direct.stderr);
    const lines = direct.stdout.trimEnd().split('\n');
    assert.equal(lines.length, 45);
    assert.equal(lines.at(-1), '44 pairs; 0 failures');
    assert.equal(direct.stderr, '');
    for (const alias of aliases) {
      const linked = spawnSync(process.execPath, [alias], options);
      assert.equal(linked.status, 0, linked.stderr);
      assert.equal(linked.stdout, direct.stdout);
      assert.equal(linked.stderr, '');
    }

    const library = join(kit, 'contrast.mjs');
    const linkedLibrary = pathToFileURL(join(link, 'contrast.mjs')).href;
    const imported = spawnSync(process.execPath, [
      '--input-type=module', '--eval', `
        import assert from 'node:assert/strict';
        const audit = await import(${JSON.stringify(linkedLibrary)});
        assert.deepEqual(Object.keys(audit), ['checkContrast', 'contrastPairs', 'contrastRatio']);
      `, library,
    ], options);
    assert.equal(imported.status, 0, imported.stderr);
    assert.equal(imported.stdout, '');
    assert.equal(imported.stderr, '');
  } finally {
    await rm(linkDir, { recursive: true, force: true });
  }
});

test('the installed contrast audit counts its failed rows and rejects malformed colors before output', async () => {
  const directory = await mkdtemp(join(tmpdir(), 'jaryo-contrast-report-'));
  try {
    const installed = installKit(directory);
    const tokenPath = join(installed, 'tokens.json');
    const entry = join(installed, 'contrast-cli.mjs');
    const options = { cwd: tmpdir(), encoding: 'utf8' };
    const tokens = JSON.parse(readFileSync(tokenPath, 'utf8'));
    tokens.palette.dark.muted = tokens.palette.dark.surface;
    fs.writeFileSync(tokenPath, JSON.stringify(tokens));

    const report = spawnSync(process.execPath, [entry], options);
    assert.equal(report.status, 1, report.stderr);
    assert.equal(report.stderr, '');
    const lines = report.stdout.trimEnd().split('\n');
    assert.equal(lines.length, 45);
    assert.equal(lines.at(-1), '44 pairs; 2 failures');
    assert.deepEqual(lines.filter(line => line.startsWith('FAIL')).map(line => line.split(' ').slice(0, 3).join(' ')), [
      'FAIL dark muted/bg', 'FAIL dark muted/surface',
    ]);

    tokens.palette.dark.accent_identity = 'transparent';
    fs.writeFileSync(tokenPath, JSON.stringify(tokens));
    for (const flags of [[], ['--unhandled-rejections=none']]) {
      const invalid = spawnSync(process.execPath, [...flags, entry], options);
      assert.equal(invalid.status, 1);
      assert.equal(invalid.stdout, '');
      assert.match(invalid.stderr, /Expected opaque six-digit color: transparent/);
    }
  } finally {
    await rm(directory, { recursive: true, force: true });
  }
});

test('javascript files parse', () => {
  for (const file of [
    'jaryo/behavior.mjs', 'jaryo/boot.js', 'jaryo/cli.mjs', 'jaryo/contract.mjs',
    'jaryo/contrast-cli.mjs', 'jaryo/contrast.mjs',
    'jaryo/install.mjs', 'jaryo/mcp.mjs', 'jaryo/theme.mjs',
  ]) {
    const result = spawnSync(process.execPath, ['--check', join(repo, file)], { encoding: 'utf8' });
    assert.equal(result.status, 0, result.stderr);
  }
});

test('the install manifest includes every kit module', () => {
  const isKitModule = (file) => /\.m?js$/.test(file) && !/\.test\.m?js$/.test(file);
  const modules = fs.readdirSync(kit, { recursive: true })
    .filter(isKitModule)
    .map((file) => file.split(path.sep).join('/'))
    .sort();
  assert.deepEqual(KIT_FILES.filter(isKitModule).sort(), modules);
});

function fakeKit(root) {
  const source = join(root, 'kit');
  for (const rel of KIT_FILES) {
    const file = join(source, rel);
    fs.mkdirSync(dirname(file), { recursive: true });
    fs.writeFileSync(file, rel === 'contract.mjs'
      ? '/** File-level contract for the kit */\nexport function checkKit() {}\n' : rel);
  }
  return source;
}

test('install refuses destinations below a link to the source before writing', async () => {
  const root = await mkdtemp(join(tmpdir(), 'jaryo-source-'));
  try {
    const source = fakeKit(root);
    const link = join(root, 'link');
    symlinkSync(source, link, 'junction');
    for (const rel of ['nested-out', 'one/two/deep', 'demo']) {
      assert.throws(() => installKit(join(link, rel), source), /Refusing to install into the kit source/);
    }
    assert.equal(existsSync(join(source, 'nested-out')), false);
    assert.equal(existsSync(join(source, 'one')), false);
    assert.equal(existsSync(join(source, 'demo', 'tokens.json')), false);
  } finally {
    await rm(root, { recursive: true, force: true });
  }
});

test('install distinguishes a case alias of the source from a separate directory', async () => {
  const root = await mkdtemp(join(tmpdir(), 'jaryo-case-'));
  try {
    const source = fakeKit(root);
    const other = join(root, 'Kit');
    if (existsSync(other)) {
      for (const [from, to] of [[source, other], [other, source]]) {
        for (const rel of ['', 'nested', 'demo/one/two']) {
          assert.throws(() => installKit(join(to, rel), from), /Refusing to install into the kit source/);
        }
      }
      assert.equal(existsSync(join(source, 'nested')), false);
      assert.equal(existsSync(join(source, 'demo/one')), false);
    } else {
      fs.mkdirSync(other);
      assert.equal(installKit(other, source), other);
      assert.equal(readFileSync(join(other, 'README.md'), 'utf8'), 'README.md');
    }
  } finally {
    await rm(root, { recursive: true, force: true });
  }
});

test('install keeps new, nested and linked destinations outside the source usable', async () => {
  const root = await mkdtemp(join(tmpdir(), 'jaryo-outside-'));
  try {
    const source = fakeKit(root);
    const folder = join(root, 'kit-other');
    fs.mkdirSync(folder);
    symlinkSync(folder, join(root, 'link'), 'junction');
    for (const rel of ['fresh', 'kit2', 'several/missing/levels', 'link/child', 'link', 'fresh']) {
      const dest = join(root, rel);
      assert.equal(installKit(dest, source), dest);
      assert.equal(readFileSync(join(dest, 'README.md'), 'utf8'), 'README.md');
    }
  } finally {
    await rm(root, { recursive: true, force: true });
  }
});

test('install accepts a destination linked to a directory', async () => {
  const root = await mkdtemp(join(tmpdir(), 'jaryo-dest-'));
  try {
    const folder = join(root, 'folder');
    const dest = join(root, 'link');
    fs.mkdirSync(folder);
    symlinkSync(folder, dest, 'junction');
    assert.equal(installKit(dest), dest);
    assert.equal(lstatSync(dest).isSymbolicLink(), true);
    for (const rel of KIT_FILES) {
      assert.deepEqual(readFileSync(join(folder, rel)), readFileSync(join(kit, rel)));
    }
    assert.throws(() => installKit(dest, folder), /Refusing to install into the kit source/);
  } finally {
    await rm(root, { recursive: true, force: true });
  }
});

test('install refuses a file, a link to a file and a dangling destination before copying', async () => {
  const root = await mkdtemp(join(tmpdir(), 'jaryo-dest-'));
  try {
    const file = join(root, 'file');
    const linked = join(root, 'linked');
    const dangling = join(root, 'dangling');
    fs.writeFileSync(file, 'keep');
    symlinkSync(file, linked, 'junction');
    symlinkSync(join(root, 'missing'), dangling, 'junction');
    for (const dest of [file, linked, dangling]) {
      assert.throws(() => installKit(dest), /Refusing to install: .*(file|directory)/);
    }
    assert.equal(readFileSync(file, 'utf8'), 'keep');
    assert.equal(lstatSync(linked).isSymbolicLink(), true);
    assert.equal(lstatSync(dangling).isSymbolicLink(), true);
    assert.deepEqual(fs.readdirSync(root).sort(), ['dangling', 'file', 'linked']);
  } finally {
    await rm(root, { recursive: true, force: true });
  }
});

test('install refuses colliding files before copying anything', async () => {
  const dest = await mkdtemp(join(tmpdir(), 'jaryo-collide-'));
  try {
    const readme = join(dest, 'README.md');
    fs.writeFileSync(readme, 'my notes');
    assert.throws(() => installKit(dest), /README\.md/);
    assert.equal(readFileSync(readme, 'utf8'), 'my notes');
    assert.equal(existsSync(join(dest, 'tokens.json')), false);
    assert.equal(existsSync(join(dest, 'contract.mjs')), false);
  } finally {
    await rm(dest, { recursive: true, force: true });
  }
});

test('reinstall over an existing kit copy keeps working', async () => {
  const dest = await mkdtemp(join(tmpdir(), 'jaryo-reinstall-'));
  try {
    installKit(dest);
    fs.writeFileSync(join(dest, 'README.md'), 'earlier kit copy');
    assert.equal(installKit(dest), dest);
    assert.notEqual(readFileSync(join(dest, 'README.md'), 'utf8'), 'earlier kit copy');
    assert.equal(existsSync(join(dest, 'contract.mjs')), true);
  } finally {
    await rm(dest, { recursive: true, force: true });
  }
});

test('a project contract.mjs does not let install overwrite README', async () => {
  const dest = await mkdtemp(join(tmpdir(), 'jaryo-project-contract-'));
  try {
    const readme = join(dest, 'README.md');
    const contract = join(dest, 'contract.mjs');
    fs.writeFileSync(readme, 'my notes');
    fs.writeFileSync(contract, 'export function check(root) { return []; }\n');
    assert.throws(() => installKit(dest), /README\.md/);
    assert.equal(readFileSync(readme, 'utf8'), 'my notes');
    assert.equal(readFileSync(contract, 'utf8'), 'export function check(root) { return []; }\n');
    assert.equal(existsSync(join(dest, 'tokens.json')), false);
  } finally {
    await rm(dest, { recursive: true, force: true });
  }
});

test('reinstall recognises an earlier kit copy by contract content', async () => {
  const dest = await mkdtemp(join(tmpdir(), 'jaryo-old-kit-'));
  try {
    fs.writeFileSync(join(dest, 'contract.mjs'),
      '/** File-level contract for the kit. Returns human-readable problems. */\nexport function checkKit(root) { return []; }\n');
    fs.writeFileSync(join(dest, 'README.md'), 'earlier kit copy');
    assert.equal(installKit(dest), dest);
    assert.notEqual(readFileSync(join(dest, 'README.md'), 'utf8'), 'earlier kit copy');
    assert.match(readFileSync(join(dest, 'contract.mjs'), 'utf8'), /KIT_TOKENS_SHA256/);
  } finally {
    await rm(dest, { recursive: true, force: true });
  }
});

test('install refuses a dangling symlink instead of writing through it', async () => {
  const dest = await mkdtemp(join(tmpdir(), 'jaryo-dangling-'));
  const outside = join(tmpdir(), `jaryo-outside-${process.pid}-${Date.now()}`);
  try {
    symlinkSync(outside, join(dest, 'README.md'));
    assert.throws(() => installKit(dest), /README\.md/);
    assert.equal(lstatSync(join(dest, 'README.md')).isSymbolicLink(), true);
    assert.equal(existsSync(outside), false);
    assert.equal(existsSync(join(dest, 'tokens.json')), false);
  } finally {
    await rm(dest, { recursive: true, force: true });
    await rm(outside, { force: true });
  }
});

const executable = file => readFileSync(file, 'utf8')
  .replace(/^#![^\n]*\n/, '').replace(/^import .*;\r?\n/gm, '').replace(/^export /gm, '')
  .replaceAll('import.meta.url', JSON.stringify(pathToFileURL(realpathSync(file)).href));

test('Windows install compares source paths without case and keeps the destination spelling', () => {
  const check = runInNewContext(`${executable(join(kit, 'install.mjs'))}\nassertInstallDest`, {
    ...path.win32, fileURLToPath, process: { platform: 'win32' },
  });
  assert.throws(() => check('C:\\Kit', 'c:\\KIT\\child'), /Refusing to install into the kit source/);
  assert.equal(check('C:\\Kit', 'C:\\Kit-Other'), 'C:\\Kit-Other');
  assert.equal(check('C:\\Kit', 'D:\\Kit'), 'D:\\Kit');
});

test('install refuses clearly when a parent path is a file', async () => {
  const dest = await mkdtemp(join(tmpdir(), 'jaryo-parent-file-'));
  try {
    fs.writeFileSync(join(dest, 'demo'), 'not a directory');
    assert.throws(() => installKit(dest), /Refusing to install: .*demo/);
    assert.equal(readFileSync(join(dest, 'demo'), 'utf8'), 'not a directory');
    assert.equal(existsSync(join(dest, 'tokens.json')), false);
  } finally {
    await rm(dest, { recursive: true, force: true });
  }
});

test('install refuses before copying when Windows reports ENOENT below a file', async () => {
  const dest = await mkdtemp(join(tmpdir(), 'jaryo-parent-file-'));
  try {
    const parent = join(dest, 'demo');
    fs.writeFileSync(parent, 'not a directory');
    const install = runInNewContext(`${executable(join(kit, 'install.mjs'))}\ninstallKit`, {
      ...fs, ...path, fileURLToPath, pathToFileURL,
      lstatSync(file, ...args) {
        if (dirname(file) === parent) throw Object.assign(new Error('missing child'), { code: 'ENOENT' });
        return lstatSync(file, ...args);
      },
    });
    assert.throws(() => install(dest), /demo/);
    assert.deepEqual(fs.readdirSync(dest), ['demo']);
    assert.equal(readFileSync(parent, 'utf8'), 'not a directory');
  } finally {
    await rm(dest, { recursive: true, force: true });
  }
});

test('reinstall refuses a linked parent before replacing kit files', async () => {
  const dest = await mkdtemp(join(tmpdir(), 'jaryo-linked-parent-'));
  try {
    const outside = join(dest, 'other');
    fs.mkdirSync(outside);
    symlinkSync(outside, join(dest, 'marks'), 'junction');
    fs.copyFileSync(join(kit, 'contract.mjs'), join(dest, 'contract.mjs'));
    fs.writeFileSync(join(dest, 'tokens.json'), 'earlier kit copy');
    assert.throws(() => installKit(dest), /Refusing.*marks/);
    assert.equal(readFileSync(join(dest, 'tokens.json'), 'utf8'), 'earlier kit copy');
    assert.deepEqual(fs.readdirSync(outside), []);
  } finally {
    await rm(dest, { recursive: true, force: true });
  }
});

test('install refuses an unreadable destination path', async () => {
  const dest = await mkdtemp(join(tmpdir(), 'jaryo-unreadable-'));
  try {
    fs.writeFileSync(join(dest, 'README.md'), 'secret notes');
    chmodSync(dest, 0);
    assert.throws(() => installKit(dest), /EACCES|permission denied|unreadable|Refusing/);
    chmodSync(dest, 0o700);
    assert.equal(readFileSync(join(dest, 'README.md'), 'utf8'), 'secret notes');
    assert.equal(existsSync(join(dest, 'tokens.json')), false);
  } finally {
    try { chmodSync(dest, 0o700); } catch { /* already restored or gone */ }
    await rm(dest, { recursive: true, force: true });
  }
});

test('a fresh install serves the pipeline page', async () => {
  const dest = await mkdtemp(join(tmpdir(), 'jaryo-kit-'));
  let linkDir = '';
  try {
    const installed = spawnSync(process.execPath, [join(repo, 'jaryo', 'cli.mjs'), 'install', '--dest', dest], { encoding: 'utf8' });
    assert.equal(installed.status, 0, installed.stderr);
    assert.match(installed.stdout, /Installed Jaryo kit/);
    linkDir = await mkdtemp(join(tmpdir(), 'jaryo-link-'));
    symlinkSync(dest, join(linkDir, 'kit'));
    // Execute the installed CLI and request handler, replacing only node:http's
    // socket boundary. This covers serving contracts without opening a port;
    // it does not establish TCP or browser integration.
    const entry = join(linkDir, 'kit', 'cli.mjs');
    const localProcess = new EventEmitter();
    localProcess.argv = [process.execPath, entry, 'demo', '--port', '0'];
    const lines = [], errors = [], listeners = [];
    const server = new EventEmitter();
    let handler, closed = false;
    server.listen = (port, host, ready) => { listeners.push({ port, host }); ready(); };
    server.address = () => ({ port: 0 });
    server.close = done => { closed = true; done(); };
    const context = {
      ...fs, ...path, fileURLToPath, pathToFileURL, URL, process: localProcess,
      createServer: callback => { assert.equal(handler, undefined); handler = callback; return server; },
      console: { log: line => lines.push(line), error: line => errors.push(line) },
    };
    runInNewContext(`${executable(join(linkDir, 'kit', 'install.mjs'))}\n${executable(entry)}`, context);
    await new Promise(resolve => setImmediate(resolve));
    try {
      assert.deepEqual(errors, []);
      assert.deepEqual(listeners, [{ port: 0, host: '127.0.0.1' }]);
      assert.match(lines.join('\n'), /Jaryo demo at http:\/\/127\.0\.0\.1:0\//);
      assert.equal(localProcess.listenerCount('SIGTERM'), 1, 'symlink entry runs the installed demo');
      const request = url => {
        const response = {};
        handler({ url }, {
          writeHead(status, headers = {}) { Object.assign(response, { status, headers }); },
          end(body = '') { response.body = Buffer.from(body).toString('utf8'); response.ended = true; },
        });
        assert.equal(response.ended, true, `response ended for ${url}`);
        return response;
      };
      const redirect = request('/');
      assert.equal(redirect.status, 302);
      assert.equal(redirect.headers.Location, '/demo/index.html');
      const page = { url: redirect.headers.Location, ...request(redirect.headers.Location) };
      const html = page.body;
      assert.equal(page.status, 200);
      assert.match(page.url, /\/demo\/index\.html$/);
      assert.match(html, /data-jk-pipeline/);
      assert.match(html, /AGIW/);
      assert.match(html, /Sample lane/);
      const pipelineResponse = request('/demo/pipeline.json');
      assert.equal(pipelineResponse.status, 200);
      const pipeline = JSON.parse(pipelineResponse.body);
      assert.equal(pipeline.stations.length, 4);
      const css = request('/components.css');
      assert.equal(css.status, 200);
      assert.match(css.body, /\.jk-station/);
      const installed = await import(pathToFileURL(join(dest, 'behavior.mjs')).href);
      const view = installed.pipelineMarkup(pipeline);
      for (const name of ['Ingress', 'Check', 'Run', 'Evidence']) assert.match(view.strip, new RegExp(name));
      assert.equal(request('/demo/%2e%2e/%2e%2e/package.json').status, 404);
    } finally {
      localProcess.emit('SIGTERM');
      await new Promise(resolve => setImmediate(resolve));
      assert.equal(closed, true);
      assert.equal(localProcess.exitCode, undefined);
    }
  } finally {
    if (linkDir) await rm(linkDir, { recursive: true, force: true });
    await rm(dest, { recursive: true, force: true });
  }
});

test('MCP accepts newline-delimited JSON and answers in the same framing', async () => {
  const input = new PassThrough(), output = new PassThrough();
  let text = '';
  output.on('data', (chunk) => { text += chunk.toString(); });
  const done = serveMcp(input, output);
  input.end(`${JSON.stringify({ jsonrpc: '2.0', id: 1, method: 'initialize', params: { protocolVersion: '2024-11-05', capabilities: {}, clientInfo: { name: 'test', version: '0' } } })}\n`);
  await done;
  assert.equal(text.includes('Content-Length'), false);
  const reply = JSON.parse(text.trim());
  assert.equal(reply.id, 1);
  assert.equal(reply.result.serverInfo.name, 'jaryo');
});

test('MCP newline mode ignores a spaces-only line and answers a last message without a newline', async () => {
  const init = { jsonrpc: '2.0', id: 1, method: 'initialize', params: { protocolVersion: '2024-11-05', capabilities: {}, clientInfo: { name: 'test', version: '0' } } };
  const ping = { jsonrpc: '2.0', id: 2, method: 'tools/list' };
  {
    const input = new PassThrough(), output = new PassThrough();
    let text = '';
    output.on('data', (chunk) => { text += chunk.toString(); });
    const done = serveMcp(input, output);
    input.end(`   \n${JSON.stringify(init)}\n`);
    await done;
    const reply = JSON.parse(text.trim());
    assert.equal(reply.id, 1);
    assert.equal(reply.error, undefined);
    assert.equal(reply.result.serverInfo.name, 'jaryo');
  }
  {
    const input = new PassThrough(), output = new PassThrough();
    let text = '';
    output.on('data', (chunk) => { text += chunk.toString(); });
    const done = serveMcp(input, output);
    input.end(`${JSON.stringify(init)}\n${JSON.stringify(ping)}`);
    await done;
    const replies = text.trim().split('\n').map((line) => JSON.parse(line));
    assert.equal(replies.length, 2);
    assert.equal(replies[0].id, 1);
    assert.equal(replies[1].id, 2);
    assert.equal(Array.isArray(replies[1].result.tools), true);
  }
});

test('MCP keeps Content-Length framing when the client uses it', async () => {
  const input = new PassThrough(), output = new PassThrough();
  let text = '';
  output.on('data', (chunk) => { text += chunk.toString(); });
  const done = serveMcp(input, output);
  input.end(frameMessage({ jsonrpc: '2.0', id: 1, method: 'initialize', params: { protocolVersion: '2024-11-05', capabilities: {}, clientInfo: { name: 'test', version: '0' } } }));
  await done;
  assert.match(text, /^Content-Length: /);
  const read = readFrames(Buffer.from(text));
  assert.equal(read.messages[0].id, 1);
  assert.equal(read.messages[0].result.serverInfo.name, 'jaryo');
});

test('the stdio tool installs a kit', async () => {
  const dest = await mkdtemp(join(tmpdir(), 'jaryo-mcp-'));
  const child = spawn(process.execPath, [join(kitRoot(), 'mcp.mjs')], { stdio: ['pipe', 'pipe', 'pipe'] });
  let buffer = Buffer.alloc(0);
  const messages = [];
  child.stdout.on('data', (chunk) => {
    buffer = Buffer.concat([buffer, chunk]);
    const read = readFrames(buffer);
    buffer = read.rest;
    messages.push(...read.messages);
  });
  const send = (message) => child.stdin.write(frameMessage(message));
  try {
    send({ jsonrpc: '2.0', id: 1, method: 'initialize', params: { protocolVersion: '2024-11-05', capabilities: {}, clientInfo: { name: 'test', version: '0' } } });
    send({ jsonrpc: '2.0', method: 'notifications/initialized' });
    send({ jsonrpc: '2.0', id: 2, method: 'tools/call', params: { name: 'jaryo_install', arguments: { dest } } });
    const reply = await new Promise((resolve, reject) => {
      const timer = setTimeout(() => reject(new Error(`no install reply: ${messages.length}`)), 8000);
      const look = () => {
        const found = messages.find((message) => message.id === 2);
        if (found) {
          clearTimeout(timer);
          resolve(found);
        }
      };
      child.stdout.on('data', look);
      look();
    });
    assert.equal(reply.error, undefined);
    assert.match(reply.result.content[0].text, /Installed Jaryo kit/);
    assert.equal(existsSync(join(dest, 'demo', 'pipeline.json')), true);
    const listed = handleMessage({ jsonrpc: '2.0', id: 3, method: 'tools/list' });
    assert.deepEqual(listed.result.tools.map((tool) => tool.name), ['jaryo_tokens', 'jaryo_install', 'jaryo_check']);
  } finally {
    child.stdin.end();
    child.kill('SIGTERM');
    await new Promise((resolve) => child.once('exit', () => resolve()));
    await rm(dest, { recursive: true, force: true });
  }
});
