const assert = require("node:assert/strict");
const test = require("node:test");
const { rendererPage } = require("../../test-support/rendererHarness.cjs");

test("capsule heart preview shows the 24h trend with accessible stats", async t => {
  const { run, root, status, window } = await rendererPage(t, "tooltip");
  status.heart = { heartRate: 82, source: "iPhone · Apple Watch", syncState: "live" };
  const now = Date.now();
  run("healthSyncStatus").heartRateHistory = [72, 88, 82].map((heartRate, i) => ({
    heartRate, sampleAt: new Date(now - (3 - i) * 3600000).toISOString()
  }));
  const context = run("({downsampleHeartRateSamples, heartCapsulePreviewPayload})");
  const dense = Array.from({ length: 80 }, (_, index) => ({
    sampleAt: new Date(Date.parse("2026-08-24T00:00:00.000Z") + index * 60_000).toISOString(),
    heartRate: 70 + (index % 5)
  }));
  assert.equal(context.downsampleHeartRateSamples(dense).length <= 48, true);
  assert.equal(context.downsampleHeartRateSamples(dense)[0].sampleAt, dense[0].sampleAt);
  assert.equal(context.downsampleHeartRateSamples(dense).at(-1).sampleAt, dense.at(-1).sampleAt);

  const payload = context.heartCapsulePreviewPayload(now);
  assert.equal(payload.type, "heart");
  assert.equal(payload.heartRate, 82);
  assert.equal(payload.samples.length, 3);
  assert.equal(payload.stats.minimum, 72);
  assert.equal(payload.stats.maximum, 88);

  window.payload = payload;
  run("renderTooltip(window.payload)");
  assert.ok(root.querySelector('[aria-label="心率预览"] .heart-tooltip-sparkline'));
  assert.match(root.textContent, /82/);
  assert.match(root.textContent, /平均/);
  assert.equal(root.querySelector(".health-heart-rate-hover"), null);
  run('renderTooltip({ type: "heart", heartRate: null, samples: [] })');
  assert.ok(root.querySelector(".heart-tooltip.is-empty"));
  assert.match(root.textContent, /24 小时/);
});

test("docked status derives alert color and unread mail from source-owned state", async t => {
  const { run, status } = await rendererPage(t);
  status.weather = { locationQuery: "A" };
  const context = run("({dockedWeatherAlertState, dockedUnreadMailCount})");
  const staleSummary = {
    items: [
      { id: "qweather:yellow", sourceId: "yellow", source: "qweather", createdAt: 300, meta: { lifecycle: "issued", alertColor: "yellow" } },
      { id: "qweather:red", sourceId: "red", source: "qweather", createdAt: 200, meta: { lifecycle: "issued", alertColor: "red" } },
      { source: "mail", createdAt: 500, meta: { alertColor: "blue" } }
    ]
  };
  assert.equal(context.dockedWeatherAlertState({ alerts: [] }, staleSummary), null);
  const alert = context.dockedWeatherAlertState({
    availability: "active", updatedAt: Date.now(), locationQuery: "A",
    alerts: [
      { id: "yellow", createdAt: 300, lifecycle: "issued" },
      { id: "red", createdAt: 200, lifecycle: "issued" },
      { id: "resolved", createdAt: 400, lifecycle: "resolved" }
    ]
  }, staleSummary);
  assert.equal(alert.color, "red");
  assert.equal(context.dockedUnreadMailCount({
    items: [
      { unread: true, labels: [] },
      { unread: false, labels: ["UNREAD"] },
      { unread: false, labels: ["STARRED"] }
    ]
  }), 2);
});

test("health display helpers preserve empty values and use Chinese sync labels", async t => {
  const { run } = await rendererPage(t);
  const context = run("({healthMetric, healthStateLabel, healthHeartRateStats})");
  assert.equal(context.healthMetric(null), "--");
  assert.equal(context.healthMetric(undefined), "--");
  assert.equal(context.healthMetric(76.5), "77");
  assert.equal(context.healthMetric(4321), "4,321");
  assert.equal(context.healthStateLabel("waiting"), "等待 iPhone");
  assert.equal(context.healthStateLabel("live"), "已同步");
  assert.equal(context.healthStateLabel("stale"), "数据过期");
  const stats = context.healthHeartRateStats([
    { heartRate: 72 },
    { heartRate: 84 },
    { heartRate: 78 }
  ]);
  assert.equal(stats.count, 3);
  assert.equal(stats.average, 78);
  assert.equal(stats.minimum, 72);
  assert.equal(stats.maximum, 84);
});
