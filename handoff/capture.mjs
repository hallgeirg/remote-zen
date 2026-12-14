// Render only trusted, self-contained pages with synthetic data, in a fresh browser.
import { writeFileSync } from 'node:fs';
import { createRequire } from 'node:module';
import { hostname } from 'node:os';
import { parseArgs } from 'node:util';
import { check, head, id, imageInfo, source } from './source.mjs';

export function chromium() {
  const playwright = createRequire(import.meta.url)(process.env.PLAYWRIGHT_MODULE || 'playwright');
  return playwright.chromium.launch({ executablePath: process.env.CHROMIUM_PATH || undefined });
}

export async function capture(browser, options) {
  const { mission, run, repo = '.', slot, scenario, page } = options;
  id(mission);
  id(run);
  const { binding, steps, viewport, html } = source({ repo, revision: head(repo), slot, scenario, page });
  const context = await browser.newContext({
    viewport, deviceScaleFactor: 2, locale: 'nb-NO', timezoneId: 'Europe/Oslo',
    colorScheme: 'light', reducedMotion: 'reduce', serviceWorkers: 'block', offline: true,
  });
  try {
    const images = [], errors = [];
    await context.route('**/*', route => {
      errors.push('External request in offline test');
      return route.abort();
    });
    const tab = await context.newPage();
    tab.on('pageerror', error => errors.push(error.message));
    tab.setDefaultTimeout(6000);
    await tab.setContent(html);
    for (const step of steps) {
      if (step.click) await tab.locator(step.click).click();
      await tab.locator(step.expect).waitFor({ state: 'visible' });
      const png = await tab.screenshot({ type: 'png', animations: 'disabled' });
      check(!errors.length, errors[0]);
      images.push({ hash: imageInfo(png).hash, png: png.toString('base64') });
    }
    return { schema: 1, mission, run, host: hostname().split('.')[0], ...binding, images };
  } finally {
    await context.close();
  }
}

if (import.meta.main) {
  const fields = ['mission', 'run', 'page', 'scenario', 'slot', 'repo', 'out'];
  const { values } = parseArgs({ options: Object.fromEntries(fields.map(k => [k, { type: 'string' }])) });
  const browser = await chromium();
  try {
    const result = await capture(browser, values);
    writeFileSync(values.out, JSON.stringify(result), { mode: 0o600, flag: 'wx' });
    const { images, ...record } = result;
    console.log(JSON.stringify({ ...record, images: images.map(i => i.hash) }));
  } finally {
    await browser.close();
  }
}
