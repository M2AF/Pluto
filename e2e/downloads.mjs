// End-to-end test of the Downloads button: progress, cancelling, failures, and
// a download outliving its tab. Files go to a throwaway folder.
//   cargo build && node e2e/downloads.mjs
// Talks to the island UI directly: Playwright takes downloads over for itself.
import assert from 'node:assert/strict'
import { spawn } from 'node:child_process'
import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs'
import { createServer } from 'node:http'
import { createServer as tcp } from 'node:net'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { fileURLToPath } from 'node:url'

const exe = process.argv[2] ?? fileURLToPath(new URL('../target/debug/pluto.exe', import.meta.url))
const slow = new Map() // path -> response still open
const server = createServer((req, res) => {
  const name = req.url.slice(1)
  if (!name.includes('.')) {
    res.writeHead(200, { 'content-type': 'text/html' })
    return res.end(`<!doctype html><title>${req.url}</title><h1>${req.url}</h1>`)
  }
  const head = { 'content-type': 'application/octet-stream', 'content-disposition': `attachment; filename="${name}"`, 'content-length': 2_000_000 }
  if (name.startsWith('unknown')) delete head['content-length']
  res.writeHead(200, head)
  // The engine resumes a broken download by itself; let that fail too.
  if (name === 'lost.bin' && slow.has(name)) return req.socket.destroy()
  if (!/^(slow|unknown|lost|kept)/.test(name)) return res.end(Buffer.alloc(2_000_000, name.endsWith('.exe') ? 'MZ' : 'x'))
  res.write(Buffer.alloc(500_000, 'x'))
  slow.set(name, res)
})
await new Promise(r => server.listen(0, '127.0.0.1', r))
const base = `http://localhost:${server.address().port}`
const port = await new Promise(r => { const s = tcp().listen(0, () => { const p = s.address().port; s.close(() => r(p)) }) })

