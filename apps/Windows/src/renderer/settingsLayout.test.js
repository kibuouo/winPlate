const assert = require("node:assert/strict");
const { spawnSync } = require("node:child_process");
const fs = require("node:fs");
const os = require("node:os");
const path = require("node:path");
const test = require("node:test");
const { rendererPage } = require("../../test-support/rendererHarness.cjs");

// jsdom doesn't lay out boxes. Measure the rendered settings page and long
// notification samples in the project's Electron build, with no live services.
test("weather controls fit and long notifications preserve badges and expanded text", async t => {
  const { run, root, window } = await rendererPage(t);
  run('currentSection="Settings"; renderMain()');
  root.querySelector('[data-settings-target="settings-services"]').click();
  root.querySelector('[data-settings-service-target="settings-weather"]').click();
  const temp = fs.mkdtempSync(path.join(os.tmpdir(), "winplate-layout-"));
  t.after(() => fs.rmSync(temp, { recursive: true, force: true, maxRetries: 4 }));
  const css = [...window.document.querySelectorAll("link[rel=stylesheet]")]
    .map(link => fs.readFileSync(path.join(__dirname, link.getAttribute("href")), "utf8")).join("\n");
  const sample = "VeryLongNotification".repeat(70);
  const document = `<!doctype html><meta charset="UTF-8">
    <meta http-equiv="Content-Security-Policy" content="default-src 'none'; style-src 'unsafe-inline'">
    <style>${css}</style><body class="main-body platform-win32"><div id="app">${root.innerHTML}</div>
    <section style="width:320px">
      ${window.WinPlateNotificationDigest.renderNotificationTimeline([{
        id: "sample", source: "mail", title: sample, body: sample, unread: true,
        updateCount: 99, createdAt: Date.now()
      }], { absoluteTime: () => "12:30" })}
      <div class="notification-inline-summary-body">
        <div class="notification-detail-body"><p>${sample}</p></div>
        <div class="notification-conversation-updates"><p>${sample}</p></div>
      </div>
    </section></body>`;
  const input = path.join(temp, "sample.html");
  fs.writeFileSync(input, document);
  const env = { ...process.env };
  delete env.ELECTRON_RUN_AS_NODE;
  const result = spawnSync(require("electron"), [require.resolve("../../test-support/layoutProbe.cjs"), input], {
    encoding: "utf8", windowsHide: true, timeout: 25000, env
  });
  assert.ifError(result.error);
  assert.equal(result.status, 0, result.stderr + result.stdout);
});
