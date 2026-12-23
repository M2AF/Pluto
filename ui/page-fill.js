// Fills one login the user picked. The origin is checked first, before any call
// a page could have replaced, in case the tab moved on since the choice.
if (location.origin !== login.origin) return
const roots = [document]
for (const root of roots) {
  for (const el of root.querySelectorAll('*')) if (el.shadowRoot) roots.push(el.shadowRoot)
}
const inputs = roots.flatMap(inputsIn)
const put = (el, value) => {
  // The prototype's setter, so frameworks that track the value notice.
  Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value').set.call(el, value)
  el.dispatchEvent(new Event('input', { bubbles: true, composed: true }))
  el.dispatchEvent(new Event('change', { bubbles: true }))
}
const password = inputs.find(el => el.type === 'password' && !hint(el).includes('new-password'))
// Some sites ask for the username on a page of its own.
const username = password ? nameFor(password, inputs)
  : inputs.find(el => isName(el) && /username|email/.test(hint(el) + el.type + el.name + el.id))
if (username && login.username && !username.readOnly) put(username, login.username)
if (password) put(password, login.password)
;(password ?? username)?.focus()
