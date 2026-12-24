// Protocol catalogue, loaded once from the server (GET /api/protocols) after login.
// The server is the only place that knows which protocols exist, their label, default port,
// accepted parameters and which server identity (host key / certificate) can be pinned.
import { api } from '../api.js';

let catalogue = [];

export async function loadProtocols() {
  catalogue = await api('/protocols');
  return catalogue;
}

export const allProtocols = () => catalogue;

// Parse only connection addresses, never a URI containing a password, path or query.
export function quickAddress(value, defaultProtocol = 'ssh') {
  let text = value.trim();
  if (!text || text.length > 320) return null;
  // This is an address convenience, not a shell parser: accept only the explicit
  // `ssh -p PORT [USER@]HOST` shape, with no quoting, extra options or command.
  if (/^ssh\s/i.test(text)) {
    const command = text.match(/^ssh\s+-p\s+([0-9]{1,5})\s+([^\s]+)$/i);
    if (!command || /^-/.test(command[2]) || /['"`$;&|\\]/.test(command[2]) ||
        /:/.test(command[2].replace(/\[[0-9a-fA-F:.]+\]/, ''))) return null;
    text = 'ssh://' + command[2] + ':' + command[1];
  }
  const match = text.match(/^(?:([a-z][a-z0-9+.-]*):\/\/)?(?:([^@:\s/?#]+)@)?(\[[0-9a-fA-F:.]+\]|[^:\s/?#@]+)(?::([0-9]{1,5}))?$/i);
  if (!match) return null;
  const protocol = (match[1] || defaultProtocol).toLowerCase();
  if (!find(protocol) || (match[4] && (Number(match[4]) < 1 || Number(match[4]) > 65535))) return null;
  const hostname = match[3].startsWith('[') ? match[3].slice(1, -1) : match[3];
  if (!hostname || hostname.length > 255 || hostname.includes('\\')) return null;
  let username = match[2] || '';
  if (match[1] && username.includes('%')) {
    try {
      username = decodeURIComponent(username);
    } catch {
      return null;
    }
  }
  if (username.includes(':') || /[\u0000-\u001f\u007f]/.test(username)) return null;
  let domain = '';
  if (protocol === 'rdp' && username.includes('\\')) {
    const parts = username.split('\\');
    if (parts.length !== 2 || !parts[0] || !parts[1]) return null;
    [domain, username] = parts;
  }
  return {
    protocol, username, domain, hostname, port: match[4] || '',
    explicit: Boolean(match[1] || match[2] || match[4]),
    protocolExplicit: Boolean(match[1]),
  };
}

const find = name => catalogue.find(protocol => protocol.name === name);

export function protocolLabel(protocol) {
  return find(protocol)?.label || String(protocol).toUpperCase();
}

export function defaultPort(protocol) {
  const port = find(protocol)?.default_port;
  return port ? String(port) : '';
}

/** Parameter names the protocol accepts; the server rejects any others. */
export function protocolArgs(protocol) {
  return new Set(find(protocol)?.args || []);
}

/** 'host-key', 'certificate' or null when the protocol has no server identity to pin. */
export function identityKind(protocol) {
  return find(protocol)?.identity || null;
}

export function endpoint(connection) {
  const params = connection.params || {};
  const user = params.username ? params.username + '@' : '';
  const port = params.port || defaultPort(connection.protocol);
  return user + params.hostname + (port ? ':' + port : '');
}

// ---- Editor prefill decisions: pure functions, no DOM. Secrets never pass through here. ----

export const EDITOR_MEMORY_KEY = 'cracamole.editor.v1';
const authChoice = auth => (auth === 'key' || auth === 'vault' ? auth : 'password');
const emptyMemory = () => ({ protocol: '', users: {}, auth: 'password' });

function browserStorage() {
  try {
    return globalThis.localStorage || null;
  } catch {
    return null; // storage disabled by the browser
  }
}

/** Last used protocol, user name per protocol and SSH auth method; never fails. */
export function readEditorMemory(storage = browserStorage()) {
  try {
    const data = JSON.parse(storage.getItem(EDITOR_MEMORY_KEY));
    const users = Object.entries(data?.users || {})
      .filter(([, user]) => typeof user === 'string' && user.length <= 255);
    return {
      protocol: typeof data?.protocol === 'string' ? data.protocol : '',
      users: Object.fromEntries(users),
      auth: authChoice(data?.auth),
    };
  } catch {
    return emptyMemory(); // unavailable storage or damaged JSON
  }
}

/** Only the whitelisted, non-secret fields are written. Returns false when it cannot be stored. */
export function rememberEditor({ protocol, username, auth }, storage = browserStorage()) {
  const memory = readEditorMemory(storage);
  memory.protocol = protocol;
  memory.users = { ...memory.users, [protocol]: username };
  if (protocol === 'ssh') memory.auth = authChoice(auth);
  try {
    storage.setItem(EDITOR_MEMORY_KEY, JSON.stringify(memory));
    return true;
  } catch {
    return false; // disabled or over quota: remembering is only a convenience
  }
}

export function rememberedUser(memory, protocol) {
  return Object.hasOwn(memory.users, protocol) ? memory.users[protocol] : '';
}

/** A port the user typed stays; an automatic (or empty) one follows the protocol. */
export function portForProtocol(current, typed, fallback) {
  return typed && current.trim() ? current : fallback;
}

/** A blank connection name becomes the host name, within the 120 character limit. */
export function effectiveName(name, hostname, group = '') {
  if (name.trim()) return name.trim();
  const room = 120 - (group ? Array.from(group).length + 3 : 0);
  return Array.from(hostname.trim()).slice(0, Math.max(room, 0)).join('').trim();
}

/**
 * `configured` is the saved connection's configured_secrets, or null for a new connection;
 * `keyId` is its key vault reference.
 */
export function defaultAuth(configured, remembered = 'password', keyId = '') {
  if (keyId) return 'vault';
  if (configured) return configured.includes('private-key') ? 'key' : 'password';
  return authChoice(remembered);
}

export function otherAuthSaved(configured, auth) {
  if (auth === 'vault') return configured.length > 0;
  return auth === 'key'
    ? configured.includes('password')
    : configured.includes('private-key') || configured.includes('passphrase');
}

/**
 * Decides which fields a parsed quickAddress() replaces; null means "leave as it is".
 * A user name typed by hand is only replaced when the address names one itself.
 * port '' means "back to the protocol's default".
 */
export function planAddress(address, { userTyped = false, memory = emptyMemory() } = {}) {
  if (!address?.explicit) return null;
  const protocol = address.protocolExplicit ? address.protocol : null;
  let username = null;
  let domain = null;
  if (address.username) {
    username = address.username;
    domain = address.domain;
  } else if (protocol && !userTyped) {
    username = rememberedUser(memory, protocol);
    domain = '';
  }
  return {
    protocol, username, domain,
    hostname: address.hostname,
    port: address.port || (protocol ? '' : null),
  };
}
