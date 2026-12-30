'use strict'
// The island UI. The Rust host owns all browser state; this file draws it,
// decides when islands are visible, and reports where the glass is.
// Page titles and addresses are untrusted: always textContent, never innerHTML.

const $ = id => document.getElementById(id)
const root = document.documentElement
const send = msg => window.chrome.webview.postMessage(msg)

let state = { tabs: [], active: 0, guard: {}, logins: { here: [], offer: null }, maximized: false, fullscreen: false }
let recents = []
let openPanel = null
let editing = false
let inside = false
let hideTimer = 0
let hoverTimer = 0
let choice = -1
let options = []
let logins = []
let loginsError = null
let secrets = new Map() // shown passwords by login id; emptied when the panel closes
let copied = 0
let lastOffer = ''
let extensions = []
let others = null // extensions in other browsers; null until asked for
let lastStore = ''
let extNote = ''
let adding = '' // the extension being copied from another browser

const active = () => state.tabs.find(t => t.id === state.active)
const hostOf = url => {
  try {
    const { protocol, host } = new URL(url)
    if (protocol === 'chrome-extension:') return extensions.find(e => e.id === host)?.name ?? 'Extension'
    return host.replace(/^www\./, '')
  } catch { return '' }
}

function icon(name) {
  const svg = document.createElementNS('http://www.w3.org/2000/svg', 'svg')
  const use = document.createElementNS('http://www.w3.org/2000/svg', 'use')
  use.setAttribute('href', `#i-${name}`)
  svg.append(use)
  return svg
}
function siteIcon(tab) {
  if (tab?.loading) return Object.assign(document.createElement('span'), { className: 'spin' })
  if (tab?.favicon) return Object.assign(new Image(), { src: tab.favicon, alt: '' })
  return icon(tab && !tab.url ? 'plus' : 'globe')
}

// ── Visibility ──────────────────────────────────────────────────────────
const pinned = () => inside || editing || openPanel
function show() {
  clearTimeout(hideTimer)
  if (state.fullscreen === 'page') return
  root.classList.add('shown')
  drawAgentCard()
  trackGlass()
}
function hideSoon(delay = 550) {
  clearTimeout(hideTimer)
  hideTimer = setTimeout(() => {
    if (pinned()) return
    root.classList.remove('shown')
    drawAgentCard()
    trackGlass()
  }, delay)
}

const PANELS = { tabs: 'tabs-panel', guard: 'guard-panel', suggest: 'suggest-panel', keys: 'keys-panel', ext: 'ext-panel', down: 'down-panel', agent: 'agent-panel' }
function setPanel(name) {
  if (openPanel === name) return
  if (openPanel === 'keys') leaveKeys()
  openPanel = name
  if (name === 'tabs') send({ t: 'check-default' })
  if (name === 'keys') send({ t: 'logins' })
  if (name === 'ext') { extNote = ''; showOthers(false); send({ t: 'extensions' }) }
  for (const [key, id] of Object.entries(PANELS)) {
    $(id).classList.toggle('open', key === name)
    $({ tabs: 'tabs', guard: 'guard', suggest: 'url', keys: 'keys', ext: 'ext', down: 'down', agent: 'agent' }[key]).setAttribute('aria-expanded', String(key === name))
  }
  if (name === 'down') { finished = 0; send({ t: 'downloads' }) }
  if (name) { show(); placePanels() }
  drawAgentCard()
  drawCard()
  trackGlass()
}
function placePanels() {
  const a = $('address').getBoundingClientRect()
  Object.assign($('suggest-panel').style, { left: `${a.left}px`, width: `${a.width}px` })
  const t = $('tabs').getBoundingClientRect()
  $('tabs-panel').style.left = `${Math.max(10, Math.min(innerWidth - 350, t.left - 4))}px`
  for (const [name, width] of [['guard', 296], ['keys', 340], ['ext', 340], ['down', 340], ['agent', 296]]) {
    const b = $(name).getBoundingClientRect()
    $(PANELS[name]).style.left = `${Math.max(10, Math.min(innerWidth - width - 10, b.right + 4 - width))}px`
  }
}

// Hovering an island opens its dropdown; leaving both closes it.
for (const name of ['tabs', 'guard', 'keys', 'ext', 'down', 'agent']) {
  const button = $(name)
  const panel = $(PANELS[name])
  button.addEventListener('mouseenter', () => {
    clearTimeout(hoverTimer)
    if (!editing && !keysBusy()) hoverTimer = setTimeout(() => setPanel(name), openPanel ? 0 : 110)
  })
  button.addEventListener('click', () => { clearTimeout(hoverTimer); stopEditing(); setPanel(name) })
  button.addEventListener('mouseleave', closeSoon)
  panel.addEventListener('mouseenter', () => clearTimeout(hoverTimer))
  panel.addEventListener('mouseleave', closeSoon)
}
function closeSoon() {
  clearTimeout(hoverTimer)
  if (openPanel === 'suggest' || keysBusy()) return
  hoverTimer = setTimeout(() => { setPanel(null); if (!inside) hideSoon() }, 260)
}

