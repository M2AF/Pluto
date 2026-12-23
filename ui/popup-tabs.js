// In Chrome a popup belongs to the window of the tab below it. In Pluto it is a
// window of its own, so an extension asking for the current tab would find its
// own popup. This points it at the page instead, in the popup and in the
// extension's background worker. `page` is the page's address; `own` is the
// popup's tab id. Once the popup is gone, it changes nothing.
for (const tabs of new Set([globalThis.chrome?.tabs, globalThis.browser?.tabs])) {
  if (!tabs?.query) continue
  const query = tabs.plutoQuery ??= tabs.query.bind(tabs)
  const ask = async ({ windowType, ...info }) => {
    // The engine calls every window of Pluto's a popup, so "normal" finds none.
    if (windowType && windowType !== 'normal') info.windowType = windowType
    const [self, found] = [await own, await query(info)]
    if (!found.some(t => t.id === self)) return found
    const rest = found.filter(t => t.id !== self)
    if (rest.length && !info.active) return rest
    const all = (await query({})).filter(t => t.id !== self)
    const here = all.filter(t => t.url === page)
    const [current] = (here.length ? here : all).sort((a, b) => (b.lastAccessed ?? 0) - (a.lastAccessed ?? 0))
    return current ? [current, ...rest.filter(t => t.id !== current.id)] : rest
  }
  tabs.query = (info, done) => {
    const found = ask(info ?? {})
    if (typeof done !== 'function') return found
    found.then(done)
  }
}
