import test from 'node:test';
import assert from 'node:assert/strict';
import {readFileSync} from 'node:fs';
import {js} from './wrapper-patch/web-edition/appstore-rules.mjs';
import {transformJs} from './wrapper-patch/web-edition/engine.mjs';

test('edition unload distinguishes empty, single and multiple instance lists', async () => {
  const file = 'model-control-view.mjs';
  const source = readFileSync(new URL('./web/' + file, import.meta.url), 'utf8');
  const problems = [];
  const {text} = transformJs(source, js[file], file, problems);
  assert.deepEqual(problems, []);
  const {modelControlView} = await import(`data:text/javascript;base64,${Buffer.from(text).toString('base64')}`);
  const row = {id: 'm', modelKey: 'm', host: 'mac', source: 'lmstudio-api', state: 'loaded', loaded: true};
  const options = {host: 'mac', feedFresh: true, supported: true, unloadMode: 'instance'};
  const view = loadedInstanceIds => modelControlView({...row, loadedInstanceIds}, options);
  assert.deepEqual(view([]), {action: null, reason: 'No instance is listed. Unload is unavailable.'});
  assert.equal(view(['a']).action, 'unload');
  assert.deepEqual(view(['a', 'b']), {action: null, reason: 'More than one instance is loaded; unload it in LM Studio.'});
});
