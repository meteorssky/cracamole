// "連線資訊" panel: live quality numbers for the session on screen (like a video player's stats overlay).
import { $, el } from '../util/dom.js';
import { rate } from '../session/stats.js';

let source = () => null; // () => { connection, session } | null
let timer = null;
const cells = {};

const ROWS = [
  ['quality', '連線品質'],
  ['rtt', '延遲（目前）'],
  ['rttAvg', '延遲（平均 / 最低 / 最高）'],
  ['jitter', '抖動'],
  ['lost', '近 1 分鐘遺失'],
  ['down', '下載'],
  ['up', '上傳'],
  ['fps', '畫面更新'],
  ['size', '遠端解析度'],
  ['view', '顯示區域'],
  ['total', '累計流量（收 / 送）'],
  ['uptime', '連線時間'],
  ['protocol', '協定'],
  ['target', '目標'],
];

const ms = value => (value === null ? '—' : value.toFixed(value < 10 ? 1 : 0) + ' ms');
const kbps = value => (value >= 1000 ? (value / 1000).toFixed(2) + ' Mbps' : value.toFixed(0) + ' kbps');

function bytes(value) {
  if (value >= 1048576) return (value / 1048576).toFixed(1) + ' MB';
  if (value >= 1024) return (value / 1024).toFixed(1) + ' KB';
  return value + ' B';
}

function duration(total) {
  const seconds = Math.floor(total / 1000);
  const pad = number => String(number).padStart(2, '0');
  return `${pad(Math.floor(seconds / 3600))}:${pad(Math.floor((seconds % 3600) / 60))}:${pad(seconds % 60)}`;
}

function graph(history) {
  const width = 240;
  const height = 40;
  if (history.length < 2) return '';
  const top = Math.max(100, ...history);
  const points = history
    .map((value, index) => `${((index / (history.length - 1)) * width).toFixed(1)},${(height - (value / top) * height).toFixed(1)}`)
    .join(' ');
  return points;
}

function render() {
  const active = source();
  const snapshot = active?.session?.stats?.();
  if (!snapshot) return;
  const { connection } = active;
  const quality = rate(snapshot);
  cells.quality.textContent = quality.label;
  cells.quality.dataset.level = quality.level;
  cells.rtt.textContent = ms(snapshot.rtt);
  cells.rttAvg.textContent = [snapshot.rttAvg, snapshot.rttMin, snapshot.rttMax].map(ms).join(' / ');
  cells.jitter.textContent = ms(snapshot.jitter);
  cells.lost.textContent = snapshot.lost + ' 次';
  cells.down.textContent = kbps(snapshot.rxKbps);
  cells.up.textContent = kbps(snapshot.txKbps);
  cells.fps.textContent = snapshot.fps.toFixed(1) + ' 次/秒';
  cells.size.textContent = snapshot.width ? `${snapshot.width} × ${snapshot.height}` : '—';
  cells.view.textContent = `${snapshot.mountWidth} × ${snapshot.mountHeight}`;
  cells.total.textContent = `${bytes(snapshot.rxBytes)} / ${bytes(snapshot.txBytes)}`;
  cells.uptime.textContent = duration(snapshot.uptimeMs);
  cells.protocol.textContent = (connection.protocol || '').toUpperCase();
  cells.target.textContent = connection.params?.hostname
    ? connection.params.hostname + (connection.params.port ? ':' + connection.params.port : '')
    : '—';
  $('stats-graph-line').setAttribute('points', graph(snapshot.history));
}

function stop() {
  clearInterval(timer);
  timer = null;
}

export function hideStats() {
  $('stats-panel').hidden = true;
  $('toggle-stats').setAttribute('aria-checked', 'false');
  stop();
}

function showStats() {
  $('stats-panel').hidden = false;
  $('toggle-stats').setAttribute('aria-checked', 'true');
  render();
  stop();
  timer = setInterval(render, 1000);
}

export function initStats(getActive) {
  source = getActive;
  const list = $('stats-list');
  for (const [key, label] of ROWS) {
    cells[key] = el('dd', { class: 'stats__value' }, '—');
    list.append(el('div', { class: 'stats__row' }, el('dt', {}, label), cells[key]));
  }
  $('toggle-stats').addEventListener('click', () => ($('stats-panel').hidden ? showStats() : hideStats()));
  $('close-stats').addEventListener('click', () => {
    hideStats();
    $('toggle-stats').focus();
  });
  $('stats-panel').addEventListener('keydown', event => {
    if (event.key === 'Escape') {
      event.stopPropagation();
      hideStats();
      $('toggle-stats').focus();
    }
  });
}

// Called when the visible session changes so a stale panel never describes another host.
export function refreshStats() {
  if (!$('stats-panel').hidden) render();
}
