const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const test = require("node:test");
const vm = require("node:vm");

const bridgeSourcePath = path.join(__dirname, "tauri-bridge.js");
const {
  COMMAND_MAP,
  EVENT_MAP,
  createTauriBridge,
  installTauriBridge
} = require("./tauri-bridge");

const EXPECTED_BRIDGE_KEYS = [
  "platform",
  "showMainWindow",
  "notifyWindowReady",
  "getSettings",
  "saveSettings",
  "onSettingsUpdated",
  "onNavigate",
  "openGithubProfile",
  "refreshGithub",
  "getGithubContributions",
  "getStatus",
  "getHealthSyncStatus",
  "publishDesktopStatus",
  "getNetworkSpeed",
  "setWeatherLocation",
  "searchWeatherLocations",
  "setManualWeatherLocation",
  "refreshWeather",
  "getWeatherSettings",
  "saveWeatherSettings",
  "getQWeatherUsage",
  "getQWeatherAlerts",
  "refreshQWeatherOfficialStats",
  "refreshQWeatherAlerts",
  "onStatusRefresh",
  "onHealthSyncUpdated",
  "getMailSettings",
  "saveMailSettings",
  "getMailOutline",
  "getMailUnreadCount",
  "refreshMailOutline",
  "connectMail",
  "getMailMessage",
  "email:read-message",
  "markAllMailRead",
  "markMailUnread",
  "openMail",
  "getNotifications",
  "getNotificationDigest",
  "getNotificationDetail",
  "navigateNotification",
  "copyNotificationText",
  "onNotificationDigestUpdated",
  "markNotificationRead",
  "markNotificationsRead",
  "markAllNotificationsRead",
  "clearNotifications",
  "clearReadNotifications",
  "pushTestNotification",
  "getAppearanceSettings",
  "saveAppearanceSettings",
  "getCodexUsage",
  "getCodexTokenUsage",
  "getAntigravityUsage",
  "getAntigravityTokenUsage",
  "getDeepSeekSettings",
  "saveDeepSeekSettings",
  "getDeepSeekUsage",
  "setWindowTheme",
  "minimizeWindow",
  "toggleMaximizeWindow",
  "closeWindow",
  "onMaximizedChange",
  "setFloatingPinned",
  "setFloatingPinInteractive",
  "restoreFloatingCapsule",
  "onFloatingDockState",
  "showTooltip",
  "hideTooltip",
  "onTooltipUpdate"
];

function createMockTauri() {
  const invokeCalls = [];
  const listenCalls = [];
  const listeners = new Map();
  let unlistenCount = 0;

  return {
    invokeCalls,
    listenCalls,
    listeners,
    get unlistenCount() {
      return unlistenCount;
    },
    api: {
      core: {
        invoke: async (...args) => {
          invokeCalls.push(args);
          return { command: args[0], args: args[1] ?? null };
        }
      },
      event: {
        listen: async (eventName, handler) => {
          listenCalls.push(eventName);
          listeners.set(eventName, handler);
          return () => {
            unlistenCount += 1;
            if (listeners.get(eventName) === handler) {
              listeners.delete(eventName);
            }
          };
        }
      }
    }
  };
}

test("createTauriBridge exposes all 70 window.winplate members and freezes the bridge", () => {
  const mock = createMockTauri();
  const bridge = createTauriBridge(mock.api);

  assert.equal(Object.keys(bridge).length, 70);
  assert.deepEqual(new Set(Object.keys(bridge)), new Set(EXPECTED_BRIDGE_KEYS));
  assert.equal(Object.keys(COMMAND_MAP).length, 61);
  assert.equal(Object.keys(EVENT_MAP).length, 8);
  assert.equal(bridge.platform, "win32");
  assert.equal(bridge.runtime, "tauri");
  assert.equal(Object.isFrozen(bridge), true);
  assert.equal(bridge.__TAURI__, undefined);
  assert.equal(bridge.invoke, undefined);
  assert.throws(() => createTauriBridge({}), /core\.invoke/);
});

