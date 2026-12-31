import { execFileSync } from 'node:child_process';
import { mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { crc32, deflateSync } from 'node:zlib';
import { head, sha256, source } from '../source.mjs';

const uint = n => {
  const buf = Buffer.alloc(4);
  buf.writeUInt32BE(n);
  return buf;
};
function chunk(type, content = Buffer.alloc(0)) {
  const bytes = Buffer.concat([Buffer.from(type), content]);
  return Buffer.concat([uint(content.length), bytes, uint(crc32(bytes))]);
}
export function png(color) {
  const header = Buffer.concat([uint(600), uint(480), Buffer.from([8, 0, 0, 0, 0])]);
  const rows = Buffer.alloc(601 * 480, color);
  for (let i = 0; i < 480; i++) rows[i * 601] = 0;
  return Buffer.concat([Buffer.from('89504e470d0a1a0a', 'hex'), chunk('IHDR', header),
    chunk('IDAT', deflateSync(rows)), chunk('IEND')]);
}
export function fixture(t) {
  const dir = mkdtempSync(join(tmpdir(), 'handoff-'));
  t.after(() => rmSync(dir, { recursive: true, force: true }));
  const git = (...args) => execFileSync('git', ['-C', dir, ...args], { stdio: 'pipe' });
  git('init', '-q');
  const page = 'demo.html', scenario = 'scenario.json';
  const data = { example: '</script><b>' };
  const journey = { viewport: { width: 300, height: 240 }, data, steps: [
    { label: 'Start', expect: '#hello' }, { label: 'Resultat', click: '#next', expect: '#end' },
  ] };
  writeFileSync(join(dir, page), '<!doctype html><p id="hello">__RZ_SLOT__</p><script>const data = __RZ_DATA__</script>');
  function commit() {
    writeFileSync(join(dir, scenario), JSON.stringify(journey));
    git('add', page, scenario);
    git('-c', 'user.name=Fixture', '-c', 'user.email=fixture@example.invalid', '-c', 'commit.gpgsign=false',
      '-c', 'core.hooksPath=/dev/null', 'commit', '-m', 'fixture');
    return head(dir);
  }
  const revision = commit();
  const address = 'https://proof.example.ts.net:4212';
  const mission = 'c'.repeat(32), run = 'a'.repeat(32), time = 1800000000;
  const spec = { mission, run, expires: time + 1800, scenario, title: 'Eksempel', question: 'Hva vil du velge?',
    variants: ['A', 'B'].map(slot => ({ host: 'worker-' + slot, page, repo: dir, revision,
      label: 'Forslag ' + slot, capture: join(dir, slot + '.json'), interactive: slot === 'B' })) };
  const proofs = [];
  function save() {
    spec.variants.forEach((v, i) => writeFileSync(v.capture, JSON.stringify(proofs[i])));
  }
  function record() {
    spec.variants.forEach((v, i) => {
      const { binding } = source({ ...v, scenario, slot: 'AB'[i] });
      const images = [0, i + 1].map(c => {
        const bytes = png(c);
        return { hash: sha256(bytes), png: bytes.toString('base64') };
      });
      proofs[i] = { schema: 1, mission, run: spec.run, host: v.host, ...binding, images };
    });
    save();
  }
  record();
  const options = { address, store: join(dir, 'results'), time };
  return { spec, options, proofs, save, record, commit, journey, dir };
}
