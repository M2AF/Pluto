// End-to-end test of tab sleeping: idle hidden tabs stop, busy ones do not,
// and everything wakes as it was left.
//   cargo build && node e2e/sleep.mjs
// Every page calls home a few times a second, so a sleeping page is one the
// server stops hearing from. Only the island UI is debugged: a debugger
// attached to a page could keep it awake.
import assert from 'node:assert/strict'
import { spawn } from 'node:child_process'
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs'
import { createServer } from 'node:http'
import { createServer as tcp } from 'node:net'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { fileURLToPath } from 'node:url'

const exe = process.argv[2] ?? fileURLToPath(new URL('../target/debug/pluto.exe', import.meta.url))
const SLEEP_MS = 3000
const wait = ms => new Promise(r => setTimeout(r, ms))

const does = {
  '/plain': '',
  // Too quiet to hear, but the engine counts it (muted output it would not).
  '/audio': `const a = new AudioContext(), o = new OscillatorNode(a, { frequency: 30 }); o.connect(new GainNode(a, { gain: .002 })).connect(a.destination); o.start()`,
  '/download': `location.href = '/file'`,
  // Allowed the microphone (below) and saying nothing, as in a muted call.
  '/mic': `navigator.mediaDevices.getUserMedia({ audio: true }).then(s => { window.s = s; ready = 1 })`,
}
const beats = {} // path -> { at, n, load, ready }
const server = createServer((req, res) => {
  const url = new URL(req.url, 'http://x')
  if (url.pathname === '/beat') {
    const q = Object.fromEntries(url.searchParams)
    beats[q.p] = { at: Date.now(), n: +q.n, load: q.load, ready: q.ready === '1' }
    return res.end()
  }
  if (url.pathname === '/file') {
    // A download that never finishes on its own.
    res.writeHead(200, { 'content-type': 'application/octet-stream', 'content-disposition': 'attachment; filename="pluto-e2e.bin"', 'content-length': 1e6 })
    const drip = setInterval(() => res.write('x'.repeat(100)), 200)
    return res.on('close', () => clearInterval(drip))
  }
  res.writeHead(200, { 'content-type': 'text/html' })
  res.end(`<!doctype html><title>${url.pathname}</title><script>
    let n = 0, ready = 0; const load = Math.random()
    setInterval(() => fetch('/beat?p=' + location.pathname + '&n=' + ++n + '&load=' + load + '&ready=' + ready), 200)
    ${does[url.pathname] ?? ''}</script>`)
})
await new Promise(r => server.listen(0, '127.0.0.1', r))
const base = `http://localhost:${server.address().port}`
const mic = `http://mic.localhost:${server.address().port}`
const port = await new Promise(r => { const s = tcp().listen(0, () => { const p = s.address().port; s.close(() => r(p)) }) })

const profile = mkdtempSync(join(tmpdir(), 'pluto-sleep-'))
writeFileSync(join(profile, 'settings.json'), JSON.stringify({ sleepAfterMinutes: SLEEP_MS / 60000 }))
// As if the user had allowed it: the real prompt cannot be clicked from here.
const allowed = join(profile, 'WebView2', 'EBWebView', 'Default')
mkdirSync(allowed, { recursive: true })
writeFileSync(join(allowed, 'Preferences'), JSON.stringify({ profile: { content_settings: { exceptions: { media_stream_mic: { [`${mic},*`]: { setting: 1 } } } } } }))
const env = {
  ...process.env,
  PLUTO_DATA: profile,
  WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS: `--remote-debugging-port=${port} --autoplay-policy=no-user-gesture-required --use-fake-device-for-media-stream`,
}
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
// Throttled hidden pages still call at least once a second.
const awake = path => Date.now() - (beats[path]?.at ?? 0) < 1800
const asleep = path => beats[path] && Date.now() - beats[path].at > 2500

let failed = false
try {
  const target = await until('island UI', async () =>
    (await (await fetch(`http://127.0.0.1:${port}/json/list`)).json()).find(t => t.url.startsWith('https://ui.')))
  const socket = new WebSocket(target.webSocketDebuggerUrl)
  await new Promise((r, e) => { socket.onopen = r; socket.onerror = e })
  const waiting = new Map()
  let id = 0
  socket.onmessage = m => { const d = JSON.parse(m.data); waiting.get(d.id)?.(d) }
  const ui = async expression => {
    const reply = await new Promise(r => { waiting.set(++id, r); socket.send(JSON.stringify({ id, method: 'Runtime.evaluate', params: { expression, returnByValue: true } })) })
    if (reply.result?.exceptionDetails) throw new Error(JSON.stringify(reply.result.exceptionDetails))
    return reply.result.result.value
  }
  const select = path => ui(`send({ t: 'select', id: state.tabs.find(t => t.url.endsWith('${path}')).id })`)
  const outside = path => spawn(exe, [(path === '/mic' ? mic : base) + path], { env, stdio: 'inherit' })

  await until('first page', () => awake('/plain'))
  for (const path of ['/audio', '/download', '/mic', '/front']) {
    outside(path)
    await until(path, () => awake(path))
    if (path === '/mic') await until('microphone on', () => beats[path].ready)
  }
  await until('the idle tab sleeps', () => asleep('/plain'))
  const { n, load } = beats['/plain']
  await wait(SLEEP_MS * 2 + 2500)
  const report = Object.fromEntries(Object.keys(beats).map(p => [p, awake(p) ? 'awake' : 'asleep']))
  console.log('   ', report)
  assert.deepEqual(report, { '/plain': 'asleep', '/audio': 'awake', '/download': 'awake', '/mic': 'awake', '/front': 'awake' })
  console.log('ok  idle tab sleeps; sound, a download, a microphone and the tab on screen do not')

  await select('/plain')
  await until('wakes when shown', () => awake('/plain'))
  assert.equal(beats['/plain'].load, load, 'waking must not reload the page')
  assert.ok(beats['/plain'].n > n)
  await until('the tab left behind sleeps', () => asleep('/front'))
  console.log('ok  showing it wakes it as it was; the tab left behind sleeps instead')

  await ui(`send({ t: 'minimize' })`)
  await until('minimized page sleeps', () => asleep('/plain'))
  outside('/back')
  await until('window comes back', () => awake('/back'))
  await select('/plain')
  await until('page wakes', () => awake('/plain'))
  assert.equal(beats['/plain'].load, load)
  assert.equal(await until('islands draw again', () => ui(`document.visibilityState`)), 'visible')
  console.log('ok  a minimized window sleeps and comes back')

  await ui(`send({ t: 'close-window' })`)
  await until('clean exit with sleeping tabs', () => child.exitCode === 0)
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