// ── Address ─────────────────────────────────────────────────────────────
function startEditing() {
  editing = true
  send({ t: 'editing', on: true })
  root.classList.add('editing')
  show()
  drawAgentCard()
  drawCard()
  $('url').value = active()?.url ?? ''
  $('url').focus()
  $('url').select()
  send({ t: 'recents' })
  suggest('')
}
function stopEditing() {
  if (!editing) return
  editing = false
  send({ t: 'editing', on: false })
  root.classList.remove('editing')
  drawAgentCard()
  drawCard()
  $('url').blur()
  if (openPanel === 'suggest') setPanel(null)
  hideSoon()
}
function suggest(query) {
  const q = query.trim().toLowerCase()
  const match = e => !q || e.title.toLowerCase().includes(q) || e.url.toLowerCase().includes(q)
  const open = q ? state.tabs.filter(t => t.id !== state.active && t.url && match(t)).slice(0, 3) : []
  const seen = new Set(open.map(t => t.url))
  options = [
    ...open.map(t => ({ title: t.title, note: 'Switch to tab', tab: t.id, favicon: t.favicon })),
    ...recents.filter(r => match(r) && !seen.has(r.url)).slice(0, 7 - open.length)
      .map(r => ({ title: r.title || hostOf(r.url), note: hostOf(r.url), url: r.url })),
  ]
  choice = -1
  $('suggest-list').replaceChildren(...options.map((o, i) => {
    const li = document.createElement('li')
    li.className = 'row'
    li.id = `option-${i}`
    li.setAttribute('role', 'option')
    li.append(siteIcon({ url: 'x', favicon: o.favicon }), text(o.title, o.note))
    // mousedown: act before the input's blur closes the list.
    li.addEventListener('mousedown', e => { e.preventDefault(); accept(o) })
    return li
  }))
  $('clear-recents').hidden = !!q || !recents.length
  setPanel(options.length ? 'suggest' : null)
  trackGlass()
}
function accept(option) {
  if (option.tab) send({ t: 'select', id: option.tab })
  else send({ t: 'navigate', text: option.url })
  stopEditing()
}
function text(main, note) {
  const el = document.createElement('span')
  el.className = 'text'
  el.append(Object.assign(document.createElement('span'), { textContent: main }))
  if (note) el.append(Object.assign(document.createElement('small'), { textContent: note }))
  return el
}
$('site').addEventListener('click', startEditing)
$('url').addEventListener('input', () => suggest($('url').value))
$('url').addEventListener('blur', () => setTimeout(() => { if (document.activeElement !== $('url')) stopEditing() }))
$('url').addEventListener('keydown', e => {
  if (e.key === 'ArrowDown' || e.key === 'ArrowUp') {
    e.preventDefault()
    if (!options.length) return
    const n = options.length + 1 // one extra stop: back to what was typed
    choice = (choice + 1 + (e.key === 'ArrowDown' ? 1 : -1) + n) % n - 1
    ;[...$('suggest-list').children].forEach((li, i) => {
      li.classList.toggle('at', i === choice)
      li.setAttribute('aria-selected', String(i === choice))
    })
    $('url').setAttribute('aria-activedescendant', choice < 0 ? '' : `option-${choice}`)
  }
})
$('address').addEventListener('submit', e => {
  e.preventDefault()
  if (choice >= 0) return accept(options[choice])
  if ($('url').value.trim()) send({ t: 'navigate', text: $('url').value })
  stopEditing()
})
$('clear-recents').addEventListener('mousedown', e => {
  e.preventDefault()
  recents = []
  send({ t: 'clear-recents' })
  suggest('')
})
addEventListener('keydown', e => {
  if (e.key !== 'Escape') return
  stopEditing()
  setPanel(null)
  send({ t: 'focus-page' })
  if (!inside) hideSoon(150)
})

// ── Passwords ───────────────────────────────────────────────────────────
// Passwords themselves arrive only one at a time, after Windows Hello.
const VIEWS = ['keys-main', 'add', 'import']
const typingInKeys = () => $('keys-panel').contains(document.activeElement) && document.activeElement.tagName === 'INPUT'
/** Something here would be lost if the panel closed because the pointer left. */
const keysBusy = () => openPanel === 'keys' && ($('keys-main').hidden || !!state.logins.offer || typingInKeys())

