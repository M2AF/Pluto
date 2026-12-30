// Notices logins being typed, so Pluto can offer to save them. It only ever
// sends: nothing from the vault reaches a page except through page-fill.js.
if (window.top !== window || !/^https?:$/.test(location.protocol)) return
const bridge = window.chrome?.webview ?? window.webkit?.messageHandlers?.pluto
if (!bridge) return
const send = bridge.postMessage.bind(bridge)
// WebKitGTK does not say which page a message is from.
const post = message => send({ ...message, origin: location.origin })
let last = null
let checks = 0

function attempt(target) {
  const roots = new Set([document, target.getRootNode()])
  const inputs = [...roots].flatMap(inputsIn)
  const filled = inputs.filter(el => el.type === 'password' && el.value)
  if (!filled.length) return
  // Sign-up and change-password forms: the new password, not the old one.
  const fresh = filled.find(el => hint(el).includes('new-password'))
  const twin = filled.length > 1 && filled.at(-1).value === filled.at(-2).value ? filled.at(-1) : null
  const password = fresh ?? twin ?? filled[0]
  last = password
  post({ t: 'login', username: nameFor(password, inputs)?.value.trim() ?? '', password: password.value })
  if (!checks) setTimeout(check, 500)
  checks = 20
}
// The password box going away is the best available sign that a login worked.
function check() {
  if (!shown(last)) { checks = 0; post({ t: 'settled' }) }
  else if (--checks > 0) setTimeout(check, 500)
}

addEventListener('submit', e => { if (e.isTrusted) attempt(e.composedPath()[0]) }, true)
addEventListener('keydown', e => {
  const at = e.composedPath()[0]
  if (e.isTrusted && e.key === 'Enter' && at instanceof HTMLInputElement) attempt(at)
}, true)
addEventListener('click', e => {
  if (!e.isTrusted) return
  const button = e.composedPath().find(el => el instanceof Element && el.matches('button, input[type=submit], input[type=button], [role=button]'))
  if (button) attempt(button)
}, true)
addEventListener('focusin', e => {
  const at = e.composedPath()[0]
  if (!e.isTrusted || !(at instanceof HTMLInputElement)) return
  const login = at.type === 'password' ? !hint(at).includes('new-password')
    : isName(at) && (hint(at).includes('username') || !!at.form?.querySelector('input[type=password]'))
  if (login) post({ t: 'field' })
}, true)
addEventListener('load', () => setTimeout(() => {
  if (!inputsIn(document).some(el => el.type === 'password')) post({ t: 'settled' })
}, 700))
// A page with something typed into it is never closed to save memory. Frames
// cannot be seen into, so using one counts.
let edited = false
const edit = () => { if (!edited) { edited = true; post({ t: 'edited' }) } }
addEventListener('input', e => { if (e.isTrusted) edit() }, true)
addEventListener('blur', () => { if (document.activeElement instanceof HTMLIFrameElement) edit() })
