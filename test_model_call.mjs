// Per-lane model-call settings shared by the pilot programs.
import test from 'node:test';
import assert from 'node:assert/strict';
import {readFileSync} from 'node:fs';
import {modelTimeoutMs, workflowDeadlineMs, reasoningFields, errorEvidence, sanitizeMessage} from './preview-pilot/model-call.mjs';

test('model timeout comes from config with a bounded default', () => {
  assert.equal(modelTimeoutMs({}), 30000);
  assert.equal(modelTimeoutMs({modelTimeoutMs: 400000}), 400000);
  assert.equal(workflowDeadlineMs({modelTimeoutMs: 400000}), 410000);
  for (const bad of [0, 999, 900001, '30000', 1.5]) assert.throws(() => modelTimeoutMs({modelTimeoutMs: bad}), /MODEL_TIMEOUT_INVALID/);
});

test('reasoning can be disabled per request, off by default', () => {
  assert.deepEqual(reasoningFields({}), {});
  assert.deepEqual(reasoningFields({disableThinking: false}), {});
  assert.deepEqual(reasoningFields({disableThinking: true}),
    {chat_template_kwargs: {enable_thinking: false}, reasoning_format: 'none', reasoning_effort: 'none'});
  assert.throws(() => reasoningFields({disableThinking: 'yes'}), /DISABLE_THINKING_INVALID/);
});

test('adapter errors become sanitized codes and messages', () => {
  const timeout = Object.assign(new Error('The operation was aborted due to timeout'), {name: 'TimeoutError'});
  assert.equal(errorEvidence(timeout).errorCode, 'MODEL_TIMEOUT');
  const http = Object.assign(new Error('HTTP_REFUSED'), {serverMessage: 'output does not match the expected peg-native format'});
  assert.deepEqual(errorEvidence(http), {errorName: 'Error', errorCode: 'HTTP_REFUSED', errorMessage: 'HTTP_REFUSED',
    serverMessage: 'output does not match the expected peg-native format'});
  const leaky = sanitizeMessage('token=sk-abcdefabcdefabcdefabcdef at /Users/me/key.txt and C:\\Users\\me\\x');
  assert.doesNotMatch(leaky, /sk-abc|\/Users|C:\\Users/);
});