function keysView(id) {
  for (const v of VIEWS) $(v).hidden = v !== id
  trackGlass()
}
function leaveKeys() {
  secrets.clear()
  $('add').reset()
  $('find').value = ''
  if ($('keys-panel').contains(document.activeElement)) document.activeElement.blur()
  keysView('keys-main')
}
const shortSite = site => site.replace(/^https:\/\/(www\.)?/, '')
function keyButton(name, label, act) {
  const b = document.createElement('button')
  b.className = 'x'
  b.title = label
  b.setAttribute('aria-label', label)
  b.append(icon(name))
  b.addEventListener('click', act)
  return b
}
function drawKeys() {
  const { here, offer } = state.logins
  $('keys-count').hidden = !offer && !here.length
  $('keys-count').textContent = offer ? '!' : here.length

  $('offer').hidden = !offer
  const key = JSON.stringify(offer)
  if (offer && key !== lastOffer) {
    $('offer-title').textContent = offer.update ? 'Update this password?' : 'Save this password?'
    $('offer-site').textContent = shortSite(offer.site)
    $('offer-name').value = offer.username
    $('offer-name').readOnly = offer.update
  }
  lastOffer = key

  $('here').hidden = !here.length
  $('here-list').replaceChildren(...here.map(l => {
    const li = document.createElement('li')
    const b = document.createElement('button')
    b.className = 'row'
    b.append(icon('key'), text(l.username || 'No username', shortSite(l.site)))
    b.addEventListener('click', () => { send({ t: 'fill', id: l.id }); setPanel(null); if (!inside) hideSoon() })
    li.append(b)
    return li
  }))
  drawKeyList()
}
function drawKeyList() {
  const MAX = 200
  const q = $('find').value.trim().toLowerCase()
  const found = logins.filter(l => !q || l.site.toLowerCase().includes(q) || l.username.toLowerCase().includes(q))
    .sort((a, b) => shortSite(a.site).localeCompare(shortSite(b.site)))
  const scroll = $('key-list').scrollTop
  $('key-list').replaceChildren(...found.slice(0, MAX).map(l => {
    const li = document.createElement('li')
    const row = document.createElement('div')
    row.className = 'row'
    const secret = secrets.get(l.id)
    row.append(
      text(shortSite(l.site), l.username),
      keyButton(copied === l.id ? 'check' : 'copy', 'Copy password', () => send({ t: 'copy', id: l.id })),
      keyButton('eye', secret ? 'Hide password' : 'Show password', () => {
        if (secrets.delete(l.id)) drawKeyList()
        else send({ t: 'reveal', id: l.id })
      }),
      keyButton('x', 'Delete', () => send({ t: 'delete-login', id: l.id })),
    )
    li.append(row)
    if (secret) {
      const box = document.createElement('div')
      box.className = 'secret'
      box.append(Object.assign(document.createElement('code'), { textContent: secret.password }))
      if (secret.note) box.append(Object.assign(document.createElement('small'), { textContent: secret.note }))
      li.append(box)
    }
    return li
  }))
  $('key-list').scrollTop = scroll
  $('find').hidden = !logins.length
  $('keys-note').textContent = loginsError
    ?? (!logins.length ? 'No passwords yet. Import them from your old browser, or add one.'
      : !found.length ? 'No matches.'
        : found.length > MAX ? `Showing ${MAX} of ${found.length}. Search to narrow the list.` : '')
  $('show-add').disabled = $('show-import').disabled = !!loginsError
  trackGlass()
}
/** 20 characters, evenly drawn, with every kind that sites tend to demand. */
function generate() {
  const kinds = ['abcdefghijkmnopqrstuvwxyz', 'ABCDEFGHJKLMNPQRSTUVWXYZ', '23456789', '!#$%&*+-=?@_']
  const all = kinds.join('')
  for (;;) {
    let out = ''
    while (out.length < 20) {
      const [n] = crypto.getRandomValues(new Uint8Array(1))
      if (n < 256 - 256 % all.length) out += all[n % all.length]
    }
    if (kinds.every(k => [...out].some(c => k.includes(c)))) return out
  }
}
$('find').addEventListener('input', drawKeyList)
$('show-add').addEventListener('click', () => {
  keysView('add')
  const url = active()?.url ?? ''
  $('add-site').value = /^https?:/.test(url) ? new URL(url).origin : ''
  $('add-site').focus()
})
$('show-import').addEventListener('click', () => keysView('import'))
for (const b of document.querySelectorAll('#keys-panel .back')) b.addEventListener('click', () => { $('add').reset(); keysView('keys-main') })
$('choose').addEventListener('click', () => { keysView('keys-main'); send({ t: 'import-logins' }) })
$('generate').addEventListener('click', () => { $('add-password').value = generate() })
$('add').addEventListener('submit', e => {
  e.preventDefault()
  send({ t: 'add-login', site: $('add-site').value, username: $('add-name').value, password: $('add-password').value })
  $('add').reset()
  keysView('keys-main')
})
const answer = a => { send({ t: 'offer', answer: a, username: $('offer-name').value }); setPanel(null); if (!inside) hideSoon() }
$('offer').addEventListener('submit', e => { e.preventDefault(); answer('save') })
$('offer-later').addEventListener('click', () => answer('later'))
$('offer-never').addEventListener('click', () => answer('never'))
// Like the address: tells the host which side gets the keyboard back.
$('keys-panel').addEventListener('focusin', e => { if (e.target.tagName === 'INPUT') send({ t: 'editing', on: true }) })
$('keys-panel').addEventListener('focusout', () => setTimeout(() => { if (!typingInKeys() && !editing) send({ t: 'editing', on: false }) }))

