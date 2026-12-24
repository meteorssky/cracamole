// A picture of an open connection, floating next to the toolbar button that switches to it.
import { $ } from '../util/dom.js';

const GAP = 8;
let owner = null;
let clicked = null; // where the pointer was when a host was chosen

export function hidePeek() {
  owner = null;
  $('peek').hidden = true;
}

function showPeek(button, name, shot) {
  owner = button; // also without a picture or room for it, so moving the pointer does not ask again
  if (!shot) return;
  const box = $('peek');
  // A copy: the picture itself may be on the home page at the same time.
  const canvas = box.querySelector('canvas');
  canvas.width = shot.canvas.width;
  canvas.height = shot.canvas.height;
  canvas.getContext('2d').drawImage(shot.canvas, 0, 0);
  $('peek-name').textContent = name;
  $('peek-time').textContent = shot.time;
  button.removeAttribute('title'); // the browser's own tooltip would cover the picture
  box.hidden = false;
  const anchor = button.getBoundingClientRect();
  const inMenu = Boolean(button.closest('#toolbar-menu'));
  const left = inMenu ? anchor.left - box.offsetWidth - GAP * 2
    : Math.min(anchor.left, window.innerWidth - box.offsetWidth - GAP);
  if (left < GAP) {
    box.hidden = true; // no room beside the menu
    return;
  }
  const top = inMenu ? anchor.bottom - box.offsetHeight : anchor.top - box.offsetHeight - GAP;
  box.style.left = left + 'px';
  box.style.top = Math.max(GAP, top) + 'px';
}

// `take` returns { canvas, time } or null, and is asked each time so the picture is current.
export function attachPeek(button, name, take) {
  const hide = () => {
    if (owner === button) hidePeek();
  };
  // Choosing a host puts another button under the resting pointer; that is not a request to see it.
  const over = event => {
    if (event.pointerType === 'touch' || owner === button) return;
    if (clicked && clicked.x === event.clientX && clicked.y === event.clientY) return;
    clicked = null;
    showPeek(button, name, take());
  };
  button.addEventListener('pointerenter', over);
  button.addEventListener('pointermove', over);
  button.addEventListener('click', event => {
    clicked = { x: event.clientX, y: event.clientY };
    hidePeek();
  });
  button.addEventListener('pointerleave', () => {
    if (document.activeElement !== button || !button.matches(':focus-visible')) hide();
  });
  button.addEventListener('focus', () => {
    if (button.matches(':focus-visible')) showPeek(button, name, take());
  });
  button.addEventListener('blur', hide);
  button.addEventListener('keydown', event => {
    if (event.key === 'Escape') hide();
  });
}
