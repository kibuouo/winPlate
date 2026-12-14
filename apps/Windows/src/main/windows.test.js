const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const { EventEmitter } = require("node:events");
const Module = require("node:module");
const test = require("node:test");

let fakeCursorPoint = { x: -1, y: -1 };

class FakeWebContents extends EventEmitter {
  constructor() {
    super();
    this.sent = [];
    this.windowOpenHandler = null;
  }

  isDestroyed() { return false; }
  isLoading() { return false; }
  send(channel, payload) { this.sent.push({ channel, payload }); }
  setWindowOpenHandler(handler) { this.windowOpenHandler = handler; }
}

class FakeBrowserWindow extends EventEmitter {
  constructor(options) {
    super();
    this.options = options;
    this.webContents = new FakeWebContents();
    this.backgroundColors = [];
    this.moveTopCalls = 0;
    this.alwaysOnTop = Boolean(options.alwaysOnTop);
    this.alwaysOnTopCalls = [];
    this.ignoreMouseEvents = [];
    this.bounds = { x: 0, y: 0, width: options.width, height: options.height };
  }

  isDestroyed() { return false; }
  isVisible() { return true; }
  isAlwaysOnTop() { return this.alwaysOnTop; }
  loadFile() {}
  setBackgroundColor(color) { this.backgroundColors.push(color); }
  show() {}
  showInactive() {}
  focus() {}
  hide() {}
  setPosition(x, y) { this.bounds = { ...this.bounds, x, y }; }
  setBounds(bounds) { this.bounds = { ...this.bounds, ...bounds }; }
  getBounds() { return { ...this.bounds }; }
  setAlwaysOnTop(flag, level, relativeLevel) {
    this.alwaysOnTop = Boolean(flag);
    this.alwaysOnTopCalls.push({ flag, level, relativeLevel });
  }
  moveTop() { this.moveTopCalls += 1; }
  setIgnoreMouseEvents(ignore, options) { this.ignoreMouseEvents.push({ ignore, options }); }
}

function loadWindows() {
  const originalLoad = Module._load;
  Module._load = function load(request, parent, isMain) {
    if (request === "electron") {
      return {
        BrowserWindow: FakeBrowserWindow,
        screen: {
          getPrimaryDisplay: () => ({ workArea: { x: 0, y: 0, width: 1920, height: 1080 } }),
          getDisplayNearestPoint: () => ({ workArea: { x: 0, y: 0, width: 1920, height: 1080 } }),
          getCursorScreenPoint: () => ({ ...fakeCursorPoint })
        }
      };
    }
    return originalLoad.call(this, request, parent, isMain);
  };
  try {
    delete require.cache[require.resolve("./windows")];
    return require("./windows");
  } finally {
    Module._load = originalLoad;
  }
}

test("Windows main window has the custom titlebar and secure preload", () => {
  const windows = loadWindows();
  const window = windows.createMainWindow("dark");
  assert.equal(window.options.frame, false);
  assert.equal(window.options.autoHideMenuBar, true);
  assert.equal(window.options.webPreferences.contextIsolation, true);
  assert.equal(window.options.webPreferences.sandbox, true);
  assert.equal(window.options.backgroundColor, "#202123");
});

test("every renderer surface denies new windows and page-initiated navigation", () => {
  const windows = loadWindows();
  const surfaces = [
    windows.createMainWindow("dark"),
    windows.createFloatingWindow(),
    windows.createTooltipWindow()
  ];

  for (const surface of surfaces) {
    assert.deepEqual(surface.webContents.windowOpenHandler(), { action: "deny" });
    for (const eventName of ["will-navigate", "will-redirect"]) {
      let prevented = false;
      surface.webContents.emit(eventName, {
        preventDefault() { prevented = true; }
      });
      assert.equal(prevented, true, `${eventName} must be prevented`);
    }
  }
});

test("Windows theme changes update the main window background", () => {
  const windows = loadWindows();
  windows.createMainWindow("dark");
  windows.setMainWindowTheme("light");
  windows.setMainWindowTheme("dark");
  const window = windows.createMainWindow();
  assert.deepEqual(window.backgroundColors, ["#ffffff", "#202123", "#202123"]);
});

test("showing the main window requests a full renderer refresh", () => {
  const windows = loadWindows();
  const window = windows.createMainWindow("dark");

  windows.showMainWindow("GitHub");

  assert.deepEqual(window.webContents.sent, [
    { channel: "main:navigate", payload: "GitHub" },
    { channel: "status:refresh", payload: null }
  ]);
});

