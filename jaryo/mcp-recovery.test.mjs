import test from 'node:test';
import assert from 'node:assert/strict';
import { PassThrough } from 'node:stream';
import { serveMcp, frameMessage, readFrames } from './mcp.mjs';

function messages(text) {
  const found=[];
  let rest=Buffer.from(text);
  while (rest.length) {
    const end=rest.indexOf('\r\n\r\n');
    const length=Number(/Content-Length:\s*(\d+)/i.exec(rest.slice(0,end).toString())[1]);
    const start=end+4;
    found.push(JSON.parse(rest.slice(start,start+length).toString()));
    rest=rest.slice(start+length);
  }
  return found;
}

test('MCP server consumes a malformed frame and handles the next valid frame', async () => {
  const input = new PassThrough(), output = new PassThrough();
  let text = '';
  output.on('data', chunk => { text += chunk.toString(); });
  const done = serveMcp(input, output);
  input.write('Content-Length: 2\r\n\r\n{x' + frameMessage({jsonrpc:'2.0',id:1,method:'tools/list'}));
  await new Promise(resolve => setImmediate(resolve));
  input.end(); await done;
  const replies=messages(text);
  assert.equal(replies[0].error.code,-32700);
  assert.equal(replies[1].id,1);
  assert.equal(Array.isArray(replies[1].result.tools),true);
});

test('MCP server handles a valid request with a parseError member', async () => {
  const input = new PassThrough(), output = new PassThrough();
  let text = '';
  output.on('data', chunk => { text += chunk.toString(); });
  const done = serveMcp(input, output);
  input.end(frameMessage({jsonrpc:'2.0',id:2,method:'tools/list',parseError:'ordinary parameter'}));
  await done;
  assert.equal(messages(text)[0].id,2);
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
  const replies=messages(text);
  assert.equal(replies[0].error.code,-32700);
  assert.equal(replies[1].id,3);
  assert.equal(replies.some(reply=>reply.id===99),false);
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
  const replies=messages(text);
  assert.equal(replies[0].error.code,-32700);
  assert.equal(replies[1].id,4);
});

test('MCP frame parser accepts bodies at the configured limit', () => {
  const body=JSON.stringify({jsonrpc:'2.0',method:'notifications/initialized'}).padEnd(1_000_000,' ');
  const parsed=readFrames(Buffer.from(`Content-Length: ${Buffer.byteLength(body)}\r\n\r\n${body}`));
  assert.deepEqual(parsed.messages,[{jsonrpc:'2.0',method:'notifications/initialized'}]);
  assert.equal(parsed.rest.length,0);
});

test('MCP server rejects oversized complete headers and handles a later request', async () => {
  const input = new PassThrough(), output = new PassThrough();
  let text = '';
  output.on('data', chunk => { text += chunk.toString(); });
  const done = serveMcp(input, output);
  input.write('X: '+'a'.repeat(9_000)+'\r\nContent-Length: 0\r\n\r\n');
  await new Promise(resolve=>setImmediate(resolve));
  input.end(frameMessage({jsonrpc:'2.0',id:6,method:'tools/list'}));
  await done;
  const replies=messages(text);
  assert.equal(replies[0].error.code,-32700);
  assert.equal(replies[1].id,6);
});

test('MCP server rejects a body just over the configured limit', async () => {
  const input = new PassThrough(), output = new PassThrough();
  let text = '';
  output.on('data', chunk => { text += chunk.toString(); });
  const done = serveMcp(input, output);
  input.end('Content-Length: 1000001\r\n\r\nx');
  await done;
  assert.equal(messages(text)[0].error.code,-32700);
});

test('MCP server rejects ambiguous or malformed Content-Length headers', async () => {
  for (const header of [
    'Content-Length: 5junk\r\n',
    'Content-Length: 1\r\nContent-Length: 1\r\n',
    'Content-Length:\r\n',
    'Content-Length: -1\r\n',
    'Content-Length: 1.5\r\n',
    'Content-Length: +1\r\n',
  ]) {
    const input = new PassThrough(), output = new PassThrough();
    let text = '';
    output.on('data', chunk => { text += chunk.toString(); });
    const done = serveMcp(input, output);
    input.write(header + '\r\n');
    await new Promise(resolve=>setImmediate(resolve));
    input.end(frameMessage({jsonrpc:'2.0',id:5,method:'tools/list'}));
    await done;
    const replies=messages(text);
    assert.equal(replies[0].error.code,-32700);
    assert.equal(replies[1].id,5);
  }
});

test('MCP server parses headers and bodies split across chunks', async () => {
  const input=new PassThrough(), output=new PassThrough();
  let text=''; output.on('data',chunk=>{text+=chunk.toString();});
  const done=serveMcp(input,output);
  const frame=frameMessage({jsonrpc:'2.0',id:7,method:'tools/list'});
  input.write(frame.slice(0,9));
  input.write(frame.slice(9,frame.indexOf('\r\n\r\n')+2));
  input.write(frame.slice(frame.indexOf('\r\n\r\n')+2,frame.length-8));
  input.end(frame.slice(frame.length-8));
  await done;
  assert.equal(messages(text)[0].id,7);
});
