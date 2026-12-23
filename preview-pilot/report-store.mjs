import fs from 'node:fs/promises';
import path from 'node:path';

// The three pilot programs share this writer. The hash is of the bytes read back.
export function createReportStore({directory, sha256Text, stableStringify}) {
  let storedPath = null;
  return {
    path() {
      return storedPath;
    },
    async store({report, reportSha256, binding}) {
      const target = path.join(directory, `${report.runId}.json`);
      const handle = await fs.open(target, 'wx', 0o600);
      try {
        await handle.writeFile(JSON.stringify(report, null, 2) + '\n');
        // Node's permission model disables fsync; every other failure is fatal.
        try { await handle.sync(); } catch (error) { if (error?.code !== 'ERR_ACCESS_DENIED') throw error; }
      } finally {
        await handle.close();
      }
      const readBack = JSON.parse(await fs.readFile(target, 'utf8'));
      if (sha256Text(`nisi/run-report/v1\0${stableStringify(readBack)}`) !== reportSha256) throw Error('REPORT_SHA_MISMATCH');
      storedPath = target;
      return {status: 'PASS', evidence: {...binding, outcome: report.outcome, reportSha256}};
    },
  };
}