test('no pilot program hardcodes a model timeout or deadline', () => {
  for (const program of ['nisi-smoke.mjs', 'tiny-arithmetic.mjs', 'tiny-extraction.mjs']) {
    const src = readFileSync(new URL('./preview-pilot/' + program, import.meta.url), 'utf8');
    assert.doesNotMatch(src, /AbortSignal\.timeout\(\d/);
    assert.doesNotMatch(src, /timeoutMs:\d/);
    assert.doesNotMatch(src, /totalDeadlineMs:\d/);
    assert.match(src, /workflowDeadlineMs\(cfg\)/);
  }
  for (const program of ['tiny-arithmetic.mjs', 'tiny-extraction.mjs']) {
    const src = readFileSync(new URL('./preview-pilot/' + program, import.meta.url), 'utf8');
    assert.match(src, /\.\.\.REASONING/);
    assert.match(src, /errorEvidence\(e\)/);
  }
});

import {maxTokens, outputSample, extractFinalJSON} from './preview-pilot/model-call.mjs';
const strict = text => JSON.parse(text);

test('max tokens come from config within bounds', () => {
  assert.equal(maxTokens({}, 64), 64);
  assert.equal(maxTokens({maxTokens: 512}, 64), 512);
  for (const bad of [8, 5000, 1.5, '64']) assert.throws(() => maxTokens({maxTokens: bad}, 64), /MAX_TOKENS_INVALID/);
});

test('output sample is sanitized and truncated', () => {
  const s = outputSample('<|channel|>analysis ' + 'y'.repeat(10) + ' secret=hunter2hunter2 ' + 'z '.repeat(400));
  assert.ok(s.length <= 300);
  assert.doesNotMatch(s, /hunter2/);
});

test('plain JSON is returned unchanged', () => {
  assert.deepEqual(extractFinalJSON('{"answer":42}', strict), {content: '{"answer":42}', stripped: null});
});

test('known harmony and think preambles yield the final JSON only', () => {
  const h = '<|channel|>analysis<|message|>6*7<|end|><|start|>assistant<|channel|>final<|message|>{"answer":42}<|return|>';
  assert.deepEqual(extractFinalJSON(h, strict), {content: '{"answer":42}', stripped: 'harmony'});
  assert.deepEqual(extractFinalJSON('<|channel|>final<|message|>{"answer":42}', strict), {content: '{"answer":42}', stripped: 'harmony'});
  assert.deepEqual(extractFinalJSON('<think>multiply</think>\n{"answer":42}', strict), {content: '{"answer":42}', stripped: 'think'});
});

test('extraction fails closed on anything else', () => {
  for (const bad of [
    'Sure: {"answer":42}',
    '<|channel|>analysis<|message|>no final channel',
    '<|channel|>analysis<|message|>x<|end|><|start|>assistant<|channel|>final<|message|>not json',
    '<|channel|>final<|message|>[42]',
    '<|channel|>final<|message|>{"answer":42} trailing',
    '<|channel|>final<|message|>{"answer":42}<|end|><|start|>assistant<|channel|>final<|message|>{"answer":1}',
    '<think>a</think>{"answer":42}<think>b</think>',
    'prefix <think>a</think>{"answer":42}',
    '',
  ]) assert.throws(() => extractFinalJSON(bad, strict), /CONTENT_REFUSED/, bad);
  assert.throws(() => extractFinalJSON(null, strict), /CONTENT_REFUSED/);
});

import {responseFormatMode, responseFormatFor, chatCompletion, postJSON} from './preview-pilot/model-call.mjs';
import {EventEmitter} from 'node:events';

const SCHEMA = {type: 'object', properties: {answer: {type: 'integer'}}, required: ['answer'], additionalProperties: false};

// Fake http.request: answers each call from the list; records the request bodies. No network.
function fakeRequest(answers, bodies) {
  return (opts, onResponse) => {
    const req = new EventEmitter();
    req.end = text => {
      bodies.push(JSON.parse(text));
      const [status, body] = answers.shift();
      const res = new EventEmitter();
      res.statusCode = status;
      onResponse(res);
      res.emit('data', JSON.stringify(body));
      res.emit('end');
    };
    return req;
  };
}

test('response_format: strict json_schema only when opted in', () => {
  assert.equal(responseFormatMode({}), null);
  assert.equal(responseFormatMode({responseFormat: 'json-schema'}), 'json-schema');
  for (const bad of ['json_schema', 'grammar', true, 1]) assert.throws(() => responseFormatMode({responseFormat: bad}), /RESPONSE_FORMAT_INVALID/);
  assert.deepEqual(responseFormatFor('json-schema', {name: 'arithmetic_answer', schema: SCHEMA, fallback: {type: 'json_object'}}),
    {type: 'json_schema', json_schema: {name: 'arithmetic_answer', strict: true, schema: SCHEMA}});
  assert.deepEqual(responseFormatFor('json-object', {name: 'x', schema: SCHEMA, fallback: null}), {type: 'json_object'});
  assert.deepEqual(responseFormatFor(null, {name: 'x', schema: SCHEMA, fallback: {type: 'json_object'}}), {type: 'json_object'});
});

const schemaPayload = () => ({model: 'm', max_tokens: 512, response_format: responseFormatFor('json-schema', {name: 'arithmetic_answer', schema: SCHEMA})});
const OK = [200, {choices: [{finish_reason: 'stop', message: {content: '{"answer":42}'}}]}];

test('schema request body is sent once when the server accepts it', async () => {
  const bodies = [], receipt = {};
  const raw = await chatCompletion({port: 1, path: '/v1/chat/completions', payload: schemaPayload(), timeoutMs: 5000, receipt,
    allowFallback: true, request: fakeRequest([OK], bodies)});
  assert.match(raw, /answer/);
  assert.equal(bodies.length, 1);
  assert.deepEqual(bodies[0].response_format.json_schema, {name: 'arithmetic_answer', strict: true, schema: SCHEMA});
  assert.deepEqual(receipt, {responseFormat: 'json_schema', attempts: 1, httpStatus: 200});
});

test('a rejected schema falls back once to json_object and is recorded', async () => {
  const bodies = [], receipt = {};
  await chatCompletion({port: 1, path: '/p', payload: schemaPayload(), timeoutMs: 5000, receipt, allowFallback: true,
    request: fakeRequest([[400, {error: {message: 'JSON schema conversion failed key=abcdefabcdefabcdefabcdefabcd'}}], OK], bodies)});
  assert.deepEqual(bodies.map(b => b.response_format.type), ['json_schema', 'json_object']);
  assert.equal(bodies[1].max_tokens, 512);
  assert.equal(receipt.responseFormatFallback, 'json_schema->json_object');
  assert.equal(receipt.fallbackHttpStatus, 400);
  assert.equal(receipt.attempts, 2);
  assert.equal(receipt.responseFormat, 'json_object');
  assert.doesNotMatch(receipt.fallbackServerMessage, /abcdefabcdef/);
});

test('no fallback without opt-in, on other statuses, or when the fallback is also rejected', async () => {
  for (const [allowFallback, answers, calls] of [[false, [[400, {error: 'bad'}]], 1], [true, [[401, {error: 'auth'}]], 1],
    [true, [[400, {error: 'bad'}], [400, {error: 'bad'}]], 2]]) {
    const bodies = [], receipt = {};
    await assert.rejects(chatCompletion({port: 1, path: '/p', payload: schemaPayload(), timeoutMs: 5000, receipt, allowFallback,
      request: fakeRequest(answers, bodies)}), /HTTP_REFUSED/);
    assert.equal(bodies.length, calls);
  }
});

test('a failed fallback records the second HTTP status and keeps the first', async () => {
  const bodies = [], receipt = {};
  const error = await chatCompletion({port: 1, path: '/p', payload: schemaPayload(), timeoutMs: 5000, receipt, allowFallback: true,
    request: fakeRequest([[400, {error: 'schema'}], [503, {error: 'unavailable'}]], bodies)}).then(() => {
    throw new Error('expected HTTP_REFUSED');
  }, (caught) => caught);
  assert.equal(error.httpStatus, 503);
  assert.equal(receipt.httpStatus, 503);
  assert.equal(receipt.fallbackHttpStatus, 400);
  assert.equal(receipt.attempts, 2);
});

test('a fallback that fails without an HTTP status does not keep the first status', async () => {
  const receipt = {};
  let calls = 0;
  const request = (_opts, onResponse) => {
    const req = new EventEmitter();
    req.end = () => {
      calls += 1;
      if (calls === 1) {
        const res = new EventEmitter();
        res.statusCode = 400;
        onResponse(res);
        res.emit('data', JSON.stringify({error: 'schema'}));
        res.emit('end');
        return;
      }
      req.emit('error', Object.assign(new Error('read ECONNRESET'), {code: 'ECONNRESET'}));
    };
    return req;
  };
  const error = await chatCompletion({port: 1, path: '/p', payload: schemaPayload(), timeoutMs: 5000, receipt, allowFallback: true, request}).then(() => {
    throw new Error('expected ECONNRESET');
  }, (caught) => caught);
  assert.equal(error.code, 'ECONNRESET');
  assert.equal(error.httpStatus, undefined);
  assert.equal(receipt.httpStatus, null);
  assert.equal(receipt.fallbackHttpStatus, 400);
  assert.equal(receipt.attempts, 2);
});

function splitCafe(text) {
  const payload = Buffer.from(text, 'utf8');
  const at = payload.indexOf(0xc3);
  assert.equal(payload[at + 1], 0xa9);
  const chunks = [payload.subarray(0, at + 1), payload.subarray(at + 1)];
  const utf8 = new TextDecoder('utf-8', {fatal: true});
  assert.throws(() => utf8.decode(chunks[0]));
  assert.throws(() => utf8.decode(chunks[1]));
  return chunks;
}

function chunkedRequest(status, chunks) {
  return (opts, onResponse) => {
    const req = new EventEmitter();
    req.end = () => {
      const res = new EventEmitter();
      res.statusCode = status;
      onResponse(res);
      for (const chunk of chunks) res.emit('data', chunk);
      res.emit('end');
    };
    return req;
  };
}

test('a utf-8 character split across chunks is decoded once', async () => {
  const chunks = splitCafe('{"color":"café"}');
  const raw = await postJSON({port: 1, path: '/p', body: {}, timeoutMs: 1000, request: chunkedRequest(200, chunks)});
  assert.equal(raw, '{"color":"café"}');
  await assert.rejects(postJSON({port: 1, path: '/p', body: {}, timeoutMs: 1000,
    request: chunkedRequest(200, [Buffer.from('{"color":"'), Buffer.from([0xc3])])}), /UTF8_REFUSED/);
});

test('invalid utf-8 in an http error keeps the status and falls back', async () => {
  const bad = Buffer.from([0xff, 0xfe]);
  const caught = await postJSON({port: 1, path: '/p', body: {}, timeoutMs: 1000, request: chunkedRequest(400, [bad])}).then(() => {
    throw new Error('expected HTTP_REFUSED');
  }, (error) => error);
  assert.equal(caught.message, 'HTTP_REFUSED');
  assert.equal(caught.httpStatus, 400);
  assert.equal(caught.serverMessage, null);
  const bodies = [], receipt = {};
  let calls = 0;
  const request = (_opts, onResponse) => {
    const req = new EventEmitter();
    req.end = (text) => {
      bodies.push(JSON.parse(text));
      const res = new EventEmitter();
      if (calls === 0) {
        calls += 1;
        res.statusCode = 400;
        onResponse(res);
        res.emit('data', bad);
        res.emit('end');
        return;
      }
      res.statusCode = 200;
      onResponse(res);
      res.emit('data', Buffer.from(JSON.stringify({choices: [{finish_reason: 'stop', message: {content: '{"answer":42}'}}]})));
      res.emit('end');
    };
    return req;
  };
  await chatCompletion({port: 1, path: '/p', payload: schemaPayload(), timeoutMs: 5000, receipt, allowFallback: true, request});
  assert.deepEqual(bodies.map((body) => body.response_format.type), ['json_schema', 'json_object']);
  assert.equal(receipt.fallbackHttpStatus, 400);
  assert.equal(receipt.attempts, 2);
});

test('an error message is quoted only when the whole error body was read', async () => {
  const body = (pad) => Buffer.from(JSON.stringify({error: {message: 'schema unsupported', prompt: 'x'.repeat(pad)}}));
  for (const [pad, message] of [[3000, 'schema unsupported'], [20000, null]]) {
    const whole = body(pad);
    for (const chunks of [[whole], [whole.subarray(0, 2048), whole.subarray(2048)]]) {
      const error = await postJSON({port: 1, path: '/p', body: {}, timeoutMs: 1000, request: chunkedRequest(400, chunks)}).then(() => {
        throw new Error('expected HTTP_REFUSED');
      }, (caught) => caught);
      assert.equal(error.httpStatus, 400);
      assert.equal(error.serverMessage, message);
    }
  }
});

test('a non-200 body split across chunks keeps the character', async () => {
  const chunks = splitCafe(JSON.stringify({error: {message: 'café'}}));
  const error = await postJSON({port: 1, path: '/p', body: {}, timeoutMs: 1000, request: chunkedRequest(400, chunks)}).then(() => {
    throw new Error('expected HTTP_REFUSED');
  }, (caught) => caught);
  assert.equal(error.message, 'HTTP_REFUSED');
  assert.equal(error.serverMessage, 'café');
  assert.equal(error.serverMessage.includes('\uFFFD'), false);
});

test('error evidence comment keeps sanitized message text', () => {
  const src = readFileSync(new URL('./preview-pilot/model-call.mjs', import.meta.url), 'utf8');
  assert.match(src, /plus sanitized message text/);
  assert.match(src, /Raw payloads, headers, and unsanitized paths are not kept/);
  assert.doesNotMatch(src, /never server messages/);
});

test('no fallback when the time budget is spent', async () => {
  const bodies = [], receipt = {};
  let t = 0;
  await assert.rejects(chatCompletion({port: 1, path: '/p', payload: schemaPayload(), timeoutMs: 5000, receipt, allowFallback: true,
    now: () => (t += 4500), request: fakeRequest([[400, {error: 'bad'}], OK], bodies)}), /HTTP_REFUSED/);
  assert.equal(bodies.length, 1);
});
