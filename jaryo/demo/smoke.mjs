/** Headless Chrome pass: install is not required. Serves this kit, then checks the page. */
import { mkdtemp, mkdir, readFile, rm, writeFile } from 'node:fs/promises';
import { existsSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { installKit, startServer } from '../install.mjs';
import { createRequire } from 'node:module';

const kitDemo = dirname(fileURLToPath(import.meta.url));
const outDir = process.argv.includes('--out')
  ? process.argv[process.argv.indexOf('--out') + 1]
  : join(tmpdir(), 'jaryo-shots');
const require = createRequire(import.meta.url);
let chromium;
try { ({ chromium } = require('playwright')); } catch { /* report actionable setup failure below */ }

function sleep(ms) {
  return new Promise((resolve) => setTimeout(resolve, ms));
}

async function waitFor(cdp, expression, timeout = 8000) {
  const started = Date.now();
  while (Date.now() - started < timeout) {
    const value = await cdp.evaluate(expression);
    if (value) return value;
    await sleep(80);
  }
  throw new Error(`timed out waiting for ${expression}`);
}

async function shot(cdp, file) {
  await writeFile(file, await cdp.page.screenshot({ type: 'png' }));
}

async function prepare(cdp, width, height, theme, motion) {
  await cdp.page.setViewportSize({ width, height });
  await cdp.page.emulateMedia({ colorScheme: theme, reducedMotion: motion });
}

async function openPage(cdp, url) {
  await cdp.page.goto(url);
  await cdp.page.waitForLoadState('load');
}

const viewports = [
  ['desktop', 1280, 800],
  ['mobile', 390, 844],
  ['narrow', 260, 640],
  ['flip6-cover', 720, 748],
  ['fold8-outer', 555, 876],
  ['fold8-inner', 1088, 821],
];

async function captureBefore(cdp, directory) {
  const saved = [];
  const root = '/tmp/jaryo-before';
  if (!existsSync(join(root, 'light.html'))) return saved;
  for (const theme of ['light', 'dark']) {
    const html = await readFile(join(root, `${theme}.html`), 'utf8');
    await writeFile(join(root, `${theme}.html`), html.replace('href="/primitives.css"', 'href="./primitives.css"'));
  }
  for (const theme of ['light', 'dark']) {
    for (const [name, width, height] of viewports) {
      await prepare(cdp, width, height, theme, 'no-preference');
      await openPage(cdp, `file://${root}/${theme}.html`);
      const file = join(directory, `before-${theme}-${name}.png`);
      await shot(cdp, file);
      saved.push(file);
    }
  }
  return saved;
}

async function main() {
  if (!chromium) throw new Error('Playwright is required: install Playwright 1.49.1 and its chromium-headless-shell with `npx playwright install chromium`');
  await mkdir(outDir, { recursive: true });
  const installed = await mkdtemp(join(tmpdir(), 'jaryo-smoke-'));
  installKit(installed);
  const running = await startServer(0, installed);
  const browser = await chromium.launch({ headless: true, channel: 'chromium-headless-shell', executablePath: process.env.CHROME_BIN, args: ['--use-mock-keychain', '--password-store=basic', '--disable-dev-shm-usage'] });
  const context = await browser.newContext({ viewport: { width: 1280, height: 800 } });
  const page = await context.newPage();
  const report = {
    install: `node jaryo/cli.mjs install --dest ${installed}`,
    demo: `node ${installed}/cli.mjs demo --port ${running.port}`,
    url: `http://127.0.0.1:${running.port}/demo/index.html`,
    screenshots: [],
    checks: [],
  };
  let failed = false;
  const fail = (name, detail) => {
    failed = true;
    report.checks.push({ name, ok: false, detail });
  };
  const pass = (name, detail) => report.checks.push({ name, ok: true, detail });
  try {
    const cdp = {
      page,
      send: async (method, params = {}) => {
        if (method === 'Emulation.setDeviceMetricsOverride') return page.setViewportSize({ width: params.width, height: params.height });
        if (method === 'Emulation.setEmulatedMedia') return page.emulateMedia({ colorScheme: params.features?.find((f) => f.name === 'prefers-color-scheme')?.value, reducedMotion: params.features?.find((f) => f.name === 'prefers-reduced-motion')?.value });
        if (method === 'Emulation.setFocusEmulationEnabled') return;
        if (method === 'Runtime.evaluate') return page.addScriptTag({ content: params.expression });
        if (method === 'Page.navigate') return page.goto(params.url);
        if (method === 'Page.captureScreenshot') return { data: (await page.screenshot({ type: 'png' })).toString('base64') };
      },
      evaluate: (expression) => page.evaluate(expression),
    };
    report.screenshots.push(...await captureBefore(cdp, outDir));

    for (const theme of ['light', 'dark']) {
      for (const [name, width, height] of viewports) {
        await prepare(cdp, width, height, theme, 'no-preference');
        await openPage(cdp, `${report.url}?theme=${theme}`);
        await waitFor(cdp, `document.querySelectorAll('.jk-station').length === 4`);
        const overflow = await cdp.evaluate(`(() => ({
          scroll: document.documentElement.scrollWidth,
          client: document.documentElement.clientWidth,
          stations: document.querySelectorAll('.jk-station').length,
          title: document.getElementById('jk-pipeline-title').textContent,
          gpuViewports: document.querySelectorAll('[data-gl-viewport]').length,
          gpuColumns: getComputedStyle(document.querySelector('.gl-previews')).gridTemplateColumns,
          ledgerRows: document.querySelector('[data-gl-ledger="full"]')?.children.length || 0,
          coverRows: document.querySelectorAll('[data-gl-ledger="cover"] .jk-ledger-row').length,
          bandText: document.querySelector('[data-gl-band]').innerText,
          bandSingleLine: [...document.querySelector('[data-gl-band]').children].every((child) => {
            const band = child.parentElement.getBoundingClientRect();
            const item = child.getBoundingClientRect();
            return Math.abs(band.y + band.height / 2 - item.y - item.height / 2) < 1;
          }),
          foldColumns: getComputedStyle(document.querySelector('.gl-fold')).gridTemplateColumns,
          ratios: [...document.querySelectorAll('[data-gl-frame]')].map((frame) => getComputedStyle(frame).aspectRatio),
          installedView: Boolean(document.querySelector('link[href="./gpulink.css"]'))
        }))()`);
        const file = join(outDir, `after-${theme}-${name}.png`);
        await shot(cdp, file);
        report.screenshots.push(file);
        if (overflow.scroll > overflow.client + 1) fail(`overflow ${theme} ${name}`, overflow);
        else pass(`overflow ${theme} ${name}`, overflow);
        if (overflow.title !== 'Sample lane' || overflow.stations !== 4) fail(`pipeline ${theme} ${name}`, overflow);
        if (overflow.gpuViewports !== 3) fail(`GPU Link viewports ${theme} ${name}`, overflow);
        else pass(`GPU Link viewports ${theme} ${name}`, overflow);
        if (overflow.ledgerRows !== 6 || overflow.coverRows !== 4 || !overflow.bandText.includes('Connected')) fail(`GPU Link composition ${theme} ${name}`, overflow);
        else pass(`GPU Link composition ${theme} ${name}`, overflow);
        if (!overflow.installedView) fail(`GPU Link installed stylesheet ${theme} ${name}`, overflow);
        if (name === 'desktop' && overflow.gpuColumns.split(' ').length !== 3) fail(`GPU Link desktop columns ${theme}`, overflow);
        if (name === 'narrow' && overflow.gpuColumns.split(' ').length !== 1) fail(`GPU Link narrow stack ${theme}`, overflow);
        if (!overflow.bandSingleLine || overflow.ratios.join(',') !== '720 / 748,555 / 876,1088 / 821' ||
            (name === 'fold8-inner' && overflow.foldColumns.split(' ').length !== 2)) {
          fail(`GPU Link preset geometry ${theme} ${name}`, overflow);
        } else pass(`GPU Link preset geometry ${theme} ${name}`, overflow);
      }
      await prepare(cdp, 1280, 800, theme, 'no-preference');
      await openPage(cdp, `${report.url}?theme=${theme}`);
      await waitFor(cdp, `document.querySelectorAll('.jk-station').length === 4`);
      await cdp.evaluate(`document.getElementById('states').scrollIntoView()`);
      await sleep(50);
      const file = join(outDir, `after-${theme}-desktop-states.png`);
      await shot(cdp, file);
      report.screenshots.push(file);
    }

    await prepare(cdp, 1280, 800, 'light', 'no-preference');
    await cdp.send('Emulation.setFocusEmulationEnabled', { enabled: true });
    await openPage(cdp, `${report.url}?theme=light`);
    await waitFor(cdp, `document.querySelectorAll('.jk-station').length === 4`);
    const keys = await cdp.evaluate(`(() => {
      const first = document.querySelector('.jk-station');
      first.focus();
      first.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowRight', bubbles: true }));
      const selected = document.querySelector('.jk-station[aria-pressed="true"]');
      const button = document.querySelector('.jk-button:not([disabled]):not([aria-disabled="true"])');
      button.focus({ focusVisible: true });
      const live = getComputedStyle(button).outlineStyle;
      const forced = getComputedStyle(document.querySelector('.jk-force-focus')).outlineStyle;
      const primary = getComputedStyle(document.querySelector('.jk-button-primary'));
      const tab = document.getElementById('jk-tab-holding');
      tab.focus();
      tab.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowRight', bubbles: true }));
      return {
        station: selected && selected.dataset.station,
        live,
        forced,
        primaryColor: primary.color,
        primaryBg: primary.backgroundColor,
        tab: document.querySelector('.jk-tab[aria-selected="true"]').textContent
      };
    })()`);
    if (keys.station !== 'check') fail('station keys', keys);
    else pass('station keys', keys);
    if (keys.live !== 'dashed' || keys.forced !== 'dashed') fail('focus ring', keys);
    else pass('focus ring', keys);
    if (keys.primaryColor === keys.primaryBg) fail('primary contrast', keys);
    else pass('primary contrast', keys);
    if (keys.tab !== 'Blocked') fail('tab keys', keys);
    else pass('tab keys', keys);

    const gpuKeys = await cdp.evaluate(`(() => {
      const root = document.querySelector('[data-gpulink]');
      const buttons = [...root.querySelectorAll('[data-gl-state]')];
      buttons[0].focus();
      buttons[0].dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowRight', bubbles: true }));
      return {
        pressed: root.querySelector('[data-gl-state="answering"]').getAttribute('aria-pressed'),
        states: [...root.querySelectorAll('[data-gl-frame]')].map((frame) => frame.dataset.state),
        labels: [...root.querySelectorAll('[data-gl-label]')].map((label) => label.textContent),
        layout: root.querySelector('[data-gl-layout="mixed"]').getAttribute('aria-pressed'),
      };
    })()`);
    if (gpuKeys.pressed !== 'true' || gpuKeys.states.some((state) => state !== 'answering') || gpuKeys.labels.some((label) => label !== 'A · breathing')) fail('GPU Link keyboard and synchronization', gpuKeys);
    else pass('GPU Link keyboard and synchronization', gpuKeys);

    const frame = page.locator('[data-gl-frame]').first();
    const animated = await frame.evaluate(async (element) => {
      const css = getComputedStyle(element);
      const timing = [css.animationDuration, css.animationTimingFunction, css.animationIterationCount];
      const animations = element.getAnimations();
      if (animations.length !== 1) return { timing, count: animations.length };
      const [animation] = animations;
      animation.pause();
      await animation.ready;
      const samples = [0, 1400, 2800].map((time) => {
        animation.currentTime = time;
        return css.boxShadow;
      });
      animation.cancel();
      return { timing, samples };
    });
    const bright = 'rgba(255, 255, 255, 0.95)';
    const dim = 'rgba(255, 255, 255, 0.5)';
    const stroke = (color, width) => `${color} 0px 0px 0px ${width}px inset`;
    const expectedAnimation = {
      timing: ['2.8s', 'ease-in-out', 'infinite'],
      samples: [stroke(bright, 1.5), stroke(dim, 1.5), stroke(bright, 1.5)],
    };
    if (JSON.stringify(animated) !== JSON.stringify(expectedAnimation)) fail('GPU Link white breathing outline', animated);
    else pass('GPU Link white breathing outline', animated);

    const staticFrames = await frame.evaluate((element) => ['paused', 'idle', 'done', 'error'].map((state) => {
      document.querySelector(`[data-gl-state="${state}"]`).click();
      const css = getComputedStyle(element);
      const mark = element.querySelector('.jk-state-frame-mark');
      return [css.boxShadow, css.outlineStyle, css.outlineColor, css.animationName, mark.textContent, getComputedStyle(mark).color];
    }));
    const expectedStatic = [
      ['none', 'dashed', bright, 'none', '‖', 'rgb(255, 255, 255)'],
      [stroke(dim, 0.75), 'none', 'rgb(255, 255, 255)', 'none', '', 'rgb(255, 255, 255)'],
      [stroke('rgb(0, 122, 54)', 4), 'none', 'rgb(255, 255, 255)', 'none', '✓', 'rgb(255, 255, 255)'],
      [stroke('rgb(181, 34, 34)', 4), 'none', 'rgb(255, 255, 255)', 'none', '✕', 'rgb(255, 255, 255)'],
    ];
    if (JSON.stringify(staticFrames) !== JSON.stringify(expectedStatic)) fail('GPU Link static outlines and marks', staticFrames);
    else pass('GPU Link static outlines and marks', staticFrames);

    await page.emulateMedia({ forcedColors: 'active' });
    const forcedFrames = await frame.evaluate((element) => ['paused', 'done', 'error'].map((state) => {
      document.querySelector(`[data-gl-state="${state}"]`).click();
      const css = getComputedStyle(element);
      const mark = element.querySelector('.jk-state-frame-mark');
      return [css.outlineStyle, css.animationName, mark.textContent, getComputedStyle(mark).color !== getComputedStyle(mark).backgroundColor];
    }));
    if (JSON.stringify(forcedFrames) !== JSON.stringify([['dashed', 'none', '‖', true], ['solid', 'none', '✓', true], ['solid', 'none', '✕', true]])) fail('GPU Link forced colors', forcedFrames);
    else pass('GPU Link forced colors', forcedFrames);
    await page.emulateMedia({ forcedColors: 'none' });

    await cdp.evaluate(`document.querySelector('[data-gl-layout="front-page"]').click()`);
    const frontPage = await cdp.evaluate(`({ layout: document.querySelector('[data-gpulink]').dataset.layout, visible: getComputedStyle(document.querySelector('[data-gl-viewport="cover"]')).display !== 'none', coverRows: document.querySelectorAll('[data-gl-ledger="cover"] .jk-ledger-row').length })`);
    if (frontPage.layout !== 'front-page' || !frontPage.visible || frontPage.coverRows !== 4) fail('Front Page layout and compact ledger', frontPage);
    else pass('Front Page layout and compact ledger', frontPage);
    const paused = await cdp.evaluate(`(() => {
      document.querySelector('[data-gl-state="done"]').click();
      document.querySelector('[data-gl-cable-pull]').click();
      return { frame: document.querySelector('[data-gl-frame]').dataset.state, label: document.querySelector('[data-gl-band-status]').textContent,
        cable: getComputedStyle(document.querySelector('[data-gl-cable]')).borderTopStyle, bus: document.querySelector('[data-gl-bus]').dataset.transport };
    })()`);
    if (paused.frame !== 'paused' || paused.label !== 'Paused' || paused.cable !== 'dashed' || paused.bus !== 'paused') fail('USB-C cable pull pause visuals', paused);
    else pass('USB-C cable pull pause visuals', paused);

    const controls = await cdp.evaluate(`(() => {
      const root = document.querySelector('[data-gpulink]');
      document.querySelector('[data-gl-ask]').click();
      const ask = { state: root.dataset.state, disabled: document.querySelector('[data-gl-ask]').disabled, stopEnabled: !document.querySelector('[data-gl-stop]').disabled };
      document.querySelector('[data-gl-stop]').click();
      const stopped = root.dataset.state;
      const notes = document.querySelector('[data-gl-destination="notes"]'); notes.click();
      const noteDialog = document.querySelector('[data-gl-sheet="notes"]');
      const focused = noteDialog.contains(document.activeElement);
      document.querySelector('[data-gl-delete="1"]').click();
      const undoShown = !document.querySelector('[data-gl-note-undo]').hidden;
      document.querySelector('[data-gl-undo-note]').click();
      const restored = Boolean(document.querySelector('[data-gl-note="1"]'));
      document.querySelector('[data-gl-close]').click();
      const returned = document.activeElement === notes;
      document.querySelector('[data-gl-rewrite-open]').click();
      document.querySelector('[data-gl-replace]').click();
      const replaced = document.querySelector('[data-gl-answer]').textContent.includes('concise');
      document.querySelector('[data-gl-undo-rewrite]').click();
      document.querySelector('[data-gl-close]').click();
      const rewriteRestored = document.querySelector('[data-gl-answer]').textContent.includes('compact answer appears');
      document.querySelector('[data-gl-pair-open]').click();
      const code = document.querySelector('.gl-pair-code').getAttribute('aria-label');
      document.querySelector('[data-gl-allow]').click();
      const allowed = document.querySelector('[data-gl-pair-status]').textContent.includes('allowed');
      document.querySelector('[data-gl-destination="info"]').click();
      document.querySelector('[data-gl-info-layout] [data-gl-layout="bus"]').click();
      const infoLayout = document.querySelector('[data-gl-info-layout] [data-gl-layout="bus"]').getAttribute('aria-pressed');
      return { ask, stopped, focused, undoShown, restored, returned, replaced, rewriteRestored, code, allowed, infoLayout };
    })()`);
    if (controls.ask.state !== 'answering' || !controls.ask.stopEnabled || controls.stopped !== 'paused' || !controls.focused || !controls.undoShown || !controls.restored || !controls.returned || !controls.replaced || !controls.rewriteRestored || controls.code !== 'Pairing code 482 731' || !controls.allowed || controls.infoLayout !== 'true') fail('GPU Link controls and sheets', controls);
    else pass('GPU Link controls and sheets', controls);

    await prepare(cdp, 1280, 800, 'dark', 'reduce');
    await openPage(cdp, `${report.url}?theme=dark`);
    await waitFor(cdp, `document.querySelector('.jk-shell .jk-main')`);
    // An earlier smooth rule loses to the reduce block's scroll-behavior on shell descendants.
    await cdp.evaluate(`document.head.insertAdjacentHTML('afterbegin', '<style>.jk-shell *{scroll-behavior:smooth}</style>')`);
    const motion = await cdp.evaluate(`getComputedStyle(document.querySelector('.jk-shell .jk-main')).scrollBehavior`);
    if (motion !== 'auto') fail('reduced motion', motion);
    else pass('reduced motion', motion);
    await cdp.evaluate(`document.querySelector('[data-gl-state="answering"]').click()`);
    await waitFor(cdp, `document.querySelector('[data-gl-frame][data-state="answering"]')`);
    const gpuMotion = await frame.evaluate((element) => {
      const css = getComputedStyle(element);
      return { animation: css.animationName, outline: css.boxShadow };
    });
    if (gpuMotion.animation !== 'none' || gpuMotion.outline !== stroke(bright, 1.5)) fail('GPU Link reduced motion', gpuMotion);
    else pass('GPU Link reduced motion', gpuMotion);

    let axeSource;
    try {
      const response = await fetch('https://cdn.jsdelivr.net/npm/axe-core@4.10.3/axe.min.js');
      if (!response.ok) throw new Error(String(response.status));
      axeSource = await response.text();
    } catch (error) {
      fail('axe download', error.message);
      axeSource = '';
    }
    if (axeSource) {
      for (const theme of ['light', 'dark']) {
        await prepare(cdp, theme === 'light' ? 1280 : 280, theme === 'light' ? 800 : 640, theme, 'no-preference');
        await openPage(cdp, `${report.url}?theme=${theme}`);
        await waitFor(cdp, `document.querySelectorAll('.jk-station').length === 4`);
        await cdp.send('Runtime.evaluate', { expression: axeSource });
        const violations = await cdp.evaluate(`axe.run(document).then((result) => result.violations.map((item) => ({
          id: item.id, impact: item.impact, help: item.help, nodes: item.nodes.slice(0, 4).map((node) => node.target.join(' '))
        })))`);
        const serious = violations.filter((item) => item.impact === 'serious' || item.impact === 'critical');
        if (serious.length > 0) fail(`axe ${theme}`, serious);
        else pass(`axe ${theme}`, violations);
      }
    }
  } finally {
    await browser.close();
    await new Promise((resolve) => running.server.close(() => resolve()));
    await rm(installed, { recursive: true, force: true });
    await writeFile(join(outDir, 'smoke.json'), `${JSON.stringify(report, null, 2)}\n`);
  }
  console.log(JSON.stringify({ outDir, failed, checks: report.checks, screenshots: report.screenshots }, null, 2));
  if (failed) process.exitCode = 1;
}

main().catch((error) => {
  console.error(error);
  process.exitCode = 1;
});
