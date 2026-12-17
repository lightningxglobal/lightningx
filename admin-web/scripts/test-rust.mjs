// Isolated browser test. Neither the developer database nor a deployed admin is used.
import { execFileSync, spawn } from 'node:child_process'
import { createHmac, randomBytes } from 'node:crypto'
import { tmpdir } from 'node:os'
import { dirname, join } from 'node:path'
import { mkdtempSync, writeFileSync, rmSync, readFileSync } from 'node:fs'
import { createServer } from 'node:net'
import { setTimeout as delay } from 'node:timers/promises'
import { once } from 'node:events'
import { strict as assert } from 'node:assert'
import { chromium } from '@playwright/test'
import { createServer as vite } from 'vite'

const binary = process.env.ADMIN_TEST_BINARY
assert(binary, 'Set ADMIN_TEST_BINARY to the absolute path of the compiled Rust admin')
const docker = (...args) => execFileSync('docker', args, { encoding: 'utf8' }).trim()
const password = randomBytes(20).toString('hex')
const secret = randomBytes(20)
const alphabet = 'ABCDEFGHIJKLMNOPQRSTUVWXYZ234567'
const bits = [...secret].map(b => b.toString(2).padStart(8, '0')).join('')
const seed = bits.match(/.{5}/g).map(group => alphabet[parseInt(group, 2)]).join('')
function code(offset = 0) {
  const step = Buffer.alloc(8)
  step.writeBigUInt64BE(BigInt(Math.floor(Date.now() / 30000) + offset))
  const mac = createHmac('sha1', secret).update(step).digest()
  return String((mac.readUInt32BE(mac[19] & 15) & 0x7fffffff) % 1000000).padStart(6, '0')
}
async function port() {
  const socket = createServer().listen(0, '127.0.0.1')
  await once(socket, 'listening')
  const value = socket.address().port
  await new Promise(resolve => socket.close(resolve))
  return value
}
async function ready(fn) {
  for (let i = 0; i < 100; i++) {
    if (await fn()) return
    await delay(100)
  }
  throw new Error('Service did not start')
}
const dbPassword = randomBytes(24).toString('hex')
const db = docker('run', '--rm', '-d', '-e', 'POSTGRES_PASSWORD=' + dbPassword, '-p', '127.0.0.1::5432', 'postgres:16-alpine')
let api, server, browser, data, account, scratch
try {
  await ready(() => {
    try { return docker('exec', db, 'pg_isready', '-h', '127.0.0.1', '-U', 'postgres').includes('accepting') }
    catch { return false }
  })
  const sql = input => execFileSync('docker', ['exec', '-i', db, 'psql', '-X', '-v', 'ON_ERROR_STOP=1', '-U', 'postgres', '-At'], { input, encoding: 'utf8' }).trim()
  sql(readFileSync('../services/admin/migrations/001_console.sql'))
  sql(readFileSync('../services/admin/migrations/002_operations.sql'))
  sql(readFileSync('../services/admin/migrations/003_iam.sql'))
  sql(readFileSync('../services/admin/migrations/004_admission.sql'))
  sql(readFileSync('../services/admin/migrations/005_matcher.sql'))
  sql('CREATE DATABASE catalog')
  const catalogSql = input => execFileSync('docker', ['exec', '-i', db, 'psql', '-X', '-v', 'ON_ERROR_STOP=1', '-U', 'postgres', '-d', 'catalog', '-At'], { input, encoding: 'utf8' }).trim()
  const dbPort = docker('port', db, '5432/tcp').split(':').pop()
  const apiAddress = '127.0.0.1:' + await port()
  const base = 'http://' + apiAddress
  const webPort = await port()
  const origin = 'http://127.0.0.1:' + webPort
  const env = {
    PATH: process.env.PATH,
    ADMISSION_INSTANCES: JSON.stringify({ PRIVATE: ['expected-gateway'] }),
    ACCOUNT_ADMIN_ADDR: '127.0.0.1:' + await port(), ACCOUNT_ADMIN_TOKEN: randomBytes(32).toString('hex'),
    ACCOUNT_ADMIN_PEER_ID: '7', ACCOUNT_ADMIN_PEER_KEY: randomBytes(32).toString('hex'),
    DATA_CATALOG_GRPC_ADDR: '127.0.0.1:' + await port(),
    DATA_MGMT_ADDR: '127.0.0.1:' + await port(), DATA_MGMT_TOKEN: randomBytes(32).toString('hex'),
    ADMIN_ADDR: apiAddress, ADMIN_ORIGIN: origin, ADMIN_FACTOR_KEY: randomBytes(32).toString('hex'),
    ADMIN_DATABASE_URL: 'postgres://postgres:' + dbPassword + '@127.0.0.1:' + dbPort + '/postgres',
  }
  env.ADMISSION_DATABASE_URL = env.ADMIN_DATABASE_URL.replace(/postgres$/, 'catalog')
  const dataAddress = '127.0.0.1:' + await port()
  data = spawn(join(dirname(binary), 'lightning-data'), [], {
    env: { PATH: env.PATH, DATA_CATALOG_GRPC_ADDR: env.DATA_CATALOG_GRPC_ADDR, DATA_ADDR: dataAddress, DATA_MGMT_ADDR: env.DATA_MGMT_ADDR,
      DATA_MGMT_TOKEN: env.DATA_MGMT_TOKEN, DATABASE_URL: env.ADMIN_DATABASE_URL.replace(/postgres$/, 'catalog') },
    stdio: ['ignore', 'ignore', 'inherit'],
  })
  const internal = 'http://' + env.DATA_MGMT_ADDR + '/api/pri/v1/admin'
  await ready(() => fetch(internal + '/operations/missing').then(r => r.status === 401, () => false))
  scratch = mkdtempSync(join(tmpdir(), 'admin-account-'))
  const trust = join(scratch, 'peers.json')
  writeFileSync(trust, JSON.stringify({ 7: 'ACCOUNT_ADMIN_PEER_KEY' }))
  env.ADMIN_INSTANCES = join(scratch, 'instances.json')
  writeFileSync(env.ADMIN_INSTANCES, JSON.stringify([
    { id: 'account-test', service: 'account', addr: env.ACCOUNT_ADMIN_ADDR },
    { id: 'catalog-test', service: 'lightning-data', addr: dataAddress },
    { id: 'unknown-test', service: 'analytics' },
  ]))
  const startAccount = () => spawn(join(dirname(binary), 'account-service'), [], {
    env: { PATH: env.PATH, ACCOUNT_GATEWAY_CONFIG: trust, ACCOUNT_ADMIN_PEER_KEY: env.ACCOUNT_ADMIN_PEER_KEY,
      ACCOUNT_PORT: env.ACCOUNT_ADMIN_ADDR.split(':')[1], ACCOUNT_HOST: '127.0.0.1', REDIS_URL: '', EXCHANGE_ENV: 'test',
      EXCHANGE_JWT_SECRET: randomBytes(32).toString('hex'), ACCOUNT_ADMIN_ACTOR: '1', ACCOUNT_ADMIN_TOKEN: env.ACCOUNT_ADMIN_TOKEN,
      DATABASE_URL: env.ADMIN_DATABASE_URL.replace(/postgres$/, 'catalog') },
    stdio: ['ignore', 'ignore', 'inherit'],
  })
  account = startAccount()
  await ready(() => fetch('http://' + env.ACCOUNT_ADMIN_ADDR + '/internal/v1/account/system-accounts',
    { headers: { Authorization: 'Bearer ' + env.ACCOUNT_ADMIN_TOKEN } }).then(r => r.status === 403, () => false))
  catalogSql("INSERT INTO users(id,email,password_hash,self_frozen) VALUES(90001,'fixture@example.invalid','disabled',true)")
  execFileSync(binary, ['bootstrap'], { input: JSON.stringify({ name: 'test-admin', password, code: seed }), env })
  api = spawn(binary, [], { env, stdio: ['ignore', 'inherit', 'inherit'] })
  const prefix = '/api/pri/v1/admin'
  await ready(() => fetch(base + prefix + '/healthz').then(r => r.ok, () => false))
  assert.equal((await fetch(base + prefix + '/whoami', { headers: { Authorization: 'Bearer customer' } })).status, 401)
  process.env.ADMIN_API = base
  // Unconfigured feeds must stay inside this test and return unavailable.
  process.env.PUB_API = base
  process.env.DASH_API = base
  server = await vite({ server: { port: webPort, host: '127.0.0.1', strictPort: true } })
  await server.listen()
  browser = await chromium.launch()
  const page = await browser.newPage()
  page.setDefaultTimeout(6000)
  await page.goto(origin)
  const input = key => page.getByTestId(key + '-input').locator('input')
  await input('name').fill('test-admin')
  await input('password').fill(password)
  // Log in with the previous accepted time step to reserve the current code for a write.
  const otp = code(-1)
  await input('totp').fill(otp)
  await page.getByTestId('submit').click()
  await page.getByTestId('side-nav').waitFor()
  const client = page.request
  const url = origin + prefix
  const who = await (await client.get(url + '/whoami')).json()
  assert.equal(who.operator, 'test-admin')
  assert(who.permissions.includes('iam.write'))
  const login = { name: 'test-admin', password, code: otp }
  assert.equal((await client.post(url + '/session/login', { data: login, headers: { Origin: origin } })).status(), 401)
  assert.equal((await client.post(url + '/session/logout', { data: {}, headers: { Origin: origin } })).status(), 403)
  const cookies = await page.context().cookies()
  const csrf = cookies.find(c => c.name === '__Host-admin-csrf').value
  assert(cookies.find(c => c.name === '__Host-admin').httpOnly)
  const headers = { Origin: origin, 'X-CSRF-Token': csrf }
  assert.equal((await client.post(url + '/session/logout', { data: {}, headers: { ...headers, Origin: 'https://invalid.test' } })).status(), 403)
  await page.goto(origin + '/instruments')
  const editor = page.getByTestId('catalog-editor')
  await editor.getByTestId('edit-newAsset').click()
  await editor.getByTestId('catalog-json').fill(JSON.stringify({ code: 'UITEST', name: 'Test asset', scale: 8, display_scale: 2, active: false }))
  const fields = editor.locator('form input')
  await fields.nth(0).fill('Browser test')
  await fields.nth(1).fill('UITEST')
  await fields.nth(2).fill(code())
  await editor.locator('button[type=submit]').click()
  await page.getByTestId('asset-row-UITEST').waitFor()
  assert.equal(catalogSql("SELECT count(*) FROM assets WHERE definition->>'code'='UITEST'"), '1')
  console.log('Chromium catalog form, TOTP, gRPC snapshot refresh and asset list passed')
  const version = Number(catalogSql('SELECT version FROM instrument_catalog_head'))
  const body = { code: 'TSTX', name: 'Sandbox', scale: 8, display_scale: 4, active: true }
  const command = { reason: 'test registration', version, body }
  const writeHeaders = { ...headers, 'Idempotency-Key': 'register-1', 'X-Admin-TOTP': code(1) }
  const write = payload => client.post(url + '/assets', { data: payload, headers: writeHeaders })
  sql('ALTER TABLE admin_audit_events RENAME TO unavailable_audit')
  assert.equal((await write(command)).status(), 503)
  assert.equal(Number(catalogSql('SELECT version FROM instrument_catalog_head')), version)
  sql('ALTER TABLE unavailable_audit RENAME TO admin_audit_events')
  const responses = await Promise.all([write(command), write(command)])
  const records = await Promise.all(responses.map(r => r.json()))
  const first = records.find(r => r.replayed === false)
  assert.equal(first?.result, 'applied')
  assert.equal(first.receipt.asset.code, 'TSTX')
  assert.equal(records.find(r => r.replayed)?.operation_id, first.operation_id)
  assert.equal((await write({ ...command, reason: 'changed' })).status(), 409)
  assert.equal((await write(command)).status(), 200)
  const direct = { Authorization: 'Bearer ' + env.DATA_MGMT_TOKEN, 'X-Operation-Id': first.operation_id, 'X-Catalog-Version': String(version) }
  assert.equal((await client.post(internal + '/assets', { data: body, headers: direct })).status(), 200)
  assert.equal((await client.post(internal + '/assets', { data: { ...body, name: 'different' }, headers: direct })).status(), 409)
  assert.equal((await client.post(internal + '/assets', { data: { ...body, code: 'TSTY' }, headers: { ...direct, 'X-Operation-Id': randomBytes(32).toString('hex') } })).status(), 409)
  assert.equal(Number(catalogSql('SELECT version FROM instrument_catalog_head')), version + 1)
  assert.equal(catalogSql('SELECT count(*) FROM catalog_operation_receipts'), '2')
  assert.equal(sql('SELECT count(*) FROM admin_operations'), '2')
  catalogSql("ALTER TABLE catalog_operation_receipts RENAME TO withheld")
  sql("UPDATE admin_operations SET state='unknown',receipt=NULL,completed_at=NULL WHERE idem_key='register-1'")
  assert.equal((await client.get(url + '/operations/' + first.operation_id)).status(), 202)
  const pending = await (await client.get(url + '/state')).json()
  assert(pending.pending.some(i => i.intent_id === first.operation_id && i.uncertain))
  await page.goto(origin + '/pending')
  await page.getByTestId('pending-list').getByText('Receipt unavailable', { exact: false }).waitFor()
  assert(!(await (await client.get(url + '/whoami')).json()).permissions.includes('pending.cancel'))
  const intents = async q => (await client.get(url + '/intents?' + q)).json()
  const page1 = await intents('limit=1')
  assert(page1.next_cursor)
  const page2 = await intents('limit=1&cursor=' + page1.next_cursor)
  assert.notEqual(page1.items[0].intent_id, page2.items[0].intent_id)
  assert.equal((await intents('state=pending&idempotency_key=register-1')).items.length, 1)
  catalogSql("ALTER TABLE withheld RENAME TO catalog_operation_receipts")
  const checked = page.waitForResponse(r => r.url().endsWith('/operations/' + first.operation_id))
  await page.getByTestId('receipt-' + first.operation_id).click()
  const restored = await (await checked).json()
  await page.getByTestId('pending-empty').waitFor()
  assert.deepEqual(restored.receipt, first.receipt)
  assert.equal((await intents('state=pending')).items.length, 0)
  assert.equal((await intents('intent_id=' + first.operation_id)).items[0].state, 'applied')
  assert.equal(catalogSql('SELECT count(*) FROM catalog_operation_receipts'), '2')
  assert.equal(sql('SELECT count(*) FROM admin_operations'), '2')
  const history = await (await client.get(url + '/me/history')).json()
  assert.equal(history.items[0].result, 'applied')
  assert(history.items.some(i => i.result === 'pending'))
  console.log('Catalog commit, audit outage, concurrent replay, stale version and receipt recovery passed')
  // Separate fixture identity so this test does not depend on waiting for a new TOTP window.
  const enroll = name => execFileSync(binary, ['enroll'], { input: JSON.stringify({ name, seed }), env })
  enroll('provisioner')
  sql(`WITH enrollment AS (DELETE FROM admin_enrollments WHERE name='provisioner' RETURNING factor)
       INSERT INTO admin_operators(name,password_hash,factor)
       SELECT 'provisioner',password_hash,enrollment.factor FROM admin_operators, enrollment WHERE name='test-admin';
       INSERT INTO admin_memberships VALUES ('provisioner','super-admin')`)
  enroll('new.hire')
  const provision = await browser.newPage()
  provision.setDefaultTimeout(6000)
  await provision.goto(origin)
  const fill = (id, text) => provision.getByTestId(id).locator('input').fill(text)
  await fill('name-input', 'provisioner')
  await fill('password-input', password)
  await fill('totp-input', code())
  await provision.getByTestId('submit').click()
  await provision.getByTestId('side-nav').locator('a[href="/admins"]').click()
  await provision.getByTestId('admin-create').click()
  await fill('field-admin-name', 'new.hire')
  await provision.getByTestId('role-pick-auditor').check()
  await provision.getByTestId('field-admin-sources').locator('textarea').fill('127.0.0.1/32')
  await fill('field-ref', 'test')
  await provision.getByTestId('field-reason').locator('textarea').fill('New auditor')
  await fill('danger-confirm-input', 'new.hire')
  await fill('step-up-code', code(1))
  const sent = provision.waitForRequest(r => r.method() === 'POST' && r.url().endsWith('/iam/admins'))
  await provision.getByTestId('danger-submit').click()
  const post = await sent
  const issued = await provision.getByTestId('iam-token').innerText()
  assert(issued.length >= 32)
  const original = await post.allHeaders()
  const replay = await provision.request.post(url + '/iam/admins', {
    headers: { Origin: origin, 'X-CSRF-Token': original['x-csrf-token'], 'Idempotency-Key': original['idempotency-key'] },
    data: post.postDataJSON(),
  })
  const replayedOperator = await replay.json()
  assert.equal(replayedOperator.replayed, true)
  assert.equal(replayedOperator.password, undefined)
  assert(!sql('SELECT receipt FROM admin_operations').includes(issued))
  const viewer = await browser.newPage()
  const signIn = await viewer.request.post(url + '/session/login', {
    headers: { Origin: origin }, data: { name: 'new.hire', password: issued, code: code() },
  })
  assert.equal(signIn.status(), 200)
  const csrfViewer = (await viewer.context().cookies()).find(c => c.name === '__Host-admin-csrf').value
  const denied = await viewer.request.post(url + '/assets', { headers: { Origin: origin, 'X-CSRF-Token': csrfViewer }, data: command })
  assert.equal(denied.status(), 403)
  assert.equal((await viewer.request.get(url + '/audit/records')).status(), 200)
  const adlPath = url + '/reports/adl?from=2020-01-01T00:00:00Z&to=2099-01-01T00:00:00Z'
  assert.equal((await viewer.request.get(adlPath)).status(), 403)
  assert.equal((await client.get(adlPath)).status(), 501)
  await page.goto(origin + '/funds')
  const reports = page.getByTestId('rust-reports')
  await reports.locator('button[type=submit]').click()
  await reports.getByText('recorded net fees atoms', { exact: true }).first().waitFor()
  await page.goto(origin + '/analytics')
  const times = reports.locator('input[type=datetime-local]')
  await times.nth(0).fill('2026-12-15T01:00')
  await times.nth(1).fill('2026-12-15T02:00')
  const period = page.waitForRequest(r => r.url().includes('/reports/volume?'))
  await reports.locator('button[type=submit]').click()
  const params = new URL((await period).url()).searchParams
  assert.equal(params.get('from'), '2026-12-15T01:00:00Z')
  assert.equal(params.get('to'), '2026-12-15T02:00:00Z')
  await reports.getByRole('alert').waitFor()
  await page.goto(origin + '/liquidations')
  await page.locator('fieldset button[type=submit]').click()
  await page.locator('section p[role=alert]').waitFor()
  const userPath = url + '/users/90001'
  assert.equal((await viewer.request.get(userPath + '/status')).status(), 403)
  await page.goto(origin + '/accounts')
  await page.getByTestId('account-user-id').fill('90001')
  await page.getByTestId('account-query').click()
  await page.getByText('self_frozen', { exact: true }).waitFor()
  for (const path of ['users/90001/accounts', 'users/90001/mail', 'accounts/90001', 'accounts/90001/tier',
    'system-accounts', 'insurance-ledger', 'commission-balances', 'fund-requests?kind=transfer']) {
    assert.equal((await client.get(url + '/' + path)).status(), 200, path)
  }
  async function operator(name) {
    enroll(name)
    sql(`WITH enrollment AS (DELETE FROM admin_enrollments WHERE name='${name}' RETURNING factor)
       INSERT INTO admin_operators(name,password_hash,factor)
       SELECT '${name}',password_hash,enrollment.factor FROM admin_operators, enrollment WHERE name='test-admin';
       INSERT INTO admin_memberships VALUES ('${name}','super-admin')`)
    const tab = await browser.newPage()
    const r = await tab.request.post(url + '/session/login', { headers: { Origin: origin }, data: { name, password, code: code(-1) } })
    assert.equal(r.status(), 200)
    const csrfToken = (await tab.context().cookies()).find(c => c.name === '__Host-admin-csrf').value
    let offset = 0
    return async (path, fields = {}, expected = 200) => {
      const options = { headers: { Origin: origin, 'X-CSRF-Token': csrfToken, 'Idempotency-Key': path, 'X-Admin-TOTP': code(offset++) },
        data: { ...fields, reason: 'isolated verification' } }
      const result = await tab.request.post(url + '/' + path, options)
      assert.equal(result.status(), expected, path)
      if (expected !== 200) return (await result.json()).result
      const applied = await result.json()
      assert.equal(applied.result, 'applied')
      assert.equal((await (await tab.request.post(url + '/' + path, options)).json()).replayed, true)
      sql(`UPDATE admin_operations SET state='unknown',receipt=NULL WHERE operation_id='${applied.operation_id}'`)
      const recovered = await (await tab.request.get(url + '/operations/' + applied.operation_id)).json()
      assert.deepEqual(recovered.receipt, applied.receipt)
      return applied.receipt
    }
  }
  const snapshot = async () => (await (await client.get(url + '/instruments')).json()).catalog
  const initial = await snapshot()
  const assetId = code => initial.assets.find(a => a.code === code && a.active).asset_id
  const underlying = assetId('TSTX')
  const quote = assetId('USDT')
  const draft = {
    symbol: 'TSTX_USDT', display_name: 'Test perpetual', product_type: 'PERPETUAL', payoff_type: 'LINEAR',
    underlying_asset_id: underlying, quote_asset_id: quote, settlement_asset_id: quote, margin_asset_id: quote,
    multiplier_asset_id: underlying, multiplier: '1', qty_unit: 'BASE_ASSET', price_scale: 2, qty_scale: 6,
    matcher_instance_id: 1, rules: { tick_size: '0.05', min_price: '0.1', limit_qty_step: '0.001',
      limit_min_qty: '0.002', market_qty_step: '0.001', market_min_qty: '0.001' },
  }
  let instrumentId
  let change
  const lifecycle = [
    ['', 'PRELISTED', 'HALTED'], ['list', 'LISTED', 'OPEN'], ['close-only', 'LISTED', 'CLOSE_ONLY'],
    ['resume', 'LISTED', 'OPEN'], ['halt', 'LISTED', 'HALTED'], ['delist', 'DELISTED', 'HALTED'],
  ]
  for (const [index, [action, expected, mode]] of lifecycle.entries()) {
    if (index % 2 === 0) change = await operator('catalog.admin' + index)
    const path = action ? 'instruments/' + instrumentId + '/' + action : 'instruments'
    const version = initial.version + index
    const result = await change(path, { version, body: action ? {} : draft })
    instrumentId ??= result.instrument.instrument_id
    assert.equal(result.version, version + 1)
    const live = await snapshot()
    assert.equal(live.version, result.version)
    const rows = live.instruments.filter(i => i.symbol === draft.symbol)
    assert.equal(rows.length, 1)
    assert.equal(rows[0].instrument_id, instrumentId)
    assert.deepEqual([rows[0].lifecycle, rows[0].trading_mode], [expected, mode])
  }
  assert.equal(catalogSql('SELECT count(*) FROM catalog_operation_receipts'), '8')
  console.log('Instrument creation, listing, close-only, resume, halt, delisting and gRPC readback passed')
  const freeze = await operator('freeze.admin')
  assert.equal((await freeze('users/90001/freeze')).admin_frozen, true)
  const thaw = await freeze('users/90001/unfreeze')
  assert.equal(thaw.admin_frozen, false)
  assert.equal(thaw.frozen, true)
  const tier = await operator('tier.admin')
  assert.equal((await tier('accounts/90001/tier/pin', { tier: '2' })).tier, 2)
  assert.equal((await tier('accounts/90001/tier/unpin')).pinned, false)
  const manage = await operator('manage.admin')
  assert.equal((await manage('users/90001/kyc', { level: 3 })).kyc_level, 3)
  await manage('system-accounts', { kind: 'insurance_fund', purpose: 'insurance', risk_group: 1, label: 'Insurance' })
  assert.equal(catalogSql('SELECT count(*) FROM account_admin_changes'), '6')
  assert.equal(catalogSql('SELECT count(*) FROM system_identities'), '1')
  console.log('Account peer authentication, user lookup, freeze, self-freeze, tier, KYC, system identity and receipt recovery passed')
  assert.equal((await viewer.request.get(url + '/admission')).status(), 403)
  const limits = await operator('policy.admin')
  const order = { enabled: true, default: { orders_10s: 5, orders_60s: 20 }, tiers: { gold: { orders_10s: 10, orders_60s: 40 } } }
  assert.equal((await limits('admission/changes', { version: 0, body: { deny: ['192.0.2.0/24'], order_rate_limit: order } })).version, 1)
  const restricted = { users: { 90001: [] }, user_tiers: { 90001: 'gold' } }
  assert.equal((await limits('admission/account/changes', { version: 1, body: restricted })).version, 2)
  assert.deepEqual((await (await client.get(url + '/admission/account')).json()).body, restricted)
  const globalPolicy = await (await client.get(url + '/admission')).json()
  assert.deepEqual(globalPolicy.body.order_rate_limit, order)
  assert.equal(globalPolicy.body.users, undefined)
  assert.equal(globalPolicy.sent, false)
  catalogSql("INSERT INTO admission_instances(kind,instance,version,received_at,loaded_at,refreshed_at) VALUES ('OMS','expired',2,now()-interval '2 minutes',1,1),('PUBLIC','old',1,now(),1,1)")
  const samples = await (await client.get(url + '/admission/instances')).json()
  assert.deepEqual(samples.items.map(r => r.status), ['stale', 'behind', 'missing'])
  assert.equal(samples.items[0].denied_10s, null)
  await page.goto(origin + '/admission')
  await page.getByTestId('admission-instances').getByText('missing').waitFor()
  await page.getByLabel('Policy JSON').waitFor()
  assert.deepEqual(JSON.parse(await page.getByLabel('Policy JSON').inputValue()), globalPolicy.body)
  const stale = await operator('policy.stale')
  assert.equal(await stale('admission/changes', { version: 0, body: { deny: [] } }, 409), 'failed')
  assert.equal(await stale('admission/account/changes', { version: 2, body: { deny: [] } }, 409), 'failed')
  assert.equal(catalogSql('SELECT max(version) FROM admission_policies'), '2')
  assert.equal(catalogSql('SELECT count(*) FROM admission_policies'), '2')
  console.log('Admission ownership, policy version, unsent state, readback and receipt recovery passed')
  sql("UPDATE admin_operators SET allowed_sources=ARRAY['10.0.0.1/32'] WHERE name='new.hire'")
  const forged = await viewer.request.post(url + '/session/login', {
    headers: { Origin: origin, 'X-Real-IP': '10.0.0.1' }, data: { name: 'new.hire', password: issued, code: code(1) },
  })
  assert.equal(forged.status(), 401)
  console.log('IAM page, one-time password, read-only operator and source restrictions passed')
  async function health() {
    const list = await (await client.get(url + '/subsystems')).json()
    return Object.fromEntries(list.subsystems.map(r => [r.id, r]))
  }
  const beforeStop = await health()
  assert.equal(beforeStop['unknown-test'].configured, false)
  assert.equal(beforeStop['account-test'].health.status, 'ok')
  assert.equal(beforeStop['catalog-test'].health.status, 'ok')
  await page.goto(origin + '/subsystems')
  await page.getByTestId('sub-card-ctl-account-test').waitFor()
  await reports.locator('button[type=submit]').click()
  await reports.getByText('account-test', { exact: true }).first().waitFor()
  const stopped = once(account, 'exit')
  account.kill()
  await stopped
  await ready(async () => {
    const now = await health()
    return now['account-test'].health.status === 'down'
      && now['catalog-test'].health.status === 'ok'
      && now['catalog-test'].health.checked_at > beforeStop['catalog-test'].health.checked_at
  })
  assert((await health())['account-test'].health.details.last_success)
  account = startAccount()
  await ready(async () => (await health())['account-test'].health.status === 'ok')
  console.log('Health cache, isolated account outage, independent catalog refresh and recovery passed')
  sql("UPDATE admin_operators SET enabled=false WHERE name='test-admin'")
  assert.equal((await client.get(url + '/whoami')).status(), 401)
  sql("UPDATE admin_operators SET enabled=true WHERE name='test-admin'")
  assert.equal((await client.get(url + '/whoami')).status(), 401)
  for (const change of [
    "DELETE FROM admin_memberships WHERE operator='test-admin'; INSERT INTO admin_memberships VALUES('test-admin','super-admin')",
    "UPDATE admin_roles SET grants=grants WHERE name='super-admin'",
  ]) {
    sql("INSERT INTO admin_sessions VALUES('test','test-admin',now()+interval '1 minute');" + change)
    assert.equal(sql("SELECT count(*) FROM admin_sessions WHERE operator='test-admin'"), '0')
  }
  console.log('Rust admin + PostgreSQL + Chromium login, MFA replay, CSRF and disabled account passed')
} finally {
  await browser?.close()
  await server?.close()
  for (const child of [api, data, account]) {
    if (!child || child.exitCode !== null || child.signalCode !== null) continue
    const exit = once(child, 'exit')
    child.kill()
    await exit
  }
  if (scratch) rmSync(scratch, { recursive: true })
  docker('stop', '-t', '2', db)
  assert.equal(docker('ps', '-aq', '--filter', 'id=' + db), '')
}
