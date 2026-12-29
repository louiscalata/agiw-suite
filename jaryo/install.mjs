/** Copy the kit to a clean directory and serve it. The source of a copy is that copy. */
import { createServer } from 'node:http';
import { lstatSync, mkdirSync, readFileSync, realpathSync, statSync, cpSync } from 'node:fs';
import { dirname, extname, isAbsolute, join, relative, resolve, sep } from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';

const here = dirname(fileURLToPath(import.meta.url));

export const KIT_FILES = [
  'tokens.json',
  'choices.json',
  'vendor/jaryo.tokens.json',
  'vendor/SOURCE.md',
  'generate.mjs',
  'contrast.mjs',
  'contrast-cli.mjs',
  'patterns.css',
  'interactions.mjs',
  'status-components.mjs',
  'decision.mjs',
  'theme.mjs',
  'primitives.css',
  'components.css',
  'layout.css',
  'motion.css',
  'behavior.mjs',
  'boot.js',
  'cli.mjs',
  'mcp.mjs',
  'install.mjs',
  'contract.mjs',
  'README.md',
  'demo/index.html',
  'demo/pipeline.json',
  'demo/demo.css',
  'demo/gpulink.mjs',
  'demo/gpulink-view.mjs',
  'demo/gpulink.test.mjs',
  'demo/gpulink.css',
  'demo/smoke.mjs',
  'marks/d1-stamp.svg',
  'marks/d2-ledger.svg',
  'marks/d3-schematic.svg',
  'marks/d4-split.svg',
  'marks/d4-split-before.svg',
  'marks/d4-split-wordmark.svg',
  'marks/d4-split-on-dark.svg',
  'marks/d4-split-on-light.svg',
  'marks/d5-signal.svg',
  'marks/favicon.svg',
];

const TYPES = {
  '.html': 'text/html; charset=utf-8',
  '.css': 'text/css; charset=utf-8',
  '.mjs': 'text/javascript; charset=utf-8',
  '.js': 'text/javascript; charset=utf-8',
  '.json': 'application/json; charset=utf-8',
  '.svg': 'image/svg+xml',
  '.md': 'text/markdown; charset=utf-8',
};

export function kitRoot() {
  return here;
}

/** True when this module is the program Node was asked to run, after symlinks. macOS temp dirs are symlinks. */
export function isDirectRun(moduleUrl) {
  const entry = process.argv[1];
  if (!entry || !moduleUrl) return false;
  try {
    return realpathSync(fileURLToPath(moduleUrl)) === realpathSync(entry);
  } catch {
    try { return pathToFileURL(entry).href === moduleUrl; }
    catch { return false; }
  }
}

export function assertInstallDest(source, dest) {
  if (typeof dest !== 'string' || dest.trim() === '') throw new Error('install needs --dest <directory>');
  const target = resolve(dest);
  const rel = relative(source, target);
  if (rel !== '..' && !rel.startsWith('..' + sep) && !isAbsolute(rel)) {
    throw new Error(`Refusing to install into the kit source: ${target}`);
  }
  return target;
}

function installEntry(file, stat = lstatSync) {
  try { return stat(file); }
  catch (error) {
    if (error.code === 'ENOENT') return null;
    if (error.code === 'ENOTDIR') throw new Error(`Refusing to install: a parent of ${file} is a file`);
    throw error;
  }
}

function realInstallDest(target) {
  let ancestor = target;
  while (dirname(ancestor) !== ancestor && !installEntry(ancestor)) {
    ancestor = dirname(ancestor);
  }
  return join(realpathSync.native(ancestor), relative(ancestor, target));
}

function checkInstallParents(target) {
  // Windows can report a missing child when its parent is a file.
  const checked = new Set();
  function check(dir, file) {
    if (checked.has(dir)) return;
    if (dir !== target) check(dirname(dir), file);
    const entry = installEntry(dir);
    const linkedTarget = dir === target && entry?.isSymbolicLink() && installEntry(dir, statSync)?.isDirectory();
    if (entry && !entry.isDirectory() && !linkedTarget) {
      if (entry.isFile()) throw new Error(`Refusing to install: a parent of ${file} is a file`);
      throw new Error(`Refusing to install: ${dir} is not a real directory`);
    }
    checked.add(dir);
  }
  for (const rel of KIT_FILES) {
    const file = join(target, rel);
    check(dirname(file), file);
  }
}

function isKitCopy(target) {
  try {
    const text = readFileSync(join(target, 'contract.mjs'), 'utf8');
    // Header and checkKit are in every kit copy in git history.
    return text.includes('File-level contract for the kit') && text.includes('export function checkKit');
  } catch {
    return false;
  }
}

export function installKit(dest, source = here) {
  const target = assertInstallDest(source, dest);
  checkInstallParents(target);
  assertInstallDest(realpathSync.native(source), realInstallDest(target));
  // Recognise a kit copy by contract.mjs content, not by the file name.
  if (!isKitCopy(target)) {
    const collisions = KIT_FILES.filter((rel) => installEntry(join(target, rel)));
    if (collisions.length) {
      throw new Error(`Refusing to overwrite existing files: ${collisions.join(', ')}`);
    }
  }
  mkdirSync(target, { recursive: true });
  for (const rel of KIT_FILES) {
    const from = join(source, rel);
    const to = join(target, rel);
    mkdirSync(dirname(to), { recursive: true });
    cpSync(from, to);
  }
  return target;
}

function fileForRequest(root, pathname) {
  let rel;
  try { rel = decodeURIComponent(pathname); }
  catch { return null; }
  rel = rel.replace(/^\/+/, '');
  if (rel.includes('\0') || rel.split('/').includes('..')) return null;
  const file = resolve(root, rel);
  if (file !== root && !file.startsWith(root + sep)) return null;
  return file;
}

export function createKitServer(root = here) {
  return createServer((req, res) => {
    const url = new URL(req.url || '/', 'http://127.0.0.1');
    if (url.pathname === '/') {
      res.writeHead(302, { Location: '/demo/index.html' });
      res.end();
      return;
    }
    const file = fileForRequest(root, url.pathname);
    if (!file) {
      res.writeHead(403);
      res.end('Forbidden');
      return;
    }
    let body;
    try {
      if (!statSync(file).isFile()) throw new Error('not a file');
      body = readFileSync(file);
    } catch (_) {
      res.writeHead(404);
      res.end('Not found');
      return;
    }
    res.writeHead(200, {
      'Content-Type': TYPES[extname(file)] || 'application/octet-stream',
      'Cache-Control': 'no-store',
    });
    res.end(body);
  });
}

export function startServer(port = 0, root = here) {
  const server = createKitServer(root);
  return new Promise((resolve, reject) => {
    server.once('error', reject);
    server.listen(port, '127.0.0.1', () => {
      const address = server.address();
      resolve({ server, port: address.port, root });
    });
  });
}
