const test = require("node:test");
const assert = require("node:assert/strict");
const { rendererPage } = require("../../test-support/rendererHarness.cjs");

test("dashboard cards navigate without hijacking nested buttons or notification previews", async t => {
  const { root, run } = await rendererPage(t);
  run("renderMain()");
  assert.ok(root.querySelector("header.app-titlebar"));
  assert.ok(root.ownerDocument.body.classList.contains("platform-win32"));
  for (const target of ["GitHub", "Agent", "Heart", "QWeather"]) {
    assert.ok(root.querySelector(`[data-dashboard-target="${target}"]`), target);
  }
  const card = root.querySelector('[data-dashboard-target="Agent"]');
  const button = card.appendChild(root.ownerDocument.createElement("button"));
  button.click();
  assert.equal(run("currentSection"), "Dashboard");
  card.dataset.notificationPreviewId = "id";
  card.click();
  assert.equal(run("currentSection"), "Dashboard");
  delete card.dataset.notificationPreviewId;
  card.click();
  assert.ok(root.querySelector('[data-agent-card="chatgpt"]'));
});

test("Agent page renders each provider, quota period, reset and chart in its own card", async t => {
  const { root, status, run } = await rendererPage(t);
  status.codex = { status: "Normal", windows: {
    fiveHour: { remainingPct: 82, resetText: "in 2h" },
    sevenDay: { remainingPct: 0, resetText: "3d" }
  } };
  status.antigravity = { status: "Normal", remainingPct: 56, windows: {
    fiveHour: { remainingPct: 56, resetText: "1h" }
  }, thirdPartyQuota: { weekly: { remainingPct: 21, resetText: "6d" } } };
  status.deepseek = { status: "Normal", balances: [{ currency: "CNY", totalBalance: 37 }] };
  run('currentSection = "Agent"; renderMain()');
  const card = id => root.querySelector(`[data-agent-card="${id}"]`);
  const rows = id => [...card(id).querySelectorAll(".agent-limit")].map(row => [
    row.querySelector("span").textContent, row.querySelector("strong").textContent,
    row.querySelector("[role=progressbar]").getAttribute("aria-valuenow"), row.querySelector("small").textContent
  ]);
  assert.deepEqual(rows("chatgpt"), [["周额度", "剩余 0%", "0", "3d 后重置"], ["5 小时额度", "剩余 82%", "82", "2h 后重置"]]);
  assert.deepEqual(rows("antigravity"), [["5 小时额度", "剩余 56%", "56", "1h 后重置"], ["周额度", "剩余 21%", "21", "6d 后重置"]]);
  for (const id of ["chatgpt", "antigravity"]) assert.ok(card(id).querySelector("[data-agent-chart]"));
  assert.ok(card("antigravity").querySelector('img[src$="antigravity-icon.svg"]'));
  assert.equal(card("deepseek").querySelector("[data-agent-chart], [role=progressbar]"), null);
  assert.match(card("deepseek").textContent, /37/);
  assert.doesNotMatch(root.textContent, /测试 AI 调用|启用 AI 摘要/);
});

test("overview and tooltip do not duplicate Antigravity five-hour quota as weekly", async t => {
  const { status, root, run } = await rendererPage(t);
  status.antigravity = { remainingPct: 52, windows: { fiveHour: { remainingPct: 52 } } };
  run("renderMain()");
  const values = () => [...root.querySelectorAll('[aria-label="Antigravity 用量"] .dashboard-codex-window strong')].map(x => x.textContent);
  assert.deepEqual(values(), ["--%", "52%"]);
  const github = root.querySelector('[data-dashboard-target="GitHub"]');
  status.antigravity.windows.sevenDay = { remainingPct: 19 };
  run('updateMainStatusDom(["codex"])');
  assert.deepEqual(values(), ["19%", "52%"]);
  assert.equal(root.querySelector('[data-dashboard-target="GitHub"]'), github);
  run('renderTooltip({type:"codex", antigravity:statusData.antigravity})');
  const block = [...root.querySelectorAll(".codex-tooltip-block")].find(x => x.textContent.includes("Antigravity"));
  assert.deepEqual([...block.querySelectorAll(".compact-percent")].map(el => el.textContent), ["19%", "52%"]);
});

test("GitHub view exposes activity, history and repository sections with localized live status", async t => {
  const { run, root, status } = await rendererPage(t);
  const months = Array.from({ length: 15 }, (_, i) => i);
  assert.deepEqual(Array.from(run("normalizeGithub")({ contributionMonths: months }).contributionMonths), months.slice(-12));
  const remember = run("rememberGithubContributionDetail");
  for (let i = 0; i < 17; i++) remember(String(i), {});
  assert.equal(run("githubContributionDetailCache.size"), 16);
  assert.equal(run('githubContributionDetailCache.has("0")'), false);
  status.github.status = "Live";
  run('currentSection="GitHub"; renderMain()');
  assert.equal(run('githubStatusLabel("Live")'), "服务正常");
  for (const id of ["github-year-heatmap-title", "github-contribution-activity", "github-commit-records-title", "github-maintained-title"]) {
    assert.ok(root.querySelector("#" + id), id);
  }
});