// ── Extensions ──────────────────────────────────────────────────────────
const extensionIcon = e => e.icon ? Object.assign(new Image(), { src: e.icon, alt: '' }) : icon('puzzle')
function showOthers(on) {
  $('ext-main').hidden = on
  $('ext-others').hidden = !on
  if (on) { others = null; send({ t: 'other-browsers' }) }
  drawOthers()
}
function drawExtensions() {
  const { store, downloading } = state
  const offer = store && !store.installed
  $('add-this').hidden = !store
  $('add-this').disabled = !offer || downloading
  $('add-this').textContent = downloading ? 'Downloading…' : offer ? 'Add this extension to Pluto' : 'Already in Pluto'
  $('ext-count').hidden = !offer
  // Arriving on a store page is the moment the button is wanted.
  if (offer && store.id !== lastStore && !editing && !keysBusy()) setPanel('ext')
  lastStore = store?.id ?? ''

  const scroll = $('ext-list').scrollTop
  $('ext-list').replaceChildren(...[...extensions].sort((a, b) => a.name.localeCompare(b.name)).map(e => {
    const li = document.createElement('li')
    li.className = `row${e.enabled ? '' : ' off'}`
    const open = document.createElement('button')
    open.className = 'text'
    open.title = `${e.name} ${e.version}`
    open.disabled = !e.enabled
    open.append(Object.assign(document.createElement('span'), { textContent: e.name }))
    open.addEventListener('click', () => {
      const b = $('ext').getBoundingClientRect()
      send({ t: 'click-extension', id: e.id, right: b.right + 4, top: b.bottom + 12 })
      setPanel(null)
    })
    li.append(extensionIcon(e), open)
    if (e.options && e.enabled) li.append(keyButton('gear', 'Settings', () => { setPanel(null); send({ t: 'extension-options', id: e.id }) }))
    const toggle = Object.assign(document.createElement('input'), { type: 'checkbox', className: 'switch', checked: e.enabled })
    toggle.setAttribute('role', 'switch')
    toggle.setAttribute('aria-label', `${e.name} on`)
    toggle.addEventListener('change', () => send({ t: 'set-extension', id: e.id, on: toggle.checked }))
    li.append(toggle, keyButton('x', 'Remove', () => send({ t: 'remove-extension', id: e.id })))
    return li
  }))
  $('ext-list').scrollTop = scroll
  if (!$('ext-others').hidden) drawOthers()
  $('ext-note').textContent = extNote || (extensions.length ? '' : 'No extensions yet.')
  trackGlass()
}
function drawOthers() {
  if (!state.downloading) adding = ''
  const scroll = $('other-list').scrollTop
  $('other-list').replaceChildren(...(others ?? []).map(e => {
    const li = document.createElement('li')
    li.className = 'row'
    const have = e.installed || extensions.some(x => x.id === e.id)
    const add = Object.assign(document.createElement('button'), { className: 'add', textContent: have ? 'Added' : adding === e.id ? 'Adding…' : 'Add', disabled: have || state.downloading })
    add.addEventListener('click', () => { send({ t: 'add-from-browser', browser: e.browser, id: e.id }); adding = e.id })
    li.append(extensionIcon(e), text(e.name, e.browser), add)
    return li
  }))
  $('other-list').scrollTop = scroll
  $('other-note').textContent = !others ? 'Looking…'
    : !others.length ? 'No extensions found in Brave, Chrome, Edge or Vivaldi.'
      : 'Only the extension is copied, not its data. Wallets start empty: restore them with your recovery phrase.'
  trackGlass()
}
$('ext').addEventListener('click', () => { if (state.store) $('add-this').focus() })
$('add-this').addEventListener('click', () => send({ t: 'add-from-store' }))
$('open-store').addEventListener('click', () => { setPanel(null); send({ t: 'open-store' }) })
$('show-others').addEventListener('click', () => showOthers(true))
$('others-back').addEventListener('click', () => showOthers(false))
$('add-folder').addEventListener('click', () => send({ t: 'add-folder' }))