test("floating window is keyboard-inert, resists accidental close, docks, and restores its capsule bounds", async () => {
  const windows = loadWindows();
  const window = windows.createFloatingWindow();
  assert.equal(window.options.focusable, false);
  let closePrevented = false;
  window.emit("close", { preventDefault() { closePrevented = true; } });
  assert.equal(closePrevented, true);

  window.setBounds({ x: 640, y: 4, width: 460, height: 104 });
  window.emit("move");
  await new Promise((resolve) => setTimeout(resolve, 120));

  assert.deepEqual(window.getBounds(), {
    x: 764,
    y: 0,
    width: 392,
    height: 44
  });
  assert.deepEqual(window.webContents.sent.at(-1), {
    channel: "floating:dock-state",
    payload: { docked: true }
  });
  assert.ok(window.moveTopCalls > 0);
  assert.equal(window.alwaysOnTopCalls.at(-1)?.level, "status");
  const moveTopAfterDock = window.moveTopCalls;
  window.emit("blur");
  assert.equal(window.moveTopCalls, moveTopAfterDock);
  assert.deepEqual(window.ignoreMouseEvents.at(-1), {
    ignore: true,
    options: { forward: true }
  });

  fakeCursorPoint = { x: 1130, y: 29 };
  await new Promise((resolve) => setTimeout(resolve, 80));
  assert.deepEqual(window.ignoreMouseEvents.at(-1), {
    ignore: false,
    options: { forward: true }
  });

  fakeCursorPoint = { x: 800, y: 29 };
  await new Promise((resolve) => setTimeout(resolve, 80));
  assert.deepEqual(window.ignoreMouseEvents.at(-1), {
    ignore: true,
    options: { forward: true }
  });

  assert.equal(windows.restoreFloatingCapsule(), false);
  assert.deepEqual(window.getBounds(), {
    x: 1428,
    y: 80,
    width: 460,
    height: 104
  });
  assert.deepEqual(window.webContents.sent.at(-1), {
    channel: "floating:dock-state",
    payload: { docked: false }
  });
  assert.deepEqual(window.ignoreMouseEvents.at(-1), {
    ignore: false,
    options: { forward: true }
  });
});

test("floating capsule stays at status z-order and does not raise on a timer", () => {
  const source = fs.readFileSync(path.join(__dirname, "windows.js"), "utf8");
  assert.match(source, /FLOATING_TOPMOST_LEVEL = "status"/);
  assert.match(source, /setInterval\(\(\) => enforceFloatingAlwaysOnTop\(\{ raise: false \}\), 5_000\)/);
  assert.match(source, /on\("blur", \(\) => enforceFloatingAlwaysOnTop\(\{ raise: false \}\)\)/);
  assert.doesNotMatch(source, /screen-saver/);

  const windows = loadWindows();
  const tooltip = windows.createTooltipWindow();
  assert.equal(tooltip.alwaysOnTopCalls.at(-1)?.level, "status");
  assert.equal(tooltip.alwaysOnTopCalls.at(-1)?.relativeLevel, 2);
});

test("tooltip renderer is configured for idle eviction", () => {
  const source = fs.readFileSync(path.join(__dirname, "windows.js"), "utf8");
  assert.match(source, /const TOOLTIP_IDLE_DESTROY_MS = 15_000/);
  assert.match(source, /tooltipDestroyTimer = setTimeout\(\(\) =>/);
  assert.match(source, /if \(!tooltipVisible\) destroyTooltipWindow\(\)/);
});

test("heart capsule preview uses a dedicated tooltip size instead of the system placeholder", () => {
  const source = fs.readFileSync(path.join(__dirname, "windows.js"), "utf8");
  assert.match(source, /HEART_TOOLTIP_SIZE = \{ width: 252, height: 196 \}/);
  assert.match(source, /heart: HEART_TOOLTIP_SIZE/);
  assert.match(source, /TOOLTIP_SIZES\[data\.type\] \|\| SYSTEM_TOOLTIP_SIZE/);

  const windows = loadWindows();
  windows.createFloatingWindow();
  windows.showTooltipWindow({
    anchor: { x: 40, y: 12, width: 48, height: 24, relativeToFloatingWindow: true },
    data: { type: "heart" }
  });
  const tooltip = windows.createTooltipWindow();
  assert.equal(tooltip.getBounds().width, 252);
  assert.equal(tooltip.getBounds().height, 196);

  windows.showTooltipWindow({
    anchor: { x: 40, y: 12, width: 48, height: 24, relativeToFloatingWindow: true },
    data: { type: "heart", lines: ["当前心率：82 BPM"] }
  });
  assert.equal(tooltip.getBounds().width, 252);
  assert.notEqual(tooltip.getBounds().width, 200);
});

test("provider previews use dedicated sizes when switching tooltip content", () => {
  const windows = loadWindows();
  windows.createFloatingWindow();
  for (const [type, width, height] of [
    ["github", 360, 276], ["network", 260, 176], ["codex", 276, 224], ["notifications", 320, 224]
  ]) {
    windows.showTooltipWindow({
      anchor: { x: 40, y: 12, width: 48, height: 24, relativeToFloatingWindow: true },
      data: { type }
    });
    const bounds = windows.createTooltipWindow().getBounds();
    assert.deepEqual([bounds.width, bounds.height], [width, height], type);
  }
});

test("IPC ownership requires matching live window and live web contents", () => {
  const windows = loadWindows();
  const main = windows.createMainWindow("dark");
  const floating = windows.createFloatingWindow();
  for (const [owns, surface, other] of [
    [windows.ownsMainWindowSender, main, floating],
    [windows.ownsFloatingWindowSender, floating, main]
  ]) {
    assert.equal(owns(surface.webContents), true);
    assert.equal(owns(other.webContents), false);
    surface.webContents.isDestroyed = () => true;
    assert.equal(owns(surface.webContents), false);
    surface.webContents.isDestroyed = () => false;
    surface.isDestroyed = () => true;
    assert.equal(owns(surface.webContents), false);
  }
});