test("settings reflect the registry, keep credentials blank and contain pairing controls outside Health", async t => {
  const { root, run, window } = await rendererPage(t);
  Object.assign(window.winplate, {
    getWeatherSettings: async () => ({ hasApiKey: true, hasPrivateKey: true, apiHost: "test.invalid" }),
    getDeepSeekSettings: async () => ({ hasApiKey: true })
  });
  run('healthSyncStatus.pairingPayloads = ["pair"]; currentSection="Settings"; renderMain()');
  await Promise.resolve();
  const form = root.querySelector("#product-settings-form");
  const toggle = form.querySelector("[data-module-enabled]");
  const id = toggle.closest("[data-module-setting]").dataset.moduleSetting;
  const original = run("appSettings.modules");
  let saved;
  window.winplate.saveSettings = async settings => { saved = settings; return settings; };
  toggle.click();
  await form.onsubmit(new window.Event("submit"));
  assert.equal(saved.modules.enabled[id], toggle.checked);
  assert.deepEqual(saved.modules.refreshSeconds, original.refreshSeconds);
  assert.deepEqual(saved.modules.order, original.order);
  for (const meta of window.WinPlateModuleRegistry.MODULES.filter(x => x.configurable)) {
    const row = root.querySelector(`[data-module-setting="${meta.id}"]`);
    assert.ok(row?.querySelector("[data-module-enabled]"), meta.id);
    assert.ok(row.textContent.includes(meta.title), meta.title);
  }
  for (const service of ["github", "weather", "deepseek", "mail", "health"]) {
    assert.ok(root.querySelector("#settings-" + service + "[data-settings-service]"), service);
  }
  for (const id of ["github-token", "qweather-api-key", "deepseek-api-key", "qq-mail-auth-code"]) {
    assert.equal(root.querySelector("#" + id).value, "");
  }
  assert.equal(root.querySelector("#settings-health [data-copy-health-payload]").dataset.copyHealthPayload, "pair");
  assert.equal(root.querySelector("[data-copy-health-token]"), null);
  run('healthSyncStatus.heartRateHistory = [72,84,75].map((heartRate,i)=>({heartRate,sampleAt:new Date(Date.now()-(3-i)*60000).toISOString()})); currentSection="Heart"; renderMain()');
  assert.ok(root.querySelector("[data-health-chart-range]"));
  assert.ok(root.querySelector("[data-health-export-csv]"));
  assert.equal(root.querySelector("[data-copy-health-payload]"), null);
  assert.match(root.textContent, /健康快照/);
  run('currentSection="Dashboard"; renderMain()');
  assert.ok(root.querySelector(".health-overview-trend .heart-tooltip-sparkline"));
  assert.ok(root.querySelector(".health-overview-sync"));
});

test("docked row caps unread counts and live floating updates use 5h and rounded heart rate", async t => {
  const { root, status, run, window } = await rendererPage(t, "floating");
  const destinations = [];
  window.winplate.showMainWindow = section => destinations.push(section);
  status.heart = { heartRate: 68.8 };
  status.codex = { windows: { fiveHour: { remainingPct: 67 }, sevenDay: { remainingPct: 45 } } };
  run("mailOutline.items = Array(105).fill({ unread:true }); renderDockedFloating()");
  assert.equal(root.querySelectorAll("button").length, 1);
  assert.ok(root.querySelector("#restore-capsule-button"));
  assert.match(root.querySelector(".docked-mail-unread-badge").textContent, /99\+/);
  assert.match(root.querySelector(".docked-heart-rate").textContent, /69/);
  run("renderFloating()");
  const metric = selector => root.querySelector(selector + " strong.metric").textContent;
  assert.equal(metric(".heart-module"), "69");
  assert.equal(metric(".codex-module"), "67%");
  status.codex.windows.fiveHour.remainingPct = 21;
  status.heart.heartRate = 72.4;
  run("updateFloatingStatusDom()");
  assert.equal(metric(".codex-module"), "21%");
  assert.equal(metric(".heart-module"), "72");
  const heart = root.querySelector(".heart-module");
  heart.click();
  heart.dispatchEvent(new window.KeyboardEvent("keydown", { key: "Enter" }));
  assert.deepEqual(destinations, ["Heart", "Heart"]);
  run('renderTooltip({type:"network"})');
  for (const key of ["download", "upload", "latency"]) assert.ok(root.querySelector(".network-icon-" + key));
  run('renderTooltip({type:"github",github:{status:"Live"}})');
  assert.ok(root.querySelector(".active-pill.live"));
});
