import test from 'node:test';
import assert from 'node:assert/strict';
import { PassThrough } from 'node:stream';
import { serveMcp, frameMessage } from './mcp.mjs';

test('MCP server consumes a malformed frame and handles the next valid frame', async () => {
  const input = new PassThrough(), output = new PassThrough();
  let text = '';
  output.on('data', chunk => { text += chunk.toString(); });
  const done = serveMcp(input, output);
  input.write('Content-Length: 2\r\n\r\n{x' + frameMessage({jsonrpc:'2.0',id:1,method:'tools/list'}));
  await new Promise(resolve => setImmediate(resolve));
  input.end(); await done;
  assert.match(text, /"code":-32700/);
  assert.match(text, /"id":1,"result":\{"tools"/);
});

test('MCP server handles a valid request with a parseError member', async () => {
  const input = new PassThrough(), output = new PassThrough();
  let text = '';
  output.on('data', chunk => { text += chunk.toString(); });
  const done = serveMcp(input, output);
  input.end(frameMessage({jsonrpc:'2.0',id:2,method:'tools/list',parseError:'ordinary parameter'}));
  await done;
  assert.match(text, /"id":2,"result":\{"tools"/);
});

test('MCP server resynchronizes after a frame without Content-Length', async () => {
  const input = new PassThrough(), output = new PassThrough();
  let text = '';
  output.on('data', chunk => { text += chunk.toString(); });
  const done = serveMcp(input, output);
  input.end('X-Bad: yes\r\n\r\ninvalid bodyContent-Length: ' + Buffer.byteLength(JSON.stringify({jsonrpc:'2.0',id:3,method:'tools/list'})) + '\r\n\r\n' + JSON.stringify({jsonrpc:'2.0',id:3,method:'tools/list'}));
  await done;
  assert.match(text, /"code":-32700/);
  assert.match(text, /"id":3,"result":\{"tools"/);
});
