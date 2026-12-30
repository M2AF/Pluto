// Passes on what a page logs, once an agent may debug it. Runs in the page's own
// world, since that is where its console is: a page can tell, and can say what it
// likes here, as it can in its console.
(() => {
  const to = window.webkit?.messageHandlers?.plutoConsole
  if (!to || console.log.pluto) return
  const say = to.postMessage.bind(to)
  const shown = v => {
    try {
      if (typeof v === 'string') return v
      if (v instanceof Error) return v.stack ? `${v}\n${v.stack}` : `${v}`
      if (v instanceof Element) return v.outerHTML.slice(0, 300)
      if (typeof v === 'object' && v) return JSON.stringify(v) ?? `${v}`
      return String(v)
    } catch { return Object.prototype.toString.call(v) }
  }
  for (const kind of ['log', 'info', 'warn', 'error', 'debug', 'trace', 'dir', 'table', 'assert']) {
    const old = console[kind]
    console[kind] = function (...args) {
      if (kind !== 'assert' || !args[0]) try { say(`${kind === 'warn' ? 'warning' : kind}: ${(kind === 'assert' ? args.slice(1) : args).map(shown).join(' ')}`.slice(0, 4000)) } catch {}
      return old.apply(this, args)
    }
    console[kind].pluto = true
  }
  // WebKitGTK keeps no answers to these two.
  const pass = (method, url, sent, got) => {
    const text = typeof sent === 'string' || sent instanceof URLSearchParams ? `${sent}`.slice(0, 20000) : ''
    say({ method: `${method}`.toUpperCase(), url: new URL(url, document.baseURI).href, sent: text, got: `${got}`.slice(0, 100000) })
  }
  const { fetch } = window
  window.fetch = async function (what, how) {
    const reply = await fetch.apply(this, arguments)
    try {
      const known = what instanceof Request
      if (/json|xml|script|text\/(?!event-stream)/.test(reply.headers.get('content-type'))) {
        reply.clone().text().then(got => pass(how?.method ?? (known ? what.method : 'GET'), known ? what.url : what, how?.body, got)).catch(() => {})
      }
    } catch {}
    return reply
  }
  const asked = new WeakMap()
  const { open, send } = XMLHttpRequest.prototype
  XMLHttpRequest.prototype.open = function (method, url) {
    asked.set(this, [method, url])
    return open.apply(this, arguments)
  }
  XMLHttpRequest.prototype.send = function (sent) {
    this.addEventListener('load', () => {
      try {
        if (/^(text|json)?$/.test(this.responseType)) pass(...asked.get(this), sent, this.responseType === 'json' ? JSON.stringify(this.response) : this.responseText)
      } catch {}
    }, { once: true })
    return send.apply(this, arguments)
  }
  addEventListener('error', e => {
    if (e.target !== window) say(`error: could not load ${e.target.src ?? e.target.href ?? e.target.tagName}`)
    else say(`uncaught: ${shown(e.error ?? e.message)}${e.filename ? ` (${e.filename}:${e.lineno})` : ''}`)
  }, true)
  addEventListener('unhandledrejection', e => say(`uncaught: ${shown(e.reason)}`))
  addEventListener('securitypolicyviolation', e => say(`error: blocked by the page's security policy: ${e.blockedURI} (${e.violatedDirective})`))
})()
