// Linux worker for trusted self-contained pages, with no desktop or network dependencies.
import { execFileSync } from 'node:child_process';
import { writeFileSync } from 'node:fs';
import { hostname } from 'node:os';
import { fileURLToPath } from 'node:url';
import { parseArgs } from 'node:util';
import { check, head, id, imageInfo, parse, source } from './source.mjs';

export function render(task) {
  const worker = fileURLToPath(new URL('./webkit.py', import.meta.url));
  return parse(execFileSync('python3', [worker], {
    input: JSON.stringify(task), maxBuffer: 15 * 1024 * 1024, timeout: 35000,
  }));
}

export function capture({ mission, run, repo = '.', slot, scenario, page }) {
  id(mission);
  id(run);
  const { binding, steps, viewport, html } = source({ repo, revision: head(repo), slot, scenario, page });
  const policy = `<meta http-equiv="Content-Security-Policy" content="default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; img-src data:; base-uri 'none'; form-action 'none'">`;
  const frames = render({ viewport, steps, html: '<!doctype html>' + policy + html });
  check(frames.length === steps.length, 'Incomplete journey');
  const images = frames.map(png => {
    const { width, height, hash } = imageInfo(Buffer.from(png, 'base64'));
    check(width === viewport.width * 2 && height === viewport.height * 2, 'Unexpected capture dimensions');
    return { hash, png };
  });
  return { schema: 1, mission, run, host: hostname().split('.')[0], ...binding, images };
}

if (import.meta.main) {
  const fields = ['mission', 'run', 'page', 'scenario', 'slot', 'repo', 'out'];
  const { values } = parseArgs({ options: Object.fromEntries(fields.map(k => [k, { type: 'string' }])) });
  const { images, ...record } = capture(values);
  writeFileSync(values.out, JSON.stringify({ ...record, images }), { mode: 0o600, flag: 'wx' });
  console.log(JSON.stringify({ ...record, images: images.map(i => i.hash) }));
}
