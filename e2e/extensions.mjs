// End-to-end test of extensions on the real executable: copied from a made-up
// Brave folder, isolated from the interface, popup, button click, on/off.
//   cargo build && node e2e/extensions.mjs
// The confirmation box is answered with window messages (e2e/answer.ps1).
// Set SHOTS to a folder to keep pictures.
import assert from 'node:assert/strict'
import { execFile, spawn } from 'node:child_process'
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs'
import { createServer } from 'node:http'
import { createServer as tcp } from 'node:net'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { fileURLToPath } from 'node:url'
import { promisify } from 'node:util'
import { chromium } from 'playwright-core'

const exe = process.argv[2] ?? fileURLToPath(new URL('../target/debug/pluto.exe', import.meta.url))
const box = mkdtempSync(join(tmpdir(), 'pluto-e2e-'))
const POPUP = 'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa'
const CLICK = 'bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb'
const plant = (id, version, files) => {
  const dir = join(box, 'BraveSoftware', 'Brave-Browser', 'User Data', 'Default', 'Extensions', id, version)
  mkdirSync(join(dir, '_metadata'), { recursive: true })
  for (const [name, text] of Object.entries(files)) writeFileSync(join(dir, name), text)
}
const manifest = more => JSON.stringify({ manifest_version: 3, version: '1.0', update_url: 'https://clients2.google.com/service/update2/crx', ...more })
plant(POPUP, '0.9_0', { 'manifest.json': manifest({ name: 'Old' }) })
plant(POPUP, '1.0_0', {
  'manifest.json': manifest({
    name: 'Popup probe', permissions: ['tabs', 'scripting'], host_permissions: ['<all_urls>'], action: { default_popup: 'popup.html' },
    background: { service_worker: 'bg.js' }, options_page: 'options.html',
    content_scripts: [{ matches: ['<all_urls>'], js: ['cs.js'], run_at: 'document_start' }],
  }),
  'cs.js': 'document.documentElement.dataset.probe = "here"',
  'options.html': '<title>Probe options</title>',
  'popup.html': '<!doctype html><title>popup</title><body style="margin:0;width:300px;height:200px;background:#cde">Popup<script src="popup.js"></script>',
  'popup.js': `chrome.tabs.query({ active: true, currentWindow: true }, async ([tab]) => {
    document.title = tab.url
    await chrome.scripting.executeScript({ target: { tabId: tab.id }, func: () => { document.documentElement.dataset.popup = 'reached' } })
  })
  chrome.runtime.sendMessage('who').then(url => { document.body.dataset.worker = url })`,
  'bg.js': `chrome.runtime.onMessage.addListener((m, s, reply) => {
    chrome.tabs.query({ active: true, lastFocusedWindow: true, windowType: 'normal' }).then(([t]) => reply(t?.url ?? 'none')); return true })`,
})
plant(CLICK, '1.0_0', {
  'manifest.json': manifest({ name: 'Click probe', permissions: ['tabs'], action: {}, background: { service_worker: 'bg.js' } }),
  'bg.js': 'chrome.action.onClicked.addListener(tab => chrome.tabs.create({ url: "clicked.html?" + encodeURIComponent(tab.url) }))',
  'clicked.html': '<title>clicked</title>',
})

const server = createServer((req, res) => { res.writeHead(200, { 'content-type': 'text/html' }); res.end(`<!doctype html><title>${req.url}</title>${req.url}`) })
await new Promise(r => server.listen(0, '127.0.0.1', r))
const base = `http://site.localtest.localhost:${server.address().port}`
const port = await new Promise(r => { const s = tcp().listen(0, () => { const p = s.address().port; s.close(() => r(p)) }) })
const child = spawn(exe, [`${base}/one`], {
  env: { ...process.env, LOCALAPPDATA: box, PLUTO_DATA: join(box, 'pluto'), WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS: `--remote-debugging-port=${port}` },
  stdio: 'inherit',
})
const sleep = ms => new Promise(r => setTimeout(r, ms))
const until = async (what, fn, ms = 12000) => {
  const end = Date.now() + ms
  let last
  while (Date.now() < end) {
    try { last = await fn(); if (last) return last } catch (e) { last = e }
    await sleep(60)
  }
  throw new Error(`timed out: ${what} (last: ${last})`)
}
const script = async (name, ...args) => (await promisify(execFile)('pwsh', ['-NoProfile', '-File', fileURLToPath(new URL(name, import.meta.url)), child.pid, ...args])).stdout
/** Press a button in Pluto's message box; resolves to what the box said. */
const answer = button => script('answer.ps1', button)
const targets = async () => (await fetch(`http://127.0.0.1:${port}/json`)).json()
const inTarget = async (match, expression) => {
  const target = await until('target', async () => (await targets()).find(match))
  const ws = new WebSocket(target.webSocketDebuggerUrl)
  await new Promise(r => { ws.onopen = r })
  ws.send(JSON.stringify({ id: 1, method: 'Runtime.evaluate', params: { expression, awaitPromise: true, returnByValue: true } }))
  const reply = await new Promise(r => { ws.onmessage = e => r(JSON.parse(e.data)) })
  ws.close()
  return reply.result?.result?.value
}

