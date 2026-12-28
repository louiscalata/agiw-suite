/** Stdio tool host for the kit. Logs stay on stderr. Stdout matches the client's framing. */
import { readFileSync } from 'node:fs';
import { join } from 'node:path';
import { checkKit } from './contract.mjs';
import { installKit, isDirectRun, kitRoot } from './install.mjs';

const TOOLS = [
  {
    name: 'jaryo_tokens',
    description: 'Return the Jaryo token file, including the black and white theme contract and the scale.',
    inputSchema: { type: 'object', properties: {} },
  },
  {
    name: 'jaryo_install',
    description: 'Copy the Jaryo kit into a directory. Then run node <dest>/cli.mjs demo.',
    inputSchema: {
      type: 'object',
      properties: { dest: { type: 'string', description: 'Directory to create' } },
      required: ['dest'],
    },
  },
  {
    name: 'jaryo_check',
    description: 'Check the kit files for the token, state, motion, and pipeline contract.',
    inputSchema: { type: 'object', properties: {} },
  },
];
const PARSE_ERROR = Symbol('parseError');
const MAX_HEADER_LENGTH = 8_192;
const MAX_FRAME_LENGTH = 1_000_000;

export function frameMessage(message) {
  const body = JSON.stringify(message);
  return `Content-Length: ${Buffer.byteLength(body)}\r\n\r\n${body}`;
}

export function readFrames(buffer) {
  const messages = [];
  let rest = buffer;
  while (rest.length > 0) {
    const headerEnd = rest.indexOf('\r\n\r\n');
    if (headerEnd === -1) {
      if (rest.length > MAX_HEADER_LENGTH) {
        messages.push({ [PARSE_ERROR]: 'MCP header too large; discarded buffered input' });
        rest = Buffer.alloc(0);
      }
      break;
    }
    if (headerEnd + 4 > MAX_HEADER_LENGTH) {
      messages.push({ [PARSE_ERROR]: 'MCP header too large; discarded buffered input' });
      rest = Buffer.alloc(0);
      break;
    }
    const header = rest.slice(0, headerEnd).toString('utf8');
    const contentLengthLines = header.split('\r\n').filter((line) => /^Content-Length\s*:/i.test(line));
    const match = contentLengthLines.length === 1
      ? /^Content-Length:\s*(\d+)\s*$/i.exec(contentLengthLines[0])
      : null;
    if (!match) {
      const reason = contentLengthLines.length === 0 ? 'Missing Content-Length' : 'Invalid Content-Length header';
      messages.push({ [PARSE_ERROR]: `${reason}; discarded buffered input` });
      rest = Buffer.alloc(0);
      break;
    }
    const length = Number(match[1]);
    if (!Number.isSafeInteger(length) || length > MAX_FRAME_LENGTH) {
      messages.push({ [PARSE_ERROR]: 'Invalid Content-Length; discarded buffered input' });
      rest = Buffer.alloc(0);
      break;
    }
    const start = headerEnd + 4;
    if (rest.length < start + length) break;
    try {
      messages.push(JSON.parse(rest.slice(start, start + length).toString('utf8')));
    } catch (error) {
      messages.push({ [PARSE_ERROR]: error.message });
    }
    rest = rest.slice(start + length);
  }
  return { messages, rest };
}

function firstNonSpace(buffer) {
  for (let i = 0; i < buffer.length; i += 1) {
    const byte = buffer[i];
    if (byte !== 0x20 && byte !== 0x09 && byte !== 0x0d && byte !== 0x0a) return byte;
  }
  return null;
}

function detectFraming(buffer) {
  const byte = firstNonSpace(buffer);
  if (byte === null) return null;
  return byte === 0x7b || byte === 0x5b ? 'ndjson' : 'framed';
}