test("createTauriBridge maps all 61 commands and defaults cleanly", async () => {
  const cases = [
    ["showMainWindow", [], "window_show_main", { section: "Dashboard" }],
    ["showMainWindow", ["Settings"], "window_show_main", { section: "Settings" }],
    ["notifyWindowReady", [], "app_window_ready", undefined],
    ["getSettings", [], "settings_get", undefined],
    ["saveSettings", [{ appearance: { theme: "dark" } }], "settings_save", { settings: { appearance: { theme: "dark" } } }],
    ["openGithubProfile", ["https://github.com/kibuouo"], "github_open_profile", { url: "https://github.com/kibuouo" }],
    ["refreshGithub", [], "github_refresh", undefined],
    ["getGithubContributions", [{ month: "2026-12" }], "github_get_contributions", { range: { month: "2026-12" } }],
    ["getStatus", [], "status_get", { options: {} }],
    ["getStatus", [{ force: true }], "status_get", { options: { force: true } }],
    ["getHealthSyncStatus", [], "health_sync_get_status", undefined],
    ["publishDesktopStatus", [{ schemaVersion: 1 }], "health_sync_publish_desktop_status", { payload: { schemaVersion: 1 } }],
    ["getNetworkSpeed", [], "network_speed", undefined],
    ["setWeatherLocation", [{ latitude: 31.23, longitude: 121.47 }], "weather_set_location", { location: { latitude: 31.23, longitude: 121.47 } }],
    ["searchWeatherLocations", ["Shanghai"], "weather_search_locations", { query: "Shanghai" }],
    ["setManualWeatherLocation", [{ locationId: "101020100" }], "weather_set_manual_location", { location: { locationId: "101020100" } }],
    ["refreshWeather", [], "weather_refresh", undefined],
    ["getWeatherSettings", [], "weather_get_settings", undefined],
    ["saveWeatherSettings", [{ apiHost: "devapi.qweather.com" }], "weather_save_settings", { settings: { apiHost: "devapi.qweather.com" } }],
    ["getQWeatherUsage", [], "weather_get_usage", undefined],
    ["getQWeatherAlerts", [], "weather_get_alerts", undefined],
    ["refreshQWeatherOfficialStats", [], "weather_refresh_official_usage", undefined],
    ["refreshQWeatherAlerts", [], "weather_refresh_alerts", undefined],
    ["getMailSettings", [], "mail_get_settings", undefined],
    ["saveMailSettings", [{ address: "user@qq.com" }], "mail_save_settings", { settings: { address: "user@qq.com" } }],
    ["getMailOutline", [], "mail_get_outline", undefined],
    ["getMailUnreadCount", [], "mail_get_unread_count", undefined],
    ["refreshMailOutline", [], "mail_refresh", undefined],
    ["connectMail", [], "mail_connect", undefined],
    ["getMailMessage", ["42"], "mail_get_message", { uid: "42" }],
    ["email:read-message", ["42"], "email_read_message", { uid: "42" }],
    ["markAllMailRead", [], "mail_mark_all_read", undefined],
    ["markMailUnread", ["42"], "mail_mark_unread", { uid: "42" }],
    ["openMail", [], "mail_open", undefined],
    ["getNotifications", [], "notifications_get", { options: {} }],
    ["getNotifications", [{ force: true }], "notifications_get", { options: { force: true } }],
    ["getNotificationDigest", [], "notification_get_digest", undefined],
    ["getNotificationDetail", ["n-1"], "notifications_get_detail", { id: "n-1" }],
    ["navigateNotification", [{ section: "Mail" }], "notifications_navigate", { action: { section: "Mail" } }],
    ["copyNotificationText", ["copied"], "notifications_copy", { text: "copied" }],
    ["markNotificationRead", ["n-1"], "notifications_mark_read", { id: "n-1" }],
    ["markNotificationsRead", [["n-1", "n-2"]], "notifications_mark_read_many", { ids: ["n-1", "n-2"] }],
    ["markAllNotificationsRead", [], "notifications_mark_all_read", undefined],
    ["clearNotifications", [], "notifications_clear", undefined],
    ["clearReadNotifications", [], "notifications_clear_read", undefined],
    ["pushTestNotification", [], "notifications_push_test", undefined],
    ["getAppearanceSettings", [], "appearance_get_settings", undefined],
    ["saveAppearanceSettings", [{ theme: "light" }], "appearance_save_settings", { settings: { theme: "light" } }],
    ["getCodexUsage", [], "codex_usage", { options: {} }],
    ["getCodexUsage", [{ force: true }], "codex_usage", { options: { force: true } }],
    ["getCodexTokenUsage", [], "codex_token_usage", { options: {} }],
    ["getCodexTokenUsage", [{ force: true }], "codex_token_usage", { options: { force: true } }],
    ["getAntigravityUsage", [], "antigravity_usage", { options: {} }],
    ["getAntigravityUsage", [{ force: true }], "antigravity_usage", { options: { force: true } }],
    ["getAntigravityTokenUsage", [], "antigravity_token_usage", { options: {} }],
    ["getAntigravityTokenUsage", [{ force: true }], "antigravity_token_usage", { options: { force: true } }],
    ["getDeepSeekSettings", [], "deepseek_get_settings", undefined],
    ["saveDeepSeekSettings", [{ baseUrl: "https://api.deepseek.com" }], "deepseek_save_settings", { settings: { baseUrl: "https://api.deepseek.com" } }],
    ["getDeepSeekUsage", [], "deepseek_usage", { options: {} }],
    ["getDeepSeekUsage", [{ force: true }], "deepseek_usage", { options: { force: true } }],
    ["setWindowTheme", ["dark"], "window_set_theme", { theme: "dark" }],
    ["minimizeWindow", [], "window_minimize", undefined],
    ["toggleMaximizeWindow", [], "window_toggle_maximize", undefined],
    ["closeWindow", [], "window_close", undefined],
    ["setFloatingPinned", [true], "floating_set_pinned", { value: true }],
    ["setFloatingPinInteractive", [false], "floating_pin_interactive", { value: false }],
    ["restoreFloatingCapsule", [], "floating_restore_capsule", undefined],
    ["showTooltip", [{ data: { type: "github" } }], "tooltip_show", { payload: { data: { type: "github" } } }],
    ["hideTooltip", [], "tooltip_hide", { payload: null }],
    ["hideTooltip", [{ reason: "blur" }], "tooltip_hide", { payload: { reason: "blur" } }]
  ];

  const mappedCommandsCovered = new Set(cases.map(([methodName]) => methodName));
  assert.equal(mappedCommandsCovered.size, Object.keys(COMMAND_MAP).length);

  const mock = createMockTauri();
  const bridge = createTauriBridge(mock.api);

  for (const [methodName, args, expectedCmd, expectedArgObj] of cases) {
    mock.invokeCalls.length = 0;
    await bridge[methodName](...args);
    assert.equal(mock.invokeCalls.length, 1, `${methodName} should invoke once`);
    assert.equal(mock.invokeCalls[0][0], expectedCmd, `${methodName} command mismatch`);
    if (expectedArgObj === undefined) {
      assert.equal(mock.invokeCalls[0].length, 1, `${methodName} should omit argument object`);
    } else {
      assert.deepEqual(mock.invokeCalls[0][1], expectedArgObj, `${methodName} args mismatch`);
    }
  }
});

