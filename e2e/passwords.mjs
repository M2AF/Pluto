// End-to-end test of the password manager and the single-instance hand-off,
// on the real executable with a throwaway profile and local pages.
//   cargo build && node e2e/passwords.mjs
// Not covered, because they wait for a person: Windows Hello (copy and show),
// the import file picker, and the choice in Windows Settings.
// Set SHOTS to a folder to keep pictures of the panel.
import assert from 'node:assert/strict'
import { execFile, spawn } from 'node:child_process'
import { existsSync, mkdtempSync, readFileSync, rmSync } from 'node:fs'
import { createServer } from 'node:http'
import { createServer as tcp } from 'node:net'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { fileURLToPath } from 'node:url'
import { promisify } from 'node:util'
import { chromium } from 'playwright-core'

const exe = process.argv[2] ?? fileURLToPath(new URL('../target/debug/pluto.exe', import.meta.url))
const FORM = `<form method="post" action="/enter"><input name="user" autocomplete="username">
<input name="pass" type="password"><button>Sign in</button></form>`
const PAGES = {
  '/login': FORM,
  '/home': '<h1>Welcome</h1>',
  // Signs in without loading a page, inside a shadow root.
  '/app': `<div id="host"></div><script>
    const root = host.attachShadow({ mode: 'open' })
    root.innerHTML = '<input id="u" type="email"><input id="p" type="password"><button id="b">Go</button>'
    root.getElementById('b').onclick = () => setTimeout(() => { root.innerHTML = 'in' }, 200)</script>`,
}
const server = createServer((req, res) => {
  if (req.method === 'POST') {
    let body = ''
    req.on('data', d => { body += d }).on('end', () => {
      res.writeHead(303, { location: body.includes('wrong') ? '/login?failed' : '/home' }).end()
    })
    return
  }
  res.writeHead(200, { 'content-type': 'text/html' })
  res.end(`<!doctype html><title>${req.url}</title>${PAGES[req.url.split('?')[0]] ?? req.url}`)
})
await new Promise(r => server.listen(0, '127.0.0.1', r))
const base = `http://site.localtest.localhost:${server.address().port}`
const other = `http://other.localtest.localhost:${server.address().port}`
const port = await new Promise(r => { const s = tcp().listen(0, () => { const p = s.address().port; s.close(() => r(p)) }) })
const profile = mkdtempSync(join(tmpdir(), 'pluto-e2e-'))
const launch = url => spawn(exe, [url], {
  env: { ...process.env, PLUTO_DATA: profile, WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS: `--remote-debugging-port=${port}` },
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

const child = launch(`${base}/login`)
let failed = false
try {
  const browser = await until('debug port', () => chromium.connectOverCDP(`http://127.0.0.1:${port}`))
  const pages = () => browser.contexts().flatMap(c => c.pages())
  const ui = await until('island UI', () => pages().find(p => p.url().startsWith('https://ui.')))
  const page = await until('login page', () => pages().find(p => p.url() === `${base}/login`))
  const uiErrors = []
  ui.on('pageerror', e => uiErrors.push(e.message))
  await until('UI state', () => ui.evaluate(() => state.tabs.length === 1))
  const vault = join(profile, 'passwords.dat')
  // Everything the interface is ever told, to prove no password is among it.
  await ui.evaluate(() => { window.heard = []; chrome.webview.addEventListener('message', e => heard.push(JSON.stringify(e.data))) })
  const offer = () => ui.evaluate(() => state.logins.offer)
  const saved = () => ui.evaluate(() => logins)
  const press = id => ui.evaluate(id => document.getElementById(id).click(), id)
  const shot = async name => { if (process.env.SHOTS) { await sleep(350); await ui.screenshot({ path: join(process.env.SHOTS, `${name}.png`) }) } }
  const signIn = async (user, pass) => {
    await page.goto(`${base}/login`)
    await page.fill('[name=user]', user)
    await page.fill('[name=pass]', pass)
    await page.click('button')
  }

  await signIn('ada', 'wrong-one')
  await until('rejected', () => page.url().endsWith('?failed'))
  await sleep(1300)
  assert.equal(await offer(), null)
  assert.ok(!existsSync(vault))
  console.log('ok  a rejected login is not offered')

  await signIn('ada', 'first-Secret-1')
  assert.deepEqual(await until('offer', offer), { site: base, username: 'ada', update: false })
  await until('panel opens', () => ui.evaluate(() => openPanel === 'keys'))
  await shot('offer')
  await ui.evaluate(() => document.getElementById('offer').requestSubmit())
  await until('saved', async () => (await saved()).length === 1)
  const raw = readFileSync(vault).toString('latin1')
  assert.ok(!raw.includes('first-Secret-1') && !raw.includes('ada'))
  console.log('ok  a login that worked is offered, saved and encrypted')

  await page.goto(`${base}/login`)
  await until('known here', () => ui.evaluate(() => state.logins.here.length === 1 && openPanel === null))
  await page.click('[name=user]')
  await until('panel opens for the login box', () => ui.evaluate(() => openPanel === 'keys'))
  await shot('fill')
  await page.evaluate(() => { window.events = 0; document.addEventListener('input', () => events++) })
  await ui.evaluate(() => document.querySelector('#here-list button').click())
  await until('filled', () => page.evaluate(() => document.querySelector('[name=pass]').value === 'first-Secret-1'))
  assert.equal(await page.inputValue('[name=user]'), 'ada')
  assert.equal(await page.evaluate(() => events), 2)
  await page.click('button')
  await until('home', () => page.url().endsWith('/home'))
  await sleep(1300)
  assert.equal(await offer(), null)
  console.log('ok  picking a login fills the page; a known login is not offered again')

  await signIn('ada', 'second-Secret-2')
  assert.equal((await until('update offer', offer)).update, true)
  await ui.evaluate(() => document.getElementById('offer').requestSubmit())
  await until('offer answered', async () => !(await offer()))
  assert.equal((await saved()).length, 1)
  await page.goto(`${base}/login`)
  const id = (await saved())[0].id
  await ui.evaluate(id => send({ t: 'fill', id }), id)
  await until('new password', () => page.evaluate(() => document.querySelector('[name=pass]').value === 'second-Secret-2'))
  console.log('ok  a changed password updates the saved login')

  await page.goto(`${other}/login`)
  await until('on the other site', () => ui.evaluate(o => active().url.startsWith(o), other))
  assert.equal(await ui.evaluate(() => state.logins.here.length), 0)
  await ui.evaluate(id => send({ t: 'fill', id }), id)
  await sleep(500)
  assert.equal(await page.inputValue('[name=pass]'), '')
  console.log('ok  another site is never filled, even when asked to')

  await page.evaluate(id => {
    window.got = []
    chrome.webview.addEventListener('message', e => got.push(e.data))
    for (const t of ['logins', 'reveal', 'copy', 'fill', 'delete-login', 'be-default', 'close-window']) chrome.webview.postMessage({ t, id })
    chrome.webview.postMessage({ t: 'login', username: 'x', password: 'y'.repeat(20000) })
    chrome.webview.postMessage({ t: 'settled' })
  }, id)
  await sleep(500)
  assert.deepEqual(await page.evaluate(() => got), [])
  assert.equal(await offer(), null)
  assert.equal((await saved()).length, 1)
  assert.equal(child.exitCode, null)
  console.log('ok  pages get no answers and cannot give orders')

  await page.goto(`${other}/app`)
  await page.fill('#u', 'bo@x.y')
  await page.fill('#p', 'third-Secret-3')
  await page.click('#b')
  assert.deepEqual(await until('offer without a page load', offer), { site: other, username: 'bo@x.y', update: false })
  await press('offer-never')
  await until('answered', async () => !(await offer()))
  await page.goto(`${other}/app`)
  await page.fill('#p', 'third-Secret-3')
  await page.click('#b')
  await sleep(1500)
  assert.equal(await offer(), null)
  assert.equal((await saved()).length, 1)
  console.log('ok  script-driven logins are noticed; "Never here" is remembered')

  await ui.evaluate(() => { setPanel('keys'); document.getElementById('show-add').click() })
  await press('generate')
  const made = await ui.evaluate(() => document.getElementById('add-password').value)
  assert.ok(made.length === 20 && /[a-z]/.test(made) && /[A-Z]/.test(made) && /\d/.test(made))
  await ui.evaluate(() => { document.getElementById('add-site').value = 'example.com'; document.getElementById('add-name').value = 'cy' })
  await shot('add')
  await ui.evaluate(() => document.getElementById('add').requestSubmit())
  await until('added', async () => (await saved()).some(l => l.site === 'https://example.com' && l.username === 'cy'))
  await shot('list')
  await press('show-import')
  await shot('import')
  await ui.evaluate(() => setPanel('tabs'))
  // Offered only while something else is the default browser.
  const { stdout } = await promisify(execFile)('reg', ['query', 'HKCU\\Software\\Microsoft\\Windows\\Shell\\Associations\\UrlAssociations\\https\\UserChoice', '/v', 'ProgId']).catch(() => ({ stdout: '' }))
  const isDefault = stdout.includes('PlutoHTML')
  await until('default browser button', () => ui.evaluate(on => document.getElementById('be-default').hidden === on, isDefault))
  await shot('tabs')
  console.log('ok  adding by hand, with a generated password')

  const second = launch(`${base}/home?second`)
  await until('second copy leaves', () => second.exitCode === 0)
  await until('its link opens here', () => ui.evaluate(() => state.tabs.length === 2 && active().url.endsWith('/home?second')))
  console.log('ok  a link opened from another program lands in the running window')

  const heard = await ui.evaluate(() => heard.join('\n'))
  for (const secret of ['first-Secret-1', 'second-Secret-2', 'third-Secret-3']) assert.ok(!heard.includes(secret))
  assert.deepEqual(uiErrors, [])
  await press('close')
  await until('clean exit', () => child.exitCode === 0)
  console.log('ok  the interface was never sent a password; closes cleanly')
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
