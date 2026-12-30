// What WebKitGTK has no function for: describing a page, and working it with
// events. Added to ui/agent-page.js by engine.rs, in the same world of its own.
//
// Pages can tell these events from a person's (`isTrusted` is false), and a few
// refuse them. What is typed goes in as real input.
({
  // ── References ──────────────────────────────────────────────────────────
  nodes: new Map(), numbers: new WeakMap(), last: 0,
  number(el) {
    let n = this.numbers.get(el)
    if (!n) {
      n = ++this.last
      this.numbers.set(el, n)
    }
    this.nodes.set(n, el)
    return n
  },
  node(n) {
    const el = this.nodes.get(n)
    if (!el?.isConnected) throw new Error('GONE')
    return el
  },
  /** The document in a frame, if it is from the same site. */
  inside(frame) { try { return frame.contentDocument } catch { return null } },

  // ── Describing the page, in the shape of Chromium's accessibility tree ──
  outline() {
    for (const [n, el] of this.nodes) if (!el.isConnected) this.nodes.delete(n)
    const frames = {}
    return { nodes: this.tree(document, frames), frames }
  },
  INPUTS: {
    button: 'button', submit: 'button', reset: 'button', image: 'button', file: 'button', checkbox: 'checkbox', radio: 'radio',
    range: 'slider', number: 'spinbutton', search: 'searchbox', color: 'ColorWell', date: 'Date', month: 'Date', week: 'Date',
    time: 'InputTime', 'datetime-local': 'DateTime', hidden: 'none',
  },
  TAGS: {
    BUTTON: 'button', TEXTAREA: 'textbox', OPTION: 'option', OPTGROUP: 'group', SUMMARY: 'DisclosureTriangle', H1: 'heading',
    H2: 'heading', H3: 'heading', H4: 'heading', H5: 'heading', H6: 'heading', UL: 'list', OL: 'list', LI: 'listitem',
    TABLE: 'table', TR: 'row', TD: 'cell', TH: 'columnheader', NAV: 'navigation', MAIN: 'main', ASIDE: 'complementary',
    ARTICLE: 'article', FORM: 'form', FIELDSET: 'group', DIALOG: 'dialog', P: 'paragraph', LABEL: 'LabelText', IFRAME: 'Iframe',
    FRAME: 'Iframe', CANVAS: 'Canvas', VIDEO: 'Video', AUDIO: 'Audio', PROGRESS: 'progressbar', METER: 'meter', FIGURE: 'figure',
    STRONG: 'strong', EM: 'emphasis',
  },
  role(el) {
    const own = el.getAttribute('role')?.trim().split(/\s+/)[0].toLowerCase()
    if (own) return { presentation: 'none', img: 'image' }[own] ?? own
    if (el.tagName === 'INPUT') return this.INPUTS[el.type] ?? (el.hasAttribute('list') ? 'combobox' : 'textbox')
    if (el.tagName === 'A') return el.hasAttribute('href') ? 'link' : 'generic'
    if (el.tagName === 'SELECT') return el.multiple || el.size > 1 ? 'listbox' : 'combobox'
    if (el.tagName === 'IMG') return el.getAttribute('alt') === '' ? 'none' : 'image'
    if (el.tagName === 'SECTION' && (el.hasAttribute('aria-label') || el.hasAttribute('aria-labelledby'))) return 'region'
    if (el.tagName === 'svg') return 'image'
    return this.TAGS[el.tagName] ?? (this.writable(el) ? 'textbox' : 'generic')
  },
  /** The outermost element of a rich text field. */
  writable(el) { return !!el.isContentEditable && !el.parentElement?.isContentEditable },
  squeeze(text) { return (text ?? '').replace(/\s+/g, ' ').trim() },
  name(el, role) {
    const by = (el.getAttribute('aria-labelledby') ?? '').split(/\s+/).filter(Boolean)
      .map(id => el.getRootNode().getElementById?.(id)?.innerText).filter(Boolean).join(' ')
    const named = by || el.getAttribute('aria-label') || [...el.labels ?? []].map(l => l.innerText).join(' ')
    if (this.squeeze(named)) return this.squeeze(named)
    const own = {
      IMG: () => el.alt,
      INPUT: () => /^(button|submit|reset)$/.test(el.type) ? el.value || (el.type === 'submit' ? 'Submit' : el.type === 'reset' ? 'Reset' : '')
        : el.type === 'image' ? el.alt : el.type === 'file' ? 'Choose file' : '',
      OPTION: () => el.label || el.text, OPTGROUP: () => el.label,
      FIELDSET: () => el.querySelector('legend')?.innerText, TABLE: () => el.caption?.innerText,
      svg: () => el.querySelector('title')?.textContent,
    }[el.tagName]?.()
    if (this.squeeze(own)) return this.squeeze(own)
    if (/^(button|link|heading|option|tab|menuitem.*|checkbox|radio|switch|treeitem|cell|gridcell|columnheader|rowheader|tooltip|DisclosureTriangle)$/.test(role)) {
      const text = this.squeeze(el.innerText)
        || [...el.querySelectorAll('img[alt], [aria-label], title')].map(e => e.getAttribute('alt') || e.getAttribute('aria-label') || e.textContent).join(' ')
      if (this.squeeze(text)) return this.squeeze(text)
    }
    return this.squeeze(el.getAttribute('title') || el.getAttribute('placeholder'))
  },
  MOST: 15000,
  tree(doc, frames) {
    const out = []
    const at = this.focused()
    const add = (parent, role, name) => {
      const node = { nodeId: `${out.length + 1}`, role: { value: role }, name: { value: name }, properties: [], childIds: [] }
      out.push(node)
      parent?.childIds.push(node.nodeId)
      return node
    }
    const text = (parent, node) => {
      const words = this.squeeze(node.data)
      if (words) add(parent, 'StaticText', words)
    }
    const walk = (el, parent) => {
      if (out.length > this.MOST) return
      if (/^(SCRIPT|STYLE|NOSCRIPT|TEMPLATE|HEAD|LINK|META|BR|WBR)$/.test(el.tagName)) return
      if (el.getAttribute('aria-hidden') === 'true' || el.inert) return
      // Options have no box of their own.
      const style = /^OPT/.test(el.tagName) ? null : doc.defaultView.getComputedStyle(el)
      if (style?.display === 'none') return
      const role = style && style.visibility !== 'visible' ? 'none' : this.role(el)
      if (role === 'none' && /^(INPUT|SELECT|TEXTAREA)$/.test(el.tagName)) return
      const name = role === 'none' || role === 'generic' ? this.squeeze(el.getAttribute('aria-label')) : this.name(el, role)
      const node = add(parent, role, name)
      const plain = this.about(el, role, node, at)
      if (plain || el.tagName === 'svg') return
      if (role === 'Iframe') {
        const inner = this.inside(el)
        if (inner?.documentElement) frames[node.backendDOMNodeId] = this.tree(inner, frames)
        return
      }
      const kids = el.shadowRoot ? el.shadowRoot.childNodes
        : el.tagName === 'SLOT' && el.assignedNodes().length ? el.assignedNodes() : el.childNodes
      const shut = el.tagName === 'DETAILS' && !el.open
      for (const kid of kids) {
        if (kid.nodeType === 3) { if (!shut && (!style || style.visibility === 'visible')) text(node, kid) }
        else if (kid.nodeType === 1 && (!shut || kid.tagName === 'SUMMARY')) walk(kid, node)
      }
    }
    const root = add(null, 'RootWebArea', doc.title)
    if (doc.body) walk(doc.body, root)
    if (out.length > this.MOST) add(root, 'StaticText', '(The page goes on. Use read_text for the rest.)')
    return out
  },
  /** Fill in what is known of an element. True for a plain field, whose inside is only its value. */
  about(el, role, node, at) {
    const say = (name, value) => node.properties.push({ name, value: { value } })
    const aria = name => el.getAttribute(`aria-${name}`)
    const off = el.disabled || aria('disabled') === 'true'
    const native = /^(BUTTON|INPUT|SELECT|TEXTAREA|SUMMARY)$/.test(el.tagName)
    const option = el.tagName === 'OPTION'
    if (!off && (native || option || role === 'link' || this.writable(el) || el.hasAttribute('tabindex'))) say('focusable', true)
    if (native || option || el.hasAttribute('role') || el.hasAttribute('tabindex') || this.writable(el) || /^(link|Iframe|Canvas)$/.test(role)) node.backendDOMNodeId = this.number(el)
    if (off) say('disabled', true)
    if (el.required || aria('required') === 'true') say('required', true)
    if (el === at) say('focused', true)
    if (option ? el.selected : aria('selected') === 'true') say('selected', true)
    if (aria('modal') === 'true' || (el.tagName === 'DIALOG' && el.matches(':modal'))) say('modal', true)
    const box = el.tagName === 'INPUT' && /^(checkbox|radio)$/.test(el.type)
    const checked = box ? (el.indeterminate ? 'mixed' : `${el.checked}`) : /^(checkbox|radio|switch|menuitemcheckbox|menuitemradio)$/.test(role) ? aria('checked') ?? 'false' : aria('pressed')
    if (checked) say('checked', checked)
    if (aria('expanded')) say('expanded', aria('expanded') === 'true')
    else if (el.tagName === 'SUMMARY' && el.parentElement?.tagName === 'DETAILS') say('expanded', el.parentElement.open)
    if (/^(true|grammar|spelling)$/.test(aria('invalid')) || (native && el.matches(':user-invalid'))) say('invalid', 'true')
    if (role === 'heading') say('level', Number(aria('level') ?? el.tagName[1]) || 2)
    if (role === 'link') say('url', el.href?.baseVal ?? el.href)
    const field = el.tagName === 'TEXTAREA' || (el.tagName === 'INPUT' && !/^(button|submit|reset|image|file|checkbox|radio|range|color)$/.test(el.type))
    if (field || this.writable(el)) say('editable', field ? 'plaintext' : 'richtext')
    if ((field && el.readOnly) || aria('readonly') === 'true') say('readonly', true)
    // Never the length of a password, let alone the password.
    if (el.type === 'password') { if (el.value) node.value = { value: '••••••••' } }
    else if (field || (el.tagName === 'INPUT' && /^(range|color)$/.test(el.type))) node.value = { value: el.value }
    else if (el.type === 'file') node.value = { value: [...el.files].map(f => f.name).join(', ') }
    else if (el.tagName === 'SELECT') node.value = { value: [...el.selectedOptions].map(o => this.squeeze(o.text)).join(', ') }
    else if (aria('valuenow')) node.value = { value: aria('valuetext') ?? aria('valuenow') }
    else if (/^(PROGRESS|METER)$/.test(el.tagName)) node.value = { value: `${el.value}` }
    return field
  },

  // ── Reaching things ─────────────────────────────────────────────────────
  /** What has the keyboard, frames of the same site included. */
  focused(doc = document) {
    let at = doc.activeElement
    while (at) {
      const next = at.shadowRoot?.activeElement ?? (/^I?FRAME$/.test(at.tagName) ? this.inside(at)?.activeElement : null)
      if (!next || next === at) break
      at = next
    }
    return at
  },
  /** How far a document is from the corner of the window. */
  offset(doc) {
    let x = 0, y = 0
    for (let frame = doc.defaultView?.frameElement; frame; frame = frame.ownerDocument.defaultView?.frameElement) {
      const box = frame.getBoundingClientRect()
      x += box.left + frame.clientLeft
      y += box.top + frame.clientTop
    }
    return { x, y }
  },
  /** Scroll into view; the middle of what shows of it, or null. */
  place(n) {
    const el = this.node(n)
    for (let at = el; at; at = at.ownerDocument.defaultView?.frameElement) at.scrollIntoViewIfNeeded(true)
    if (el.ownerDocument.defaultView.getComputedStyle(el).visibility !== 'visible') return null
    const { x, y } = this.offset(el.ownerDocument)
    for (const box of el.getClientRects()) {
      const [left, right] = [Math.max(0, box.left + x), Math.min(innerWidth, box.right + x)]
      const [top, bottom] = [Math.max(0, box.top + y), Math.min(innerHeight, box.bottom + y)]
      if (right - left >= 1 && bottom - top >= 1) return [(left + right) / 2, (top + bottom) / 2]
    }
    return null
  },
  hit(x, y) {
    let root = document
    let found = null
    for (;;) {
      const el = root.elementFromPoint(x, y)
      if (!el || el === found) return found
      found = el
      if (el.shadowRoot) { root = el.shadowRoot; continue }
      const inner = /^I?FRAME$/.test(el.tagName) && this.inside(el)
      if (!inner) return found
      const box = el.getBoundingClientRect()
      x -= box.left + el.clientLeft
      y -= box.top + el.clientTop
      root = inner
    }
  },
  /** What a click would land on: what is in the way, and why to ask first. */
  aim(n, x, y) {
    let hit = this.hit(x, y)
    if (n) {
      const el = this.node(n)
      const by = hit && this.covered(el, hit)
      if (by) return { by }
      hit ??= el
    }
    return { risk: hit ? this.click(hit) : null }
  },
  pointOut(n) {
    const ring = { outline: '3px solid #bdec89', outlineOffset: '2px' }
    this.node(n).animate([ring, ring], { duration: 450 })
  },

  // ── The mouse ───────────────────────────────────────────────────────────
  over: null,
  mouse(el, type, x, y, more = {}) {
    const view = el.ownerDocument.defaultView
    const from = this.offset(el.ownerDocument)
    const Kind = type.startsWith('pointer') ? view.PointerEvent : view.MouseEvent
    return el.dispatchEvent(new Kind(type, {
      bubbles: !/enter$|leave$/.test(type), cancelable: !/enter$|leave$/.test(type), composed: true, view,
      clientX: x - from.x, clientY: y - from.y, screenX: x, screenY: y,
      pointerId: 1, pointerType: 'mouse', isPrimary: true, ...more,
    }))
  },
  point(x, y) {
    const el = this.hit(x, y)
    if (!el) return null
    const old = this.over?.deref()
    if (old !== el) {
      const line = at => { const all = []; for (; at; at = this.up(at)) all.push(at); return all }
      const now = line(el)
      const before = old?.isConnected ? line(old) : []
      if (before.length) {
        for (const kind of ['pointerout', 'mouseout']) this.mouse(old, kind, x, y, { relatedTarget: el })
        for (const at of before) if (!now.includes(at)) for (const kind of ['pointerleave', 'mouseleave']) this.mouse(at, kind, x, y)
      }
      for (const kind of ['pointerover', 'mouseover']) this.mouse(el, kind, x, y)
      for (const at of now.reverse()) if (!before.includes(at)) for (const kind of ['pointerenter', 'mouseenter']) this.mouse(at, kind, x, y)
      this.over = new WeakRef(el)
    }
    for (const kind of ['pointermove', 'mousemove']) this.mouse(el, kind, x, y)
    return el
  },
  press(x, y, button, twice) {
    if (!this.point(x, y)) return { error: 'There is nothing at that place.' }
    const which = button === 'right' ? 2 : 0
    for (let detail = 1; detail <= (twice ? 2 : 1); detail++) {
      const el = this.hit(x, y)
      if (!el) return {}
      if (this.closest(el, 'button, input, select, textarea')?.disabled) return { error: 'It is disabled.' }
      const down = { button: which, buttons: which ? 2 : 1, detail }
      const up = { button: which, buttons: 0, detail }
      this.mouse(el, 'pointerdown', x, y, { ...down, detail: 0 })
      if (this.mouse(el, 'mousedown', x, y, down)) {
        const next = this.closest(el, 'a[href], button, input, select, textarea, summary, [tabindex], [contenteditable]')
        if (next) this.focus(next)
        else this.leave()
      }
      this.mouse(el, 'pointerup', x, y, { ...up, detail: 0 })
      this.mouse(el, 'mouseup', x, y, up)
      this.mouse(el, which ? 'contextmenu' : 'click', x, y, up)
      if (detail === 2) this.mouse(el, 'dblclick', x, y, up)
    }
    return {}
  },
  activate(el) {
    if (!el.disabled) el.dispatchEvent(new (el.ownerDocument.defaultView.MouseEvent)('click', { bubbles: true, cancelable: true, composed: true, view: el.ownerDocument.defaultView }))
  },

  // ── The keyboard ────────────────────────────────────────────────────────
  typing: null,
  /** A tab in the background has no focus events of its own, but pages rely on them. */
  tell(el, ...types) {
    const { FocusEvent, document: doc } = el.ownerDocument.defaultView
    if (!doc.hasFocus()) for (const type of types) el.dispatchEvent(new FocusEvent(type, { bubbles: /in$|out$/.test(type), composed: true }))
  },
  /** Say that a field was changed, once, as when a person leaves it. */
  settled() {
    const { el, value } = this.typing ?? {}
    if (!el?.isConnected || el.value === value) return
    this.typing.value = el.value
    if (!el.ownerDocument.hasFocus()) el.dispatchEvent(new Event('change', { bubbles: true }))
  },
  focus(el) {
    const old = this.focused()
    if (old === el) return
    this.settled()
    el.focus({ preventScroll: true })
    if (this.focused() !== el) return
    if (old && old !== document.body) this.tell(old, 'blur', 'focusout')
    this.tell(el, 'focus', 'focusin')
    this.typing = this.field(el) ? { el, value: el.value } : null
  },
  leave() {
    const old = this.focused()
    if (!old || old === old.ownerDocument.body) return
    this.settled()
    old.blur()
    this.tell(old, 'blur', 'focusout')
    this.typing = null
  },
  prepare(el, text, append) {
    this.focus(el)
    return super.prepare(el, text, append)
  },
  field(el) { return /^(INPUT|TEXTAREA)$/.test(el.tagName) && !/^(button|submit|reset|image|file|checkbox|radio|range|color)$/.test(el.type) },
  insert(text) {
    const at = this.focused()
    if (!at || !(this.field(at) || at.isContentEditable)) return { error: 'No text field has the keyboard. Click one first.' }
    const before = at.value
    // Before typing, which moves the selection. Typing the same again changes nothing, and that is right.
    // Mail and number fields do not tell their selection.
    const same = !this.field(at) || (at.selectionStart === null && before === text)
    const all = !same ? before.slice(0, at.selectionStart ?? before.length) + text + before.slice(at.selectionEnd ?? before.length) : before
    at.ownerDocument.execCommand('insertText', false, text)
    if (at.value === before && all !== before) {
      Object.getOwnPropertyDescriptor((at.tagName === 'INPUT' ? HTMLInputElement : HTMLTextAreaElement).prototype, 'value').set.call(at, all)
      at.dispatchEvent(new Event('input', { bubbles: true, composed: true }))
    }
    return {}
  },
  strike({ key, code, vk, text, alt, ctrl, meta, shift }) {
    const at = this.focused() ?? document.body
    const view = at.ownerDocument.defaultView
    const send = (to, type, n) => to.dispatchEvent(new view.KeyboardEvent(type, {
      key, code, keyCode: n, which: n, charCode: type === 'keypress' ? n : 0, bubbles: true, cancelable: true, composed: true,
      view, altKey: alt, ctrlKey: ctrl, metaKey: meta, shiftKey: shift,
    }))
    let go = send(at, 'keydown', vk)
    if (go && text) go = send(at, 'keypress', text.codePointAt(0))
    if (go) this.natural(this.focused() ?? at, { key, text, shift, command: ctrl || meta, alt })
    const now = this.focused() ?? at
    if (now.isConnected) send(now.ownerDocument.defaultView === view ? now : at, 'keyup', vk)
    return {}
  },
  /** What a browser does with a key the page did not want for itself. */
  natural(at, { key, text, shift, command, alt }) {
    const doc = at.ownerDocument
    const view = doc.defaultView
    const field = this.field(at)
    const writing = field || at.isContentEditable
    const run = name => doc.execCommand(name)
    if (command) {
      if (key.toLowerCase() === 'a') { if (field) at.select(); else run('selectAll') }
      if (key.toLowerCase() === 'z' && writing) run(shift ? 'redo' : 'undo')
      return
    }
    if (alt) return
    const presses = at.matches('button, summary, a[href], input[type=submit], input[type=button], input[type=reset], input[type=image], input[type=checkbox], input[type=radio]')
    const step = { ArrowUp: -1, ArrowLeft: -1, ArrowDown: 1, ArrowRight: 1 }[key]
    const changed = () => { for (const type of ['input', 'change']) at.dispatchEvent(new Event(type, { bubbles: true })) }
    if (key === 'Enter') {
      if (at.tagName === 'TEXTAREA') return this.insert('\n')
      if (at.isContentEditable) return run(shift ? 'insertLineBreak' : 'insertParagraph')
      if (presses && !/^(checkbox|radio)$/.test(at.type)) return this.activate(at)
      if (at.tagName !== 'INPUT' || !at.form) return
      this.settled()
      const button = [...at.form.elements].find(e => /^(submit|image)$/.test(e.type))
      if (button) this.activate(button)
      else if ([...at.form.elements].filter(e => this.field(e)).length <= 1) at.form.requestSubmit()
    } else if (key === ' ' && presses && at.tagName !== 'A') this.activate(at)
    else if (text && writing) this.insert(text)
    else if (key === 'Backspace' && writing) run('delete')
    else if (key === 'Delete' && writing) run('forwardDelete')
    else if (key === 'Tab') {
      const all = [...doc.querySelectorAll('a[href], button, input, select, textarea, summary, iframe, [tabindex], [contenteditable]')]
        .filter(e => e.tabIndex >= 0 && !e.disabled && e.getClientRects().length)
        .map((e, i) => ({ e, i, t: e.tabIndex || Infinity })).sort((a, b) => a.t - b.t || a.i - b.i).map(o => o.e)
      const next = all.at((all.indexOf(at) + (shift ? -1 : 1)) % all.length)
      if (next) { this.focus(next); if (this.field(next)) next.select() }
    } else if (key === 'Escape') {
      const open = [...doc.querySelectorAll('dialog:modal')].at(-1)
      if (open) { if (open.dispatchEvent(new Event('cancel', { cancelable: true }))) open.close() }
      else [...doc.querySelectorAll(':popover-open')].at(-1)?.hidePopover()
    } else if (step && at.tagName === 'SELECT') {
      const next = at.selectedIndex + step
      if (at.options[next] && !at.options[next].disabled) { at.selectedIndex = next; changed() }
    } else if (step && at.type === 'radio') {
      const group = [...doc.querySelectorAll('input[type=radio]')].filter(r => r.name === at.name && r.form === at.form && !r.disabled)
      const next = group.at((group.indexOf(at) + step) % group.length)
      this.focus(next)
      this.activate(next)
    } else if (step && /^(range|number)$/.test(at.type)) {
      if (key === 'ArrowUp' || key === 'ArrowRight') at.stepUp()
      else at.stepDown()
      changed()
    } else if (writing && (step || key === 'Home' || key === 'End')) {
      const by = /Left|Right/.test(key) ? 'character' : step ? 'line' : 'lineboundary'
      doc.getSelection().modify(shift ? 'extend' : 'move', step > 0 || key === 'End' ? 'forward' : 'backward', by)
    } else {
      const far = { PageDown: innerHeight * 0.9, PageUp: -innerHeight * 0.9, ' ': innerHeight * 0.9, Home: -1e9, End: 1e9, ArrowDown: 40, ArrowUp: -40 }[key]
      if (far) view.scrollBy({ top: far, behavior: 'instant' })
    }
  },

  // ── Files, and the size of things ───────────────────────────────────────
  fileOf(n) { const el = this.fileField(this.node(n)); return el && `${this.number(el)}` },
  pickFile(n) { this.node(n).click() },
  size() { return [innerWidth, innerHeight] },
})
