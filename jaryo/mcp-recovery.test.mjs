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
function assertParseError(reply) {
  assert.equal(reply.jsonrpc,'2.0');
  assert.equal(reply.id,null);
  assert.equal(reply.error.code,-32700);
}
function assertListResponse(reply,id) {
  assert.equal(reply.jsonrpc,'2.0');
  assert.equal(reply.id,id);
  assert.equal(Array.isArray(reply.result.tools),true);
  assert.equal(reply.error,undefined);
}
function waitForFirstMessage(output) {
  return new Promise((resolve,reject) => {
    let bytes=Buffer.alloc(0);
    const onData=chunk => {
      bytes=Buffer.concat([bytes,Buffer.from(chunk)]);
      const end=bytes.indexOf('\r\n\r\n');
      if (end<0) return;
      const match=/Content-Length:\s*(\d+)/i.exec(bytes.slice(0,end).toString());
      if (!match) {
        output.off('data',onData);
        reject(new Error('MCP response is missing Content-Length'));
        return;
      }
      const length=Number(match[1]);
      if (!Number.isSafeInteger(length) || length>1_000_000) {
        output.off('data',onData);
        reject(new Error('MCP response Content-Length is invalid'));
        return;
      }
      if (bytes.length<end+4+length) return;
      output.off('data',onData);
      resolve(JSON.parse(bytes.slice(end+4,end+4+length).toString()));
    };
    output.on('data',onData);
  });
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
  assert.equal(replies.length,2);
  assertParseError(replies[0]);
  assertListResponse(replies[1],1);
});

test('MCP server handles a valid request with a parseError member', async () => {
  const input = new PassThrough(), output = new PassThrough();
  let text = '';
  output.on('data', chunk => { text += chunk.toString(); });
  const done = serveMcp(input, output);
  input.end(frameMessage({jsonrpc:'2.0',id:2,method:'tools/list',parseError:'ordinary parameter'}));
  await done;
  assertListResponse(messages(text)[0],2);
});

test('MCP server continues after a non-object JSON message', async () => {
  const input=new PassThrough(), output=new PassThrough();
  let text=''; output.on('data',chunk=>{text+=chunk.toString();});
  const done=serveMcp(input,output);
  input.end(frameMessage(null)+frameMessage({jsonrpc:'2.0',id:13,method:'tools/list'}));
  await done;
  const replies=messages(text);
  assert.equal(replies.length,2);
  assert.equal(replies[0].error.code,-32600);
  assertListResponse(replies[1],13);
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
  assert.equal(replies.length,2);
  assertParseError(replies[0]);
  assertListResponse(replies[1],3);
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
  assert.equal(replies.length,2);
  assertParseError(replies[0]);
  assertListResponse(replies[1],4);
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
  assert.equal(replies.length,2);
  assertParseError(replies[0]);
  assertListResponse(replies[1],6);
});

test('MCP server bounds an incomplete header and accepts a later frame', async () => {
  const input=new PassThrough(), output=new PassThrough();
  let text=''; output.on('data',chunk=>{text+=chunk.toString();});
  const firstReply=waitForFirstMessage(output);
  const done=serveMcp(input,output);
  // The parser caps incomplete headers at 8 KiB.
  input.write('x'.repeat(8_193));
  const first=await firstReply;
  const beforeNextFrame=messages(text);
  assert.equal(beforeNextFrame.length,1);
  assertParseError(beforeNextFrame[0]);
  assertParseError(first);
  assert.match(first.error.message,/header too large/i);
  input.end(frameMessage({jsonrpc:'2.0',id:11,method:'tools/list'}));
  await done;
  const replies=messages(text);
  assert.equal(replies.length,2);
  assertParseError(replies[0]);
  assertListResponse(replies[1],11);
});

test('MCP server consumes a zero-length invalid body and handles a following frame', async () => {
  const input=new PassThrough(), output=new PassThrough();
  let text=''; output.on('data',chunk=>{text+=chunk.toString();});
  const done=serveMcp(input,output);
  input.end('Content-Length: 0\r\n\r\n'+frameMessage({jsonrpc:'2.0',id:12,method:'tools/list'}));
  await done;
  const replies=messages(text);
  assert.equal(replies.length,2);
  assertParseError(replies[0]);
  assertListResponse(replies[1],12);
});

test('MCP server rejects a body just over the configured limit', async () => {
  const input = new PassThrough(), output = new PassThrough();
  let text = '';
  output.on('data', chunk => { text += chunk.toString(); });
  const done = serveMcp(input, output);
  input.end('Content-Length: 1000001\r\n\r\nx');
  await done;
  assertParseError(messages(text)[0]);
});

test('MCP server rejects ambiguous or malformed Content-Length headers', async () => {
  for (const header of [
    'Content-Length: 5junk\r\n',
    'Content-Length: 1\r\nContent-Length: 1\r\n',
    'Content-Length: 1\r\nContent-Length: 2\r\n',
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
    assert.equal(replies.length,2);
    assertParseError(replies[0]);
    assertListResponse(replies[1],5);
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
  assertListResponse(messages(text)[0],7);
});

test('MCP server handles multiple complete frames in one chunk', async () => {
  const input=new PassThrough(), output=new PassThrough();
  let text=''; output.on('data',chunk=>{text+=chunk.toString();});
  const done=serveMcp(input,output);
  const first={jsonrpc:'2.0',id:8,method:'tools/list'};
  const second={jsonrpc:'2.0',id:9,method:'tools/list'};
  input.end(frameMessage(first)+frameMessage(second));
  await done;
  const replies=messages(text);
  assert.equal(replies.length,2);
  assertListResponse(replies[0],8);
  assertListResponse(replies[1],9);
});

test('MCP frame parser accepts case-insensitive Content-Length names', () => {
  const body=JSON.stringify({jsonrpc:'2.0',method:'notifications/initialized'});
  const parsed=readFrames(Buffer.from(`content-length: ${Buffer.byteLength(body)}\r\n\r\n${body}`));
  assert.deepEqual(parsed.messages,[{jsonrpc:'2.0',method:'notifications/initialized'}]);
});


test('MCP server parses UTF-8 JSON split across body bytes', async () => {
  const input=new PassThrough(), output=new PassThrough();
  let text=''; output.on('data',chunk=>{text+=chunk.toString();});
  const done=serveMcp(input,output);
  const frame=Buffer.from(frameMessage({jsonrpc:'2.0',id:10,method:'unknown-λ'}));
  const split=frame.indexOf(Buffer.from('λ'))+1;
  input.write(frame.subarray(0,split));
  input.end(frame.subarray(split));
  await done;
  const replies=messages(text);
  assert.equal(replies.length,1);
  assert.equal(replies[0].id,10);
  assert.match(replies[0].error.message,/unknown-λ/);
});
