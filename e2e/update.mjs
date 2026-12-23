// End-to-end test of updating: a copy of the real executable downloads a "new
// version" from a local server, takes its place, restarts and reopens its tabs.
//   cargo build && node e2e/update.mjs
// Debug builds only: a release build asks GitHub and nothing else.
import assert from 'node:assert/strict'
import { execFile, spawn } from 'node:child_process'
import { createHash } from 'node:crypto'
import { copyFileSync, existsSync, mkdtempSync, readdirSync, readFileSync, rmSync, writeFileSync } from 'node:fs'
import { createServer } from 'node:http'
import { createServer as tcp } from 'node:net'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { fileURLToPath } from 'node:url'
import { promisify } from 'node:util'
import { chromium } from 'playwright-core'

const here = path => fileURLToPath(new URL(path, import.meta.url))
const built = process.argv[2] ?? here('../target/debug/pluto.exe')
const dir = mkdtempSync(join(tmpdir(), 'pluto-update-'))
const exe = join(dir, 'My Pluto.exe')
const old = readFileSync(built)
// Windows runs a program with a tail; it tells the two versions apart.
const next = Buffer.concat([old, Buffer.from('the new version')])
copyFileSync(built, exe)
writeFileSync(join(dir, 'settings.json'), JSON.stringify({ checkForUpdates: false }))

let release = null // { tag, digest }
const server = createServer((req, res) => {
  if (req.url === '/latest') {
    if (!release) return res.writeHead(404).end()
    const asset = { name: 'Pluto.exe', browser_download_url: `${base}/Pluto.exe`, digest: `sha256:${release.digest}`, size: next.length }
    return res.end(JSON.stringify({ tag_name: release.tag, assets: [asset] }))
  }
  if (req.url === '/Pluto.exe') return res.end(next)
  res.writeHead(200, { 'content-type': 'text/html' })
  res.end(`<!doctype html><title>${req.url}</title><input id="i">`)
})
await new Promise(r => server.listen(0, '127.0.0.1', r))
const base = `http://localhost:${server.address().port}`
const port = await new Promise(r => { const s = tcp().listen(0, () => { const p = s.address().port; s.close(() => r(p)) }) })

const child = spawn(exe, [`${base}/one`], {
  env: { ...process.env, PLUTO_DATA: dir, PLUTO_UPDATE_SERVER: base, WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS: `--remote-debugging-port=${port}` },
  stdio: 'inherit',
})
const until = async (what, fn, ms = 15000) => {
  const end = Date.now() + ms
  let last
  while (Date.now() < end) {
    try { last = await fn(); if (last) return last } catch (e) { last = e }
    await new Promise(r => setTimeout(r, 60))
  }
  throw new Error(`timed out: ${what} (last: ${last})`)
}
const connect = async () => {
  const browser = await until('debug port', () => chromium.connectOverCDP(`http://127.0.0.1:${port}`))
  const ui = await until('island UI', () => browser.contexts().flatMap(c => c.pages()).find(p => p.url().startsWith('https://ui.')))
  return { browser, ui, find: path => browser.contexts().flatMap(c => c.pages()).find(p => p.url() === base + path) }
}
const answer = button => promisify(execFile)('pwsh', ['-NoProfile', '-File', here('answer.ps1'), String(child.pid), String(button)]).then(r => r.stdout)
const running = async () => (await promisify(execFile)('pwsh', ['-NoProfile', '-Command', `(Get-Process | Where-Object Path -eq '${exe}').Id`])).stdout.trim()

