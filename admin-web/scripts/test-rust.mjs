// Isolated browser test. Neither the developer database nor a deployed admin is used.
import { execFileSync, spawn } from 'node:child_process'
import { createHmac, randomBytes } from 'node:crypto'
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
function code() {
  const step = Buffer.alloc(8)
  step.writeBigUInt64BE(BigInt(Math.floor(Date.now() / 30000)))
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
let api, server, browser
try {
  await ready(() => {
    try { return docker('exec', db, 'pg_isready', '-h', '127.0.0.1', '-U', 'postgres').includes('accepting') }
    catch { return false }
  })
  const sql = input => execFileSync('docker', ['exec', '-i', db, 'psql', '-X', '-v', 'ON_ERROR_STOP=1', '-U', 'postgres', '-At'], { input, encoding: 'utf8' }).trim()
  sql(readFileSync('../services/admin/migrations/001_console.sql'))
  const dbPort = docker('port', db, '5432/tcp').split(':').pop()
  const apiAddress = '127.0.0.1:' + await port()
  const base = 'http://' + apiAddress
  const webPort = await port()
  const origin = 'http://127.0.0.1:' + webPort
  const env = {
    PATH: process.env.PATH,
    ADMIN_ADDR: apiAddress, ADMIN_ORIGIN: origin, ADMIN_FACTOR_KEY: randomBytes(32).toString('hex'),
    ADMIN_DATABASE_URL: 'postgres://postgres:' + dbPassword + '@127.0.0.1:' + dbPort + '/postgres',
  }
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
  const otp = code()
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
  sql("UPDATE admin_operators SET enabled=false WHERE name='test-admin'")
  assert.equal((await client.get(url + '/whoami')).status(), 401)
  sql("UPDATE admin_operators SET enabled=true WHERE name='test-admin'")
  assert.equal((await client.get(url + '/whoami')).status(), 401)
  for (const change of [
    "DELETE FROM admin_memberships WHERE operator='test-admin'; INSERT INTO admin_memberships VALUES('test-admin','super-admin')",
    "UPDATE admin_roles SET grants=grants WHERE name='super-admin'",
  ]) {
    sql("INSERT INTO admin_sessions VALUES('test','test-admin',now()+interval '1 minute');" + change)
    assert.equal(sql('SELECT count(*) FROM admin_sessions'), '0')
  }
  console.log('Rust admin + PostgreSQL + Chromium login, MFA replay, CSRF and disabled account passed')
} finally {
  await browser?.close()
  await server?.close()
  if (api && api.exitCode === null && api.signalCode === null) {
    const exit = once(api, 'exit')
    api.kill()
    await exit
  }
  docker('stop', '-t', '2', db)
  assert.equal(docker('ps', '-aq', '--filter', 'id=' + db), '')
}
