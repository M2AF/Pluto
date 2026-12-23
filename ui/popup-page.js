// Runs first in an extension's popup, after popup-tabs.js: tells the host how
// large the popup wants to be.
const size = () => {
  const { documentElement: html, body } = document
  if (!body) return [0, 0]
  const before = html.style.width
  html.style.width = 'max-content'
  const css = getComputedStyle(body)
  const w = body.getBoundingClientRect().width + parseFloat(css.marginLeft) + parseFloat(css.marginRight)
  html.style.width = before
  const h = body.getBoundingClientRect().height + parseFloat(css.marginTop) + parseFloat(css.marginBottom)
  return [w, h]
}
let last = ''
const tell = () => {
  const now = size()
  if (String(now) !== last) { last = String(now); window.chrome.webview?.postMessage(now) }
}
addEventListener('load', () => { tell(); new ResizeObserver(tell).observe(document.body) })
