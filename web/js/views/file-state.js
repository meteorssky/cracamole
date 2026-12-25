// File state of each session: listing, upload queue and rows. It lives as long as the session's
// tunnel, whether or not that session is on screen; views/files.js draws the one that is.
import { api, ApiError, notifyUnauthorized } from '../api.js';
import { state } from '../state.js';
import { toast } from '../ui/toast.js';
import { parentPath, parseListing } from '../session/files.js';
import {
  createTransport, createUploadQueue, isUnfinished, runUpload, uploadSummary,
} from '../session/upload.js';
import { cancelledText, CHECK_AGAIN, createUploadNotices } from '../session/upload-notices.js';

const views = new Map(); // stage record -> view; removed when its session ends
const interrupted = new Map(); // connection id -> what to say when its panel is shown again
const notices = createUploadNotices({ show: toast });
// isShown(view), onListing(view), onUploads(view), onDone(view, item), onRelease(view),
// onSummary(connectionId, text)
let hooks = null;

export function initFileState(callbacks) {
  hooks = callbacks;
}

export const endpoint = (view, name) => '/sessions/' + encodeURIComponent(view.sid) + '/files/' + name;
export const messageOf = error => (error instanceof ApiError ? error.message : '操作失敗，請再試一次。');

// The connection may have been renamed since the session was opened.
function nameOf({ connection }) {
  return (state.get('connections') || []).find(item => item.id === connection.id)?.name ?? connection.name;
}

// Counts for the library, and a toast for what happened out of sight.
function track(view) {
  const { id } = view.record.connection;
  for (const item of view.queue.items) {
    if (view.seen.get(item.id) === item.state) continue;
    view.seen.set(item.id, item.state);
    if (['done', 'failed', 'conflict'].includes(item.state) && !hooks.isShown(view)) {
      notices.add(id, nameOf(view.record), item, item.state);
    }
  }
  const summary = uploadSummary(view.queue.items);
  if (summary === view.summary) return;
  view.summary = summary;
  hooks.onSummary(id, summary);
}

function createView(record) {
  const view = {
    record,
    sid: record.session.fileSessionId,
    listing: null,
    loading: false,
    wanted: null, // the path last asked for
    error: '',
    notice: '',
    request: 0,
    rows: new Map(), // upload id -> row, while on screen
    seen: new Map(), // upload id -> last state
    summary: '',
    panelOpen: false,
    released: false,
  };
  const transport = createTransport(view.sid, { onUnauthorized: () => notifyUnauthorized() });
  view.queue = createUploadQueue({
    run: (item, signal, callbacks) => runUpload({
      transport, signal, ...callbacks, file: item.file, path: item.path, overwrite: item.overwrite,
      // To the tunnel of the session that uploads, on screen or not.
      onReport: (kind, ...values) => record.session.report?.(kind, ...values),
    }),
    onChange: () => {
      track(view);
      if (hooks.isShown(view)) hooks.onUploads(view);
    },
    onDone: item => {
      if (hooks.isShown(view)) hooks.onDone(view, item);
      // Refresh the directory the user is in or heading to, never pull them back.
      const shown = view.loading ? view.wanted : view.listing?.path;
      if (shown && parentPath(item.path) === shown) load(view, shown);
    },
  });
  return view;
}

export function viewOf(record) {
  let view = views.get(record);
  if (!view) {
    view = createView(record);
    views.set(record, view);
  }
  return view;
}

export async function load(view, path) {
  const request = ++view.request;
  const render = () => {
    if (hooks.isShown(view)) hooks.onListing(view);
  };
  view.loading = true;
  view.wanted = path;
  view.error = '';
  render();
  let listing = null;
  let error = '';
  try {
    listing = parseListing(await api(endpoint(view, 'list'), { method: 'POST', body: { path } }));
    if (!listing) error = '伺服器的回應無法辨識，請重新整理。';
  } catch (failure) {
    error = messageOf(failure);
  }
  if (view.released || request !== view.request) return; // session ended or a newer request
  view.loading = false;
  view.error = error;
  if (listing) view.listing = listing;
  render();
}

export const unfinishedUploads = record =>
  views.get(record)?.queue.items.filter(isUnfinished).length ?? 0;

/**
 * The session has ended: cancel its uploads and forget everything, including the chosen files.
 * Returns true when that cancelled something, which is then already announced.
 */
export function releaseFiles(record) {
  const view = views.get(record);
  if (!view) return false;
  const { id } = record.connection;
  const count = unfinishedUploads(record);
  views.delete(record);
  view.released = true;
  view.queue.dispose(); // aborts the requests; each upload then tells the server
  view.listing = null;
  view.rows.clear();
  view.seen.clear();
  hooks.onRelease(view);
  hooks.onSummary(id, '');
  if (!count) return false;
  const name = nameOf(record);
  interrupted.set(id, `「${name}」${cancelledText(count)}。${CHECK_AGAIN}`);
  notices.cancelled(id, name, count);
  return true;
}

export function takeInterrupted(connectionId) {
  const message = interrupted.get(connectionId);
  interrupted.delete(connectionId);
  return message;
}

// A panel opened on another session takes the corner; do not reopen this one over it.
export function forgetOpenPanels() {
  for (const view of views.values()) view.panelOpen = false;
}

/** Drop pending upload toasts (logout): file names must not show up afterwards. */
export const clearUploadNotices = () => notices.clear();
