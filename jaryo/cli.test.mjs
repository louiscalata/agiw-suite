import test from 'node:test';
import assert from 'node:assert/strict';
import net from 'node:net';
import { run } from './cli.mjs';

test('demo returns 2 when the port is already bound', async () => {
  const server = net.createServer();
  await new Promise((resolve, reject) => {
    server.once('error', reject);
    server.listen(0, '127.0.0.1', resolve);
  });
  const { port } = server.address();
  const errors = [];
  try {
    const code = await run(['demo', '--port', String(port)], { stdout() {}, stderr(line) { errors.push(line); } });
    assert.equal(code, 2);
    assert.match(errors.join('\n'), /EADDRINUSE/);
  } finally {
    await new Promise((resolve) => server.close(resolve));
  }
});
