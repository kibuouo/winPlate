const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const test = require("node:test");
const vm = require("node:vm");

function readSource(...segments) {
  return fs.readFileSync(path.join(__dirname, ...segments), "utf8");
}

function loadPreloadBridge(platform, invoke = () => Promise.resolve({})) {
  const source = readSource("..", "preload", "preload.js");
  let exposed;
  const ipcRenderer = {
    invoke,
    on() {},
    send() {}
  };
  vm.runInNewContext(source, {
    process: { platform },
    require(name) {
      assert.equal(name, "electron");
      return {
        contextBridge: { exposeInMainWorld: (_name, value) => { exposed = value; } },
        ipcRenderer
      };
    }
  });
  return exposed;
}

test("preload exposes a Windows-only, narrow bridge", () => {
  const windows = loadPreloadBridge("win32");
  const unsupported = loadPreloadBridge("linux");
  assert.equal(windows.platform, "win32");
  assert.equal(unsupported.platform, "unsupported");
  assert.equal(typeof windows.setFloatingPinned, "function");
  assert.equal(typeof windows.restoreFloatingCapsule, "function");
  assert.equal(typeof windows.onFloatingDockState, "function");
  assert.equal(windows.getAppSettings, undefined);
  assert.equal(windows.saveAppSettings, undefined);
  assert.equal(windows.ipcRenderer, undefined);
  assert.equal(windows.require, undefined);
});

test("preload forwards mail and batch operations with the required arguments", () => {
  const api = loadPreloadBridge("win32", (...args) => args);
  assert.deepEqual(api.markNotificationsRead(["one"]), ["notifications:mark-read-many", ["one"]]);
  assert.deepEqual(api.markMailUnread("uid"), ["mail:mark-unread", "uid"]);
  assert.deepEqual(api.markAllMailRead(), ["mail:mark-all-read"]);
  assert.equal(typeof api.getCodexTokenUsage, "function");
  assert.equal(typeof api.getAntigravityTokenUsage, "function");
  assert.doesNotMatch(Object.keys(api).join(" "), /testDeepSeekChat|smartBrief/i);
});

test("renderer restricts scripts, images and backend access", () => {
  const { JSDOM } = require("jsdom");
  const document = new JSDOM(readSource("index.html")).window.document;
  const policies = document.querySelectorAll('meta[http-equiv="Content-Security-Policy" i]');
  assert.equal(policies.length, 1);
  const rules = new Map();
  for (const part of policies[0].content.split(";").filter(item => item.trim())) {
    const [key, ...values] = part.trim().split(/\s+/);
    assert.equal(rules.has(key), false, key);
    rules.set(key, values.sort());
  }
  for (const key of ["default-src", "script-src", "style-src"]) assert.deepEqual(rules.get(key), ["'self'"]);
  assert.deepEqual(rules.get("img-src"), ["'self'", "data:", "https:"]);
  assert.deepEqual(rules.get("connect-src"), ["http://127.0.0.1:8765"]);
  document.defaultView.close();
});
