import { closeSync, lstatSync, mkdirSync, openSync, renameSync, rmSync, writeFileSync } from 'node:fs';
import { isAbsolute, join } from 'node:path';
import { parseArgs } from 'node:util';
import { check, id, imageInfo, MAX_BUNDLE, MAX_IMAGE, now, origin, parse, read, revision, sha256, source, text } from './source.mjs';

// Replay only the synchronous clicks from the pinned scenario. No untrusted URL is evaluated.
function trialHtml(html, steps) {
  const selectors = JSON.stringify(steps.slice(1).map(step => step.click));
  return html + `<script>
    addEventListener('load', () => {
      const step = /^#step=([0-4])$/.exec(location.hash);
      if (!step) return;
      for (const id of ${selectors}.slice(0, Number(step[1]))) document.querySelector(id).click();
    }, { once: true });
  </script>`;
}

function recorded(spec, variant, slot) {
  const { binding, steps, viewport, html } = source({ ...variant, scenario: spec.scenario, slot });
  const proof = parse(read(variant.capture, 15 * 1024 * 1024));
  const expected = { schema: 1, mission: spec.mission, run: spec.run, host: text(variant.host), ...binding };
  for (const [key, value] of Object.entries(expected)) {
    check(proof[key] === value, 'Mismatched capture ' + slot + ' field ' + key);
  }
  check(Array.isArray(proof.images) && proof.images.length === steps.length, 'Incomplete journey');
  const frames = proof.images.map(({ png, hash }) => {
    check(typeof png === 'string', 'Missing PNG');
    const bytes = Buffer.from(png, 'base64');
    const info = imageInfo(bytes);
    check(info.hash === hash && png === bytes.toString('base64') &&
      info.width === viewport.width * 2 && info.height === viewport.height * 2, 'Mismatched capture image');
    return png;
  });
  return { ...binding, host: expected.host, label: text(variant.label, 60),
    viewport, steps: steps.map(s => s.label), frames, html: variant.interactive === true ? trialHtml(html, steps) : null };
}

// A single human-supplied screenshot is clearly marked and cannot enter an A/B comparison.
function manual(variant) {
  const bytes = read(variant.image, MAX_IMAGE);
  const { width, height, hash } = imageInfo(bytes);
  return { slot: 'A', host: text(variant.host), label: text(variant.label, 60), revision: revision(variant.revision),
    viewport: { width, height }, steps: ['Skjermbilde'], frames: [bytes.toString('base64')], pageHash: hash, html: null };
}

export function prepare(spec, address, time = now()) {
  const { mission, run, expires, variants } = spec;
  check(Number.isSafeInteger(expires) && expires > time && expires <= time + 7 * 86400, 'Expiry must be within seven days');
  check(Array.isArray(variants) && [1, 2].includes(variants.length), 'Expected one or two variants');
  const results = variants.map((v, i) => {
    if (!v.image) return recorded(spec, v, 'AB'[i]);
    check(variants.length === 1 && !v.capture && !v.interactive, 'Manual screenshot must stand alone');
    return manual(v);
  });
  check(results.every(v => v.scenarioHash === results[0].scenarioHash), 'Variants must use the same test data and steps');
  return { schema: 1, mission: id(mission), run: id(run), origin: origin(address).origin, expires,
    title: text(spec.title, 110), question: text(spec.question, 240), variants: results };
}

export function location(view, digest) {
  return view.origin + '/vis/' + view.mission + '/' + view.run + '/' + digest + '/';
}
export function current(store, mission) {
  const bytes = read(join(store, id(mission) + '.json'));
  const view = parse(bytes);
  check(view.schema === 1 && view.mission === mission, 'Wrong stored result');
  return { view, digest: sha256(bytes) };
}

export function publish(spec, { store, address, replace, time = now() }) {
  const view = prepare(spec, address, time);
  const { mission, run, expires } = view;
  const content = JSON.stringify(view);
  check(Buffer.byteLength(content) <= MAX_BUNDLE, 'Result too large');
  const digest = sha256(content);
  const result_view = { schema: 1, mission, run, digest, port: +origin(address).port, count: view.variants.length, expires };
  const receipt = { url: location(view, digest), result_view };
  check(isAbsolute(store), 'Use an absolute private store directory');
  mkdirSync(store, { recursive: true, mode: 0o700 });
  const dir = lstatSync(store);
  check(dir.isDirectory() && !(dir.mode & 0o077) && dir.uid === process.getuid(), 'Use an owner-only 0700 store');
  const path = join(store, mission + '.json');
  const lock = path + '.lock';
  // The lock is also the new snapshot. Readers see the old or new file, never a partially written view.
  const fd = openSync(lock, 'wx', 0o600);
  try {
    let previous;
    try { previous = current(store, mission); }
    catch (error) { if (error.code !== 'ENOENT') throw error; }
    if (previous?.digest === digest) {
      rmSync(lock);
      return receipt;
    }
    check(previous?.digest === replace, 'Use --replace with the current digest');
    check(previous?.view.run !== run, 'Use a new run ID for a changed result');
    writeFileSync(fd, content);
    renameSync(lock, path);
  } catch (error) {
    rmSync(lock, { force: true });
    throw error;
  } finally {
    closeSync(fd);
  }
  return receipt;
}

// Compatible with commander-mission report --input -. Output alone never sends or accepts an answer.
export function report(spec, receipt) {
  const criteria = spec.criteria ?? [];
  check(Array.isArray(criteria) && criteria.every(c => typeof c === 'string' && c.length && c.length <= 80),
    'Invalid mission criteria');
  return { parts: [{ id: 'oppdragsvisning', title: spec.title, criteria,
    result: spec.question, evidence: [receipt.url], result_view: receipt.result_view }] };
}

if (import.meta.main) {
  const { values } = parseArgs({ options: {
    spec: { type: 'string' }, store: { type: 'string' }, origin: { type: 'string' }, replace: { type: 'string' }, report: { type: 'boolean' },
  } });
  const spec = parse(read(values.spec, 65536));
  const result = publish(spec, { store: values.store, address: values.origin, replace: values.replace });
  console.log(JSON.stringify(values.report ? report(spec, result) : result, null, 2));
}
