import test from 'node:test';
import assert from 'node:assert/strict';
import { request } from 'node:http';
import { startServer } from './install.mjs';

function get(port, path) { return new Promise((resolve, reject) => { const req=request({host:'127.0.0.1',port,path},res=>{res.resume();res.on('end',()=>resolve(res.statusCode));});req.on('error',reject);req.end(); }); }

test('malformed percent escape returns 403 and server remains usable', async () => {
  const {server,port}=await startServer(0);
  try {
    assert.equal(await get(port,'/%'),403);
    assert.equal(await get(port,'/demo/index.html'),200);
  } finally { await new Promise(resolve=>server.close(resolve)); }
});
