const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const test = require("node:test");
const vm = require("node:vm");

function readSource(...segments) {
  return fs.readFileSync(path.join(__dirname, ...segments), "utf8");
}

function readStyles() {
  return Array.from(readSource("index.html").matchAll(/<link rel="stylesheet" href="([^"]+)">/g),
    (match) => readSource(match[1])).join("\n");
}

function sourceSection(source, startMarker, endMarker) {
  const start = source.indexOf(startMarker);
  const end = source.indexOf(endMarker, start);
  assert.ok(start >= 0 && end > start, `${startMarker} must precede ${endMarker}`);
  return source.slice(start, end);
}

const EXPECTED_WINPLATE_MEMBERS = [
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

function loadTauriBridgeFromScript() {
  const { createTauriBridge } = require("./tauri-bridge");
  return createTauriBridge({
    core: { invoke: async () => ({}) },
    event: { listen: async () => () => {} }
  });
}

test("tauri-bridge and Tauri capabilities expose a Windows-only, narrow bridge", () => {
  const windows = loadTauriBridgeFromScript();
  const capabilities = JSON.parse(readSource("..", "..", "src-tauri", "capabilities", "default.json"));
  const defaultCap = capabilities.find((entry) => entry.identifier === "default");
  const tooltipCap = capabilities.find((entry) => entry.identifier === "tooltip");

  assert.equal(windows.platform, "win32");
  assert.equal(windows.runtime, "tauri");
  assert.equal(Object.isFrozen(windows), true);
  assert.equal(typeof windows.setFloatingPinned, "function");
  assert.equal(typeof windows.restoreFloatingCapsule, "function");
  assert.equal(typeof windows.onFloatingDockState, "function");
  assert.equal(windows.getAppSettings, undefined);
  assert.equal(windows.saveAppSettings, undefined);
  assert.equal(windows.ipcRenderer, undefined);
  assert.equal(windows.require, undefined);
  assert.equal(windows.__TAURI__, undefined);
  assert.equal(windows.invoke, undefined);

  assert.deepEqual(defaultCap?.windows, ["main", "floating"]);
  assert.deepEqual(defaultCap?.permissions, [
    "core:event:allow-listen",
    "core:event:allow-unlisten",
    "core:window:allow-start-dragging"
  ]);
  assert.equal(defaultCap?.permissions?.includes("core:default"), false);
  assert.deepEqual(tooltipCap?.windows, ["tooltip"]);
  assert.deepEqual(tooltipCap?.permissions, [
    "core:event:allow-listen",
    "core:event:allow-unlisten"
  ]);
  assert.equal(tooltipCap?.permissions?.includes("core:default"), false);
});

test("renderer and Tauri desktop shell contain no macOS Electron implementation", () => {
  const files = [
    path.join(__dirname, "app.js"),
    path.join(__dirname, "styles.css"),
    path.join(__dirname, "tauri-bridge.js"),
    path.join(__dirname, "..", "..", "src-tauri", "src", "lib.rs"),
    path.join(__dirname, "..", "..", "src-tauri", "src", "windows.rs"),
    path.join(__dirname, "..", "..", "src-tauri", "src", "commands.rs"),
    path.join(__dirname, "..", "..", "src-tauri", "src", "tray.rs")
  ];
  for (const file of files) {
    const source = fs.readFileSync(file, "utf8");
    assert.doesNotMatch(source, /macos|darwin|electron-menubar|createMacMenuBar|platform-darwin/i);
  }
});

test("renderer always renders the Windows titlebar and Windows platform class", () => {
  const source = fs.readFileSync(path.join(__dirname, "app.js"), "utf8");
  assert.match(source, /document\.body\.className = "main-body platform-win32"/);
  assert.match(source, /<header class="app-titlebar">/);
  assert.doesNotMatch(source, /data-tauri-drag-region/);
  assert.doesNotMatch(source, /applicationSettings|macApplicationSettingsSection|getAppSettings|saveAppSettings/);
  assert.doesNotMatch(source, /bindApplicationSettingsControls/);
});

test("overview cards navigate to their module while preserving nested controls and notification previews", () => {
  const appSource = fs.readFileSync(path.join(__dirname, "app.js"), "utf8");
  const styles = readStyles();

  assert.match(appSource, /function dashboardCardNavigationAttributes\(moduleId\)/);
  assert.match(appSource, /data-dashboard-target/);
  assert.match(appSource, /dashboardCardContainsInteractiveControl/);
  assert.match(appSource, /button, a, input, select, textarea, summary/);
  assert.match(appSource, /card\.hasAttribute\("data-notification-preview-id"\)/);
  assert.match(appSource, /dashboardCardNavigationAttributes\("github"\)/);
  assert.match(appSource, /dashboardCardNavigationAttributes\("codex"\)/);
  assert.match(appSource, /dashboardCardNavigationAttributes\("weather"\)/);
  assert.match(appSource, /dashboardCardNavigationAttributes\("heart"\)/);
  assert.match(appSource, /card\.setAttribute\("aria-label", "打开相关通知"\)/);
  assert.match(styles, /\.dashboard-card\[data-dashboard-target\]\s*\{[^}]*cursor:\s*pointer/);
  assert.match(styles, /\.dashboard-card\[data-dashboard-target\]:focus-visible/);
});

test("Antigravity renders the remaining quota derived from agy CLI usage", () => {
  const source = fs.readFileSync(path.join(__dirname, "app.js"), "utf8");

  assert.match(source, /usageRow\("7d", antigravityWeekly\)/);
  assert.match(source, /dashboardCodexRow\("Antigravity", antigravity, \{ icon: antigravityBrandIcon, period: "7 天" \}\)/);
  assert.match(source, /id: "antigravity"/);
  assert.match(source, /const percentage = normalizePercent\(usage\?\.remainingPct\)/);
});

test("overview groups ChatGPT quota windows below their provider", () => {
  const dashboardSource = sourceSection(readSource("app.js"), "function dashboardCodexCard()", "function mailStatusLabel");
  const styles = readStyles();

  assert.match(dashboardSource, /dashboard-codex-service dashboard-codex-chatgpt-service/);
  assert.match(dashboardSource, /<strong>ChatGPT<\/strong>/);
  assert.match(dashboardSource, /dashboardCodexRow\("5 小时", fiveHour, \{ nested: true \}\)/);
  assert.match(dashboardSource, /dashboardCodexRow\("7 天", sevenDay, \{ nested: true \}\)/);
  assert.match(dashboardSource, /dashboardCodexRow\("Antigravity", antigravity, \{ icon: antigravityBrandIcon, period: "7 天" \}\)/);
  assert.doesNotMatch(dashboardSource, /ChatGPT · |dashboard-card-heading|codex-card-icon/);
  assert.match(dashboardSource, /serviceHealthBadge\(dashboardServiceHealthKind\("codex"\)\)/);
  assert.match(styles, /\.dashboard-codex-window-list\s*\{/);
  assert.match(styles, /\.dashboard-codex-window-nested/);
});

test("Agent workspace prefers 7d remaining and token trends without DeepSeek chat", () => {
  const appSource = fs.readFileSync(path.join(__dirname, "app.js"), "utf8");
  const styles = readStyles();
  const bridgeSource = readSource("tauri-bridge.js");
  const commandsSource = readSource("..", "..", "src-tauri", "src", "commands.rs");
  const libSource = readSource("..", "..", "src-tauri", "src", "lib.rs");

  assert.match(appSource, /function buildAgentUsageItems\(\)/);
  assert.match(appSource, /function agentTokenUsageCharts\(/);
  assert.match(appSource, /function dashboardDeepSeekBalanceColumn\(\)/);
  assert.match(appSource, /windows\.fiveHour \|\| null/);
  assert.match(appSource, /7 天剩余/);
  assert.match(appSource, /ChatGPT、DeepSeek、Antigravity 的用量与额度/);
  assert.match(appSource, /getCodexTokenUsage|refreshCodexTokenUsageData/);
  assert.match(styles, /\.agent-token-hover-card\[hidden\]\s*\{\s*display:\s*none/);
  assert.match(bridgeSource, /getCodexTokenUsage/);
  assert.match(bridgeSource, /getAntigravityTokenUsage/);
  assert.match(commandsSource, /pub async fn codex_token_usage/);
  assert.match(commandsSource, /pub async fn antigravity_token_usage/);
  assert.match(libSource, /commands::codex_token_usage/);
  assert.match(libSource, /commands::antigravity_token_usage/);
  assert.doesNotMatch(appSource, /今日 Token|应用累计|测试 AI 调用|启用 AI 摘要/);
  assert.doesNotMatch(bridgeSource, /testDeepSeekChat|SmartBrief|smart-brief/);
  assert.doesNotMatch(commandsSource, /deepseekChatClient|chat\/completions|deepseek_chat/);
  assert.equal(fs.existsSync(path.join(__dirname, "..", "..", "src-tauri", "src", "deepseek_chat.rs")), false);
});

test("GitHub uses the localized service-health label", () => {
  const appSource = fs.readFileSync(path.join(__dirname, "app.js"), "utf8");
  const styles = readStyles();

  assert.match(appSource, /function githubStatusLabel\(status = ""\)/);
  assert.match(appSource, /value\.toLowerCase\(\) === "live" \? "服务正常"/);
  assert.match(appSource, /serviceHealthBadge\(dashboardServiceHealthKind\("github"\)\)/);
  assert.match(appSource, /githubStatusLabel\(github\.status\)/);
  assert.doesNotMatch(appSource, /github\.status \|\| "Live"/);
  assert.doesNotMatch(appSource, /github-profile-status[\s\S]*?relativeUpdatedAt\(github\.updatedAt\)/);
  assert.match(styles, /\.github-profile-status\s*\{[^}]*align-self:\s*start/);
});

test("overview health state uses one shared badge without a duplicate pseudo-element", () => {
  const styles = readStyles();

  assert.doesNotMatch(styles, /\.dashboard-card\[data-module-health="stale"\]::after/);
  assert.doesNotMatch(styles, /\.dashboard-card\[data-module-health="error"\]::after/);
});

test("overview cache stores data only and restores it through the current renderer", () => {
  const appSource = fs.readFileSync(path.join(__dirname, "app.js"), "utf8");
  const cacheSource = fs.readFileSync(path.join(__dirname, "dashboardCache.js"), "utf8");
  const html = fs.readFileSync(path.join(__dirname, "index.html"), "utf8");

  assert.match(html, /<script src="\.\/dashboardCache\.js"><\/script>/);
  assert.match(cacheSource, /winplate-dashboard-data-v1/);
  assert.match(cacheSource, /CACHE_VERSION = 1/);
  assert.match(appSource, /function restoreDashboardCache()/);
  assert.match(appSource, /WinPlateDashboardCache\?\.read/);
  assert.match(appSource, /function dashboardCachePayload()/);
  assert.match(appSource, /WinPlateDashboardCache\.write\(dashboardCachePayload\(\)\)/);
  assert.match(appSource, /restoreDashboardCache\(\);\s*registerRefreshTasks\(\);/);
  assert.doesNotMatch(cacheSource, /innerHTML|styles\.css|<article/);
});

test("DeepSeek exposes only balance configuration and balance display", () => {
  const appSource = fs.readFileSync(path.join(__dirname, "app.js"), "utf8");
  const bridgeSource = readSource("tauri-bridge.js");
  const commandsSource = readSource("..", "..", "src-tauri", "src", "commands.rs");
  const buildStart = appSource.indexOf("function buildAgentUsageItems()");
  const buildEnd = appSource.indexOf("function deepseekCompactSection()", buildStart);
  const buildSource = appSource.slice(buildStart, buildEnd);

  assert.match(buildSource, /id: "deepseek"/);
  assert.match(buildSource, /primaryDeepSeekBalance/);
  assert.match(buildSource, /tokenUsage: null/);
  assert.doesNotMatch(appSource, /今日 Token|应用累计|测试 AI 调用|启用 AI 摘要/);
  assert.doesNotMatch(bridgeSource, /testDeepSeekChat|SmartBrief|smart-brief/);
  assert.match(commandsSource, /pub fn deepseek_get_settings/);
  assert.match(commandsSource, /pub async fn deepseek_save_settings/);
  assert.match(commandsSource, /pub async fn deepseek_usage/);
  assert.doesNotMatch(commandsSource, /deepseekChatClient|chat\/completions/);
});

test("notification summaries are generated automatically by local rules", () => {
  const appSource = fs.readFileSync(path.join(__dirname, "app.js"), "utf8");
  const summarySource = sourceSection(
    readSource("..", "..", "..", "..", "crates", "winplate-local-api", "src", "notifications.rs"),
    "pub struct NotificationSummaryService",
    "pub fn schedule_refresh("
  );

  assert.match(appSource, /通知摘要/);
  assert.match(appSource, /Local rules automatically classify, deduplicate, and group updates/);
  assert.match(summarySource, /create_local_digest/);
  assert.doesNotMatch(summarySource, /callChat|DeepSeek|responseFormat|persistDigest/);
});

test("workspace settings use registry labels and card controls without changing the settings payload", () => {
  const appSource = fs.readFileSync(path.join(__dirname, "app.js"), "utf8");
  const styles = readStyles();
  const panelStart = appSource.indexOf("const WORKSPACE_MODULE_COPY");
  const panelEnd = appSource.indexOf("function githubSettingsPanel()", panelStart);
  const panelSource = appSource.slice(panelStart, panelEnd);
  const bindingStart = appSource.indexOf("function bindProductSettings()");
  const bindingEnd = appSource.indexOf("function bindGithubSettings()", bindingStart);
  const bindingSource = appSource.slice(bindingStart, bindingEnd);

  assert.match(panelSource, /workspace-settings-summary/);
  assert.match(panelSource, /workspace-module-card/);
  assert.match(panelSource, /const title = module\.title/);
  assert.match(panelSource, /概览/);
  assert.match(panelSource, /Floating/);
  assert.match(panelSource, /Notification digest/);
  assert.doesNotMatch(panelSource, /WORKSPACE_MODULE_TITLES|WORKSPACE_VIEW_LABELS/);
  assert.doesNotMatch(panelSource, /module\.views\.join/);
  assert.match(bindingSource, /modules:\s*\{\s*\.\.\.appSettings\.modules,\s*enabled\s*\}/);
  assert.match(bindingSource, /configureRefreshTasks\(\)/);
  assert.match(styles, /\.workspace-module-card:has\(input:checked\)/);
  assert.match(styles, /\.workspace-module-switch input:focus-visible \+ span/);
});

test("connected services use one status-led card system while preserving service handlers", () => {
  const appSource = fs.readFileSync(path.join(__dirname, "app.js"), "utf8");
  const styles = readStyles();

  assert.match(appSource, /const SETTINGS_SERVICE_PRESENTATION/);
  assert.match(appSource, /settings-services-summary/);
  assert.match(appSource, /settingsServiceNavButton\("github"/);
  assert.match(appSource, /settingsServiceNavButton\("weather"/);
  assert.match(appSource, /settingsServiceNavButton\("deepseek"/);
  assert.match(appSource, /settingsServiceNavButton\("mail"/);
  assert.match(appSource, /settingsServiceNavButton\("health"/);
  assert.match(appSource, /id="settings-health" data-settings-service data-settings-service-label="健康"/);
  assert.match(appSource, /Object\.keys\(SETTINGS_SERVICE_PRESENTATION\)\.length/);
  assert.match(appSource, /本地服务连接/);
  assert.match(appSource, /敏感值保持空白，并以加密方式保存在当前 Windows 用户下/);
  assert.match(appSource, /function settingsServiceIconMarkup/);
  assert.match(appSource, /SETTINGS_HEALTH_ICON/);
  assert.match(appSource, /SETTINGS_SERVICES_SUMMARY_ICON/);
  assert.doesNotMatch(appSource, /settings-services-summary-icon\}?\$\{window\.WinPlateSmartNotificationIcons\.renderSmartNotificationIcon\("plug"\)/);
  assert.doesNotMatch(appSource, /Local service connections/);
  assert.match(appSource, /window\.winplate\.saveWeatherSettings/);
  assert.match(appSource, /window\.winplate\.saveDeepSeekSettings/);
  assert.match(appSource, /window\.winplate\.saveMailSettings/);
  assert.match(appSource, /window\.winplate\.connectMail/);
  assert.match(styles, /\.settings-service-nav\s*\{[^}]*grid-template-columns:\s*repeat\(2,/);
  assert.match(styles, /\.settings-service-nav b\[data-state="ready"\]/);
});

test("GitHub workspace exposes annual navigation, Git commit history, and maintained repositories", () => {
  const appSource = fs.readFileSync(path.join(__dirname, "app.js"), "utf8");
  const styles = readStyles();
  const githubSource = readSource("githubView.js");

  assert.match(githubSource, /function githubYearHeatmap/);
  assert.match(githubSource, /data-contribution-month/);
  assert.match(githubSource, /function renderGithubContributionActivity/);
  assert.match(githubSource, /Git 提交历史/);
  assert.match(githubSource, /贡献热力图/);
  assert.match(githubSource, /维护中的仓库/);
  assert.match(githubSource, /data-github-contribution-repository/);
  assert.match(githubSource, /commit\?\.message/);
  assert.match(githubSource, /commit\?\.author/);
  assert.match(githubSource, /commit\?\.committedAt/);
  assert.match(githubSource, /function githubRepositoryCards/);
  assert.match(githubSource, /github\.repositories/);
  assert.doesNotMatch(githubSource, /Pinned repository/);
  assert.match(githubSource, /function revealSelectedGithubMonth\(\)/);
  assert.match(githubSource, /strip\.scrollLeft = Math\.min\(maximumScroll, Math\.max\(0, selectedEnd - strip\.clientWidth \+ 2\)\)/);
  assert.match(appSource, /function bindGithubControls\(\) \{\s*revealSelectedGithubMonth\(\);/);
  assert.match(appSource, /pageContent\.onchange = \(event\) =>/);
  assert.match(styles, /\.github-year-heatmap-scroll\s*\{[^}]*overflow-x:\s*auto/);
  assert.match(styles, /\.github-year-month\s*\{[^}]*width:\s*89px[^}]*flex:\s*0 0 89px/);
  assert.match(styles, /\.github-year-month-grid\s*\{[^}]*grid-template-columns:\s*repeat\(7, 9px\)[^}]*grid-auto-flow:\s*row[^}]*grid-auto-rows:\s*9px[^}]*gap:\s*2px/);
  assert.match(styles, /\.github-commit-records ol\s*\{[^}]*overflow-y:\s*auto/);
  assert.match(styles, /\.github-maintained-grid\s*\{[^}]*repeat\(auto-fit,/);
});

test("top-docked floating view is a single frosted row with only requested controls", () => {
  const appSource = fs.readFileSync(path.join(__dirname, "app.js"), "utf8");
  const styles = readStyles();
  const start = appSource.indexOf("function renderDockedFloating()");
  const end = appSource.indexOf("function renderFloating()", start);
  const dockedRenderer = appSource.slice(start, end);

  assert.match(dockedRenderer, /docked-status-line/);
  assert.match(dockedRenderer, /docked-weather/);
  assert.match(dockedRenderer, /docked-alert-slot/);
  assert.match(dockedRenderer, /renderSmartNotificationIcon\("alert-triangle"\)/);
  assert.match(dockedRenderer, /docked-usage/);
  assert.match(dockedRenderer, /docked-heart-rate/);
  assert.match(dockedRenderer, /healthMetric\(heart\.heartRate\)/);
  assert.doesNotMatch(dockedRenderer, /docked-heart-rate-unit|>BPM</);
  assert.match(dockedRenderer, /docked-mail-status/);
  assert.match(dockedRenderer, /docked-mail-unread-badge/);
  assert.match(dockedRenderer, /unreadMailCount > 99 \? "99\+"/);
  assert.match(dockedRenderer, /renderSmartNotificationIcon\("mail"\)/);
  assert.match(dockedRenderer, /id="restore-capsule-button"/);
  assert.match(dockedRenderer, /restore-capsule-icon-back/);
  assert.match(dockedRenderer, /restore-capsule-icon-front/);
  assert.match(dockedRenderer, /document\.onmousemove = null/);
  assert.doesNotMatch(dockedRenderer, /id="pin-button"|github-module|notification-strip|heart-module|network-module|settings-button/);
  assert.doesNotMatch(dockedRenderer, /<button class="docked-module/);
  assert.equal((dockedRenderer.match(/<button\b/g) || []).length, 1);
  assert.ok(dockedRenderer.indexOf("docked-weather") < dockedRenderer.indexOf("docked-alert-slot"));
  assert.ok(dockedRenderer.indexOf("docked-alert-slot") < dockedRenderer.indexOf("docked-usage"));
  assert.ok(dockedRenderer.indexOf("docked-usage") < dockedRenderer.indexOf("docked-heart-rate"));
  assert.ok(dockedRenderer.indexOf("docked-heart-rate") < dockedRenderer.indexOf("docked-mail-status"));
  assert.ok(dockedRenderer.indexOf("docked-mail-status") < dockedRenderer.indexOf("restore-capsule-button"));
  assert.match(appSource, /function dockedWeatherAlertState[\s\S]*?notificationAlertColor\(item\)/);
  assert.match(appSource, /function dockedUnreadMailCount[\s\S]*?labels\.includes\("UNREAD"\)/);
  assert.match(styles, /\.docked-status-line\s*\{[\s\S]*?display:\s*flex/);
  assert.match(styles, /\.docked-alert-slot\.is-empty\s*\{[\s\S]*?visibility:\s*hidden/);
  assert.match(styles, /\.docked-mail-status\s*\{[\s\S]*?background:\s*transparent/);
  assert.match(styles, /\.docked-heart-rate\s*\{[\s\S]*?flex:\s*0 0 44px/);
  assert.match(styles, /\.docked-weather\s*\{[\s\S]*?flex:\s*0 1 84px/);
  assert.match(styles, /\.docked-usage\s*\{[\s\S]*?flex:\s*1 1 108px/);
  assert.match(styles, /\.docked-usage \.usage-track\s*\{[\s\S]*?max-width:\s*58px/);
  assert.match(styles, /\.docked-capsule\s*\{[\s\S]*?height:\s*44px/);
  assert.match(styles, /\.docked-capsule\s*\{[\s\S]*?background:\s*rgba\(20,\s*27,\s*36,\s*\.34\)/);
  assert.match(styles, /\.docked-capsule\s*\{[\s\S]*?backdrop-filter:\s*blur\(26px\)\s+saturate\(135%\)/);
  assert.match(styles, /\.restore-capsule-icon-back\s*\{[\s\S]*?fill:\s*none/);
  assert.match(styles, /\.restore-capsule-icon-front\s*\{[\s\S]*?fill:\s*none/);
});

test("floating capsules render Codex quota from the five-hour window", () => {
  const appSource = readSource("app.js");
  const dockedSource = sourceSection(appSource, "function renderDockedFloating()", "function renderFloating()");
  const floatingSource = sourceSection(appSource, "function renderFloating()", "function bindNotificationStrip");
  const updateSource = sourceSection(appSource, "function updateFloatingStatusDom", "async function refreshNetworkSpeed");

  assert.match(appSource, /function codexCapsuleQuota\(codex = \{\}\)/);
  for (const source of [dockedSource, floatingSource, updateSource]) {
    assert.match(source, /const codexQuota = codexCapsuleQuota\(codex\)/);
    assert.match(source, /codexQuota\.remainingPct/);
  }
  assert.match(floatingSource, /remainingPct: codexQuota\.remainingPct/);
});

test("floating health module shows whole BPM values and opens the Health section", () => {
  const appSource = fs.readFileSync(path.join(__dirname, "app.js"), "utf8");
  const renderStart = appSource.indexOf("function renderFloating()");
  const renderEnd = appSource.indexOf("function bindNotificationStrip", renderStart);
  const renderSource = appSource.slice(renderStart, renderEnd);
  const updateStart = appSource.indexOf("function updateFloatingStatusDom");
  const updateEnd = appSource.indexOf("async function refreshNetworkSpeed", updateStart);
  const updateSource = appSource.slice(updateStart, updateEnd);

  assert.match(renderSource, /<strong class="metric">\$\{healthMetric\(statusData\.heart\.heartRate\)\}<\/strong>/);
  assert.match(updateSource, /<strong class="metric">\$\{healthMetric\(statusData\.heart\.heartRate\)\}<\/strong>/);
  assert.match(renderSource, /heartModule\.addEventListener\("click", \(\) => Promise\.resolve\(window\.winplate\?\.showMainWindow\?\.\("Heart"\)\)\.catch/);
  assert.match(renderSource, /heartModule\.addEventListener\("keydown", \(event\) =>/);
  assert.match(renderSource, /heartModule\.setAttribute\("aria-label", "Open Health section"\)/);
  assert.match(renderSource, /bindSystemTooltip\(heartModule, heartCapsulePreviewPayload\)/);
  assert.doesNotMatch(renderSource, /type: "heart",\s*lines:/);
});

test("capsule non-weather health previews use readable, source-specific cards", () => {
  const tooltipSource = sourceSection(readSource("app.js"), "function renderTooltip(", "function qweatherServiceCard");
  const windowsSource = readSource("..", "..", "src-tauri", "src", "windows.rs");
  const tooltipSizesSection = sourceSection(windowsSource, "pub fn tooltip_size_for_type(", "fn sanitize_scale(");

  for (const marker of [
    /github-preview-kicker/,
    /active-pill \$\{githubStatusKind\}/,
    /codex-tooltip-provider/,
    /codex-tooltip-status \$\{usageStatusKind/
  ]) {
    assert.match(tooltipSource, marker);
  }
  for (const metric of ["download", "upload", "latency"]) {
    assert.match(tooltipSource, new RegExp(`network-metric-icon network-icon-${metric}`));
  }
  assert.match(readSource("components", "notificationDigest.js"), /notification-capsule-context/);
  assert.match(tooltipSizesSection, /"codex" => LogicalSize \{\s*width: 276\.0,\s*height: 224\.0/);
  assert.match(tooltipSizesSection, /"network" => LogicalSize \{\s*width: 260\.0,\s*height: 176\.0/);
  assert.match(tooltipSizesSection, /"github" => LogicalSize \{\s*width: 360\.0,\s*height: 276\.0/);
  assert.match(tooltipSizesSection, /"notifications" => LogicalSize \{\s*width: 320\.0,\s*height: 224\.0/);
  assert.match(tooltipSizesSection, /"heart" => LogicalSize \{\s*width: 252\.0,\s*height: 196\.0/);
});

test("capsule heart preview shows the 24h trend instead of placeholder lines", () => {
  const appSource = fs.readFileSync(path.join(__dirname, "app.js"), "utf8");
  const styles = readStyles();
  const healthHistory = require("@winplate/core/health");
  const healthTrend = require("./healthTrend");
  const sliceFn = (name, nextName) => {
    const start = appSource.indexOf(`function ${name}`);
    const end = appSource.indexOf(`function ${nextName}`, start);
    assert.ok(start >= 0 && end > start, `${name} must precede ${nextName}`);
    return appSource.slice(start, end);
  };
  const context = {
    window: { WinPlateHealthHistory: healthHistory, WinPlateHealthTrend: healthTrend },
    Date,
    Math,
    Number,
    String,
    Array
  };
  vm.runInNewContext(`
    function healthHistoryApi() { return window.WinPlateHealthHistory; }
    let healthChartRange = "day";
    let mockStatus = { heart: { heartRate: 82, source: "iPhone · Apple Watch" } };
    let statusData = {
      heart: {
        heartRate: 82,
        source: "iPhone · Apple Watch",
        updatedAt: "2026-08-24T10:00:00.000Z",
        syncState: "live"
      }
    };
    let healthSyncStatus = {
      state: "live",
      heartRateHistory: [
        { sampleAt: "2026-08-24T08:00:00.000Z", heartRate: 72 },
        { sampleAt: "2026-08-24T09:00:00.000Z", heartRate: 88 },
        { sampleAt: "2026-08-24T10:00:00.000Z", heartRate: 82 }
      ]
    };
    ${sliceFn("healthTimestamp", "healthMetric")}
    ${sliceFn("healthMetric", "healthStateLabel")}
    ${sliceFn("healthStateLabel", "healthConnectionTitle")}
    ${sliceFn("escapeHtml", "themeSelector")}
    ${sliceFn("relativeUpdatedAt", "usageWindowCard")}
    ${sliceFn("healthHeartRateRange", "healthHeartRateSamples")}
    ${sliceFn("healthHeartRateSamples", "healthHeartRateStats")}
    ${sliceFn("healthHeartRateStats", "healthHeartRateAxisBounds")}
    ${sliceFn("healthHeartRateAxisBounds", "healthHeartRateAxisLabel")}
    ${sliceFn("healthHeartRateAxisLabel", "healthHeartRateChartPoints")}
    ${sliceFn("healthHeartRateChartPoints", "healthHeartRateChartSvg")}
    ${sliceFn("downsampleHeartRateSamples", "heartCapsulePreviewPayload")}
    ${sliceFn("heartCapsulePreviewPayload", "heartTooltipChartSvg")}
    ${sliceFn("heartTooltipChartSvg", "heartTooltipMarkup")}
    ${sliceFn("heartTooltipMarkup", "healthHeartRateCard")}
    this.downsampleHeartRateSamples = downsampleHeartRateSamples;
    this.heartCapsulePreviewPayload = heartCapsulePreviewPayload;
    this.heartTooltipMarkup = heartTooltipMarkup;
  `, context);

  const dense = Array.from({ length: 80 }, (_, index) => ({
    sampleAt: new Date(Date.parse("2026-08-24T00:00:00.000Z") + index * 60_000).toISOString(),
    heartRate: 70 + (index % 5)
  }));
  assert.equal(context.downsampleHeartRateSamples(dense).length <= 48, true);
  assert.equal(context.downsampleHeartRateSamples(dense)[0].sampleAt, dense[0].sampleAt);
  assert.equal(context.downsampleHeartRateSamples(dense).at(-1).sampleAt, dense.at(-1).sampleAt);

  const now = Date.parse("2026-08-24T10:30:00.000Z");
  const payload = context.heartCapsulePreviewPayload(now);
  assert.equal(payload.type, "heart");
  assert.equal(payload.heartRate, 82);
  assert.equal(payload.samples.length, 3);
  assert.equal(payload.stats.minimum, 72);
  assert.equal(payload.stats.maximum, 88);

  const markup = context.heartTooltipMarkup(payload);
  assert.match(markup, /class="heart-tooltip"/);
  assert.match(markup, /aria-label="心率预览"/);
  assert.match(markup, /heart-tooltip-sparkline/);
  assert.match(markup, /近 24 小时心率趋势/);
  assert.match(markup, />82<\/strong>/);
  assert.match(markup, /平均/);
  assert.doesNotMatch(markup, /当前心率：/);
  assert.doesNotMatch(markup, /health-heart-rate-hover/);

  const emptyMarkup = context.heartTooltipMarkup({ type: "heart", heartRate: null, samples: [] });
  assert.match(emptyMarkup, /heart-tooltip is-empty/);
  assert.match(emptyMarkup, /同步心率后会显示近 24 小时趋势/);

  assert.match(appSource, /if \(data\.type === "heart"\) \{\s*appRoot\.innerHTML = heartTooltipMarkup\(data\);/);
  assert.match(styles, /\.heart-tooltip\s*\{/);
  assert.match(styles, /\.heart-tooltip-sparkline\s*\{/);
});

test("top-docked status derives alert color and unread mail from source-owned state", () => {
  const appSource = fs.readFileSync(path.join(__dirname, "app.js"), "utf8");
  const start = appSource.indexOf("const DOCKED_ALERT_COLOR_RANK");
  const end = appSource.indexOf("function renderDockedFloating()", start);
  const context = {
    statusData: { weather: { locationQuery: "A" } },
    window: {
      WinPlateWeatherState: require("./weatherState"),
      WinPlateNotificationDigest: {
        notificationAlertColor: (item) => item.meta?.alertColor || null
      }
    }
  };
  vm.runInNewContext(`${appSource.slice(start, end)}
    this.dockedWeatherAlertState = dockedWeatherAlertState;
    this.dockedUnreadMailCount = dockedUnreadMailCount;`, context);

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

test("mail workspace exposes mark-all-read and a per-message mark-unread control", () => {
  const appSource = fs.readFileSync(path.join(__dirname, "app.js"), "utf8");
  const bridgeSource = readSource("tauri-bridge.js");
  const commandsSource = readSource("..", "..", "src-tauri", "src", "commands.rs");
  const styles = readStyles();
  const mailStart = appSource.indexOf("function mailContent()");
  const mailEnd = appSource.indexOf("function notificationContent()", mailStart);
  const mailSource = appSource.slice(mailStart, mailEnd);
  const detailStart = appSource.indexOf("function mailDetailSheet()");
  const detailEnd = appSource.indexOf("function notificationDetailValue", detailStart);
  const detailSource = appSource.slice(detailStart, detailEnd);
  const bindStart = appSource.indexOf("function bindMailControls()");
  const bindEnd = appSource.indexOf("async function openMailDetail", bindStart);
  const bindSource = appSource.slice(bindStart, bindEnd);
  const clickStart = appSource.indexOf("async function handleMailPageClick");
  const clickEnd = appSource.indexOf("function handleMailPageKeydown", clickStart);
  const clickSource = appSource.slice(clickStart, clickEnd);

  assert.match(mailSource, /id="mark-all-mail-read"/);
  assert.match(mailSource, /全部已读/);
  assert.match(bindSource, /window\.winplate\.markAllMailRead\(\)/);
  assert.match(bridgeSource, /markAllMailRead:\s*Object\.freeze\(\{\s*command:\s*"mail_mark_all_read"\s*\}\)/);
  assert.match(bridgeSource, /markMailUnread:\s*Object\.freeze\(\{\s*command:\s*"mail_mark_unread"/);
  assert.match(commandsSource, /pub async fn mail_mark_all_read\(/);
  assert.match(commandsSource, /pub async fn mail_mark_unread\(/);
  assert.match(detailSource, /mail-mark-unread-button/);
  assert.match(detailSource, /标记未读/);
  assert.match(clickSource, /markOpenedMailUnread\(\)/);
  assert.doesNotMatch(detailSource, /mail-mark-read-button/);
  assert.doesNotMatch(clickSource, /mail-mark-read-button/);
  assert.match(styles, /\.mail-mark-all-read-button\s*\{/);
});

test("scheduled mail refreshes force an IMAP pull instead of rereading the outline cache", () => {
  const appSource = fs.readFileSync(path.join(__dirname, "app.js"), "utf8");
  const start = appSource.indexOf("async function refreshMailData(");
  const end = appSource.indexOf("function moduleHealthMessage", start);
  const refreshMailData = appSource.slice(start, end);

  assert.match(refreshMailData, /hydrateMail\(\{\s*force:\s*true\s*\}\)/);
  assert.doesNotMatch(refreshMailData, /hydrateMail\(\{\s*force\s*\}\)/);
});

test("Windows health configuration lives in settings while the health workspace keeps its useful cards", () => {
  const appSource = fs.readFileSync(path.join(__dirname, "app.js"), "utf8");
  const styles = readStyles();
  const connectionStart = appSource.indexOf("function healthConnectionCard()");
  const connectionEnd = appSource.indexOf("function healthSnapshotCard()", connectionStart);
  const connectionSource = appSource.slice(connectionStart, connectionEnd);
  const detailStart = appSource.indexOf("function healthDetailContent()");
  const detailEnd = appSource.indexOf("function dashboardContributionMonth", detailStart);
  const detailSource = appSource.slice(detailStart, detailEnd);
  const snapshotStart = appSource.indexOf("function healthSnapshotCard()");
  const snapshotEnd = appSource.indexOf("function healthHeartRateRange", snapshotStart);
  const snapshotSource = appSource.slice(snapshotStart, snapshotEnd);

  assert.match(connectionSource, /iPhone 通信/);
  assert.match(connectionSource, /Windows 配对信息/);
  assert.match(connectionSource, /data-copy-health-payload/);
  assert.match(connectionSource, /复制配对信息/);
  assert.doesNotMatch(connectionSource, /data-copy-health-token/);
  assert.match(appSource, /lines\.map\(\(line\) => `<span>\$\{escapeHtml\(line\)\}<\/span>`\)/);
  assert.match(appSource, /id="settings-health" data-settings-service data-settings-service-label="健康"\s*>\s*\$\{healthConnectionCard\(\)\}/);
  assert.match(detailSource, /healthSnapshotCard\(\)/);
  assert.match(detailSource, /healthHeartRateCard\(\)/);
  assert.doesNotMatch(detailSource, /healthDiagnosticsCard\(\)/);
  assert.doesNotMatch(appSource, /function healthDiagnosticsCard\(\)/);
  assert.match(detailSource, /data-module-id="heart"/);
  assert.match(snapshotSource, /健康快照/);
  assert.doesNotMatch(detailSource, /通信诊断|健康权限|步数采样|能量采样/);
  assert.doesNotMatch(detailSource, /iPhone 通信|Windows 接收地址|Windows 配对信息|data-copy-health-url|data-copy-health-payload/);
  assert.match(appSource, /Heart: healthDetailContent\(\)/);
  assert.match(appSource, /if \(value === null \|\| value === undefined \|\| value === ""\) return "--"/);
  assert.match(appSource, /function healthStatusBadge\(status = healthSyncStatus\)/);
  assert.match(appSource, /function healthHeartRateCard\(\)/);
  assert.match(appSource, /data-health-chart-range/);
  assert.match(appSource, /data-health-export-csv/);
  assert.match(appSource, /WinPlateHealthHeartRateExport/);
  assert.match(appSource, /data-health-heart-rate-chart/);
  assert.match(styles, /\.health-metrics-grid\s*\{/);
  assert.match(styles, /\.health-empty-state\s*\{/);
  assert.doesNotMatch(styles, /\.health-diagnostic-row\s*\{/);
  assert.match(styles, /\.health-heart-rate-chart\s*\{/);
  assert.match(styles, /\.health-heart-rate-summary\s*\{/);
});

test("overview health preview uses real heart history and separates metrics from sync metadata", () => {
  const overviewSource = sourceSection(readSource("app.js"), "function healthOverviewTrend()", "function healthPairingHostLabel");
  const styles = readStyles();

  assert.match(overviewSource, /healthHeartRateSamples\("day"\)/);
  assert.match(overviewSource, /heartTooltipChartSvg\(samples\)/);
  assert.match(overviewSource, /24 小时趋势/);
  assert.match(overviewSource, /health-overview-vital/);
  assert.match(overviewSource, /health-overview-sync/);
  assert.doesNotMatch(overviewSource, /health-overview-primary/);
  assert.match(styles, /\.health-overview-body\s*\{/);
  assert.match(styles, /\.health-overview-trend \.heart-tooltip-sparkline\s*\{/);
});

test("health display helpers preserve empty values and use Chinese sync labels", () => {
  const appSource = fs.readFileSync(path.join(__dirname, "app.js"), "utf8");
  const helperStart = appSource.indexOf("function healthHistoryApi");
  const helperEnd = appSource.indexOf("function normalizeGithub", helperStart);
  const healthHistory = require("@winplate/core/health");
  const context = { window: { WinPlateHealthHistory: healthHistory } };
  vm.runInNewContext(`${appSource.slice(helperStart, helperEnd)}
    this.healthMetric = healthMetric;
    this.healthStateLabel = healthStateLabel;
    this.healthHeartRateStats = window.WinPlateHealthHistory.heartRateStats;`, context);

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

test("opening an unread notification paints detail before marking it read and keeps the row pinned", () => {
  const appSource = fs.readFileSync(path.join(__dirname, "app.js"), "utf8");
  const selectStart = appSource.indexOf("function scheduleOpenedNotificationRead");
  const selectEnd = appSource.indexOf("function openNotificationDigestDrawer", selectStart);
  const selectSource = appSource.slice(selectStart, selectEnd);
  const inlineStart = appSource.indexOf("function notificationDetailBodyText");
  const inlineEnd = appSource.indexOf("function updateNotificationAcknowledgement", inlineStart);
  const inlineSource = appSource.slice(inlineStart, inlineEnd);
  const listStart = appSource.indexOf("function notificationContent()");
  const listEnd = appSource.indexOf("function notificationDetailBodyText", listStart);
  const listSource = appSource.slice(listStart, listEnd);

  assert.match(selectSource, /function scheduleOpenedNotificationRead/);
  assert.match(selectSource, /requestAnimationFrame\(\(\) => requestAnimationFrame\(callback\)\)/);
  assert.match(selectSource, /notificationSelection = \{ id: safeId, loading: false, data: payload, error: "" \}/);
  assert.match(selectSource, /updateMainStatusDom\(\);\s*if \(conversation\?\.unread \|\| payload\?\.notification\?\.unread\) \{\s*scheduleOpenedNotificationRead/);
  assert.match(selectSource, /updateMainStatusDom\(\);\s*focusNotificationDrawerControl\("\.notification-detail-back"\);\s*if \(conversation\?\.unread \|\| payload\?\.notification\?\.unread\) \{\s*scheduleOpenedNotificationRead/);
  assert.doesNotMatch(selectSource, /await markConversationRead\(conversation \|\| payload\?\.notification/);
  assert.match(inlineSource, /notificationSelection\.loading\s*\n\s*\? `<div class="notification-detail-body">/);
  assert.match(inlineSource, /Array\.isArray\(conversation\?\.updates\) && conversation\.updates\.length > 1/);
  assert.doesNotMatch(inlineSource, /正在加载通知详情/);
  assert.match(listSource, /visibleNotificationConversations\(\)/);
  assert.match(listSource, /pinnedId: notificationSelection\.id/);
});

test("scheduled status refresh patches modules instead of rebuilding the whole page", () => {
  const appSource = fs.readFileSync(path.join(__dirname, "app.js"), "utf8");
  const refreshStart = appSource.indexOf("async function refreshStatus(");
  const refreshEnd = appSource.indexOf("function bindAgentTokenChartHover", refreshStart);
  const refreshSource = appSource.slice(refreshStart, refreshEnd);
  const updateStart = appSource.indexOf("function updateMainStatusDom(");
  const updateEnd = appSource.indexOf("function updateFloatingStatusDom", updateStart);
  const updateSource = appSource.slice(updateStart, updateEnd);

  assert.match(appSource, /function scopedModuleMarkup\(/);
  assert.match(appSource, /function renderDashboardModule\(/);
  assert.match(refreshSource, /Each loader already patched its own module/);
  assert.doesNotMatch(refreshSource, /updateMainStatusDom\(\)/);
  assert.doesNotMatch(refreshSource, /updateFloatingStatusDom\(\)/);
  assert.match(updateSource, /scopedModuleMarkup\(requested\)/);
  assert.match(updateSource, /if \(!markup\) \{\s*updateModuleHealthDom\(requested\);/);
});

test("main renderer avoids rebuilding mail HTML and caches dashboard snapshots on a delay", () => {
  const appSource = fs.readFileSync(path.join(__dirname, "app.js"), "utf8");
  const effects = fs.readFileSync(path.join(__dirname, "weatherEffects.js"), "utf8");
  const styles = readStyles();
  const mailStart = appSource.indexOf("function mailPreviewFrameKey");
  const mailEnd = appSource.indexOf("function closeMailDetail", mailStart);
  const mailSource = appSource.slice(mailStart, mailEnd);
  const cacheStart = appSource.indexOf("function persistDashboardCache");
  const cacheEnd = appSource.indexOf("let healthSyncStatus", cacheStart);
  const cacheSource = appSource.slice(cacheStart, cacheEnd);

  assert.match(mailSource, /data-mail-frame=/);
  assert.doesNotMatch(mailSource, /srcdoc="\$\{escapeHtml\(mailIframeDocument/);
  assert.match(mailSource, /function bindMailPreviewFrame/);
  assert.match(appSource, /shouldPreserveMailFrameState/);
  assert.match(appSource, /GITHUB_CONTRIBUTION_CACHE_LIMIT = 16/);
  assert.match(appSource, /contributionMonths\.slice\(-12\)/);
  assert.match(cacheSource, /DASHBOARD_CACHE_PERSIST_MS/);
  assert.match(cacheSource, /setTimeout/);
  assert.match(effects, /MAX_CANVAS_WIDTH = 720/);
  assert.match(effects, /MAX_PARTICLES = 64/);
  assert.match(effects, /document\?\.hidden/);
  assert.match(effects, /hasFocus\(\)/);
  assert.match(effects, /activeElementIsEditable/);
  assert.match(effects, /sceneNeedsAnimation/);
  assert.match(effects, /weather-effects-paused/);
  assert.match(effects, /canvas\.width = 1/);
  assert.match(styles, /weather-effects-paused/);
  assert.doesNotMatch(styles, /will-change:\s*transform/);
});

test("renderer CSP allows only the intended external image capability", () => {
  const html = fs.readFileSync(path.join(__dirname, "index.html"), "utf8");
  assert.match(html, /img-src[^;]*https:/);
});

test("renderer loads tauri-bridge.js before bootstrap.mjs and permits Tauri IPC in CSP", () => {
  const html = fs.readFileSync(path.join(__dirname, "index.html"), "utf8");
  const appSource = readSource("app.js");
  const bridgeIndex = html.indexOf('<script src="./tauri-bridge.js"></script>');
  const bootstrapIndex = html.indexOf('<script type="module" src="./bootstrap.mjs"></script>');
  assert.ok(bridgeIndex >= 0 && bootstrapIndex > bridgeIndex, "tauri-bridge.js must load before bootstrap.mjs");

  const cspMatch = html.match(/http-equiv="Content-Security-Policy"\s+content="([^"]+)"/i);
  assert.ok(cspMatch, "CSP meta tag must exist");
  const csp = cspMatch[1];
  const directives = csp.split(";").map((part) => part.trim()).filter(Boolean);
  const connectSrc = directives.find((part) => part.startsWith("connect-src "));
  assert.ok(connectSrc, "CSP must declare connect-src");
  for (const allowed of ["'self'", "ipc:", "http://ipc.localhost", "https://ipc.localhost", "tauri:"]) {
    assert.ok(connectSrc.includes(allowed), `connect-src must allow ${allowed}`);
  }
  assert.equal(connectSrc.includes("127.0.0.1:8765"), false, "connect-src must not permit direct 127.0.0.1:8765 access");
  for (const hardening of ["object-src 'none'", "base-uri 'none'", "form-action 'none'"]) {
    assert.ok(directives.includes(hardening), `CSP must include ${hardening}`);
  }
  const scriptSrc = directives.find((part) => part.startsWith("script-src "));
  assert.equal(scriptSrc, "script-src 'self'");
  assert.doesNotMatch(csp, /unsafe-inline|unsafe-eval/);
  assert.doesNotMatch(appSource, /refreshLocalJson|http:\/\/127\.0\.0\.1:8765/);
});

test("tauri-bridge exposes exact 70 window.winplate members and registers all 61 commands in src-tauri", () => {
  const { COMMAND_MAP } = require("./tauri-bridge");
  const bridge = loadTauriBridgeFromScript();
  const libSource = readSource("..", "..", "src-tauri", "src", "lib.rs");

  assert.deepEqual(Object.keys(bridge).sort(), [...EXPECTED_WINPLATE_MEMBERS].sort());
  assert.equal(Object.keys(bridge).length, 70);
  assert.equal(bridge.platform, "win32");
  assert.equal(bridge.runtime, "tauri");
  assert.equal(bridge.ipcRenderer, undefined);
  assert.equal(bridge.require, undefined);
  assert.equal(bridge.__TAURI__, undefined);

  const handlerBlock = sourceSection(libSource, "tauri::generate_handler![", "]);");
  const registered = new Set(
    Array.from(handlerBlock.matchAll(/commands::([a-z0-9_]+)/g), (match) => match[1])
  );
  const mappedCommands = Object.values(COMMAND_MAP).map((spec) => spec.command);
  assert.equal(mappedCommands.length, 61);
  for (const commandName of mappedCommands) {
    assert.equal(registered.has(commandName), true, `src-tauri must register ${commandName}`);
  }
});

test("src-tauri enforces window-label isolation, URL validation, secret masking, and navigation policies", () => {
  const commandsSource = readSource("..", "..", "src-tauri", "src", "commands.rs");
  const windowsSource = readSource("..", "..", "src-tauri", "src", "windows.rs");
  const stateSource = readSource("..", "..", "src-tauri", "src", "state.rs");

  const mainWindowGuarded = [
    "settings_save",
    "appearance_save_settings",
    "github_open_profile",
    "github_get_contributions",
    "health_sync_publish_desktop_status",
    "weather_set_location",
    "weather_set_manual_location",
    "weather_get_settings",
    "weather_save_settings",
    "weather_refresh_official_usage",
    "mail_get_outline",
    "mail_save_settings",
    "mail_refresh",
    "mail_get_message",
    "email_read_message",
    "mail_mark_all_read",
    "mail_mark_unread",
    "notifications_get_detail",
    "notifications_mark_read",
    "notifications_mark_read_many",
    "notifications_mark_all_read",
    "notifications_clear",
    "notifications_clear_read",
    "notifications_push_test",
    "deepseek_get_settings",
    "deepseek_save_settings",
    "window_set_theme",
    "window_minimize",
    "window_toggle_maximize",
    "window_close"
  ];
  for (const fnName of mainWindowGuarded) {
    const start = commandsSource.indexOf(`fn ${fnName}(`);
    assert.ok(start >= 0, `missing command ${fnName}`);
    const body = commandsSource.slice(start, commandsSource.indexOf("\n}", start));
    assert.match(body, /authorize_main_window\(window\.label\(\)\)\?/, `${fnName} must require main window sender`);
  }

  for (const fnName of [
    "floating_set_pinned",
    "floating_pin_interactive",
    "floating_restore_capsule",
    "tooltip_show",
    "tooltip_hide"
  ]) {
    const start = commandsSource.indexOf(`fn ${fnName}(`);
    assert.ok(start >= 0, `missing floating command ${fnName}`);
    const body = commandsSource.slice(start, commandsSource.indexOf("\n}", start));
    assert.match(body, /authorize_floating_window\(window\.label\(\)\)\?/, `${fnName} must require floating window sender`);
  }

  const deepseekUsageStart = commandsSource.indexOf("fn deepseek_usage(");
  assert.match(
    commandsSource.slice(deepseekUsageStart, commandsSource.indexOf("\n}", deepseekUsageStart)),
    /authorize_usage_window\(window\.label\(\)\)\?/
  );

  assert.match(commandsSource, /let include_pairing_token = window\.label\(\) == MAIN_WINDOW_LABEL;/);
  assert.match(commandsSource, /if !include_pairing_token \{\s*status\.connection_urls\.clear\(\);\s*\}/);
  assert.match(commandsSource, /validate_github_profile_url\(/);
  assert.doesNotMatch(commandsSource, /write_hkcu_environment_var\("GITHUB_TOKEN"|write_hkcu_environment_var\("QQ_MAIL_AUTH_CODE"/);
  assert.match(stateSource, /has_github_token/);

  assert.equal((windowsSource.match(/\.on_new_window\(\|_url, _features\| NewWindowResponse::Deny\)/g) || []).length, 3);
  assert.equal((windowsSource.match(/\.on_navigation\(is_allowed_app_navigation\)/g) || []).length, 3);
  assert.match(windowsSource, /pub const TOOLTIP_IDLE_DESTROY_MS: u64 = 15_000;/);
  assert.match(windowsSource, /const FLOATING_TOPMOST_WATCHDOG_MS: u64 = 5_000;/);
  assert.doesNotMatch(windowsSource, /screen-saver/);
});

test("renderer routes manual mail refresh through window.winplate and wires Tauri drag regions safely", () => {
  const { JSDOM } = require("jsdom");
  const appSource = readSource("app.js");
  const styles = readStyles();

  const mailRefreshSection = sourceSection(appSource, "function bindMailControls()", "async function openMailDetail");
  assert.match(mailRefreshSection, /window\.winplate\?\.refreshMailOutline/);
  assert.match(mailRefreshSection, /await window\.winplate\.refreshMailOutline\(\)/);

  assert.doesNotMatch(appSource, /data-tauri-drag-region/);
  assert.match(appSource, /<header class="app-titlebar">/);
  assert.match(appSource, /<div class="titlebar-drag-region" aria-hidden="true"><\/div>/);
  assert.match(appSource, /<div class="titlebar-weather no-drag" id="titlebar-weather">/);
  assert.match(appSource, /<div class="titlebar-clock no-drag">/);
  assert.match(appSource, /<div class="window-controls no-drag">/);
  assert.match(styles, /\.titlebar-drag-region\s*\{[^}]*height:\s*100%/);
  assert.match(styles, /\[data-drag-region\]\s*\{[^}]*touch-action:\s*none/);

  const dragSection = sourceSection(appSource, "const TAURI_DRAG_EXCLUDED_SELECTOR", "function bindFloatingPinControls");
  const dom = new JSDOM(`<!doctype html><body>
    <header class="app-titlebar">
      <div class="titlebar-brand"><img src="icon.png" alt=""></div>
      <div class="titlebar-drag-region"></div>
      <div class="titlebar-weather no-drag"><span id="weather-temp">21</span></div>
      <div class="titlebar-clock no-drag"><span id="clock-time">12:00</span></div>
      <div class="window-controls no-drag"><button id="win-close" type="button">x</button></div>
    </header>
    <main class="floating-shell" id="floating-shell" data-drag-region>
      <section class="status-capsule" data-drag-region>
        <div class="module no-drag" id="mod"><span id="mod-label">GitHub</span></div>
        <button id="pin-button" type="button">pin</button>
      </section>
    </main>
  </body>`);

  let dragStarts = 0;
  const ctx = {
    window: {
      __TAURI__: {
        window: {
          getCurrentWindow: () => ({
            startDragging: () => {
              dragStarts += 1;
              return Promise.resolve();
            }
          })
        }
      }
    },
    document: dom.window.document,
    Element: dom.window.Element,
    WeakSet,
    Promise,
    Math,
    Number,
    Boolean,
    floatingDocked: false,
    floatingPinned: false
  };
  vm.runInNewContext(`${dragSection}
    this.bindTauriDragRegion = bindTauriDragRegion;
    this.syncFloatingDragRegion = syncFloatingDragRegion;`, ctx);

  const titlebar = dom.window.document.querySelector(".app-titlebar");
  const dragRegion = dom.window.document.querySelector(".titlebar-drag-region");
  const weatherTemp = dom.window.document.querySelector("#weather-temp");
  const clockTime = dom.window.document.querySelector("#clock-time");
  const closeButton = dom.window.document.querySelector("#win-close");
  const shell = dom.window.document.querySelector("#floating-shell");
  const capsule = dom.window.document.querySelector(".status-capsule");
  const moduleLabel = dom.window.document.querySelector("#mod-label");
  const pinButton = dom.window.document.querySelector("#pin-button");

  ctx.bindTauriDragRegion(dragRegion);
  ctx.bindTauriDragRegion(titlebar);
  ctx.bindTauriDragRegion(shell, { canDrag: () => !ctx.floatingDocked && !ctx.floatingPinned });

  const mouseEvent = (type, { button = 0, detail = 1, clientX = 0, clientY = 0, buttons } = {}) => (
    new dom.window.MouseEvent(type, {
      bubbles: true,
      cancelable: true,
      button,
      detail,
      clientX,
      clientY,
      buttons
    })
  );

  const dragGesture = (target, { button = 0, detail = 1, dx = 8, dy = 0 } = {}) => {
    target.dispatchEvent(mouseEvent("mousedown", { button, detail, clientX: 10, clientY: 10, buttons: 1 }));
    dom.window.document.dispatchEvent(mouseEvent("mousemove", { button, clientX: 10 + dx, clientY: 10 + dy, buttons: 1 }));
    dom.window.document.dispatchEvent(mouseEvent("mouseup", { button, detail, clientX: 10 + dx, clientY: 10 + dy, buttons: 0 }));
  };

  // Single click / sub-threshold jitter must not trigger dragging.
  dragGesture(dragRegion, { dx: 2, dy: 2 });
  assert.equal(dragStarts, 0, "sub-threshold pointer movement must preserve clicks and dblclicks");

  // Double-click must not trigger dragging even with movement.
  dragGesture(dragRegion, { detail: 2, dx: 12, dy: 0 });
  assert.equal(dragStarts, 0, "double-click mousedown (detail !== 1) must not drag");

  // Dragging across threshold invokes startDragging once (no double fire across parent titlebar).
  dragGesture(dragRegion, { dx: 5, dy: 0 });
  assert.equal(dragStarts, 1, "dragging on titlebar drag region invokes startDragging once (no double fire)");
  dragGesture(titlebar, { dx: 0, dy: 6 });
  assert.equal(dragStarts, 2);

  dragGesture(dragRegion, { button: 2, dx: 10 });
  assert.equal(dragStarts, 2, "secondary mouse button must not drag");
  dragGesture(weatherTemp, { dx: 10 });
  assert.equal(dragStarts, 2, ".titlebar-weather.no-drag must not drag");
  dragGesture(clockTime, { dx: 10 });
  assert.equal(dragStarts, 2, ".titlebar-clock.no-drag must not drag");
  dragGesture(closeButton, { dx: 10 });
  assert.equal(dragStarts, 2, "buttons inside window-controls must not drag");

  dragGesture(capsule, { dx: 6 });
  assert.equal(dragStarts, 3);
  dragGesture(moduleLabel, { dx: 10 });
  assert.equal(dragStarts, 3, ".no-drag descendant must not drag");
  dragGesture(pinButton, { dx: 10 });
  assert.equal(dragStarts, 3, "pin button must not drag");

  ctx.floatingPinned = true;
  ctx.syncFloatingDragRegion();
  assert.equal(shell.hasAttribute("data-drag-region"), false);
  assert.equal(capsule.hasAttribute("data-drag-region"), false);
  assert.equal(shell.hasAttribute("data-tauri-drag-region"), false);
  dragGesture(capsule, { dx: 10 });
  assert.equal(dragStarts, 3, "pinned floating shell must not drag");

  ctx.floatingPinned = false;
  ctx.floatingDocked = true;
  ctx.syncFloatingDragRegion();
  assert.equal(shell.hasAttribute("data-drag-region"), false);
  dragGesture(capsule, { dx: 10 });
  assert.equal(dragStarts, 3, "docked floating shell must not drag");

  ctx.floatingDocked = false;
  ctx.syncFloatingDragRegion();
  assert.equal(shell.hasAttribute("data-drag-region"), true);
  assert.equal(capsule.hasAttribute("data-drag-region"), true);
  dragGesture(capsule, { dx: 6 });
  assert.equal(dragStarts, 4);
});

test("floating and tooltip views isolate privileged commands and listeners while flushing ready signal", async () => {
  const appSource = readSource("app.js");
  const invokeCalls = [];
  const createContext = (viewName) => {
    const storage = new Map([["winplate-theme", "dark"]]);
    const context = {
      view: viewName,
      localStorage: {
        getItem: (key) => storage.get(key) ?? null,
        removeItem: (key) => storage.delete(key)
      },
      window: {
        winplate: {
          getAppearanceSettings: async () => {
            invokeCalls.push(`${viewName}:appearance_get_settings`);
            return { theme: "light", accent: "blue", opacity: 0.9, density: "compact" };
          },
          getSettings: async () => {
            invokeCalls.push(`${viewName}:settings_get`);
            return {
              appearance: { theme: "dark", accent: "green", opacity: 0.94, density: "comfortable" },
              modules: { refreshSeconds: { mail: 30 } }
            };
          },
          saveAppearanceSettings: async () => {
            invokeCalls.push(`${viewName}:appearance_save_settings`);
          },
          publishDesktopStatus: async () => {
            invokeCalls.push(`${viewName}:health_sync_publish_desktop_status`);
          },
          setWindowTheme: async () => {
            invokeCalls.push(`${viewName}:window_set_theme`);
          },
          getMailSettings: async () => {
            invokeCalls.push(`${viewName}:mail_get_settings`);
            return { configured: true };
          },
          getMailOutline: async () => {
            invokeCalls.push(`${viewName}:mail_get_outline`);
            return { items: [] };
          },
          refreshMailOutline: async () => {
            invokeCalls.push(`${viewName}:mail_refresh`);
            return { items: [] };
          },
          getMailUnreadCount: async () => {
            invokeCalls.push(`${viewName}:mail_get_unread_count`);
            return { unreadCount: 7, availability: "live" };
          }
        }
      },
      THEME_STORAGE_KEY: "winplate-theme",
      ACCENT_COLORS: { green: "#10a37f", blue: "#2563eb" },
      DEFAULT_MAIL_AUTO_REFRESH_SECONDS: 30,
      themePreference: "system",
      accentPreference: "green",
      mailAutoRefreshSeconds: 30,
      appSettings: {
        appearance: { theme: "system", accent: "green", opacity: 0.94, density: "comfortable" },
        modules: { refreshSeconds: { mail: 30 } }
      },
      mailSettings: {},
      mailOutline: { availability: "loading", items: [] },
      desktopStatusPublishTimer: null,
      normalizeMailAutoRefreshSeconds: (v) => Number(v) || 30,
      buildDesktopStatusSnapshot: () => ({ schemaVersion: 1 }),
      applyMainTheme: () => {},
      updateCurrentViewDom: () => {},
      hydrateNotifications: async () => {},
      setTimeout,
      clearTimeout,
      console,
      Promise,
      Number,
      Math,
      Boolean,
      Array
    };
    vm.runInNewContext([
      sourceSection(appSource, "function scheduleDesktopStatusPublish()", "function normalizeGithub("),
      sourceSection(appSource, "async function hydrateAppearanceSettings()", "function themeSelector()"),
      sourceSection(appSource, "function dockedUnreadMailCount(", "function renderDockedFloating()"),
      sourceSection(appSource, "async function hydrateMail(", "function changeGithubContributionMonth("),
      sourceSection(appSource, "async function refreshMailData(", "async function refreshNotificationData(")
    ].join("\n"), context);
    return context;
  };

  const tooltipCtx = createContext("tooltip");
  await tooltipCtx.hydrateAppearanceSettings();
  tooltipCtx.scheduleDesktopStatusPublish();
  await tooltipCtx.hydrateMail({ force: true });
  await tooltipCtx.refreshMailData({ force: true });
  await new Promise((resolve) => setTimeout(resolve, 170));
  assert.deepEqual(invokeCalls, ["tooltip:appearance_get_settings"]);

  invokeCalls.length = 0;
  const floatingCtx = createContext("floating");
  floatingCtx.scheduleDesktopStatusPublish();
  await floatingCtx.hydrateMail({ force: true });
  await floatingCtx.refreshMailData({ force: true });
  await new Promise((resolve) => setTimeout(resolve, 170));
  assert.deepEqual(invokeCalls, ["floating:mail_get_unread_count"]);
  assert.equal(floatingCtx.dockedUnreadMailCount(), 7);

  const startupTail = appSource.slice(appSource.indexOf('Promise.all([hydrateAppearanceSettings(), hydrateQWeatherUsage()])'));
  const mainListenerBlock = sourceSection(startupTail, 'if (view === "main") {', 'if (["main", "floating", "tooltip"].includes(view))');
  assert.match(mainListenerBlock, /window\.winplate\?\.onNavigate\?\./);
  assert.match(mainListenerBlock, /window\.winplate\?\.onMaximizedChange\?\./);
  assert.match(startupTail, /window\.winplate\?\.notifyWindowReady\?\./);
});
