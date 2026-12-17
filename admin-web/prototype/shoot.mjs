import { chromium } from '../node_modules/@playwright/test/index.mjs';
import { fileURLToPath } from 'node:url';
import path from 'node:path';
const dir = path.dirname(fileURLToPath(import.meta.url));
const out = process.argv[2];
const jobs = [
  ['overview', 'overview.html', ''], ['danger', 'danger.html', ''], ['outcome', 'outcome.html', ''], ['outcome-slow', 'outcome.html', 'slow=1'],
];
const b = await chromium.launch();
for (const [name, file, extra] of jobs) {
  for (const [mode, w, h, theme] of [['light', 1440, 900, 'light'], ['dark', 1440, 900, 'dark'], ['mobile', 390, 844, 'light']]) {
    const p = await b.newPage({ viewport: { width: w, height: h } });
    await p.goto(`file://${dir}/${file}?theme=${theme}&${extra}`);
    if (name !== 'danger') { const hh = await p.evaluate(() => document.documentElement.scrollHeight); await p.setViewportSize({ width: w, height: hh }); }
    await p.screenshot({ path: `${out}/proto-${name}-${mode}.png` });
    await p.close();
  }
}
const p = await b.newPage({ viewport: { width: 1440, height: 900 } });
await p.goto(`file://${dir}/overview.html?menu=1`); await p.screenshot({ path: `${out}/proto-overview-menu-light.png` });
await b.close();