let failed = false
try {
  let { browser, ui } = await connect()
  const errors = []
  ui.on('pageerror', e => errors.push(e.message))
  const button = () => ui.evaluate(() => document.getElementById('update').textContent)
  const says = pattern => until(String(pattern), async () => pattern.test(await button()))
  const press = () => ui.evaluate(() => document.getElementById('update').click())
  const dot = () => ui.evaluate(() => !document.getElementById('update-dot').hidden)

  await says(/^Pluto [\d.]+ · Check for updates$/)
  await press()
  await says(/is up to date$/)
  release = { tag: 'v0.0.1', digest: '' }
  await press()
  await says(/is up to date$/)
  assert.equal(await dot(), false)
  console.log('ok  no release, or an older one, is not an update')

  release = { tag: 'v99.0.0', digest: '0'.repeat(64) }
  await press()
  await says(/^Update to Pluto 99.0.0$/)
  assert.equal(await dot(), true)
  const card = () => ui.evaluate(() => document.getElementById('card').classList.contains('open') && document.getElementById('card-text').textContent)
  assert.equal(await card(), 'Pluto 99.0.0 is available')
  await ui.evaluate(() => document.getElementById('card-later').click())
  assert.equal(await card(), false)
  await ui.evaluate(() => send({ t: 'check-update' }))
  await until('card again', card)
  await ui.evaluate(() => setPanel('tabs'))
  assert.equal(await card(), false, 'not under an open dropdown')
  await ui.evaluate(() => setPanel(null))
  if (process.env.SHOT) { await ui.evaluate(() => { document.body.style.background = '#223' }); await new Promise(r => setTimeout(r, 400)); await ui.screenshot({ path: `${process.env.SHOT}/c-1.png`, clip: { x: 340, y: 0, width: 600, height: 120 } }) }
  await ui.evaluate(() => document.getElementById('card-go').click())
  await says(/^Try again/)
  assert.match(await ui.evaluate(() => document.getElementById('update-note').textContent), /damaged/)
  assert.ok(readFileSync(exe).equals(old))
  assert.deepEqual(readdirSync(dir).filter(f => /\.(new|old)$/.test(f)), [])
  console.log('ok  a download that does not match its checksum changes nothing')

  release.digest = createHash('sha256').update(next).digest('hex')
  // The failed one keeps what it was told, so look again.
  await ui.evaluate(() => send({ t: 'check-update' }))
  await says(/^Update to Pluto 99.0.0$/)
  await press()
  await says(/^Restart to finish updating$/)
  assert.ok(readFileSync(exe).equals(next))
  assert.equal(await card(), 'Pluto 99.0.0 is ready')
  if (process.env.SHOT) { await ui.evaluate(() => { inside = true; show() }); await new Promise(r => setTimeout(r, 400)); await ui.screenshot({ path: `${process.env.SHOT}/c-2.png`, clip: { x: 340, y: 0, width: 600, height: 120 } }) }
  assert.equal(child.exitCode, null)
  console.log('ok  the new version takes the program\'s place while it runs')

  for (const path of ['/two', '/three']) {
    await ui.evaluate(() => send({ t: 'new' }))
    const n = await until('new tab', () => ui.evaluate(() => state.tabs.length > 1 && active().url === '' && state.tabs.length))
    await ui.evaluate(text => send({ t: 'navigate', text }), base + path)
    await until(path, () => ui.evaluate(p => active().title === p, path))
    assert.ok(n)
  }
  const before = await ui.evaluate(() => { send({ t: 'select', id: state.tabs[1].id }); return state.tabs.map(t => t.url) })
  await until('middle tab', () => ui.evaluate(() => active().url.endsWith('/two')))
  const fresh = await connect()
  await (await until('page two', () => fresh.find('/two'))).fill('#i', 'half a letter')
  await new Promise(r => setTimeout(r, 1000)) // for the page to report it
  await press()
  assert.match(await answer(7), /will be lost/)
  await new Promise(r => setTimeout(r, 300))
  assert.equal(child.exitCode, null)
  console.log('ok  it asks before throwing away something typed')

  await press()
  const yes = answer(6)
  const from = Date.now()
  await yes
  await until('old one gone', () => child.exitCode === 0)
  await Promise.allSettled([browser.close(), fresh.browser.close()])
  ;({ browser, ui } = await connect())
  ui.on('pageerror', e => errors.push(e.message))
  await until('tabs back', () => ui.evaluate(() => state.tabs.length === 3 && state.tabs.every(t => t.title && !t.loading)))
  console.log(`    back after ${Date.now() - from} ms`)
  assert.deepEqual(await ui.evaluate(() => state.tabs.map(t => t.url)), before)
  assert.ok(await ui.evaluate(() => active().url.endsWith('/two')))
  assert.ok(!existsSync(join(dir, 'reopen.json')))
  await until('old program deleted', () => !existsSync(`${exe}.old`))
  console.log('ok  it restarts with the same tabs, and deletes the old version')

  assert.deepEqual(errors, [])
  await ui.evaluate(() => send({ t: 'close-window' }))
  await until('clean exit', async () => !(await running()))
  console.log('ok  closes cleanly')
} catch (e) {
  failed = true
  console.error('FAILED', e)
} finally {
  if (child.exitCode === null) child.kill()
  for (const id of (await running().catch(() => '')).split(/\s+/).filter(Boolean)) process.kill(+id)
  server.close()
  // WebView2's own processes let go of the profile a moment after Pluto exits.
  await until('profile released', () => { rmSync(dir, { recursive: true, force: true }); return true })
}
process.exit(failed ? 1 : 0)
