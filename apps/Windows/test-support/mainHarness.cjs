const assert = require("node:assert/strict");
const fs = require("node:fs");
const vm = require("node:vm");
const { createRequire } = require("node:module");
const entry = require.resolve("../src/main/main.js");
const local = createRequire(entry);

// Run the real startup and IPC registration against isolated OS and service boundaries.
exports.boot = async function boot() {
  const main = { sender: {} };
  const floating = { sender: {} };
  const handlers = new Map();
  const calls = [];
  const events = new Map();
  const opened = [];
  const env = { GITHUB_TOKEN: "override" };
  const { defaultSettings, normalizeSettings } = local("./settingsStore");
  const settings = defaultSettings();
  const persisted = [];
  const commands = [];
  const storageCalls = [];
  const operation = name => (...args) => { storageCalls.push([name, ...args]); };
  const manager = { markManyRead: ids => Array.from(ids) };
  const safeStorage = {};
  let ready, migration, lifecycle, backend, summary;
  const register = (channel, handler) => {
    assert.equal(handlers.has(channel), false, channel);
    handlers.set(channel, handler);
  };
  const noop = () => {};
  const record = name => () => { calls.push(name); };
  const app = {
    requestSingleInstanceLock: () => true, isPackaged: true, getPath: name => name,
    on: (name, listener) => events.set(name, listener),
    whenReady: () => ({ then(fn) { ready = fn(); } })
  };
  const mocks = {
    electron: {
      app, nativeTheme: { shouldUseDarkColors: false }, ipcMain: { handle: register, on: register }, safeStorage,
      shell: { openExternal: url => opened.push(url) },
      BrowserWindow: { getAllWindows: () => [] },
      session: { defaultSession: { setPermissionCheckHandler: noop, setPermissionRequestHandler: noop } }
    },
    "node:child_process": {
      execFile(program, args, options, callback) {
        commands.push([program, ...args]);
        callback(null, "");
      }
    },
    "node:http": {},
    "./windows": {
      ownsMainWindowSender: sender => sender === main.sender && !sender.destroyed,
      ownsFloatingWindowSender: sender => sender === floating.sender && !sender.destroyed,
      ...Object.fromEntries(["createMainWindow", "createFloatingWindow", "showMainWindow", "setAppWindowOpacity",
        "setFloatingPinned", "setFloatingPinInteractive", "restoreFloatingCapsule", "showTooltipWindow",
        "hideTooltipWindow"].map(name => [name, record(name)]))
    },
    "./startupPolicy": { startupPolicy() { calls.push("policy"); return local("./startupPolicy").startupPolicy("win32"); } },
    "./tray": { createAppTray: record("tray") },
    "./desktopAppRegistration": { registerWindowsDesktopApp: noop },
    "./pythonService": { startPythonService(options) { backend = options; calls.push("python"); }, stopPythonService: noop },
    "./healthSyncToken": { loadOrCreateHealthSyncToken: () => "pairing" },
    "./healthSyncServer": { HEART_RATE_HISTORY_FILE_NAME: "heart", createHealthSyncServer: () => ({
      start: noop, getStatus: ({ includePairingToken } = {}) => ({
        connectionUrls: ["http://localhost:8766"], token: includePairingToken ? "pairing" : undefined
      })
    }) },
    "./healthSyncFirewall": { ensureHealthSyncFirewallRule: () => ({ applied: true }) },
    "./serviceSettings": {
      ...local("./serviceSettings"),
      serviceSettingsFileExists: operation("exists"),
      readServiceSettings: operation("read"),
      writeServiceSettings: operation("write")
    },
    "./windowsEnvironment": { readWindowsServiceEnvironment: operation("legacy") },
    "./serviceSettingsMigration": { createServiceSettingsMigration(options) {
      migration = options;
      calls.push("migration");
      env.GITHUB_TOKEN = "changed";
      return { read: noop, write: noop };
    } },
    "./serviceSettingsLifecycle": { ...local("./serviceSettingsLifecycle"), createServiceSettingsLifecycle(options) {
      lifecycle = options;
      calls.push("lifecycle");
      return {
        loadForStartup: record("load"), publicSettings: () => ({ hasGitHubToken: true }),
        effectiveSettings: () => ({}), persist: patch => persisted.push(patch)
      };
    } },
    "./settingsStore": { readSettings: () => settings, writeSettings: (_, value) => normalizeSettings(value, settings) },
    "./notifications/notificationStore": { createNotificationManager: () => manager },
    "./notifications/summaryService": { createNotificationSummaryService(options) { summary = options; return {}; } }
  };
  vm.runInNewContext(fs.readFileSync(entry, "utf8"), {
    require: id => mocks[id] ?? local(id), URL, process: { platform: "win32", env },
    console: { warn: console.warn, error(message) { throw Error(message); } }
  }, { filename: entry });
  await ready;
  const invoke = (channel, ...args) => {
    assert.ok(handlers.has(channel), channel);
    return handlers.get(channel)(...args);
  };
  return {
    invoke, main, floating, calls, events, opened, env, migration, lifecycle, backend,
    summary, manager, settings, persisted, safeStorage, storageCalls, commands
  };
};