// ── Downloads ───────────────────────────────────────────────────────────
let downloads = []
let finished = 0 // since the list was last looked at
const size = bytes => {
  const units = ['bytes', 'KB', 'MB', 'GB', 'TB']
  let i = 0
  while (bytes >= 1000 && i < units.length - 1) { bytes /= 1024; i++ }
  return `${i && bytes < 10 ? bytes.toFixed(1) : Math.round(bytes)} ${units[i]}`
}
function gotDownloads(items) {
  const known = new Map(downloads.map(d => [d.id, d.state]))
  downloads = items
  const done = items.filter(d => d.state === 'done' && !['done', 'gone'].includes(known.get(d.id))).length
  const busy = editing || keysBusy() || state.fullscreen === 'page'
  if (openPanel !== 'down') finished += done
  const held = items.some(d => d.state === 'held' && known.get(d.id) !== 'held')
  if (held && !busy) { clearTimeout(hoverTimer); setPanel('down') }
  else if (items.some(d => !known.has(d.id)) && !busy) {
    // Show where it went, then get out of the way.
    setPanel('down')
    clearTimeout(hoverTimer)
    hoverTimer = setTimeout(() => { if (openPanel === 'down' && !$('down-panel').matches(':hover')) { setPanel(null); if (!inside) hideSoon() } }, 3000)
  } else if (done && !busy) { show(); if (!pinned()) hideSoon(3000) }
  drawDownloads()
}
function drawDownloads() {
  const running = downloads.filter(d => d.state === 'running').length
  const held = downloads.some(d => d.state === 'held')
  $('down-count').hidden = !running && !finished && !held
  $('down-count').textContent = held ? '!' : running || '✓'
  const scroll = $('down-list').scrollTop
  const focus = document.activeElement?.dataset.key
  $('down-list').replaceChildren(...downloads.map(d => {
    const li = document.createElement('li')
    const row = document.createElement('div')
    row.className = 'row'
    const open = document.createElement('button')
    open.className = 'file'
    open.disabled = d.state !== 'done'
    open.title = d.state === 'done' ? `Open ${d.name}` : d.name
    const note = d.state === 'running' ? (d.total ? `${size(d.received)} of ${size(d.total)}` : size(d.received))
      : d.note || [size(d.received), d.site].filter(Boolean).join(' · ')
    open.append(...text(d.name, note).childNodes)
    open.addEventListener('click', () => { send({ t: 'open-download', id: d.id }); setPanel(null) })
    row.append(icon('file'), open)
    if (d.state === 'held') {
      const review = Object.assign(document.createElement('button'), { className: 'review', textContent: 'Review' })
      review.addEventListener('click', () => { setPanel(null); send({ t: 'review-download', id: d.id }) })
      row.append(review)
    }
    if (d.state === 'running' || d.state === 'held') row.append(keyButton('x', 'Cancel', () => send({ t: 'cancel-download', id: d.id })))
    if (d.state === 'done') row.append(keyButton('folder', 'Show in folder', () => { send({ t: 'show-download', id: d.id }); setPanel(null) }))
    for (const [i, b] of [...row.querySelectorAll('button')].entries()) b.dataset.key = `${d.id}-${i}`
    li.append(row)
    if (d.state === 'running') {
      const bar = document.createElement('progress')
      bar.setAttribute('aria-label', `${d.name} progress`)
      if (d.total) { bar.max = d.total; bar.value = d.received }
      li.append(bar)
    }
    return li
  }))
  $('down-list').scrollTop = scroll
  if (focus) $('down-list').querySelector(`[data-key="${focus}"]`)?.focus()
  $('down-note').hidden = !!downloads.length
  $('down-clear').disabled = downloads.every(d => d.state === 'running' || d.state === 'held')
  trackGlass()
}
$('down-folder').addEventListener('click', () => { setPanel(null); send({ t: 'downloads-folder' }) })
$('down-clear').addEventListener('click', () => send({ t: 'clear-downloads' }))

// ── Updates ─────────────────────────────────────────────────────────────
let update = { stage: 'idle' }
function drawUpdate() {
  const { stage, current, version, percent, note } = update
  const [label, message] = {
    idle: [`Pluto ${current} · Check for updates`, 'check-update'],
    checking: ['Checking for updates…'],
    latest: [`Pluto ${current} is up to date`, 'check-update'],
    available: [`Update to Pluto ${version}`, 'download-update'],
    downloading: [`Downloading Pluto ${version} · ${percent}%`],
    ready: [`Restart to finish updating`, 'restart'],
    failed: version ? [`Try again to update to ${version}`, 'download-update'] : ['Check for updates again', 'check-update'],
  }[stage]
  const wanted = stage === 'available' || stage === 'ready'
  $('update').textContent = label
  $('update').disabled = !message
  $('update').classList.toggle('go', wanted)
  $('update').onclick = () => send({ t: message })
  $('update-dot').hidden = !wanted
  $('tabs').title = wanted ? label : ''
  $('update-note').textContent = note ?? ''
  drawCard()
  trackGlass()
}
/** The same button, where it is seen without opening anything. */
let later = false // "Later" lasts until the next look for updates
function drawCard() {
  const { stage, version, percent, note } = update
  const [message, action, click] = {
    available: [`Pluto ${version} is available`, 'Update', 'download-update'],
    downloading: [`Downloading Pluto ${version}`],
    ready: [`Pluto ${version} is ready`, 'Restart', 'restart'],
    failed: version ? [note, 'Try again', 'download-update'] : [],
  }[stage] ?? []
  $('card').classList.toggle('open', !!message && !later && !openPanel && !editing && !state.fullscreen && !$('agent-card').classList.contains('open'))
  if (message) $('card-text').textContent = message
  $('card-go').hidden = !action
  $('card-go').textContent = action ?? ''
  $('card-go').onclick = () => send({ t: click })
  $('card-bar').hidden = stage !== 'downloading'
  $('card-bar').style.setProperty('--done', `${percent ?? 0}%`)
  trackGlass()
}
$('card-later').addEventListener('click', () => { later = true; drawCard() })

