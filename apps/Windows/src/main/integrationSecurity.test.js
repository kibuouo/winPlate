const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const test = require("node:test");

const mainPath = path.join(__dirname, "main.js");

function readMain() {
  return fs.readFileSync(mainPath, "utf8");
}

const { boot } = require("../../test-support/mainHarness.cjs");

test("startup preserves environment overrides, loads settings before Python and registers each surface once", async () => {
  const { calls, events, env, lifecycle, migration, backend, summary, manager, invoke } = await boot();
  assert.deepEqual(calls.filter(name => ["policy", "migration", "lifecycle", "load", "python"].includes(name)),
    ["policy", "migration", "lifecycle", "load", "python"]);
  assert.equal(migration.platform, "win32");
  assert.equal(lifecycle.externalEnvironment.GITHUB_TOKEN, "override");
  assert.equal(lifecycle.targetEnvironment, env);
  assert.equal(backend.isPackaged, true);
  assert.equal(backend.userDataPath, "userData");
  for (const surface of ["createMainWindow", "createFloatingWindow", "tray"]) {
    assert.equal(calls.filter(name => name === surface).length, 1);
  }
  assert.equal(typeof events.get("activate"), "function");
  assert.equal(summary.store, manager);
  assert.equal(typeof summary.onUpdated, "function");
  assert.deepEqual(Object.keys(summary).sort(), ["onUpdated", "store"]);
  assert.doesNotMatch(readMain(), /deepseekChatClient|deepseekTokenUsage|chat\/completions|notifications:(?:get|refresh)-smart-brief|deepseek:test-chat/);
  assert.equal((await invoke("settings:get")).integrations.github.hasToken, true);
});

test("sensitive IPC rejects unrelated and destroyed senders", async () => {
  const { invoke, main, floating } = await boot();
  const guardedChannels = [
    "settings:save", "weather:get-settings", "weather:save-settings",
    "deepseek:get-settings", "deepseek:save-settings", "mail:get-outline",
    "health-sync:publish-desktop-status",
    "appearance:save-settings",
    "weather:set-location",
    "github:get-contributions",
    "weather:set-manual-location",
    "weather:refresh-official-usage",
    "mail:save-settings",
    "mail:get-message",
    "email:read-message",
    "mail:refresh",
    "mail:mark-all-read",
    "mail:mark-unread",
    "notifications:get-detail",
    "notifications:mark-read",
    "notifications:mark-read-many",
    "notifications:mark-all-read",
    "notifications:clear",
    "notifications:clear-read",
    "notifications:push-test"
  ];

  main.sender.destroyed = true;
  for (const channel of guardedChannels) {
    for (const event of [main, floating, { sender: {} }]) {
      await assert.rejects(async () => invoke(channel, event), /Unauthorized settings sender/, channel);
    }
  }
});

test("batch reads accept unique nonempty IDs only", async () => {
  const { invoke, main } = await boot();
  const mark = ids => invoke("notifications:mark-read-many", main, ids);
  for (const bad of [null, "a", [], ["a", " a "], [" "]]) {
    await assert.rejects(mark(bad), /ids are required/);
  }
  assert.deepEqual(await mark([" a ", "b"]), ["a", "b"]);
});

test("floating actions run only for the live floating window", async () => {
  const { invoke, main, floating, calls } = await boot();
  for (const [channel, action] of Object.entries({
    "floating:set-pinned": "setFloatingPinned", "floating:pin-interactive": "setFloatingPinInteractive",
    "floating:restore-capsule": "restoreFloatingCapsule", "tooltip:show": "showTooltipWindow",
    "tooltip:hide": "hideTooltipWindow"
  })) {
    floating.sender.destroyed = true;
    const before = calls.length;
    for (const event of [main, floating, { sender: {} }]) {
      await assert.rejects(async () => invoke(channel, event, true), /Unauthorized floating sender/);
    }
    assert.equal(calls.length, before);
    floating.sender.destroyed = false;
    await invoke(channel, floating, true);
    assert.deepEqual(calls.slice(before), [action]);
  }
});

test("only the main window receives pairing data and opens approved GitHub destinations", async () => {
  const { invoke, main, floating, opened } = await boot();
  const health = event => invoke("health-sync:get-status", event);
  assert.equal(health(main).token, "pairing");
  assert.equal(health(floating).connectionUrls.length, 0);
  assert.equal(health(floating).token, undefined);
  const open = url => invoke("github:open-profile", main, url);
  assert.throws(() => invoke("github:open-profile", floating, "https://github.com/user"), /Unauthorized/);
  for (const url of ["http://github.com/user", "https://github.com.example.org/user", "https://a@github.com/user",
    "https://github.com/u/r/commit/abcdef", "https://github.com/u/r/commit/" + "a".repeat(65),
    "https://github.com/u/r/commit/ggggggg", "https://github.com/u/r/issues/1", "https://github.com/u?q=1",
    "https://github.com/u#fragment", "invalid"]) open(url);
  const valid = ["https://github.com/u", "https://github.com/u/r", "https://github.com/u/r/commit/abcdef0"];
  valid.forEach(open);
  assert.deepEqual(opened, valid);
});

test("saving public settings preserves token presence without exposing private values", async () => {
  const { invoke, main, settings, persisted, commands } = await boot();
  settings.integrations.github.token = "private-token";
  const result = await invoke("settings:save", main, settings);
  assert.equal(result.integrations.github.hasToken, true);
  assert.equal(persisted[0].githubToken, "private-token");
  const mail = await invoke("mail:save-settings", main, { address: "fixture@qq.com", authCode: "private-code" });
  assert.equal(persisted[1].qqMailAuthCode, "private-code");
  assert.deepEqual(commands.map(command => command[4]), ["WINPLATE_GITHUB_USERNAME"]);
  assert.doesNotMatch(JSON.stringify(commands), /private-token|private-code|GITHUB_TOKEN|QQ_MAIL_AUTH_CODE/);
  assert.doesNotMatch(JSON.stringify([mail, result]), /private-token|private-code|override|changed|notificationDigest/);
});

test("sandboxed preload does not load workspace packages", () => {
  const preload = fs.readFileSync(path.join(__dirname, "..", "preload", "preload.js"), "utf8");

  assert.doesNotMatch(preload, /require\(["']@winplate\//);
});

test("migration callbacks use the application data directory and OS encryption adapter", async () => {
  const { migration, safeStorage, storageCalls } = await boot();
  await migration.hasPersistedSettings();
  await migration.readStoredSettings();
  await migration.writeStoredSettings({ sample: true });
  await migration.readLegacyEnvironment();
  assert.deepEqual(storageCalls.slice(0, 3), [
    ["exists", "userData"], ["read", "userData", safeStorage], ["write", "userData", { sample: true }, safeStorage]
  ]);
  assert.equal(storageCalls[3][0], "legacy");
  assert.equal(typeof storageCalls[3][1], "function");
});

test("GitHub and QQ secrets no longer persist through user environment writes", () => {
  const main = readMain();

  assert.doesNotMatch(main, /writeUserEnvironment\("GITHUB_TOKEN"/);
  assert.doesNotMatch(main, /writeUserEnvironment\("QQ_MAIL_AUTH_CODE"/);
});
