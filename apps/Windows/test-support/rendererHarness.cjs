const fs = require("node:fs");
const path = require("node:path");
const vm = require("node:vm");
const { JSDOM } = require("jsdom");

const read = file => fs.readFileSync(path.resolve(__dirname, "../src/renderer", file), "utf8");
const html = read("index.html");
// Load the same browser scripts as index.html. Leave polling and IPC subscriptions
// to the desktop app so tests can inject deterministic snapshots.
const app = read("app.js");
const startup = app.lastIndexOf("\nrestoreDashboardCache();");
if (startup < 0) throw new Error("Cannot isolate renderer startup");

exports.rendererPage = async function rendererPage(t, view = "main") {
  const { createRendererModule } = await import("../src/renderer/modules/contract.mjs");
  const dom = new JSDOM(html, { url: "https://winplate.invalid/?view=" + view, runScripts: "outside-only", pretendToBeVisual: true });
  const { window } = dom;
  t.after(() => window.close());
  window.HTMLElement.prototype.scrollTo = () => {};
  window.matchMedia = () => ({ matches: false, addEventListener() {} });
  window.winplate = { platform: "win32", setWindowTheme() {} };
  const run = code => vm.runInContext(code, dom.getInternalVMContext());
  for (const script of window.document.querySelectorAll("script[src]:not([type=module])")) {
    if (script.src.endsWith("/mockStatus.js")) run(read(script.getAttribute("src")));
    else run(`(() => { ${read(script.getAttribute("src"))}\n })()`);
  }
  window.WinPlateRendererModules = window.WinPlateModuleRegistry.MODULES.map(createRendererModule);
  run(app.slice(0, startup));
  const root = window.document.querySelector("#app");
  return { run, window, root, status: run("statusData") };
};