test("createTauriBridge maps all 8 events, unwraps payloads, and unsubscribes cleanly", async () => {
  const expectedEvents = [
    ["onSettingsUpdated", "settings:updated", { appearance: { theme: "dark" } }],
    ["onNavigate", "main:navigate", { section: "Mail" }],
    ["onStatusRefresh", "status:refresh", { weather: { temperature: 21 } }],
    ["onHealthSyncUpdated", "health:refresh", { state: "live" }],
    ["onNotificationDigestUpdated", "notification:digest-updated", { unreadCount: 3 }],
    ["onMaximizedChange", "window:maximized", true],
    ["onFloatingDockState", "floating:dock-state", { docked: true }],
    ["onTooltipUpdate", "tooltip:update", { type: "heart" }]
  ];

  const mock = createMockTauri();
  const bridge = createTauriBridge(mock.api);

  for (const [methodName, expectedEventName, samplePayload] of expectedEvents) {
    assert.throws(() => bridge[methodName]("not-a-function"), TypeError);

    const received = [];
    const unsubscribe = bridge[methodName]((payload) => received.push(payload));
    assert.equal(typeof unsubscribe, "function");
    await Promise.resolve();

    const handler = mock.listeners.get(expectedEventName);
    assert.equal(typeof handler, "function", `${expectedEventName} listener registered`);
    handler({ payload: samplePayload });
    assert.deepEqual(received, [samplePayload]);

    await unsubscribe();
    assert.equal(mock.listeners.has(expectedEventName), false);
    handler({ payload: "ignored-after-unlisten" });
    assert.deepEqual(received, [samplePayload]);
  }
});

test("unsubscribe called before async listen resolves prevents delivery and runs unlisten", async () => {
  let resolveListen;
  let unlistenCalled = 0;
  let capturedHandler;

  const bridge = createTauriBridge({
    core: { invoke: async () => null },
    event: {
      listen: (_eventName, handler) => {
        capturedHandler = handler;
        return new Promise((resolve) => {
          resolveListen = resolve;
        });
      }
    }
  });

  const received = [];
  const unsubscribe = bridge.onSettingsUpdated((payload) => received.push(payload));
  const pendingUnsubscribe = unsubscribe();
  capturedHandler({ payload: { stale: true } });

  resolveListen(() => {
    unlistenCalled += 1;
  });
  await pendingUnsubscribe;

  assert.equal(unlistenCalled, 1);
  assert.deepEqual(received, []);
});