// ── AI agents ───────────────────────────────────────────────────────────
// Off, this is one line under Tabs. On, it is an island; and a card, only while
// an agent works on the page in view or needs an answer.
let agents = { on: false }
let showAgents = false // just switched on: open the panel once it is so
let asked = 0 // the question on the card
let askedAt = 0
function drawAgents() {
  agents = state.agents ?? { on: false }
  $('allow-agents').hidden = agents.on || !state.agents // not in the Linux app yet
  $('agent-island').hidden = !agents.on
  if (!agents.on && openPanel === 'agent') setPanel(null)
  $('agent-on').checked = agents.on
  $('agent-share').checked = !!agents.shared
  $('agent-share').disabled = !agents.shareable
  $('agent-note').textContent = active()?.agent ? 'This tab belongs to an agent. It has its own cookies and logins.'
    : agents.shared ? 'Agents can read this tab, signed in as you, while it stays on this site. They ask before doing more.'
      : 'They work in tabs of their own, without your logins, and ask before acting on a site.'
  $('agent-sites').hidden = !agents.sites?.length
  $('agent-list').replaceChildren(...(agents.sites ?? []).map(s => {
    const li = document.createElement('li')
    li.className = 'row'
    li.append(text(s.host, s.level === 'debug' ? 'act and debug' : 'act'), keyButton('x', `Stop allowing ${s.host}`, () => send({ t: 'forget-agent-site', host: s.host })))
    return li
  }))
  $('agent-resume').hidden = !agents.stopped
  if (agents.on && showAgents) { showAgents = false; setPanel('agent') }
  drawAgentCard()
}
function drawAgentCard() {
  const c = agents.on ? agents.card : null
  root.classList.toggle('agents', !!c)
  const asks = !!c && c.kind !== 'doing'
  // A page may not hide a question, but other panels and typing come first.
  const wanted = !!c && !openPanel && !editing && state.fullscreen !== 'page'
    && (asks || c.paused || c.here || root.classList.contains('shown'))
  $('agent-card').classList.toggle('open', wanted)
  $('agent-card').classList.toggle('working', !!c && !asks && !c.paused)
  if (!c) { asked = 0; trackGlass(); return }
  if (asks && c.id !== asked) askedAt = performance.now()
  asked = asks ? c.id : 0
  const line = asks ? c.text : c.paused ? 'Paused. The page is yours.' : `${c.who}: ${c.text}`
  $('agent-text').replaceChildren(line)
  $('agent-text').title = line
  if (c.note) $('agent-text').append(Object.assign(document.createElement('small'), { textContent: c.note }))
  // Asked about a page that is not in view: look first.
  const yes = asks ? (c.kind === 'hand' ? (c.here ? 'Done' : '') : c.kind === 'dialog' ? 'OK' : 'Allow') : ''
  $('agent-yes').hidden = !yes
  $('agent-yes').textContent = yes
  $('agent-always').hidden = !c.always
  $('agent-show').hidden = c.here
  $('agent-show').textContent = asks ? 'Show' : 'Take over'
  $('agent-show').classList.toggle('go', c.kind === 'hand')
  $('agent-pause').hidden = asks
  $('agent-pause').title = c.paused ? 'Let it continue' : 'Pause'
  $('agent-pause').setAttribute('aria-label', $('agent-pause').title)
  $('agent-pause').querySelector('use').setAttribute('href', c.paused ? '#i-play' : '#i-pause')
  $('agent-no').textContent = asks ? (c.kind === 'dialog' ? 'Cancel' : 'No') : 'Stop'
  trackGlass()
}
const settleAsk = answer => {
  // A question that appears under a click already on its way was not read.
  if (asked && performance.now() - askedAt > 600) send({ t: 'answer-agent', id: asked, answer })
}
$('agent-yes').addEventListener('click', () => settleAsk('yes'))
$('agent-always').addEventListener('click', () => settleAsk('always'))
$('agent-no').addEventListener('click', () => { if (asked) settleAsk('no'); else send({ t: 'stop-agents' }) })
$('agent-pause').addEventListener('click', () => send({ t: 'pause-agents', on: !agents.card?.paused }))
$('agent-show').addEventListener('click', () => {
  if (!asked) send({ t: 'pause-agents', on: true })
  send({ t: 'show-agent-tab' })
})
$('allow-agents').addEventListener('click', () => { showAgents = true; send({ t: 'allow-agents', on: true }) })
$('agent-on').addEventListener('change', () => send({ t: 'allow-agents', on: $('agent-on').checked }))
$('agent-share').addEventListener('change', () => send({ t: 'share-tab', on: $('agent-share').checked }))
$('agent-resume').addEventListener('click', () => send({ t: 'resume-agents' }))
$('agent-folder').addEventListener('click', () => { setPanel(null); send({ t: 'agents-folder' }) })
for (const program of ['claude', 'codex']) {
  const button = $(`agent-${program}`)
  const label = button.textContent
  button.title = 'Copies a command to run once in a terminal'
  button.addEventListener('click', () => {
    send({ t: 'copy-agent-setup', program })
    button.textContent = 'Copied'
    setTimeout(() => { button.textContent = label }, 1500)
  })
}