let failed = false
try {
  const browser = await until('debug port', () => chromium.connectOverCDP(`http://127.0.0.1:${port}`))
  const pages = () => browser.contexts().flatMap(c => c.pages())
  const ui = await until('island UI', () => pages().find(p => p.url().startsWith('https://ui.')))
  const uiErrors = []
  ui.on('pageerror', e => uiErrors.push(e.message))
  const shot = async name => { if (process.env.SHOTS) { await sleep(350); await ui.screenshot({ path: join(process.env.SHOTS, `${name}.png`) }) } }
  const inPage = expression => inTarget(t => t.url === `${base}/one`, expression)
  await until('UI state', () => ui.evaluate(() => state.tabs.length === 1))
  await until('nothing installed', async () => { await ui.evaluate(() => setPanel('ext')); return ui.evaluate(() => extensions.length === 0) })

  await ui.evaluate(() => showOthers(true))
  assert.deepEqual(await until('Brave extensions', () => ui.evaluate(() => others?.map(o => [o.browser, o.name, o.installed]))), [['Brave', 'Popup probe', false], ['Brave', 'Click probe', false]])
  await shot('ext-others')
  const names = () => ui.evaluate(() => extensions.map(e => e.name).sort())
  const add = async (at, button) => {
    await ui.evaluate(at => document.querySelectorAll('#other-list .add')[at].click(), at)
    return answer(button)
  }
  assert.match(await add(0, 7), /Popup probe[^]*every website[^]*which sites you visit/)
  await sleep(300)
  assert.deepEqual(await names(), [])
  await add(0, 6)
  await until('first installed', async () => (await names()).length === 1)
  await add(1, 6)
  await until('both installed', async () => (await names()).length === 2)
  console.log('ok  extensions are found in Brave and added only after a yes')
  await ui.evaluate(() => showOthers(false))
  await shot('ext-list')

  const [popupId, clickId] = await ui.evaluate(() => ['Popup probe', 'Click probe'].map(n => extensions.find(e => e.name === n).id))
  await ui.evaluate(() => send({ t: 'reload' }))
  await until('runs on pages', async () => await inPage('document.documentElement.dataset.probe') === 'here')
  await ui.reload()
  await sleep(800)
  assert.equal(await ui.evaluate(() => document.documentElement.dataset.probe), undefined)
  console.log('ok  extensions run on pages but cannot touch the interface')

  await until('list after reload', async () => { await ui.evaluate(() => setPanel('ext')); return (await names()).length === 2 })
  const press = id => ui.evaluate(id => { const b = document.getElementById('ext').getBoundingClientRect(); send({ t: 'click-extension', id, right: b.right, top: 58 }) }, id)
  await press(popupId)
  const isPopup = t => t.url.endsWith('/popup.html')
  await until('popup knows the page', async () => await inTarget(isPopup, 'document.title') === `${base}/one`)
  await until('popup reaches the page', async () => await inPage('document.documentElement.dataset.popup') === 'reached')
  assert.deepEqual(await until('popup fits its content', async () => { const s = await inTarget(isPopup, '[innerWidth, innerHeight]'); return s[0] === 300 && s[1] === 200 && s }), [300, 200])
  assert.equal((await script('popup-shown.ps1')).trim(), 'shown', 'the popup is painted on the screen')
  const worker = await until('worker answered', () => inTarget(isPopup, 'document.body.dataset.worker'))
  assert.equal(worker, `${base}/one`, 'the worker sees the page, not the popup')
  await inTarget(isPopup, 'setTimeout(() => window.close(), 50), 1')
  await until('popup closes itself', async () => !(await targets()).some(isPopup))
  console.log('ok  the popup opens, fits, and works on the page below it')

  await press(clickId)
  await until('click delivered', () => ui.evaluate(u => state.tabs.length === 2 && active().url.endsWith('/clicked.html?' + encodeURIComponent(u)), `${base}/one`))
  assert.equal(await ui.evaluate(() => hostOf(active().url)), 'Click probe')
  await ui.evaluate(() => send({ t: 'close', id: state.active }))
  await until('one tab again', () => ui.evaluate(() => state.tabs.length === 1))
  console.log('ok  an extension without a popup gets the button press')

  await ui.evaluate(id => send({ t: 'extension-options', id }), popupId)
  await until('options open', () => ui.evaluate(() => active().url.endsWith('/options.html')))
  await ui.evaluate(() => send({ t: 'close', id: state.active }))
  await ui.evaluate(id => send({ t: 'set-extension', id, on: false }), popupId)
  await until('off', () => ui.evaluate(id => !extensions.find(e => e.id === id).enabled, popupId))
  await ui.evaluate(() => send({ t: 'reload' }))
  await until('no longer on pages', async () => await inPage('document.readyState + document.documentElement.dataset.probe') === 'completeundefined')
  await ui.evaluate(id => send({ t: 'remove-extension', id }), popupId)
  assert.match(await answer(6), /recovery phrase/)
  await until('removed', async () => String(await names()) === 'Click probe')
  console.log('ok  settings open; extensions can be switched off and removed')

  assert.deepEqual(uiErrors, [])
  await ui.evaluate(() => send({ t: 'close-window' }))
  await until('clean exit', () => child.exitCode === 0)
  console.log('ok  closes cleanly')
} catch (e) {
  failed = true
  console.error('FAILED', e)
} finally {
  if (child.exitCode === null) child.kill()
  server.close()
  // WebView2's own processes let go of the profile a moment after Pluto exits.
  await until('profile released', () => { rmSync(box, { recursive: true, force: true }); return true })
}
process.exit(failed ? 1 : 0)
