// Host information for SSH sessions: the `sysinfo` instruction in both directions. The server is
// not trusted to be well formed, and nothing here may throw into the tunnel (that would end the
// session).

const OPCODE = 'sysinfo';
const REASONS = ['unsupported', 'refused', 'timeout', 'failed'];
const MAX_INTERFACES = 16;
const MAX_FILESYSTEMS = 20;

// Only these connections ask the server to negotiate the instruction (`?sysinfo=1`).
export function sysinfoEnabled(connection) {
  return connection?.protocol === 'ssh' && connection.params?.['enable-system-info'] === 'true';
}

const INVALID = Symbol('invalid');
const isObject = value => typeof value === 'object' && value !== null && !Array.isArray(value);
const text = value => (typeof value === 'string' ? value : INVALID);
const amount = value => (Number.isFinite(value) && value >= 0 ? value : INVALID);
const integer = value => (Number.isInteger(value) && value >= 0 ? value : INVALID);
const percent = value => (Number.isFinite(value) && value >= 0 && value <= 100 ? value : INVALID);

// null (or absent) means "not available" and stays null; anything else must pass the check.
const optional = check => value => (value === null || value === undefined ? null : check(value));

// An object whose listed members must all be present and valid.
const record = shape => value => {
  if (!isObject(value)) return INVALID;
  const out = {};
  for (const [key, check] of Object.entries(shape)) {
    out[key] = check(value[key]);
    if (out[key] === INVALID) return INVALID;
  }
  return out;
};

const list = (check, limit) => value => {
  if (!Array.isArray(value)) return INVALID;
  const out = value.slice(0, limit).map(check);
  return out.includes(INVALID) ? INVALID : out;
};

const load = value => {
  const values = list(amount, 4)(value);
  return values !== INVALID && values.length === 3 ? values : INVALID;
};

const SNAPSHOT = record({
  hostname: optional(text),
  os: optional(text),
  kernel: optional(text),
  arch: optional(text),
  uptimeSeconds: optional(integer),
  load: optional(load),
  cpuCount: optional(integer),
  cpuPercent: optional(percent),
  memory: optional(record({ totalBytes: integer, usedBytes: integer, availableBytes: integer })),
  swap: optional(record({ totalBytes: integer, usedBytes: integer })),
  network: optional(list(
    record({ name: text, rxBytesPerSecond: amount, txBytesPerSecond: amount }), MAX_INTERFACES)),
  filesystems: optional(list(
    record({ mount: text, totalBytes: integer, usedBytes: integer, availableBytes: integer }),
    MAX_FILESYSTEMS)),
});

// Returns a clean `{state:'ok', …}` or `{state:'unavailable', reason}`, or null when malformed.
export function parseSysinfo(payload) {
  let message;
  try {
    message = JSON.parse(payload);
  } catch {
    return null;
  }
  if (!isObject(message)) return null;
  if (message.state === 'unavailable') {
    const reason = REASONS.includes(message.reason) ? message.reason : 'failed';
    return { state: 'unavailable', reason };
  }
  if (message.state !== 'ok') return null;
  const snapshot = SNAPSHOT(message);
  return snapshot === INVALID ? null : { state: 'ok', ...snapshot };
}

// Call after `new Guacamole.Client(tunnel)`: the client installs tunnel.oninstruction, and this
// takes `sysinfo` out of that stream. Sampling is off until start().
export function attachSysinfo(tunnel) {
  let listener = null; // non-null exactly while sampling
  const forward = tunnel.oninstruction;
  tunnel.oninstruction = (opcode, args) => {
    if (opcode !== OPCODE) {
      forward?.(opcode, args);
      return;
    }
    listener?.(parseSysinfo(args[0]) ?? { state: 'unavailable', reason: 'failed' });
  };
  return {
    start(onData) {
      if (listener) return;
      listener = onData;
      tunnel.sendMessage(OPCODE, '1');
    },
    stop() {
      if (!listener) return;
      listener = null;
      tunnel.sendMessage(OPCODE, '0');
    },
  };
}
