const KEY = "testflying.accounts.v1";
const LIMIT = 2 * 1024 * 1024;
const AGE = 7 * 24 * 60 * 60 * 1000;
const allowedScope = scope => typeof scope === "string" && /^[0-9a-f]{64}$/.test(scope);
const bounded = raw => raw.length <= LIMIT && new TextEncoder().encode(raw).byteLength <= LIMIT;
const nodeFields = ["connectorId", "name", "kind", "enabled", "connected"];
const accountFields = ["id", "name", "platform", "storeConnectorId", "screenshotConnectorId", "enabled", "catalogStatus", "lastCatalogAt", "migrationError"];
const appFields = ["platform", "bundleIdentifier", "name", "enabled", "source", "resolutionStatus", "screenshotResolutionStatus"];
const identity = value => typeof value === "string" && value.length > 0;
const pick = (row, fields) => Object.fromEntries(fields.map(key => {
  const value = row[key] ?? null;
  const valid = ["enabled", "connected"].includes(key) ? typeof value === "boolean"
    : key === "lastCatalogAt" ? typeof value === "number" && Number.isFinite(value)
    : typeof value === "string";
  if (value !== null && !valid) throw new Error("Invalid cached value");
  return [key, value];
}));

// Only display metadata is allowed here: never persist installer credentials/errors.
export function accountCacheValue(value) {
  if (!Array.isArray(value.nodes) || !Array.isArray(value.accounts) || !Array.isArray(value.directories) || !Array.isArray(value.bindings)) throw new Error("Invalid account cache");
  if (!value.nodes.every(row => identity(row.connectorId) && ["store", "screenshot"].includes(row.kind))
      || !value.accounts.every(row => identity(row.id) && identity(row.storeConnectorId) && ["ios", "android"].includes(row.platform))) throw new Error("Invalid account identity");
  return {
    nodes: value.nodes.map(row => pick(row, nodeFields)),
    accounts: value.accounts.map(row => ({...pick(row, accountFields), catalogError: null})),
    directories: value.directories.map(entry => {
      if (!Array.isArray(entry) || entry.length !== 2) throw new Error("Invalid app cache");
      const [id, apps] = entry;
      if (!identity(id) || !Array.isArray(apps) || !apps.every(row => identity(row.bundleIdentifier) && ["ios", "android"].includes(row.platform))) throw new Error("Invalid app cache");
      return [id, apps.map(row => pick(row, appFields))];
    }),
    bindings: value.bindings.map(entry => {
      if (!Array.isArray(entry) || entry.length !== 2) throw new Error("Invalid binding cache");
      const [id, node] = entry;
      if (!identity(id) || (node != null && !identity(node))) throw new Error("Invalid binding cache");
      return [id, node ?? null];
    }),
    selected: typeof value.selected === "string" ? value.selected : "",
  };
}

export function createAccountCache({storage = () => window.localStorage, now = Date.now} = {}) {
  function clear() { try { storage().removeItem(KEY); } catch { /* Storage may be disabled. */ } }
  return {
    clear,
    load(scope) {
      if (!allowedScope(scope)) return null;
      try {
        const raw = storage().getItem(KEY);
        if (!raw) return null;
        if (!bounded(raw)) throw new Error("Account cache too large");
        const record = JSON.parse(raw), age = now() - record.savedAt;
        if (record.version !== 1 || record.scope !== scope || !Number.isFinite(age) || age < 0 || age >= AGE) throw new Error("Expired account cache");
        return accountCacheValue(record.value);
      } catch { clear(); return null; }
    },
    save(scope, value) {
      if (!allowedScope(scope)) return;
      try {
        const record = {version: 1, scope, savedAt: now(), value: accountCacheValue(value)};
        let raw = JSON.stringify(record);
        if (!bounded(raw)) { record.value.directories = []; raw = JSON.stringify(record); }
        if (!bounded(raw)) { record.value = {nodes: [], accounts: [], directories: [], bindings: [], selected: record.value.selected}; raw = JSON.stringify(record); }
        if (bounded(raw)) storage().setItem(KEY, raw);
      } catch { /* Cache failure must not prevent normal center reads. */ }
    },
  };
}

export function accountRenderKey(value) {
  const normalized = accountCacheValue(value);
  normalized.accounts = normalized.accounts.map(row => ({...row, catalogError: value.accounts.find(account => account.id === row.id)?.catalogError ?? null}));
  for (const field of ["nodes", "accounts"]) normalized[field].sort((a, b) => (a.id || a.connectorId).localeCompare(b.id || b.connectorId));
  for (const field of ["directories", "bindings"]) normalized[field].sort(([a], [b]) => a.localeCompare(b));
  return JSON.stringify(normalized);
}