// ── Buttons ─────────────────────────────────────────────────────────────
const on = (id, fn) => $(id).addEventListener('click', fn)
on('new', () => send({ t: 'new' }))
on('back', () => send({ t: 'back' }))
on('fwd', () => send({ t: 'forward' }))
on('reload', () => send({ t: active()?.loading ? 'stop' : 'reload' }))
on('min', () => send({ t: 'minimize' }))
on('max', () => send({ t: 'maximize' }))
on('close', () => send({ t: 'close-window' }))
on('be-default', () => { setPanel(null); send({ t: 'be-default' }) })
on('guard-reload', () => { $('guard-reload').hidden = true; send({ t: 'reload' }) })
for (const [id, scope] of [['guard-site', 'site'], ['guard-all', 'all']]) {
  $(id).addEventListener('change', () => {
    send({ t: 'guard', scope, on: $(id).checked })
    $('guard-reload').hidden = !active()?.url
    trackGlass()
  })
}

// Dragging an island (not just clicking it) moves the window.
let press = null
for (const el of document.querySelectorAll('[data-drag]')) {
  el.addEventListener('mousedown', e => { if (e.button === 0 && e.target !== $('url')) press = { x: e.screenX, y: e.screenY } })
}
addEventListener('mousemove', e => {
  if (!press || !(e.buttons & 1)) { press = null; return }
  if (Math.hypot(e.screenX - press.x, e.screenY - press.y) < 5) return
  press = null
  setPanel(null)
  send({ t: 'drag' })
})
addEventListener('mouseup', () => { press = null })
addEventListener('contextmenu', e => { if (e.target !== $('url')) e.preventDefault() })

// ── Drawing ─────────────────────────────────────────────────────────────
function drawTabs() {
  const list = $('tab-list')
  const scroll = list.scrollTop
  list.replaceChildren(...state.tabs.map(t => {
    const li = document.createElement('li')
    li.className = `row${t.id === state.active ? ' active' : ''}`
    const pick = document.createElement('button')
    pick.className = 'text'
    pick.style.height = '100%'
    pick.style.alignItems = 'center'
    pick.append(...text(t.url ? t.title || hostOf(t.url) : 'New tab', hostOf(t.url)).childNodes)
    li.addEventListener('click', e => { if (!e.target.closest('.x')) send({ t: 'select', id: t.id }) })
    li.addEventListener('auxclick', e => { if (e.button === 1) send({ t: 'close', id: t.id }) })
    const x = document.createElement('button')
    x.className = 'x'
    x.setAttribute('aria-label', `Close ${t.title || 'tab'}`)
    x.append(icon('x'))
    x.addEventListener('click', () => send({ t: 'close', id: t.id }))
    li.append(siteIcon(t), pick)
    if (t.agent) {
      const mark = icon('agent')
      mark.classList.add('mark')
      li.append(mark)
    }
    li.append(x)
    return li
  }))
  list.scrollTop = scroll
}
function draw() {
  const tab = active()
  const guard = state.guard
  const guarded = guard.enabled && guard.siteEnabled && guard.status === 'ready'
  root.classList.toggle('loading', !!tab?.loading)
  root.classList.toggle('guarded', !!guarded)
  root.classList.toggle('fullscreen', !!state.fullscreen)
  $('tab-count').textContent = state.tabs.length
  $('back').disabled = !tab?.canBack
  $('fwd').disabled = !tab?.canForward
  $('reload').disabled = !tab?.url
  $('reload').firstElementChild.firstElementChild.setAttribute('href', tab?.loading ? '#i-x' : '#i-reload')
  $('reload').setAttribute('aria-label', tab?.loading ? 'Stop' : 'Reload')
  $('max-icon').setAttribute('href', state.maximized ? '#i-restore' : '#i-max')
  $('max').setAttribute('aria-label', state.maximized ? 'Restore' : 'Maximize')

  // A saved page opened from disk has no host; its name says more anyway.
  const host = hostOf(tab?.url) || (tab?.url.startsWith('file:') ? 'Local file' : '')
  $('site').replaceChildren(host || 'Search or enter address')
  if (host && tab.url.startsWith('http:')) $('site').append(Object.assign(document.createElement('small'), { textContent: 'Not secure' }))
  else if (host && tab.title) $('site').append(Object.assign(document.createElement('small'), { textContent: tab.title }))
  $('favicon').replaceChildren(tab?.url ? siteIcon({ ...tab, loading: false }) : icon('search'))

  const short = n => (n > 99 ? '99+' : String(n ?? 0))
  $('guard-count').textContent = short(guard.page)
  $('guard-count').hidden = !guard.page
  $('guard-page').textContent = short(guard.page)
  $('guard-tab').textContent = short(guard.tab)
  $('guard-host').textContent = guard.hostname ?? 'No site loaded'
  $('guard-site').checked = !!guard.siteEnabled
  $('guard-site').disabled = !guard.hostname
  $('guard-all').checked = !!guard.enabled
  $('guard-note').textContent =
    !guard.enabled ? 'Magic Guard is off. Turn it on to block ads and trackers.'
      : guard.status === 'loading' ? 'Filter lists are loading…'
        : guard.status === 'degraded' ? 'Filter lists failed to load, so nothing is being blocked.'
          : !guard.siteEnabled ? 'Protection is paused for this site.'
            : 'Ads and trackers are blocked on this site.'
  drawTabs()
  drawKeys()
  drawExtensions()
  drawAgents()
  drawCard()
}

