import assert from 'node:assert/strict';
import { existsSync, mkdirSync, statSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import test from 'node:test';
import { current, prepare, publish, report } from '../publish.mjs';
import { fixture, png } from './fixture.mjs';

test('one pinned publication, repeatable receipt, no untracked edits in a trial', t => {
  const { spec, options, dir } = fixture(t);
  writeFileSync(join(dir, spec.variants[0].page), 'uncommitted');
  const receipt = publish(spec, options);
  const { view, digest } = current(options.store, spec.mission);
  assert.equal(receipt.url, options.address + '/vis/' + spec.mission + '/' + spec.run + '/' + digest + '/');
  assert.deepEqual(receipt.result_view, { schema: 1, mission: spec.mission, run: spec.run, digest, port: 4212,
    count: 2, expires: spec.expires });
  const { parts } = report({ ...spec, criteria: ['A1', 'A2'] }, receipt);
  assert.deepEqual(parts, [{ id: 'oppdragsvisning', title: spec.title, result: spec.question,
    evidence: [receipt.url], result_view: receipt.result_view, criteria: ['A1', 'A2'] }]);
  assert.equal(view.variants[0].html, null);
  assert.ok(view.variants[1].html.includes('"B"'));
  assert.ok(!view.variants[1].html.includes('uncommitted'));
  assert.ok(!view.variants[1].html.includes('</script><b>'));
  assert.deepEqual(publish(spec, options), receipt);
  const path = join(options.store, spec.mission + '.json');
  assert.equal(statSync(path).mode & 0o777, 0o600);
  assert.equal(existsSync(path + '.lock'), false);
});

test('replacement needs the previous digest AND a new, consistently captured run', t => {
  const { spec, options, record } = fixture(t);
  const { result_view: old } = publish(spec, options);
  spec.question = 'En rettelse?';
  assert.throws(() => publish(spec, options), /replace/);
  assert.throws(() => publish(spec, { ...options, replace: old.digest }), /new run ID/);
  spec.run = 'f'.repeat(32);
  assert.throws(() => publish(spec, { ...options, replace: old.digest }), /field run/);
  record();
  const next = publish(spec, { ...options, replace: old.digest });
  assert.notEqual(next.result_view.digest, old.digest);
  assert.equal(current(options.store, spec.mission).view.run, spec.run);
  spec.question = 'Et utdatert forsøk';
  assert.throws(() => publish(spec, { ...options, replace: old.digest }), /replace/);
  const lock = join(options.store, spec.mission + '.json.lock');
  writeFileSync(lock, 'in progress');
  assert.throws(() => publish(spec, options), { code: 'EEXIST' });
  assert.equal(existsSync(lock), true);
});

test('independent sources may differ, but their journey must match byte for byte', t => {
  const { spec, options, journey, dir, commit, record } = fixture(t);
  writeFileSync(join(dir, spec.variants[0].page), '<p id="hello">new version</p>');
  spec.variants[1].revision = commit();
  record();
  assert.doesNotThrow(() => publish(spec, options));
  journey.data.example = 'Changed fixture';
  spec.variants[1].revision = commit();
  record();
  assert.throws(() => publish(spec, options), /same test data/);
});

test('reject mixed hosts, jobs, slots, revisions, frames, damaged PNGs and broken JSON', t => {
  const { spec, options, save, proofs } = fixture(t);
  const original = proofs[1];
  for (const key of ['schema','run','mission','host','revision','slot','page','scenario','scenarioHash','pageHash']) {
    proofs[1] = { ...original, [key]: 'other' };
    save();
    assert.throws(() => publish(spec, options), new RegExp('field ' + key));
  }
  proofs[1] = { ...original, images: original.images.slice(1) };
  save();
  assert.throws(() => publish(spec, options), /Incomplete/);
  proofs[1] = structuredClone(original);
  proofs[1].images[0].hash = '0'.repeat(64);
  save();
  assert.throws(() => publish(spec, options), /Mismatched capture image/);
  proofs[1].images[0].png = 'b3Bz';
  save();
  assert.throws(() => publish(spec, options), /Invalid PNG/);
  writeFileSync(spec.variants[1].capture, '{');
  assert.throws(() => publish(spec, options), /Invalid JSON/);
  assert.equal(existsSync(options.store), false);
});

test('only explicit isolated stores, supported origins, times and IDs', t => {
  const { spec, options } = fixture(t);
  for (const address of ['https://example.com:4212','http://dev.example.ts.net:4212',
    'https://dev.example.ts.net:8443', options.address + '/other']) {
    assert.throws(() => publish(spec, { ...options, address }), /preview origin/);
  }
  for (const expires of [null, options.time, options.time + 604801]) {
    assert.throws(() => publish({ ...spec, expires }, options), /Expiry/);
  }
  assert.throws(() => current(options.store, '../oops'), /full mission/);
  assert.throws(() => publish({ ...spec, variants: [] }, options), /one or two/);
  assert.throws(() => publish(spec, { ...options, store: 'relative' }), /absolute/);
  mkdirSync(options.store, { mode: 0o755 });
  assert.throws(() => publish(spec, options), /0700/);
});

test('a single screenshot is labeled, read-only, and never accepted as a comparable run', t => {
  const { spec, options, dir } = fixture(t);
  const image = join(dir, 'single.png');
  writeFileSync(image, png(127));
  const manual = { label: 'Ett bilde', host: 'manual', revision: 'e'.repeat(40), image };
  spec.variants[0] = manual;
  assert.throws(() => publish(spec, options), /stand alone/);
  spec.variants = [manual];
  const corrupt = png(127);
  corrupt[42] ^= 1;
  writeFileSync(image, corrupt);
  assert.throws(() => publish(spec, options), /PNG checksum/);
  writeFileSync(image, png(127));
  const result = publish(spec, options);
  assert.equal(result.result_view.count, 1);
  const view = prepare(spec, options.address, options.time);
  assert.equal(view.variants[0].html, null);
  assert.deepEqual(view.variants[0].steps, ['Skjermbilde']);
});