test("installTauriBridge auto-installs in browser contexts without overwriting Electron preload", () => {
  const source = fs.readFileSync(bridgeSourcePath, "utf8");
  const mock = createMockTauri();

  const tauriContext = { window: { __TAURI__: mock.api }, Promise, console };
  tauriContext.globalThis = tauriContext.window;
  vm.runInNewContext(source, tauriContext);
  assert.equal(tauriContext.window.winplate.platform, "win32");
  assert.equal(Object.keys(tauriContext.window.winplate).length, 70);

  const existingPreload = Object.freeze({ platform: "win32", custom: true });
  const electronContext = {
    window: { winplate: existingPreload, __TAURI__: mock.api },
    Promise,
    console
  };
  electronContext.globalThis = electronContext.window;
  vm.runInNewContext(source, electronContext);
  assert.equal(electronContext.window.winplate, existingPreload);

  const plainBrowserContext = { window: {}, Promise, console };
  plainBrowserContext.globalThis = plainBrowserContext.window;
  assert.equal(installTauriBridge(plainBrowserContext.window), null);
  assert.equal(plainBrowserContext.window.winplate, undefined);
});

test("createTauriBridge normalizes string and non-Error invoke rejections to Error instances", async () => {
  const modes = [
    { rejection: "Unauthorized settings sender", expected: "Unauthorized settings sender" },
    { rejection: { message: "bad input" }, expected: "bad input" },
    { rejection: 403, expected: "403" },
    { rejection: new Error("already-error"), expected: "already-error", exactSame: true }
  ];

  for (const mode of modes) {
    const bridge = createTauriBridge({
      core: {
        invoke: async () => {
          throw mode.rejection;
        }
      },
      event: { listen: async () => () => {} }
    });

    await assert.rejects(bridge.getSettings(), (error) => {
      assert.equal(error instanceof Error, true);
      assert.equal(error.message, mode.expected);
      if (mode.exactSame) assert.equal(error, mode.rejection);
      return true;
    });

    await assert.rejects(bridge.saveSettings({}), (error) => {
      assert.equal(error instanceof Error, true);
      assert.equal(error.message, mode.expected);
      return true;
    });
  }

  const syncThrowBridge = createTauriBridge({
    core: {
      invoke: () => {
        throw "sync string failure";
      }
    },
    event: { listen: async () => () => {} }
  });
  await assert.rejects(syncThrowBridge.getAppearanceSettings(), (error) => {
    assert.equal(error instanceof Error, true);
    assert.equal(error.message, "sync string failure");
    return true;
  });
});

test("createTauriBridge catches sync and async listener errors without unhandled rejections", async () => {
  const mock = createMockTauri();
  const bridge = createTauriBridge(mock.api);
  const warnings = [];
  const unhandled = [];
  const originalWarn = console.warn;
  const onUnhandled = (reason) => unhandled.push(reason);

  console.warn = (...args) => warnings.push(args);
  process.on("unhandledRejection", onUnhandled);
  try {
    bridge.onStatusRefresh(async () => {
      throw new Error("async listener failure");
    });
    bridge.onNavigate(() => {
      throw new Error("sync listener failure");
    });
    await Promise.resolve();

    mock.listeners.get("status:refresh")({ payload: { ok: true } });
    mock.listeners.get("main:navigate")({ payload: { section: "Mail" } });
    await new Promise((resolve) => setTimeout(resolve, 10));

    assert.equal(unhandled.length, 0);
    assert.equal(warnings.length, 2);
  } finally {
    process.off("unhandledRejection", onUnhandled);
    console.warn = originalWarn;
  }
});

test("notifyWindowReady waits for pending listener registrations before invoking app_window_ready", async () => {
  const events = [];
  let resolveListen;
  const bridge = createTauriBridge({
    core: {
      invoke: async (cmd) => {
        events.push(`invoke:${cmd}`);
        return null;
      }
    },
    event: {
      listen: (eventName) => new Promise((resolve) => {
        events.push(`listen-start:${eventName}`);
        resolveListen = () => {
          events.push(`listen-done:${eventName}`);
          resolve(() => {});
        };
      })
    }
  });

  bridge.onTooltipUpdate(() => {});
  const readyPromise = bridge.notifyWindowReady();
  await Promise.resolve();
  assert.deepEqual(events, ["listen-start:tooltip:update"]);

  resolveListen();
  await readyPromise;
  assert.deepEqual(events, [
    "listen-start:tooltip:update",
    "listen-done:tooltip:update",
    "invoke:app_window_ready"
  ]);
});
