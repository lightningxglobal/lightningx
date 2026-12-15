import { expect, test } from '@playwright/test';
import { execFileSync } from 'node:child_process';
import { createServer, type Server } from 'node:http';
import { createReadStream } from 'node:fs';
import { mkdir, mkdtemp, rm, stat } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { extname, resolve, sep } from 'node:path';
import type { AddressInfo } from 'node:net';
import { fileURLToPath } from 'node:url';

const root = fileURLToPath(new URL('../../', import.meta.url));
const inventory = '/_viewer/html.html?file=capability-inventory.html';
const chain = '/_viewer/html.html?file=dist/chain-map/index.html';
const historyApi = 'GET /api/v1/positions/history';
let previewDir: string;
let server: Server;
let origin: string;

const prepareFixture = `
from pathlib import Path
import shutil
import sys
from build_api_feature_trace import check_projection, render_chain, render_inventory
from build_chain_bundle import main as build_bundle
from chain_feature_links import build_index
from check_chain_feature_links import ROOT, load_inputs

target = Path(sys.argv[1])
chains, routes, view, registry, exemptions = load_inputs()
index = build_index(chains, routes, view, registry, exemptions)
if index.errors:
    raise SystemExit("\\n".join(index.errors))
page = render_chain((ROOT / "docs/api-chain-map.html").read_text(), chains, index)
inventory = render_inventory(view, trace_index=index)
source = target / "api-chain-map.html"
source.write_text(page)
bundle = target / "dist/chain-map"
build_bundle(str(bundle), source=str(source))
check_projection(page, inventory, bundle)
(target / "capability-inventory.html").write_text(inventory)
viewer = target / "_viewer"
(viewer / "vendor").mkdir(parents=True)
for name in ("html.html", "markdown.html"):
    shutil.copy2(ROOT / "docs/_viewer" / name, viewer)
for name in ("mermaid.min.js", "marked.umd.js"):
    shutil.copy2(ROOT / "docs/_viewer/vendor" / name, viewer / "vendor")
ledger = target / "tracking"
ledger.mkdir()
shutil.copy2(ROOT / "docs/tracking/system-components.md", ledger)
`;

test.beforeAll(async () => {
  previewDir = await mkdtemp(resolve(tmpdir(), 'matching-trace-edge-'));
  const docs = resolve(previewDir, 'docs');
  await mkdir(docs);
  execFileSync('python3', ['-B', '-c', prepareFixture, docs], {
    cwd: root,
    env: { ...process.env, PYTHONPATH: resolve(root, 'tools') },
  });
  const types: Record<string, string> = {
    '.html': 'text/html; charset=utf-8',
    '.js': 'text/javascript; charset=utf-8',
    '.json': 'application/json; charset=utf-8',
    '.md': 'text/markdown; charset=utf-8',
  };
  server = createServer(async (req, res) => {
    const url = new URL(req.url ?? '/', 'http://localhost');
    const path = resolve(docs, '.' + url.pathname);
    if (!path.startsWith(docs + sep)) {
      res.writeHead(404).end();
      return;
    }
    const file = await stat(path).catch(() => null);
    if (!file?.isFile()) {
      res.writeHead(404).end();
      return;
    }
    res.setHeader('Content-Type', types[extname(path)] ?? 'application/octet-stream');
    createReadStream(path).pipe(res);
  });
  await new Promise<void>((done, reject) => {
    server.once('error', reject);
    server.listen(0, '127.0.0.1', done);
  });
  origin = 'http://127.0.0.1:' + (server.address() as AddressInfo).port;
});

test.afterAll(async () => {
  if (server?.listening) {
    await new Promise<void>((done) => server.close(() => done()));
  }
  if (previewDir) await rm(previewDir, { recursive: true, force: true });
});

test('按 API 筛选功能点，查看链路并返回相同筛选', async ({ page }) => {
  await page.goto(origin + inventory);
  const app = page.frameLocator('#document');
  const api = app.getByLabel('按 API 过滤');
  await api.selectOption(historyApi);
  const feature = (id: string) => app.locator(`tr:not([hidden]) a[data-row-id="${id}"]:not([hidden])`).first();
  await expect(feature('1.4.30')).toBeVisible();
  await expect(feature('7.6.2')).toBeVisible();
  await expect(feature('1.4.31')).toBeHidden();
  const related = app.locator('#related-apis');
  await related.locator('summary').click();
  await related.getByRole('button', { name: historyApi, exact: true }).click();
  await expect(api).toHaveValue(historyApi);
  await app.getByLabel('起始日期').fill('2026-12-09');
  await related.getByRole('link', { name: /查看 GET \/api\/v1\/positions\/history/ }).click();
  await expect(page).toHaveURL(/file=dist\/chain-map\/index\.html#api=/);
  const trace = page.frameLocator('#document').locator('#trace-detail');
  await expect(trace).toContainText(historyApi);
  const ledger = trace.getByRole('link', { name: /^1\.4\.30 / }).first();
  await expect(ledger).toBeVisible();
  await ledger.click();
  await expect(page).toHaveURL(/markdown\.html\?file=tracking\/system-components\.md#/);
  await expect(page.locator('#content')).toContainText('按会话交易子账户查询已结束仓位段');
  await page.goBack();
  await expect(trace).toContainText(historyApi);
  await page.goBack();
  await expect(api).toHaveValue(historyApi);
  await expect(app.getByLabel('起始日期')).toHaveValue('2026-12-09');
  await expect(feature('1.4.30')).toBeVisible();
  await expect(feature('1.4.31')).toBeHidden();
  await api.selectOption('');
  await app.getByLabel('起始日期').fill('');
  await expect(feature('1.4.31')).toBeVisible();
});

test('链路节点接受旧定位并保持正确接口', async ({ page }) => {
  const hash = new URLSearchParams({ api: historyApi, node: 'removed-node' });
  await page.goto(origin + chain + '#' + hash);
  const app = page.frameLocator('#document');
  const panel = app.locator('#trace-detail');
  await expect(panel).toContainText(historyApi);
  await expect(panel.getByRole('status')).toContainText('原节点定位不可用');
  const node = app.locator('#mmslot svg [data-trace-clickable]').first();
  await expect(node).toBeVisible();
  await node.click();
  await expect(panel.locator('details[open]').first()).toBeVisible();
});
