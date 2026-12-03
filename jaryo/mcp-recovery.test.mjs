import test from 'node:test';
import assert from 'node:assert/strict';
import { PassThrough } from 'node:stream';
import { serveMcp, frameMessage, readFrames } from './mcp.mjs';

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

test('MCP server discards ambiguous malformed frame data and handles later requests', async () => {
  const input = new PassThrough(), output = new PassThrough();
  let text = '';
  output.on('data', chunk => { text += chunk.toString(); });
  const done = serveMcp(input, output);
  const embedded=JSON.stringify({jsonrpc:'2.0',id:99,method:'tools/list'});
  const embeddedFrame='content-length: '+Buffer.byteLength(embedded)+'\r\n\r\n'+embedded;
  input.write('X-Bad: yes\r\n\r\ninvalid body\r\n'+embeddedFrame);
  await new Promise(resolve=>setImmediate(resolve));
  input.end(frameMessage({jsonrpc:'2.0',id:3,method:'tools/list'}));
  await done;
  assert.match(text, /"code":-32700/);
  assert.match(text, /"id":3,"result":\{"tools"/);
  assert.doesNotMatch(text, /"id":99/);
});

test('MCP server rejects excessive Content-Length and handles later requests', async () => {
  const input = new PassThrough(), output = new PassThrough();
  let text = '';
  output.on('data', chunk => { text += chunk.toString(); });
  const done = serveMcp(input, output);
  input.write('Content-Length: '+'9'.repeat(100)+'\r\n\r\n');
  await new Promise(resolve=>setImmediate(resolve));
  input.end(frameMessage({jsonrpc:'2.0',id:4,method:'tools/list'}));
  await done;
  assert.match(text, /"code":-32700/);
  assert.match(text, /"id":4,"result":\{"tools"/);
});

test('MCP frame parser accepts bodies at the configured limit', () => {
  const body=JSON.stringify({jsonrpc:'2.0',method:'notifications/initialized'}).padEnd(1_000_000,' ');
  assert.equal(readFrames(Buffer.from(`Content-Length: ${Buffer.byteLength(body)}\r\n\r\n${body}`)).messages.length,1);
});

test('MCP server rejects oversized complete headers', async () => {
  const input = new PassThrough(), output = new PassThrough();
  let text = '';
  output.on('data', chunk => { text += chunk.toString(); });
  const done = serveMcp(input, output);
  input.end('X: '+'a'.repeat(9_000)+'\r\nContent-Length: 0\r\n\r\n');
  await done;
  assert.match(text, /"code":-32700/);
});

test('MCP server rejects a body just over the configured limit', async () => {
  const input = new PassThrough(), output = new PassThrough();
  let text = '';
  output.on('data', chunk => { text += chunk.toString(); });
  const done = serveMcp(input, output);
  input.end('Content-Length: 1000001\r\n\r\nx');
  await done;
  assert.match(text, /"code":-32700/);
});

test('MCP server rejects ambiguous or malformed Content-Length headers', async () => {
  for (const header of [
    'Content-Length: 5junk\r\n',
    'Content-Length: 1\r\nContent-Length: 1\r\n',
  ]) {
    const input = new PassThrough(), output = new PassThrough();
    let text = '';
    output.on('data', chunk => { text += chunk.toString(); });
    const done = serveMcp(input, output);
    input.write(header + '\r\n');
    await new Promise(resolve=>setImmediate(resolve));
    input.end(frameMessage({jsonrpc:'2.0',id:5,method:'tools/list'}));
    await done;
    assert.match(text, /"code":-32700/);
    assert.match(text, /"id":5,"result":\{"tools"/);
  }
});
