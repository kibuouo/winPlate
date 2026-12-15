const test = require("node:test");
const assert = require("node:assert/strict");
const { rendererPage } = require("../../test-support/rendererHarness.cjs");

test("dashboard persistence coalesces updates and restores data without saving page markup", async t => {
  const { window, run, status } = await rendererPage(t);
  const pending = [];
  window.setTimeout = (callback, delay) => pending.push({ callback, delay });
  run("persistDashboardCache(); persistDashboardCache()");
  assert.equal(pending.length, 1);
  assert.ok(pending[0].delay > 0);
  status.codex = { status: "Normal", windows: { fiveHour: { remainingPct: 43 } } };
  pending[0].callback();
  const snapshot = window.WinPlateDashboardCache.read();
  assert.doesNotMatch(JSON.stringify(snapshot.data), /<article|<html/);
  status.codex = {};
  run("restoreDashboardCache(); renderMain()");
  assert.match(window.document.querySelector(".dashboard-codex-chatgpt-service").textContent, /43%/);
});

test("scheduled mail refresh pulls IMAP and message updates preserve the sandboxed frame", async t => {
  const { window, root, run } = await rendererPage(t);
  const calls = [];
  Object.assign(window.winplate, {
    getMailSettings: async () => ({ configured: true }),
    getMailOutline: async () => { calls.push("cached"); return {}; },
    refreshMailOutline: async () => { calls.push("fresh"); return { items: [] }; },
    getNotifications: async () => ({ items: [] })
  });
  await run("refreshMailData()");
  assert.deepEqual(calls, ["fresh"]);
  run('currentSection="Mail"; mailDetail={uid:"1",open:true,message:{subject:"Example",htmlBody:"<p>Body</p>",unread:false}}; renderMain()');
  assert.ok(root.querySelector("#mark-all-mail-read"));
  assert.equal(root.querySelector(".mail-mark-unread-button").disabled, false);
  assert.equal(root.querySelector(".mail-mark-read-button"), null);
  const frame = root.querySelector("iframe.mail-detail-frame");
  assert.equal(frame.getAttribute("sandbox"), "");
  assert.match(frame.srcdoc, /Body/);
  run('updateMainStatusDom(["mail"])');
  assert.equal(root.querySelector("iframe.mail-detail-frame"), frame);
});

for (const open of ["selectNotification", "openNotificationDetail"]) {
  test(`${open} paints detail before marking it read and ignores dismissed items`, async t => {
    const { window, run, root } = await rendererPage(t);
    const frames = [], reads = [];
    window.requestAnimationFrame = callback => frames.push(callback);
    const paint = () => frames.splice(0).forEach(fn => fn());
    const item = { id: "a", title: "Pinned item", message: "preview", source: "codex", unread: true };
    window.winplate.getNotificationDetail = async () => ({ notification: item, actions: [], body: "detail" });
    window.winplate.markNotificationRead = async id => {
      reads.push(id);
      return { items: [{ ...item, unread: false }], unreadCount: 0 };
    };
    window.fixture = item;
    run('notificationFilters.state="unread"; notificationSummary={items:[window.fixture],unreadCount:1}; currentSection="Notifications"; renderMain()');
    const select = () => run(`${open}("a")`);
    await select();
    assert.ok(run('notificationSelection.data?.notification.id === "a" || notificationDetail.data?.notification.id === "a"'));
    assert.match(root.textContent, /Pinned item/);
    paint();
    assert.deepEqual(reads, []);
    run('notificationSelection.id = null; notificationDetail.id = null');
    paint();
    assert.deepEqual(reads, []);
    await select();
    const expansion = root.querySelector(".notification-expansion");
    if (open === "selectNotification") {
      assert.ok(expansion);
      assert.ok(root.querySelector(".notification-timeline-entry.read.selected"));
      assert.equal(root.querySelector(".notification-quick-read"), null);
      assert.equal(root.querySelector(".notification-timeline-entry .unread-badge"), null);
    }
    paint();
    assert.deepEqual(reads, []);
    paint();
    await new Promise(resolve => setImmediate(resolve));
    assert.deepEqual(reads, ["a"]);
    if (open === "selectNotification") {
      assert.ok(root.querySelector(".notification-timeline-entry.read.selected"));
      assert.equal(root.querySelector(".notification-expansion"), expansion);
      await select();
      window.winplate.getNotifications = async () => ({ items: [{ ...item, unread: false }], unreadCount: 0 });
      await run("hydrateNotifications()");
      run("renderMain()");
      assert.match(root.querySelector(".notification-timeline-entry.read").textContent, /Pinned item/);
      assert.equal(root.querySelector(".notification-timeline-entry .unread-badge"), null);
      root.querySelector('[data-notification-state-choice="unread"]').click();
      assert.equal(root.querySelector(".notification-timeline-entry"), null);
      root.querySelector('[data-notification-state-choice="read"]').click();
      assert.match(root.textContent, /Pinned item/);
    }
  });
}
