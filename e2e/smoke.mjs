// End-to-end smoke test of the real executable: Magic Guard blocking and its
// switches, tabs, popups, address input and UI isolation.
//   cargo build && node e2e/smoke.mjs
// Uses playwright-core (npm install) over a debug port, a
// throwaway profile, and a local page; the blocked hosts are never contacted.
import assert from 'node:assert/strict'
import { spawn } from 'node:child_process'
import { mkdtempSync, rmSync } from 'node:fs'
import { createServer } from 'node:http'
import { createServer as tcp } from 'node:net'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { fileURLToPath } from 'node:url'
import { chromium } from 'playwright-core'

const exe = process.argv[2] ?? fileURLToPath(new URL('../target/debug/pluto.exe', import.meta.url))
const AD = 'https://securepubads.g.doubleclick.net/tag/js/gpt.js'
const FRAME_AD = 'https://googleads.g.doubleclick.net/pagead/ads?client=x'

const page = title => `<!doctype html><title>${title}</title><h1>${title}</h1>
<script>window.log=[]</script>
<script src="/ok.js" onload="log.push('ok')"></script>
<script src="${AD}" onload="log.push('ad-ran')" onerror="log.push('ad-blocked')"></script>
<iframe src="${FRAME_AD}"></iframe>
<iframe src="/inner"></iframe>
<a id="pop" href="/popup" target="_blank">open</a>
<button id="opener" onclick="window.w=window.open('/popup?opener')">opener</button>`
const server = createServer((req, res) => {
  const js = req.url === '/ok.js'
  res.writeHead(200, { 'content-type': js ? 'text/javascript' : 'text/html' })
  res.end(js ? '' : req.url === '/inner' ? '<p>inner frame</p>' : page(req.url))
})
await new Promise(r => server.listen(0, '127.0.0.1', r))
// A dotted name, so Magic Guard has a real site host; it resolves to loopback.
const base = `http://site.localtest.localhost:${server.address().port}`
const port = await new Promise(r => { const s = tcp().listen(0, () => { const p = s.address().port; s.close(() => r(p)) }) })

