import assert from 'node:assert/strict';
import { execFile } from 'node:child_process';
import { once } from 'node:events';
import { mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import test from 'node:test';
import { fileURLToPath } from 'node:url';
import { capture } from '../capture.mjs';
import { publish } from '../publish.mjs';
import { server } from '../serve.mjs';
import { now } from '../source.mjs';

const root = fileURLToPath(new URL('../../', import.meta.url));
const client = fileURLToPath(new URL('./client.py', import.meta.url));
function exercise(url, width, checks) {
  return new Promise((resolve, reject) => {
    const worker = execFile('python3', ['-B', client], { timeout: 35000 }, (error, out) => {
      if (error) return reject(error);
      try {
        const result = JSON.parse(out);
        assert.ok(!result.error, result.error);
        resolve(result);
      } catch (err) { reject(err); }
    });
    worker.stdin.end(JSON.stringify({ url, width, height: 844, checks }));
  });
}

const ready = `
  const q = sel => document.querySelector(sel);
  const check = (ok, message) => { if (!ok) throw new Error(message); };
  const until = condition => new Promise(resolve => {
    if (condition()) return resolve();
    const observer = new MutationObserver(() => {
      if (condition()) { observer.disconnect(); resolve(); }
    });
    observer.observe(document.body, { subtree:true, attributes:true, childList:true, characterData:true });
  });
  await until(() => !q('#review').hidden || !q('#retry').hidden);
  check(!q('#review').hidden, q('#message').textContent);
  check(document.documentElement.scrollWidth === innerWidth, 'unexpected side scroll');
  await Promise.all([...document.images].filter(img => img.src).map(img => img.decode()));
`;

const flow = ready + `
  check(q('#steps button:nth-child(2)').ariaPressed === 'true', 'first differing step');
  check(q('#modes [value=B]').ariaPressed === 'true', 'mobile defaults to B');
  q('#steps button:last-child').click();
  q('#modes [value=slide]').click();
  const slider = q('.layers input');
  slider.value = 68;
  slider.dispatchEvent(new Event('input'));
  check(!q('#compare').hidden && q('.layers').style.getPropertyValue('--split') === '68%', 'slider');
  check(q('#before').src.endsWith('/A/2.png') && q('#after').src.endsWith('/B/2.png'), 'synced rewind');
  q('#modes [value=A]').click();
  q('[data-slot=A] .mark').click();
  q('[data-slot=A] .expand').click();
  check(!q('#pin-note').hidden && q('#pin-note span').innerText.includes('Frakoblet'), 'anchored annotation');
  q('#steps button:first-child').click();
  check(q('[data-slot=A] .pin').hidden, 'annotation kept on its own step');
  q('[data-slot=A] .zoom').click();
  await until(() => q('dialog').open);
  check(q('#content img').src.endsWith('/A/0.png'), 'zoomed first step');
  q('#close').click();
  await until(() => !q('#content img'));
  q('#steps button:last-child').click();
  const loaded = new Promise(resolve => document.addEventListener('load', e => {
    if (e.target.tagName === 'IFRAME') resolve();
  }, true));
  q('[data-slot=A] .expand').click();
  await loaded;
  check(q('iframe').getAttribute('sandbox') === 'allow-scripts' && !q('iframe').contentDocument,
    'separate trial context');
  check(q('iframe').src.endsWith('/A/try#step=2'), 'open at current step');
  q('#close').click();
  q('#steps button:first-child').click();
  q('#modes [value=B]').click();
  q('#choices [value=B]').click();
  q('#comment').value = 'Behold sist sett.';
  q('#comment').dispatchEvent(new Event('input'));
  Object.defineProperty(navigator, 'clipboard', { value:undefined, configurable:true });
  q('#copy').click();
  await until(() => !q('#fallback').hidden);
  const answer = q('#fallback').value;
  check(answer.includes('Jeg velger B') && answer.includes('Behold sist sett.') &&
    answer.includes('Punkt A') && answer.endsWith('#steg=3&vis=A&x=50&y=50'), 'reply lost the annotated slot, step or coordinates');
  const navigate = async fragment => {
    const changed = new Promise(resolve => addEventListener('hashchange', resolve, { once:true }));
    location.hash = fragment;
    await changed;
  };
  q('[data-slot=B] .zoom').click();
  await until(() => q('dialog').open);
  await navigate('#steg=2&vis=A&x=0&y=71');
  check(!q('dialog').open && !q('[data-slot=A]').hidden &&
    q('[data-slot=A] img').src.endsWith('/A/1.png') && q('[data-slot=A] .pin').style.top === '71%',
    'same-document link must open the new step, slot and marker');
  await navigate('#steg=3&vis=B');
  check(q('[data-slot=B] img').src.endsWith('/B/2.png') && q('#pin-note').hidden,
    'same-document link without a marker must clear the old one');
  await navigate('#steg=1&vis=both&x=200&y=30');
  check(q('#modes [value=B]').ariaPressed === 'true' && q('#pin-note').hidden,
    'compact deep links handle desktop layouts and malformed markers');
  dispatchEvent(new Event('offline'));
  check(q('#review').hidden && !q('#panels img') && !q('iframe'), 'hide stale content when offline');
  dispatchEvent(new Event('online'));
  await until(() => !q('#review').hidden);
  check(q('#comment').value === 'Behold sist sett.', 'draft survives revalidation');
  return JSON.stringify({ link:answer.split('\\n').at(-1) });
`;

test('WebKit workers, mobile decisions, desktop pair and shared deep links use the same pinned run', async t => {
  const dir = mkdtempSync(join(tmpdir(), 'view-'));
  t.after(() => rmSync(dir, { recursive: true, force: true }));
  const mission = '1'.repeat(32), run = '2'.repeat(32), scenario = 'handoff/example/journey.json';
  const page = 'handoff/example/device.html';
  const proofs = ['A', 'B'].map(slot => capture({ mission, run, slot, scenario, page, repo: root }));
  assert.equal(proofs[0].images[0].hash, proofs[1].images[0].hash);
  assert.notEqual(proofs[0].images[1].hash, proofs[1].images[1].hash);
  assert.notEqual(proofs[0].images[2].hash, proofs[1].images[2].hash);
  const variants = proofs.map(({ slot, revision, host }, i) => {
    const path = join(dir, slot + '.json');
    writeFileSync(path, JSON.stringify(proofs[i]));
    return { page, repo: root, revision, host, capture: path, label: 'Variant ' + slot, interactive: true };
  });
  const config = { store: join(dir, 'result'), address: 'https://test.example.ts.net:4212' };
  const receipt = publish({ mission, run, scenario, variants, expires: now() + 300,
    title: 'Sammenlign to løsninger', question: 'Hva bør vi velge?' }, config);
  const app = server(config);
  app.listen(0, '127.0.0.1');
  await once(app, 'listening');
  t.after(() => app.close());
  const url = 'http://127.0.0.1:' + app.address().port + new URL(receipt.url).pathname;
  const { link } = await exercise(url, 390, flow);
  assert.equal(link, url + '#steg=3&vis=A&x=50&y=50');
  const layout = ready + `return JSON.stringify({ mode:q('#modes [aria-pressed=true]').value,
    pin:q('.pin:not([hidden])')?.style.left || null,
    images:[...document.querySelectorAll('article:not([hidden]) img')].map(img=>img.getAttribute('src')) });`;
  assert.deepEqual(await exercise(url + '#x=999&y=-1', 1150, layout),
    { mode: 'both', pin: null, images: ['A/1.png', 'B/1.png'] });
  assert.deepEqual(await exercise(link, 320, layout), { mode: 'A', pin: '50%', images: ['A/2.png'] });
});
