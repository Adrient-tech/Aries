//! Popover API: light dismiss.
//!
//! `popover`, `showPopover()`, `hidePopover()`, `togglePopover()`, `popovertarget`,
//! `beforetoggle`/`toggle` and top-layer placement are implemented natively in
//! `native_bridge/element/popover.rs`. What the native code does not do is close
//! `popover=auto` popovers when the user clicks outside them or presses Escape.
//! This module adds exactly that, following the HTML "light dismiss open
//! popovers" steps: the popover stack is rebuilt from `toggle` events, a click
//! counts only when pointer-down and pointer-up land in the same popover chain,
//! and the invoker button of a popover counts as inside it.

pub(super) const JS: &str = r####"
if (typeof global.HTMLElement !== 'function' || !global.HTMLElement.prototype.showPopover) return;
const doc = global.document;
const open = []; // open auto popovers, oldest first

function isAuto(element) {
  const value = element.getAttribute('popover');
  return value !== null && (value === '' || value.toLowerCase() === 'auto');
}
function isOpenNow(element) {
  try { return element.matches(':popover-open'); } catch (error) { return open.includes(element); }
}
function parentOf(node) {
  if (node.assignedSlot) return node.assignedSlot;
  if (node.parentNode) return node.parentNode;
  return node.host || null; // shadow root -> host
}
function invokerTarget(element) {
  if (element.popoverTargetElement) return element.popoverTargetElement;
  const id = element.getAttribute && element.getAttribute('popovertarget');
  return id ? (element.getRootNode().getElementById ? element.getRootNode().getElementById(id) : null) : null;
}
// Index in `open` of the topmost popover that contains `node` or is invoked by an ancestor of it.
function topmostIndex(node) {
  let best = -1;
  for (let current = node; current; current = parentOf(current)) {
    const direct = open.indexOf(current);
    if (direct > best) best = direct;
    if (current.nodeType === 1) {
      const target = invokerTarget(current);
      const viaInvoker = target ? open.indexOf(target) : -1;
      if (viaInvoker > best) best = viaInvoker;
    }
  }
  return best;
}
function hideAbove(index) {
  for (let i = open.length - 1; i > index; i--) {
    const popover = open[i];
    try { popover.hidePopover(); } catch (error) {}
    open.splice(open.indexOf(popover), 1);
  }
}

doc.addEventListener('toggle', (event) => {
  const element = event.target;
  if (!element || element.nodeType !== 1 || !element.hasAttribute('popover')) return;
  const at = open.indexOf(element);
  if (event.newState === 'open') {
    if (at < 0 && isAuto(element)) open.push(element);
  } else if (at >= 0) {
    open.splice(at, 1);
  }
}, true);

let downTarget = null;
const eventTarget = (event) => (event.composedPath && event.composedPath()[0]) || event.target;
const onDown = (event) => { if (event.isTrusted) downTarget = eventTarget(event); };
const onUp = (event) => {
  if (!event.isTrusted) return;
  const down = downTarget; downTarget = null;
  for (let i = open.length - 1; i >= 0; i--) if (!open[i].isConnected || !isOpenNow(open[i])) open.splice(i, 1);
  if (!open.length) return;
  const up = eventTarget(event);
  const upIndex = topmostIndex(up);
  // A press that started in one popover chain and ended in another is not a dismissal.
  if (down && topmostIndex(down) !== upIndex) return;
  hideAbove(upIndex);
};
if (typeof global.PointerEvent === 'function') {
  doc.addEventListener('pointerdown', onDown, true);
  doc.addEventListener('pointerup', onUp, true);
} else {
  doc.addEventListener('mousedown', onDown, true);
  doc.addEventListener('mouseup', onUp, true);
}
doc.addEventListener('keydown', (event) => {
  if (event.key !== 'Escape' || !event.isTrusted || event.defaultPrevented || !open.length) return;
  const top = open[open.length - 1];
  try { top.hidePopover(); } catch (error) {}
  const at = open.indexOf(top);
  if (at >= 0) open.splice(at, 1);
}, true);
"####;
