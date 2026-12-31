import assert from 'node:assert/strict';
import { once } from 'node:events';
import { writeFileSync } from 'node:fs';
import { join } from 'node:path';
import test from 'node:test';
import { publish } from '../publish.mjs';
import { server } from '../serve.mjs';
import { fixture, png } from './fixture.mjs';

async function start(t, setup = () => {}, commander = true) {
  const f = fixture(t);
  setup(f);
  const { spec, options } = f;
  const receipt = publish(spec, options);
  const app = server({ ...options, clock: () => options.time, commander });
  app.listen(0, '127.0.0.1');
  await once(app, 'listening');
  t.after(() => app.close());
  const root = 'http://127.0.0.1:' + app.address().port;
  const base = root + new URL(receipt.url).pathname;
  return { ...f, root, base, receipt, get: (file = '', opts) => fetch(base + file, opts) };
}

test('only the named version is served, without filesystem paths or executable metadata', async t => {
  const { spec, root, get, receipt } = await start(t);
  const home = await (await fetch(root)).text();
  assert.ok(!home.includes(spec.mission) && !home.includes('href='));
  const response = await get();
  assert.equal(response.status, 200);
  assert.equal(response.headers.get('cache-control'), 'no-store');
  assert.equal(response.headers.get('referrer-policy'), 'no-referrer');
  assert.match(response.headers.get('content-security-policy'), /frame-ancestors 'none'/);
  const meta = await (await get('meta.json')).json();
  assert.equal(meta.digest, receipt.result_view.digest);
  assert.equal(meta.start, 1);
  assert.equal(meta.back, 'https://proof.example.ts.net:8443/oppdrag?oppdrag=' + spec.mission);
  assert.deepEqual(meta.variants.map(v => v.interactive), [false, true]);
  for (const key of ['repo','capture','html','frames']) assert.ok(!Object.hasOwn(meta.variants[0], key));
  const img = await get('B/1.png');
  assert.equal(img.headers.get('content-type'), 'image/png');
  assert.deepEqual(Buffer.from(await img.arrayBuffer()), png(2));
  const trial = await get('B/try');
  assert.equal(trial.status, 200);
  assert.match(trial.headers.get('content-security-policy'), /^sandbox allow-scripts; default-src 'none'/);
  assert.ok(!trial.headers.get('content-security-policy').includes('allow-same-origin'));
  assert.ok((await trial.text()).includes('"B"'));
  assert.equal((await get('view.css')).status, 200);
  assert.equal((await get('view.js')).status, 200);
  for (const file of ['A/try','D/0.png','A/2.png','meta.json?x=1','.git','A/../0.png','A/%2e%2e%2fsecret']) {
    assert.equal((await get(file)).status, 404, file);
  }
  assert.equal((await get('meta.json', { method: 'POST' })).status, 405);
  assert.equal((await get('meta.json', { method: 'HEAD' })).status, 200);
});

test('unknown run, mission, wrong digest, replaced results and corrupt files never fall through', async t => {
  const { spec, options, root, base, get, receipt, record } = await start(t);
  for (const field of [spec.mission, spec.run, receipt.result_view.digest]) {
    assert.equal((await fetch(base.replace(field, 'f'.repeat(field.length)))).status, 410);
  }
  spec.run = 'b'.repeat(32);
  record();
  const fresh = publish(spec, { ...options, replace: receipt.result_view.digest });
  for (const path of ['', 'A/0.png', 'meta.json', 'view.js', 'B/try']) {
    assert.equal((await get(path)).status, 410);
  }
  const updated = root + new URL(fresh.url).pathname;
  assert.equal((await fetch(updated)).status, 200);
  writeFileSync(join(options.store, spec.mission + '.json'), '{}');
  assert.equal((await fetch(updated)).status, 410);
});

test('every asset expires together, including already opened trials and captions on the next request', async t => {
  const { spec, get, options } = await start(t);
  options.time = spec.expires - 1;
  assert.equal((await get()).status, 200);
  options.time++;
  for (const file of ['', 'view.css', 'view.js', 'meta.json', 'A/1.png', 'B/try']) {
    assert.equal((await get(file)).status, 410);
  }
});

test('single capture without Commander has no second variant or invented back link', async t => {
  const { get } = await start(t, f => f.spec.variants.pop(), false);
  const meta = await (await get('meta.json')).json();
  assert.equal(meta.start, 0);
  assert.equal(meta.back, null);
  assert.equal(meta.variants.length, 1);
  assert.equal((await get('B/0.png')).status, 404);
});