window.chrome.webview.addEventListener('message', ({ data }) => {
  switch (data.t) {
    case 'state': {
      const before = active()
      state = data
      const now = active()
      if (before?.id !== now?.id || before?.url !== now?.url) $('guard-reload').hidden = true
      draw()
      if (state.fullscreen === 'page') { stopEditing(); setPanel(null); root.classList.remove('shown') }
      else if (pinned()) show()
      else if (root.classList.contains('shown') && before?.url !== now?.url) hideSoon()
      trackGlass()
      break
    }
    case 'logins': logins = data.items; loginsError = data.error; drawKeyList(); break
    case 'secret': if (openPanel === 'keys') { secrets.set(data.id, data); drawKeyList() } break
    case 'copied':
      copied = data.id
      drawKeyList()
      setTimeout(() => { copied = 0; drawKeyList() }, 2000)
      break
    case 'show-logins': if (!editing) { keysView('keys-main'); setPanel('keys') } break
    case 'extensions': extensions = data.items; drawExtensions(); drawOthers(); break
    case 'other-browsers': others = data.items; drawOthers(); break
    case 'no-popup': {
      const e = extensions.find(x => x.id === data.id)
      setPanel('ext')
      extNote = `${e?.name ?? 'This extension'} has no window of its own. It works on pages by itself.`
      drawExtensions()
      break
    }
    case 'update': if (data.stage === 'checking') later = false; update = data; drawUpdate(); break
    case 'downloads': gotDownloads(data.items); break
    case 'default': $('be-default').hidden = data.on; trackGlass(); break
    case 'recents': recents = data.items; if (editing) suggest(''); break
    case 'reveal': show(); hideSoon(1500); break
    case 'enter': inside = true; show(); break
    case 'leave': inside = false; hideSoon(); break
    case 'outside': setPanel(null); stopEditing(); break
    case 'edit': startEditing(); break
  }
})

// ── Glass tracking ──────────────────────────────────────────────────────
// While anything moves, report every island's box each frame so the native
// blur stays under it. Idle costs nothing.
const glassEls = [...document.querySelectorAll('[data-glass]')]
let trackUntil = 0
let tracking = false
let lastGlass = ''
function trackGlass() {
  trackUntil = performance.now() + 380
  if (!tracking) { tracking = true; requestAnimationFrame(sampleGlass) }
}
function sampleGlass(now) {
  const islands = []
  const hits = []
  for (const el of glassEls) {
    const css = getComputedStyle(el)
    const o = css.visibility === 'hidden' ? 0 : +css.opacity
    const b = el.getBoundingClientRect()
    if (!b.width || o < 0.01) continue
    islands.push({ id: el.dataset.glass, x: b.x, y: b.y, w: b.width, h: b.height, r: parseFloat(css.borderRadius) || 0, o })
    if (el.id === 'nub') continue
    // A dropdown's hit area reaches up to its island so the pointer can cross the gap.
    const reach = el.classList.contains('panel') ? 10 : 0
    hits.push([b.x, b.y - reach, b.width, b.height + reach])
  }
  const m = $('max').getBoundingClientRect()
  const msg = { t: 'glass', islands, hits, max: root.classList.contains('shown') ? [m.x, m.y, m.width, m.height] : null }
  const key = JSON.stringify(msg)
  if (key !== lastGlass) { lastGlass = key; send(msg) }
  if (now < trackUntil) requestAnimationFrame(sampleGlass)
  else tracking = false
}
addEventListener('resize', () => { placePanels(); trackGlass() })
new ResizeObserver(trackGlass).observe($('tabs-panel'))
new ResizeObserver(trackGlass).observe($('suggest-panel'))
new ResizeObserver(trackGlass).observe($('guard-panel'))
new ResizeObserver(trackGlass).observe($('keys-panel'))
new ResizeObserver(trackGlass).observe($('ext-panel'))
new ResizeObserver(trackGlass).observe($('down-panel'))
new ResizeObserver(trackGlass).observe($('agent-panel'))
new ResizeObserver(trackGlass).observe($('agent-card'))
new ResizeObserver(trackGlass).observe($('card'))

send({ t: 'ready' })
trackGlass()
