// Only read files pinned in Git. No working-tree files enter an interactive result.
import { execFileSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import { statSync, readFileSync } from 'node:fs';
import { isAbsolute } from 'node:path';
import { crc32 } from 'node:zlib';

export const sha256 = bytes => createHash('sha256').update(bytes).digest('hex');
export const now = () => Math.floor(Date.now() / 1000);
export const MAX_IMAGE = 2 * 1024 * 1024;
export const MAX_BUNDLE = 30 * 1024 * 1024;

export function check(ok, message) {
  if (!ok) throw new Error(message);
}
export function id(value) {
  check(typeof value === 'string' && /^[0-9a-f]{32}$/.test(value), 'Expected a full mission/run ID');
  return value;
}
export function text(value, limit = 90) {
  check(typeof value === 'string' && value.trim() && value.length <= limit &&
    !/[\x00-\x1f\x7f]/.test(value), 'Missing or invalid text');
  return value.trim();
}
export function revision(value) {
  check(typeof value === 'string' && /^(?:[0-9a-f]{40}|[0-9a-f]{64})$/.test(value), 'Expected a full Git revision');
  return value;
}
export function origin(value) {
  const url = new URL(value);
  check(url.origin === value && url.protocol === 'https:' && url.hostname.endsWith('.ts.net') &&
    +url.port >= 4100 && +url.port <= 4999, 'Use the exact tailnet HTTPS preview origin (port 4100–4999)');
  return url;
}
export function read(path, max = MAX_BUNDLE) {
  const s = statSync(path);
  check(s.isFile() && s.size > 0 && s.size <= max, 'File missing, empty or too large');
  return readFileSync(path);
}
export function parse(bytes) {
  try { return JSON.parse(bytes.toString('utf8')); }
  catch { throw new Error('Invalid JSON input'); }
}

function gitFile(repo, ref, file, extension) {
  check(typeof file === 'string' && !isAbsolute(file) && file.endsWith(extension) &&
    file.split('/').every(part => /^[\w.-]+$/.test(part) && part !== '.' && part !== '..'),
    'Use a tracked, repository-relative ' + extension + ' path');
  return execFileSync('git', ['-C', repo, 'cat-file', 'blob', ref + ':' + file],
    { maxBuffer: 512 * 1024, encoding: 'utf8' });
}
export function head(repo) {
  return revision(execFileSync('git', ['-C', repo, 'rev-parse', 'HEAD'], { encoding: 'utf8' }).trim());
}
export function source({ repo = '.', revision: ref, page, scenario, slot }) {
  check(['A', 'B'].includes(slot), 'Slot must be A or B');
  revision(ref);
  const template = gitFile(repo, ref, page, '.html');
  const fixture = gitFile(repo, ref, scenario, '.json');
  const { viewport, steps, data = {} } = parse(fixture);
  const { width, height } = viewport ?? {};
  check(Number.isInteger(width) && width >= 300 && width <= 1440 &&
    Number.isInteger(height) && height >= 240 && height <= 1200, 'Invalid scenario viewport');
  check(Array.isArray(steps) && steps.length > 0 && steps.length <= 5, 'Provide one to five steps');
  const selector = value => typeof value === 'string' && /^#[A-Za-z][\w-]{0,64}$/.test(value);
  for (const [i, step] of steps.entries()) {
    text(step.label, 42);
    check(selector(step.expect) && (i ? selector(step.click) : step.click === undefined), 'Invalid step selector');
  }
  const html = template.replace(/__RZ_(SLOT|DATA)__/g, (_, key) =>
    JSON.stringify(key === 'SLOT' ? slot : data).replaceAll('<', '\\u003c'));
  const binding = { revision: ref, page, slot, scenario, scenarioHash: sha256(fixture), pageHash: sha256(html) };
  return { binding, steps, viewport: { width, height }, html };
}

export function imageInfo(bytes) {
  check(bytes.length >= 45 && bytes.length <= MAX_IMAGE &&
    bytes.subarray(0, 16).toString('hex') === '89504e470d0a1a0a0000000d49484452' &&
    bytes.subarray(-12).toString('hex') === '0000000049454e44ae426082', 'Invalid PNG');
  let data = false;
  for (let pos = 8; pos < bytes.length;) {
    check(pos + 12 <= bytes.length, 'Invalid PNG chunk');
    const end = pos + 8 + bytes.readUInt32BE(pos);
    check(end + 4 <= bytes.length && crc32(bytes.subarray(pos + 4, end)) === bytes.readUInt32BE(end), 'Invalid PNG checksum');
    const type = bytes.toString('ascii', pos + 4, pos + 8);
    if (type === 'IDAT') data = true;
    if (type === 'IEND') check(end + 4 === bytes.length, 'Invalid PNG trailer');
    pos = end + 4;
  }
  check(data, 'Missing PNG data');
  const width = bytes.readUInt32BE(16), height = bytes.readUInt32BE(20);
  check(width > 0 && height > 0 && width * height <= 8_000_000, 'Invalid image size');
  return { width, height, hash: sha256(bytes) };
}
