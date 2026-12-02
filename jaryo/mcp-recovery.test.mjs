import test from 'node:test';
import assert from 'node:assert/strict';
import { PassThrough } from 'node:stream';
import { serveMcp, frameMessage } from './mcp.mjs';

test('MCP server consumes a malformed frame and handles the next valid frame', async () => {
  const input = new PassThrough(), output = new PassThrough();
  let text = '';
  output.on('data', chunk => { text += chunk.toString(); });
  const done = serveMcp(input, output);
  input.write('Content-Length: 2\r\n\r\n{x');
  input.write(frameMessage({jsonrpc:'2.0',id:1,method:'tools/list'}));
  await new Promise(resolve => setImmediate(resolve));
  input.end(); await done;
  assert.match(text, /"code":-32700/);
  assert.match(text, /"id":1,"result":\{"tools"/);
});