const profile = mkdtempSync(join(tmpdir(), 'pluto-down-'))
const folder = join(profile, 'files')
const defaults = join(profile, 'WebView2', 'EBWebView', 'Default')
mkdirSync(folder)
mkdirSync(defaults, { recursive: true })
writeFileSync(join(defaults, 'Preferences'), JSON.stringify({ download: { default_directory: folder } }))
const child = spawn(exe, [`${base}/page`], {
  env: { ...process.env, PLUTO_DATA: profile, WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS: `--remote-debugging-port=${port}` },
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

let failed = false
try {
  const target = await until('island UI', async () =>
    (await (await fetch(`http://127.0.0.1:${port}/json/list`)).json()).find(t => t.url.startsWith('https://ui.')))
  const socket = new WebSocket(target.webSocketDebuggerUrl)
  await new Promise((r, e) => { socket.onopen = r; socket.onerror = e })
  const waiting = new Map()
  const errors = []
  let id = 0
  socket.onmessage = m => {
    const d = JSON.parse(m.data)
    if (d.method === 'Runtime.exceptionThrown') errors.push(d.params.exceptionDetails)
    waiting.get(d.id)?.(d)
  }
  const call = (method, params = {}) => new Promise(r => { waiting.set(++id, r); socket.send(JSON.stringify({ id, method, params })) })
  await call('Runtime.enable')
  const ui = {
    async evaluate(fn, arg) {
      const { result } = await call('Runtime.evaluate', { expression: `(${fn})(${JSON.stringify(arg)})`, returnByValue: true })
      if (result.exceptionDetails) throw new Error(JSON.stringify(result.exceptionDetails))
      return result.result.value
    },
  }
  await until('first page', () => ui.evaluate(() => active()?.title === '/page'))
  const get = name => ui.evaluate(text => send({ t: 'navigate', text }), `${base}/${name}`)
  const item = name => ui.evaluate(n => downloads.find(d => d.name === n), name)
  const is = (name, state) => until(`${name} ${state}`, async () => { const d = await item(name); return d?.state === state && d })
  const badge = () => ui.evaluate(() => { const b = document.getElementById('down-count'); return b.hidden ? '' : b.textContent })
  const press = (name, label) => ui.evaluate(([n, l]) => [...document.querySelectorAll('#down-list li')].find(li => li.textContent.includes(n)).querySelector(`[aria-label="${l}"]`).click(), [name, label])

  await get('slow.bin')
  const running = await until('progress', async () => { const d = await item('slow.bin'); return d?.received >= 400_000 && d })
  assert.equal(running.state, 'running')
  assert.equal(running.total, 2_000_000)
  assert.equal(await ui.evaluate(() => openPanel), 'down')
  assert.equal(await badge(), '1')
  await until('list closes again', () => ui.evaluate(() => openPanel === null), 6000)
  slow.get('slow.bin').end(Buffer.alloc(1_500_000, 'x'))
  await is('slow.bin', 'done')
  assert.equal(await badge(), '✓')
  const file = join(folder, 'slow.bin')
  assert.equal(readFileSync(file).length, 2_000_000)
  console.log('ok  a download is shown with progress, and saved')

  await ui.evaluate(() => setPanel('down'))
  assert.equal(await badge(), '')
  rmSync(file)
  await ui.evaluate(() => send({ t: 'open-download', id: downloads[0].id }))
  await is('slow.bin', 'gone')
  await get('slow2.bin')
  await is('slow2.bin', 'running')
  await press('slow2.bin', 'Cancel')
  assert.equal((await is('slow2.bin', 'failed')).note, 'Cancelled')
  await get('unknown.bin')
  assert.equal((await is('unknown.bin', 'running')).total, 0)
  slow.get('unknown.bin').end()
  await is('unknown.bin', 'done')
  await get('lost.bin')
  await is('lost.bin', 'running')
  slow.get('lost.bin').destroy()
  assert.equal((await is('lost.bin', 'failed')).note, 'The connection was lost')
  assert.equal(await ui.evaluate(() => downloads.filter(d => d.name === 'lost.bin').length), 1, 'the engine\'s own retry is the same download')
  console.log('ok  deleted, cancelled, sizeless and broken downloads are told apart')

  await get('program.exe')
  await is('program.exe', 'held')
  assert.equal(await badge(), '!')
  assert.ok(await ui.evaluate(() => [...document.querySelectorAll('#down-list button')].some(b => b.textContent === 'Review')))
  await press('program.exe', 'Cancel')
  await is('program.exe', 'failed')
  console.log('ok  a program the engine has doubts about waits for an answer')

  await ui.evaluate(() => send({ t: 'new' }))
  await until('second tab', () => ui.evaluate(() => state.tabs.length === 2 && active().url === ''))
  await get('kept.bin')
  await is('kept.bin', 'running')
  await ui.evaluate(() => send({ t: 'close', id: state.active }))
  await until('one tab', () => ui.evaluate(() => state.tabs.length === 1))
  await new Promise(r => setTimeout(r, 500))
  slow.get('kept.bin').end(Buffer.alloc(1_500_000, 'x'))
  assert.equal((await is('kept.bin', 'done')).received, 2_000_000)
  await until('its webview is gone', async () => {
    const all = await (await fetch(`http://127.0.0.1:${port}/json/list`)).json()
    return !all.some(t => t.url === 'about:blank')
  })
  console.log('ok  a download outlives its tab')

  if (process.env.SHOT) {
    await get('slow-holiday-video-with-a-very-long-name-2026.mp4')
    await until('three', () => ui.evaluate(() => downloads.some(d => d.state === 'running')))
    await ui.evaluate(() => { document.body.style.background = '#223'; inside = true; setPanel(null); setPanel('down') })
    for (const [n, w] of [['wide', 1100], ['min', 545]]) {
      await call('Emulation.setDeviceMetricsOverride', { width: w, height: 520, deviceScaleFactor: 1, mobile: false })
      await new Promise(r => setTimeout(r, 500))
      writeFileSync(`${process.env.SHOT}/d-${n}.png`, Buffer.from((await call('Page.captureScreenshot')).result.data, 'base64'))
    }
  }
  await ui.evaluate(() => send({ t: 'clear-downloads' }))
  await until('cleared', () => ui.evaluate(() => downloads.every(d => d.state === 'running')))
  console.log('ok  the list can be cleared')

  assert.deepEqual(errors, [])
  await ui.evaluate(() => send({ t: 'close-window' }))
  await until('clean exit', () => child.exitCode === 0)
  console.log('ok  closes cleanly')
} catch (e) {
  failed = true
  console.error('FAILED', e)
} finally {
  if (child.exitCode === null) child.kill()
  server.closeAllConnections()
  server.close()
  // WebView2's own processes let go of the profile a moment after Pluto exits.
  await until('profile released', () => { rmSync(profile, { recursive: true, force: true }); return true })
}
process.exit(failed ? 1 : 0)
