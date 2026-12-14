const test = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const vm = require("node:vm");

test("the sandboxed browser icon registry agrees with the shared package", () => {
  const window = {};
  for (const script of ["../../shared/smartNotificationIconKeys.js", "./smartNotificationIcons.js"]) {
    vm.runInNewContext(fs.readFileSync(require.resolve(script), "utf8"), { window });
  }
  const browser = window.WinPlateSmartNotificationIcons;
  const shared = require("@winplate/icons/electron/smartNotificationIcons");
  assert.deepEqual([...browser.ICON_KEYS], [...shared.ICON_KEYS]);
  for (const key of [...shared.ICON_KEYS, "<script>"]) {
    assert.equal(browser.renderSmartNotificationIcon(key), shared.renderSmartNotificationIcon(key), key);
  }
  for (const item of [{ title: "GitHub Pull Request", iconKey: "star" }, { iconKey: "<svg>" }, { source: "mail" }]) {
    assert.equal(browser.resolveSmartNotificationIcon(item), shared.resolveSmartNotificationIcon(item));
  }
});
