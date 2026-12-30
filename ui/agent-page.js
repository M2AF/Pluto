// What Pluto needs to know about a page while an AI agent uses it. Pasted by
// src/app/agent/page.rs into a world of its own, where the page cannot change
// it. The page is still untrusted: it can mislabel its own buttons.
({
  // ── Would the user want to be asked first? ──────────────────────────────
  // Words are matched whole. English, then Spanish, French, German, Italian and
  // Portuguese; the form rule below is what covers other languages.
  WORDS: Object.entries({
    pay: 'buy|pay|purchase|check ?out|place (the |your |my )?order|order now|order and pay|donate|subscribe|place bid|book now|reserve|upgrade|start (free )?trial|comprar|pagar|acheter|payer|commander|kaufen|bezahlen|bestellen|zahlungspflichtig|acquista|paga|finalizar compra',
    send: 'send|post|publish|submit|invite|tweet|apply|enviar|publicar|envoyer|publier|soumettre|senden|absenden|veröffentlichen|invia|pubblica',
    delete: 'delete|remove|erase|deactivate|unsubscribe|terminate|empty trash|close account|cancel (my |your |the )?(order|subscription|plan|account|membership|booking)|eliminar|borrar|supprimer|löschen|elimina|excluir',
    agree: 'confirm|approve|authori[sz]e|accept|agree|i agree|sign up|sign and .*|sign document|create (an |my |your )?account|register|transfer|withdraw|grant( access)?|confirmar|aceptar|confirmer|accepter|bestätigen|akzeptieren|conferma|accetta|aceitar',
  }).map(([kind, words]) => [kind, new RegExp(`(?<!\\p{L})(${words})(?!\\p{L})`, 'iu')]),

  up(el) { return el.parentElement ?? el.getRootNode()?.host ?? null },
  closest(el, selector) {
    for (let at = el; at; at = this.up(at)) if (at.matches?.(selector)) return at
    return null
  },
  within(outer, inner) {
    for (let at = inner; at; at = this.up(at)) if (at === outer) return true
    return false
  },
  label(el) {
    const text = el.getAttribute?.('aria-label') || (el.tagName === 'INPUT' ? /^(submit|button|reset)$/.test(el.type) && el.value : el.innerText) || el.title || el.querySelector?.('[aria-label]')?.getAttribute('aria-label') || el.querySelector?.('img[alt]')?.alt || ''
    return text.replace(/\s+/g, ' ').trim().slice(0, 80)
  },
  fields(form) {
    return [...form.elements ?? []].filter(e => /^(INPUT|TEXTAREA|SELECT)$/.test(e.tagName) && !/^(hidden|submit|button|image|reset|checkbox|radio)$/.test(e.type) && e.getClientRects().length)
  },
  /** Sending this form does more than look something up or sign in. */
  matters(form) {
    if (!form) return false
    const fields = this.fields(form)
    if (!fields.length) return form.method === 'post'
    if (form.getAttribute('role') === 'search' || fields.some(f => f.type === 'search' || f.getAttribute('role') === 'searchbox')) return false
    if (/^get$/i.test(form.getAttribute('method') ?? '') && !fields.some(f => f.tagName === 'TEXTAREA')) return false
    const passwords = fields.filter(f => f.type === 'password')
    if (passwords.length === 1 && fields.length <= 3 && !/new-password/.test(passwords[0].autocomplete)) return false
    return true
  },
  kindOf(label) { return this.WORDS.find(([, words]) => words.test(label))?.[0] },

  /** Null, or why to ask and what the thing is called. */
  click(el) {
    if (el.nodeType !== 1) el = el.parentElement ?? el
    const file = this.closest(el, 'input[type=file]') ?? (el => el?.control?.type === 'file' ? el : null)(this.closest(el, 'label'))
    if (file) return { kind: 'file', label: '' }
    if (el.tagName === 'IFRAME' || el.tagName === 'FRAME') return { kind: 'frame', label: (() => { try { return new URL(el.src).host } catch { return '' } })() }
    const on = this.closest(el, 'button, a, summary, input, select, textarea, label, [role=button], [role=menuitem], [role=link], [role=switch], [onclick]')
    // Clickable things that do not say so still have a label.
    const at = on ?? el
    if (at.matches?.('input:not([type=submit]):not([type=button]):not([type=image]), select, textarea, summary')) return null
    const label = this.label(at)
    if (!on && label.length > 40) return null
    const kind = label.length <= 80 ? this.kindOf(label) : null
    const link = at.tagName === 'A' && /^https?:/.test(at.href) && !at.getAttribute('href').startsWith('#')
    if (link) return kind === 'delete' && label.split(' ').length <= 4 ? { kind, label } : null
    if (kind) return { kind, label }
    const submits = at.form && (at.type === 'submit' || at.type === 'image')
    return submits && this.matters(at.form) ? { kind: 'form', label } : null
  },
  focused() {
    let at = document.activeElement
    while (at?.shadowRoot?.activeElement) at = at.shadowRoot.activeElement
    return at
  },
  /** The same for a key that activates or submits: Enter, or Space on a button. */
  key(key) {
    const at = this.focused()
    if (!at || at === document.body) return null
    if (/^(IFRAME|FRAME)$/.test(at.tagName)) return this.click(at)
    if (at.matches('button, a, input[type=submit], input[type=button], input[type=image], input[type=file], [role=button], [role=menuitem], summary')) return this.click(at)
    if (key === ' ') return null
    // Where Enter usually sends a message.
    if (at.isContentEditable || (at.tagName === 'TEXTAREA' && !at.form)) return { kind: 'send', label: this.label(at) || 'this text' }
    if (at.tagName === 'TEXTAREA' || !at.form) return null
    const button = [...at.form.elements].find(e => e.type === 'submit' || e.type === 'image')
    const risk = button && this.click(button)
    return risk ?? (this.matters(at.form) ? { kind: 'form', label: '' } : null)
  },

  // ── Reaching things ─────────────────────────────────────────────────────
  /** Null when a click there lands on `el`, else what is in the way. */
  covered(el, hit) {
    if (!hit) return null
    const label = this.closest(el, 'label')
    if (this.within(el, hit) || this.within(hit, el) || (label && this.within(label, hit)) || [...el.labels ?? []].some(l => this.within(l, hit))) return null
    const at = hit.nodeType === 1 ? hit : hit.parentElement
    return this.label(at) || at.tagName.toLowerCase()
  },
  describe(el) {
    return { password: el.type === 'password', readonly: !!(el.readOnly || el.disabled) }
  },
  /** Ready to be typed into. True when the value was set here instead. */
  prepare(el, text, append) {
    el.focus()
    if (el.tagName === 'INPUT' && /^(date|time|month|week|datetime-local|color|range)$/.test(el.type)) {
      Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value').set.call(el, text)
      el.dispatchEvent(new Event('input', { bubbles: true, composed: true }))
      el.dispatchEvent(new Event('change', { bubbles: true }))
      return true
    }
    if (/^(INPUT|TEXTAREA)$/.test(el.tagName)) {
      if (append) { try { el.setSelectionRange(el.value.length, el.value.length) } catch {} }
      else el.select()
    } else {
      const range = el.ownerDocument.createRange()
      range.selectNodeContents(el)
      if (append) range.collapse(false)
      const selection = el.ownerDocument.getSelection()
      selection.removeAllRanges()
      selection.addRange(range)
    }
    return false
  },
  choose(el, wanted) {
    if (el.tagName !== 'SELECT') return { error: 'This is not a plain drop-down list. Click it, then click the option.' }
    const norm = s => s.replace(/\s+/g, ' ').trim().toLowerCase()
    const options = [...el.options]
    const at = options.find(o => o.value === wanted) ?? options.find(o => norm(o.text) === norm(wanted)) ?? options.find(o => norm(o.text).includes(norm(wanted)))
    if (!at) return { error: `No such option. There are: ${options.slice(0, 60).map(o => o.text.trim()).join(' | ')}` }
    if (el.multiple) at.selected = true
    else Object.getOwnPropertyDescriptor(HTMLSelectElement.prototype, 'value').set.call(el, at.value)
    el.dispatchEvent(new Event('input', { bubbles: true, composed: true }))
    el.dispatchEvent(new Event('change', { bubbles: true }))
    return { chosen: at.text.trim() }
  },
  /** The file field a button or drop zone stands for. */
  fileField(el) {
    if (el.matches('input[type=file]')) return el
    if (el.control?.type === 'file') return el.control
    for (let at = el; at; at = this.up(at)) {
      const found = at.querySelectorAll?.('input[type=file]') ?? []
      if (found.length) return found.length === 1 ? found[0] : null
    }
    return null
  },

  // ── The page as a whole ─────────────────────────────────────────────────
  text() {
    const main = document.querySelector('main, [role=main], article')
    const all = document.body?.innerText ?? ''
    const part = main?.innerText ?? ''
    return part.length > 400 || part.length > all.length / 2 ? part : all
  },
  everything() { return document.body?.innerText ?? '' },
  mark(name) { performance.mark(name) },
  ratio() { return devicePixelRatio },
  /** The browser's own measurements of this page load. */
  async vitals() {
    const seen = type => new Promise(done => {
      if (!PerformanceObserver.supportedEntryTypes.includes(type)) return done(null)
      try {
        const watch = new PerformanceObserver(list => { watch.disconnect(); done(list.getEntries()) })
        watch.observe({ type, buffered: true })
        setTimeout(() => { watch.disconnect(); done([]) }, 300)
      } catch { done([]) }
    })
    const [paints, largest, shifts, tasks] = await Promise.all(['paint', 'largest-contentful-paint', 'layout-shift', 'longtask'].map(seen))
    const page = performance.getEntriesByType('navigation')[0]
    const ms = n => n === undefined ? 'not seen' : `${Math.round(n)} ms`
    const lcp = largest?.at(-1)
    return {
      'First response': ms(page?.responseStart),
      'DOM ready': ms(page?.domContentLoadedEventEnd),
      'Loaded': ms(page?.loadEventEnd),
      'First contentful paint': ms(paints?.find(p => p.name === 'first-contentful-paint')?.startTime),
      'Largest contentful paint': !largest ? 'not measured here' : ms(lcp?.startTime) + (lcp?.element ? ` (${lcp.element.tagName.toLowerCase()})` : ''),
      'Layout shift': !shifts ? 'not measured here' : shifts.filter(s => !s.hadRecentInput).reduce((n, s) => n + s.value, 0).toFixed(3),
      'Long tasks': !tasks ? 'not measured here' : `${tasks.length}, ${ms(tasks.reduce((n, t) => n + t.duration, 0))} in all`,
      'Elements': document.querySelectorAll('*').length,
    }
  },
  /** Resolves once nothing has changed for a moment. */
  quiet(still, most) {
    return new Promise(done => {
      const end = () => { watch.disconnect(); clearTimeout(timer); clearTimeout(limit); done(true) }
      let timer = setTimeout(end, still)
      const limit = setTimeout(end, most)
      const watch = new MutationObserver(() => { clearTimeout(timer); timer = setTimeout(end, still) })
      watch.observe(document, { subtree: true, childList: true, attributes: true, characterData: true })
    })
  },
  scroll(screens) {
    const before = scrollY
    scrollBy({ top: innerHeight * screens, behavior: 'instant' })
    const all = document.documentElement.scrollHeight
    return { moved: Math.round(scrollY - before), top: Math.round(scrollY), screen: innerHeight, all }
  },
})
