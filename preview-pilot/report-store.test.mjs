import test from 'node:test';
import assert from 'node:assert/strict';
import { mkdtemp, readFile, rm } from 'node:fs/promises';
import { readFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { createReportStore } from './report-store.mjs';
import { sha256Text, stableStringify } from '../vendor/nisi/package/workflow/contracts.mjs';

test('the shared store writes the report and rejects a different hash', async () => {
  const directory = await mkdtemp(join(tmpdir(), 'agiw-report-store-'));
  try {
    const report = { runId: 'run-a', outcome: 'COMPLETED' };
    const reportSha256 = sha256Text(`nisi/run-report/v1\0${stableStringify(report)}`);
    const store = createReportStore({ directory, sha256Text, stableStringify });
    const result = await store.store({ report, reportSha256, binding: { id: 'b' } });
    assert.equal(result.status, 'PASS');
    assert.equal(store.path(), join(directory, 'run-a.json'));
    assert.equal(await readFile(store.path(), 'utf8'), `${JSON.stringify(report, null, 2)}\n`);
    const other = createReportStore({ directory, sha256Text, stableStringify });
    await assert.rejects(
      other.store({ report: { runId: 'run-b', outcome: 'COMPLETED' }, reportSha256, binding: {} }),
      /REPORT_SHA_MISMATCH/,
    );
  } finally {
    await rm(directory, { recursive: true, force: true });
  }
});

test('the three pilot programs call the shared store', () => {
  for (const name of ['nisi-smoke.mjs', 'tiny-arithmetic.mjs', 'tiny-extraction.mjs']) {
    const src = readFileSync(new URL(`./${name}`, import.meta.url), 'utf8');
    assert.match(src, /createReportStore\(/);
    assert.doesNotMatch(src, /fs\.open\(/);
  }
});
