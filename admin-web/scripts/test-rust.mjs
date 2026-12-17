// Isolated browser test. Neither the developer database nor a deployed admin is used.
import { execFileSync, spawn } from 'node:child_process'
import { createHmac, randomBytes } from 'node:crypto'
import { dirname, join } from 'node:path'
import { readFileSync } from 'node:fs'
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
let api, server, browser, data
try {
  await ready(() => {
    try { return docker('exec', db, 'pg_isready', '-h', '127.0.0.1', '-U', 'postgres').includes('accepting') }
    catch { return false }
  })
  const sql = input => execFileSync('docker', ['exec', '-i', db, 'psql', '-X', '-v', 'ON_ERROR_STOP=1', '-U', 'postgres', '-At'], { input, encoding: 'utf8' }).trim()
  sql(readFileSync('../services/admin/migrations/001_console.sql'))
  sql(readFileSync('../services/admin/migrations/002_operations.sql'))
  sql(readFileSync('../services/admin/migrations/003_iam.sql'))
  sql('CREATE DATABASE catalog')
  const catalogSql = input => execFileSync('docker', ['exec', '-i', db, 'psql', '-X', '-v', 'ON_ERROR_STOP=1', '-U', 'postgres', '-d', 'catalog', '-At'], { input, encoding: 'utf8' }).trim()
  const dbPort = docker('port', db, '5432/tcp').split(':').pop()
  const apiAddress = '127.0.0.1:' + await port()
  const base = 'http://' + apiAddress
  const webPort = await port()
  const origin = 'http://127.0.0.1:' + webPort
  const env = {
    PATH: process.env.PATH,
    DATA_CATALOG_GRPC_ADDR: '127.0.0.1:' + await port(),
    DATA_MGMT_ADDR: '127.0.0.1:' + await port(), DATA_MGMT_TOKEN: randomBytes(32).toString('hex'),
    ADMIN_ADDR: apiAddress, ADMIN_ORIGIN: origin, ADMIN_FACTOR_KEY: randomBytes(32).toString('hex'),
    ADMIN_DATABASE_URL: 'postgres://postgres:' + dbPassword + '@127.0.0.1:' + dbPort + '/postgres',
  }
  data = spawn(join(dirname(binary), 'lightning-data'), [], {
    env: { PATH: env.PATH, DATA_CATALOG_GRPC_ADDR: env.DATA_CATALOG_GRPC_ADDR, DATA_ADDR: '127.0.0.1:' + await port(), DATA_MGMT_ADDR: env.DATA_MGMT_ADDR,
      DATA_MGMT_TOKEN: env.DATA_MGMT_TOKEN, DATABASE_URL: env.ADMIN_DATABASE_URL.replace(/postgres$/, 'catalog') },
    stdio: ['ignore', 'ignore', 'inherit'],
  })
  const internal = 'http://' + env.DATA_MGMT_ADDR + '/api/pri/v1/admin'
  await ready(() => fetch(internal + '/operations/missing').then(r => r.status === 401, () => false))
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
  sql("UPDATE admin_operations SET state='unknown',receipt=NULL WHERE idem_key='register-1'")
  const restored = await (await client.get(url + '/operations/' + first.operation_id)).json()
  assert.deepEqual(restored.receipt, first.receipt)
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
  const once = await replay.json()
  assert.equal(once.replayed, true)
  assert.equal(once.password, undefined)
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
  sql("UPDATE admin_operators SET allowed_sources=ARRAY['10.0.0.1/32'] WHERE name='new.hire'")
  const forged = await viewer.request.post(url + '/session/login', {
    headers: { Origin: origin, 'X-Real-IP': '10.0.0.1' }, data: { name: 'new.hire', password: issued, code: code(1) },
  })
  assert.equal(forged.status(), 401)
  console.log('IAM page, one-time password, read-only operator and source restrictions passed')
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
  for (const child of [api, data]) {
    if (!child || child.exitCode !== null || child.signalCode !== null) continue
    const exit = once(child, 'exit')
    child.kill()
    await exit
  }
  docker('stop', '-t', '2', db)
  assert.equal(docker('ps', '-aq', '--filter', 'id=' + db), '')
}
