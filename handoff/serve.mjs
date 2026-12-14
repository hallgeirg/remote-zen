import { readFileSync } from 'node:fs';
import { createServer } from 'node:http';
import { parseArgs } from 'node:util';
import { current } from './publish.mjs';
import { now, origin } from './source.mjs';

const assets = new Map([
  ['', ['text/html', 'index.html']], ['view.css', ['text/css', 'view.css']], ['view.js', ['text/javascript', 'view.js']],
].map(([path, [type, file]]) => [path, [type, readFileSync(new URL('./web/' + file, import.meta.url))]]));
const path = /^\/vis\/([a-f0-9]{32})\/([a-f0-9]{32})\/([a-f0-9]{64})\/([^?]*)$/;
const policy = "default-src 'none'; script-src 'self'; style-src 'self'; img-src 'self'; connect-src 'self'; frame-src 'self'; frame-ancestors 'none'; form-action 'none'; base-uri 'none'";
const trial = "sandbox allow-scripts; default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; img-src data:; frame-ancestors 'self'; base-uri 'none'; form-action 'none'";
const gone = 'Denne visningen er utløpt, erstattet eller utilgjengelig. Gå tilbake til oppdraget og åpne siste resultat.';

function metadata(view, digest, commander) {
  const { mission, run, expires, title, question, variants } = view;
  const firstChange = variants.length === 2 ? variants[0].frames.findIndex((png, i) => png !== variants[1].frames[i]) : 0;
  return { mission, run, digest, expires, title, question, start: Math.max(0, firstChange),
    back: commander ? 'https://' + origin(view.origin).hostname + ':8443/oppdrag?oppdrag=' + mission : null,
    variants: variants.map(({ frames, html, ...v }) => ({ ...v, interactive: Boolean(html) })) };
}

export function server({ store, address, commander = false, clock = now }) {
  const expected = origin(address);
  return createServer((req, res) => {
    const send = (status, type, body, csp = policy) => {
      res.writeHead(status, {
        'Content-Type': type + (type === 'image/png' ? '' : '; charset=utf-8'),
        'Cache-Control': 'no-store', 'X-Content-Type-Options': 'nosniff',
        'Content-Security-Policy': csp, 'Referrer-Policy': 'no-referrer',
        'Permissions-Policy': 'camera=(), microphone=(), geolocation=()',
      });
      res.end(req.method === 'HEAD' ? undefined : body);
    };
    const message = (status, body) => send(status, 'text/plain', body);
    if (!['GET', 'HEAD'].includes(req.method)) return message(405, 'Kun lesing.');
    if (req.url === '/') return message(200, 'Åpne resultatet med lenken fra oppdraget.');
    const match = path.exec(req.url);
    if (!match) return message(404, 'Ukjent visning.');
    const [, mission, run, digest, file] = match;
    try {
      const result = current(store, mission);
      const view = result.view;
      if (view.origin !== expected.origin || result.digest !== digest || view.run !== run || view.expires <= clock()) {
        return message(410, gone);
      }
      if (assets.has(file)) return send(200, ...assets.get(file));
      if (file === 'meta.json') return send(200, 'application/json', JSON.stringify(metadata(view, digest, commander)));
      const resource = /^([AB])\/(try|([0-4])\.png)$/.exec(file);
      if (resource) {
        const variant = view.variants.find(v => v.slot === resource[1]);
        if (resource[2] === 'try' && variant?.html) return send(200, 'text/html', variant.html, trial);
        const frame = variant?.frames[resource[3]];
        if (frame) return send(200, 'image/png', Buffer.from(frame, 'base64'));
      }
      return message(404, 'Ukjent ressurs.');
    } catch {
      return message(410, gone);
    }
  });
}

if (import.meta.main) {
  const { values } = parseArgs({ options: {
    store: { type: 'string' }, origin: { type: 'string' }, commander: { type: 'boolean' },
  } });
  const { port } = origin(values.origin);
  server({ store: values.store, address: values.origin, commander: values.commander }).listen(+port, '127.0.0.1',
    () => console.log('Review server listening on loopback port ' + port));
}
