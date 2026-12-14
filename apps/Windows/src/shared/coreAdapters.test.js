const test = require("node:test");
const assert = require("node:assert/strict");

for (const [adapter, target] of [
  ["../main/notifications/digestEngine", "@winplate/core/digest"],
  ["../main/notifications/notificationStore", "@winplate/core/notification"],
  ["./moduleRegistry", "@winplate/core/module-registry"]
]) {
  test(`Windows adapter ${adapter} forwards ${target}`, () => {
    assert.equal(require(adapter), require(target));
  });
}
