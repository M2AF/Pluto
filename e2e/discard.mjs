// End-to-end test of closing long-unused tabs: the page goes, the tab stays,
// and showing it loads the address again.
//   cargo build && node e2e/discard.mjs
// A closed page is one the debug port no longer lists; a sleeping one still is.
import assert from 'node:assert/strict'
import { spawn } from 'node:child_process'
import { mkdtempSync, rmSync, writeFileSync } from 'node:fs'
import { createServer } from 'node:http'
import { createServer as tcp } from 'node:net'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { fileURLToPath } from 'node:url'

const exe = process.argv[2] ?? fileURLToPath(new URL('../target/debug/pluto.exe', import.meta.url))
const wait = ms => new Promise(r => setTimeout(r, ms))

const loads = {}
const server = createServer((req, res) => {
  loads[req.url] = (loads[req.url] ?? 0) + 1
  res.writeHead(200, { 'content-type': 'text/html' })
  res.end(`<!doctype html><title>title of ${req.url}</title><input id="box" autofocus>${req.url === '/frame' ? '<iframe src="/inner"></iframe>' : ''}`)
})
await new Promise(r => server.listen(0, '127.0.0.1', r))
const base = `http://localhost:${server.address().port}`
const port = await new Promise(r => { const s = tcp().listen(0, () => { const p = s.address().port; s.close(() => r(p)) }) })


const profile = mkdtempSync(join(tmpdir(), 'pluto-discard-'))
writeFileSync(join(profile, 'settings.json'), JSON.stringify({ sleepAfterMinutes: 1 / 60, discardAfterMinutes: 4 / 60 }))
const env = { ...process.env, PLUTO_DATA: profile, WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS: `--remote-debugging-port=${port}` }
const child = spawn(exe, [`${base}/plain`], { env, stdio: 'inherit' })
const until = async (what, fn, ms = 15000) => {
  const end = Date.now() + ms
  let last
  while (Date.now() < end) {
    try { last = await fn(); if (last) return last } catch (e) { last = e }
    await wait(60)
  }
  throw new Error(`timed out: ${what} (last: ${last})`)
}
const targets = async () => (await fetch(`http://127.0.0.1:${port}/json/list`)).json()
const alive = async path => (await targets()).some(t => t.url === base + path)
const connect = async target => {
  const socket = new WebSocket(target.webSocketDebuggerUrl)
  await new Promise((r, e) => { socket.onopen = r; socket.onerror = e })
  const waiting = new Map()
  let id = 0
  socket.onmessage = m => { const d = JSON.parse(m.data); waiting.get(d.id)?.(d) }
  const call = (method, params) => new Promise(r => { waiting.set(++id, r); socket.send(JSON.stringify({ id, method, params })) })
  const run = async expression => {
    const reply = await call('Runtime.evaluate', { expression, returnByValue: true, awaitPromise: true })
    if (reply.result?.exceptionDetails) throw new Error(JSON.stringify(reply.result.exceptionDetails))
    return reply.result.result.value
  }
  return { call, run, close: () => socket.close() }
}

let failed = false
try {
  const { run: ui } = await connect(await until('island UI', async () => (await targets()).find(t => t.url.startsWith('https://ui.'))))
  const errors = () => ui('window.uiErrors.length')
  await until('island UI ready', () => ui(`document.readyState === 'complete' && state.tabs.length === 1`))
  await ui(`window.uiErrors = []; addEventListener('error', e => uiErrors.push(e.message)); 0`)
  const find = path => `state.tabs.find(t => t.url.endsWith('${path}'))`
  const shown = path => ui(`state.active === ${find(path)}?.id`)
  const open = async path => { spawn(exe, [base + path], { env, stdio: 'inherit' }); await until(`${path} shown`, () => shown(path)); await until(path, () => alive(path)) }
  const page = async path => connect((await targets()).find(t => t.url === base + path))

  await until('first page', () => alive('/plain'))
  await until('its title', () => ui(`${find('/plain')}?.title === 'title of /plain'`))
  await open('/typed')
  const typed = await page('/typed')
  await until('typed', async () => {
    await typed.run(`box.focus()`)
    await typed.call('Input.insertText', { text: 'draft' })
    return typed.run(`box.value.includes('draft')`)
  })
  typed.close()
  await open('/frame')
  const frame = await page('/frame')
  const at = await until('frame placed', () => frame.run(`(() => { const r = document.querySelector('iframe').getBoundingClientRect(); return { x: r.x + 40, y: r.y + 40 } })()`))
  // A click before the frame can take one is lost.
  await until('frame in use', async () => {
    for (const type of ['mousePressed', 'mouseReleased']) await frame.call('Input.dispatchMouseEvent', { type, ...at, button: 'left', clickCount: 1 })
    return frame.run(`document.activeElement.tagName === 'IFRAME'`)
  })
  frame.close()
  await open('/front')

  const order = await ui(`state.tabs.map(t => t.id).join()`)
  await until('the unused page closes', async () => !(await alive('/plain')))
  await wait(6000)
  assert.deepEqual([await alive('/typed'), await alive('/frame'), await alive('/front')], [true, true, true])
  assert.equal(await ui(`state.tabs.map(t => t.id).join()`), order)
  assert.equal(await ui(`${find('/plain')}.title`), 'title of /plain')
  assert.equal(loads['/plain'], 1)
  console.log('ok  an unused page closes and its tab stays; typed-in pages and the one on screen are kept')

  // Asking twice must not make two.
  await ui(`send({ t: 'select', id: ${find('/plain')}.id }); send({ t: 'select', id: ${find('/plain')}.id })`)
  await until('shown again', () => shown('/plain'))
  await until('loaded again', async () => loads['/plain'] === 2 && await alive('/plain'))
  assert.equal(await ui(`state.tabs.map(t => t.id).join()`), order)
  await wait(500)
  assert.equal((await targets()).filter(t => t.url === base + '/plain').length, 1)
  console.log('ok  showing it loads it again in the same place, once')

  await until('the tab left behind closes', async () => !(await alive('/front')))
  await ui(`send({ t: 'minimize' })`)
  await wait(7000)
  assert.ok(await alive('/plain'), 'the active tab must survive a minimized window')
  await open('/extra')
  await ui(`send({ t: 'close', id: ${find('/plain')}.id })`)
  await ui(`send({ t: 'close', id: ${find('/typed')}.id })`)
  await ui(`send({ t: 'close', id: ${find('/frame')}.id })`)
  await until('one closed, one shown', async () => await ui(`state.tabs.length === 2`) && !(await alive('/front')))
  await ui(`send({ t: 'close', id: state.active })`)
  await until('closing lands on the closed page', () => shown('/front'))
  await until('and loads it', () => alive('/front'))
  assert.equal(await errors(), 0)
  console.log('ok  a minimized window keeps its page; closing the tab beside a closed page reopens it')

  await ui(`send({ t: 'close-window' })`)
  await until('clean exit', () => child.exitCode === 0)
  console.log('ok  closes cleanly')
} catch (e) {
  failed = true
  console.error('FAILED', e)
} finally {
  if (child.exitCode === null) child.kill()
  server.closeAllConnections()
  server.close()
  await until('profile released', () => { rmSync(profile, { recursive: true, force: true }); return true })
}
process.exit(failed ? 1 : 0)