function readNdjson(buffer) {
  const messages = [];
  let start = 0;
  while (start < buffer.length) {
    const nl = buffer.indexOf(0x0a, start);
    if (nl === -1) {
      if (buffer.length - start > MAX_FRAME_LENGTH) {
        messages.push({ [PARSE_ERROR]: 'MCP frame too large; discarded buffered input' });
        return { messages, rest: Buffer.alloc(0) };
      }
      break;
    }
    let line = buffer.subarray(start, nl);
    if (line.length && line[line.length - 1] === 0x0d) line = line.subarray(0, line.length - 1);
    start = nl + 1;
    if (line.toString('utf8').trim() === '') continue;
    if (line.length > MAX_FRAME_LENGTH) {
      messages.push({ [PARSE_ERROR]: 'MCP frame too large; discarded buffered input' });
      continue;
    }
    try {
      messages.push(JSON.parse(line.toString('utf8')));
    } catch (error) {
      messages.push({ [PARSE_ERROR]: error.message });
    }
  }
  return { messages, rest: buffer.subarray(start) };
}

function result(id, value) {
  return { jsonrpc: '2.0', id, result: value };
}

function failure(id, code, message) {
  return { jsonrpc: '2.0', id, error: { code, message } };
}

function toolText(text) {
  return { content: [{ type: 'text', text }] };
}

export function handleMessage(message) {
  const id = Object.prototype.hasOwnProperty.call(message, 'id') ? message.id : null;
  switch (message.method) {
    case 'initialize':
      return result(id, {
        protocolVersion: '2024-11-05',
        capabilities: { tools: {} },
        serverInfo: { name: 'jaryo', version: 'kit' },
      });
    case 'notifications/initialized':
      return null;
    case 'tools/list':
      return result(id, { tools: TOOLS });
    case 'tools/call': {
      const name = message.params && message.params.name;
      const args = message.params && message.params.arguments || {};
      switch (name) {
        case 'jaryo_tokens':
          return result(id, toolText(readFileSync(join(kitRoot(), 'tokens.json'), 'utf8')));
        case 'jaryo_install': {
          try {
            const dest = installKit(args.dest);
            return result(id, toolText(`Installed Jaryo kit in ${dest}\nRun: node ${dest}/cli.mjs demo --port 8731`));
          } catch (error) {
            return result(id, { content: [{ type: 'text', text: error.message }], isError: true });
          }
        }
        case 'jaryo_check': {
          const problems = checkKit(kitRoot());
          const text = problems.length === 0 ? 'ok' : problems.join('\n');
          return result(id, { content: [{ type: 'text', text }], isError: problems.length > 0 });
        }
        default:
          return failure(id, -32602, `Unknown tool: ${String(name)}`);
      }
    }
    default:
      if (id === null) return null;
      return failure(id, -32601, `Method not found: ${String(message.method)}`);
  }
}

export function serveMcp(input = process.stdin, output = process.stdout) {
  return new Promise((resolve) => {
    let buffer = Buffer.alloc(0);
    let framing = null;
    const write = (message) => {
      if (!message) return;
      if (framing === 'ndjson') output.write(`${JSON.stringify(message)}\n`);
      else output.write(frameMessage(message));
    };
    const take = () => {
      if (!framing) framing = detectFraming(buffer);
      if (!framing) return;
      try {
        const read = framing === 'ndjson' ? readNdjson(buffer) : readFrames(buffer);
        buffer = read.rest;
        read.messages.forEach((message) => {
          if (message?.[PARSE_ERROR]) write(failure(null, -32700, message[PARSE_ERROR]));
          else if (!message || typeof message !== 'object' || Array.isArray(message)) write(failure(null, -32600, 'Invalid request'));
          else write(handleMessage(message));
        });
      } catch (error) {
        write(failure(null, -32700, error.message));
      }
    };
    input.on('data', (chunk) => {
      buffer = Buffer.concat([buffer, Buffer.from(chunk)]);
      take();
    });
    input.on('end', () => {
      // A last ndjson message may arrive without a trailing newline.
      if (buffer.length && (framing === 'ndjson' || (!framing && detectFraming(buffer) === 'ndjson'))) {
        buffer = Buffer.concat([buffer, Buffer.from('\n')]);
        take();
      }
      resolve();
    });
  });
}

if (isDirectRun(import.meta.url)) serveMcp();
