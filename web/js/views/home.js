// The stage while no session is on it: a summary of the library and the hosts used last.
import { $, el } from '../util/dom.js';
import { allProtocols, endpoint, identityKind, protocolLabel } from '../util/protocols.js';

const RECENT_LIMIT = 6;

// A host whose identity can be checked, but nothing has been saved to check it against.
export function lacksIdentity(connection, kind) {
  if (!kind) return false;
  return !connection.params[kind === 'host-key' ? 'host-key' : 'server-cert-sha256'];
}

// Pure: "今天 14:32", "12/24 14:32", or with the year when it is another one.
export function usedText(time, now = Date.now()) {
  if (!Number.isFinite(time)) return '';
  const then = new Date(time);
  const today = new Date(now);
  const clock = String(then.getHours()).padStart(2, '0') + ':' + String(then.getMinutes()).padStart(2, '0');
  const day = (then.getMonth() + 1) + '/' + then.getDate();
  if (then.getFullYear() !== today.getFullYear()) return then.getFullYear() + '/' + day;
  return (then.getMonth() === today.getMonth() && then.getDate() === today.getDate() ? '今天' : day) + ' ' + clock;
}

function fact(label, value) {
  return el('div', { class: 'home__fact' }, el('dt', {}, label), el('dd', {}, String(value)));
}

/**
 * @param {object} options
 * @param {Array<object>} options.connections  every saved host
 * @param {Array<object>} options.recent  hosts used before and not open now, newest first
 * @param {number} options.openCount
 * @param {(id:string) => number|undefined} options.lastUsed
 * @param {(connection:object) => void} options.onOpen
 */
export function renderHome({ connections, recent, openCount, lastUsed, onOpen }) {
  $('terminal-placeholder').dataset.home = String(connections.length > 0);
  $('home-facts').hidden = connections.length === 0;
  const unchecked = connections.filter(connection => lacksIdentity(connection, identityKind(connection.protocol))).length;
  $('home-facts').replaceChildren(
    fact('主機', connections.length),
    fact('已開啟', openCount),
    ...allProtocols().map(({ name }) => [name, connections.filter(item => item.protocol === name).length])
      .filter(([, count]) => count > 0).map(([name, count]) => fact(protocolLabel(name), count)),
    ...(unchecked ? [fact('未保存主機身分', unchecked)] : []),
  );
  const shown = recent.slice(0, RECENT_LIMIT);
  $('home-recent').hidden = shown.length === 0;
  const list = $('home-recent').querySelector('ul');
  const focusedId = list.contains(document.activeElement) ? document.activeElement.dataset.recentId : null;
  list.replaceChildren(...shown.map(connection => {
    const used = usedText(lastUsed(connection.id));
    return el('li', {}, el('button', {
      class: 'home__host', type: 'button', 'data-recent-id': connection.id,
      title: connection.name + '\n' + endpoint(connection), onclick: () => onOpen(connection),
    },
    el('span', { class: 'home__name' }, el('span', { class: 'visually-hidden' }, '開啟 '), connection.name),
    el('span', { class: 'badge', 'data-protocol': connection.protocol }, protocolLabel(connection.protocol)),
    el('span', { class: 'home__endpoint' }, endpoint(connection)),
    used ? el('span', { class: 'home__used' }, used) : null));
  }));
  if (focusedId) {
    const button = [...list.querySelectorAll('button')].find(item => item.dataset.recentId === focusedId);
    (button || $('library-search')).focus({ preventScroll: true });
  }
}