const profile = mkdtempSync(join(tmpdir(), 'pluto-e2e-'))
const child = spawn(exe, [`${base}/one`], {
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
  const browser = await until('debug port', () => chromium.connectOverCDP(`http://127.0.0.1:${port}`))
  const pages = () => browser.contexts().flatMap(c => c.pages())
  // Playwright does not notice webviews created after it connected, so look
  // for pages through a fresh connection.
  const find = async path => {
    const fresh = await chromium.connectOverCDP(`http://127.0.0.1:${port}`)
    return fresh.contexts().flatMap(c => c.pages()).find(p => p.url() === base + path)
  }
  const ui = await until('island UI', () => pages().find(p => p.url().startsWith('https://ui.')))
  const uiErrors = []
  ui.on('pageerror', e => uiErrors.push(e.message))
  const one = await until('first page', () => find('/one'))
  const click = id => ui.evaluate(id => document.getElementById(id).click(), id)
  const guard = () => ui.evaluate(() => ({ ...state.guard }))
  const typed = async t => {
    await click('site')
    await ui.evaluate(t => { document.getElementById('url').value = t; document.getElementById('address').requestSubmit() }, t)
  }
  const log = p => p.evaluate(() => window.log)

  await until('lists loaded', async () => (await guard()).status === 'ready')
  await one.reload()
  await until('two blocks counted', async () => (await guard()).page === 2)
  assert.deepEqual((await log(one)).sort(), ['ad-blocked', 'ok'])
  const texts = await Promise.all(one.frames().slice(1).map(f => f.evaluate(() => document.body?.innerText ?? '')))
  assert.ok(texts.some(t => t.includes('inner frame')), 'ordinary frames must load')
  console.log('ok  ad script and ad frame blocked, ordinary script and frame loaded')

  await until('dotted host', async () => (await guard()).hostname === 'site.localtest.localhost')
  await ui.evaluate(() => { const c = document.getElementById('guard-site'); c.checked = false; c.dispatchEvent(new Event('change')) })
  await until('site exception', async () => !(await guard()).siteEnabled)
  // Abort at the debugger so the allowed request still never leaves the machine.
  const asked = []
  await one.context().route(/doubleclick\.net/, r => { asked.push(r.request().url()); return r.abort() })
  await one.reload()
  await until('allowed after exception', async () => asked.includes(AD))
  assert.equal((await guard()).page, 0)
  console.log('ok  site exception lets requests through and counts nothing')
  await one.context().unroute(/doubleclick\.net/)
  await ui.evaluate(() => { const c = document.getElementById('guard-site'); c.checked = true; c.dispatchEvent(new Event('change')) })
  await until('protected again', async () => (await guard()).siteEnabled)
  await one.reload()
  await until('blocking again', async () => (await guard()).page === 2)
  assert.ok((await guard()).tab > 2, 'the tab counter outlives page loads')
  console.log('ok  protection resumes; page count resets, tab count accumulates')

  await one.click('#pop')
  await until('popup tab', () => find('/popup'))
  await until('two tabs, new one active', () => ui.evaluate(() => state.tabs.length === 2 && active().url.endsWith('/popup')))
  await click('back') // no history: must be harmless
  await ui.evaluate(() => send({ t: 'close', id: state.active }))
  await until('back to one tab', () => ui.evaluate(() => state.tabs.length === 1 && active().url.endsWith('/one')))
  await one.click('#opener')
  const pop = await until('opener popup', () => find('/popup?opener'))
  assert.equal(await pop.evaluate(() => !!window.opener), true)
  await pop.evaluate(() => window.close())
  await until('window.close() closes its tab', () => ui.evaluate(() => state.tabs.length === 1))
  await one.evaluate(() => new Promise(r => setTimeout(() => { window.open('/sneaky'); r() }, 6000)))
  assert.equal(await ui.evaluate(() => state.tabs.length), 1)
  console.log('ok  popups open as tabs with an opener; unprompted popups are blocked')

  await click('new')
  await until('new tab edits the address', () => ui.evaluate(() => state.tabs.length === 2 && editing && !active().url && active().title === 'New tab' && !active().loading))
  await typed(`${base}/two`)
  const two = await until('typed address loads', () => find('/two'))
  await until('title and history arrive', () => ui.evaluate(() => (active().title === '/two' && active().canBack) || Promise.reject(new Error(JSON.stringify(active())))))
  await click('back')
  await until('back to the start page', () => ui.evaluate(() => !active().url && active().canForward))
  await ui.evaluate(() => { inside = false; stopEditing(); hideSoon(0) })
  await until('islands hide on the start page', () => ui.evaluate(() => !root.classList.contains('shown')))
  await click('fwd')
  await until('forward', () => ui.evaluate(() => active().url.endsWith('/two')))
  await until('recents', async () => {
    await click('site')
    return ui.evaluate(() => recents.some(r => r.url.endsWith('/two')))
  })
  console.log('ok  new tab, address, back, forward and recent sites')

  assert.equal(await two.evaluate(() => typeof window.chrome?.webview?.postMessage), 'function')
  await two.evaluate(() => window.chrome.webview.postMessage({ t: 'close-window' }))
  await new Promise(r => setTimeout(r, 300))
  assert.equal(child.exitCode, null, 'pages must not be able to drive the browser')
  await two.goto('https://ui.pluto.invalid/').catch(() => {})
  const html = await until('error page settles', () => two.evaluate(() => document.readyState === 'complete' && document.documentElement.outerHTML))
  assert.ok(!html.includes('data-glass'), 'pages must not load the island UI')
  console.log('ok  pages cannot message the host or load its UI')

  assert.deepEqual(uiErrors, [])
  await click('close')
  await until('clean exit', () => child.exitCode === 0)
  console.log('ok  closes cleanly')
} catch (e) {
  failed = true
  console.error('FAILED', e)
} finally {
  if (child.exitCode === null) child.kill()
  server.close()
  // WebView2's own processes let go of the profile a moment after Pluto exits.
  await until('profile released', () => { rmSync(profile, { recursive: true, force: true }); return true })
}
process.exit(failed ? 1 : 0)
