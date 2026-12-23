// Shared by page-watch.js and page-fill.js; pasted into each by src/app.rs.
// Runs inside web pages, so everything here must tolerate a hostile page.
function shown(el) {
  return el.isConnected && el.getClientRects().length > 0 && getComputedStyle(el).visibility !== 'hidden'
}
function inputsIn(root) {
  return [...root.querySelectorAll('input')].filter(el => !el.disabled && shown(el))
}
function isName(el) {
  return /^(text|email|tel|)$/.test(el.getAttribute('type')?.toLowerCase() ?? '')
}
function hint(el) {
  return el.getAttribute('autocomplete')?.toLowerCase() ?? ''
}
// The username box that goes with a password box: a labelled one, else the nearest before it.
function nameFor(password, inputs) {
  const near = inputs.filter(el => isName(el) && el.form === password.form)
  return near.find(el => /username|email/.test(hint(el)))
    ?? near.filter(el => el.compareDocumentPosition(password) & 4).pop()
}
