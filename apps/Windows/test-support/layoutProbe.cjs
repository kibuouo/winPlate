const { app, BrowserWindow } = require("electron");
const path = require("node:path");
const { getMainWindowOptions } = require("../src/main/windowPolicy");

const file = process.argv[2];
app.setPath("userData", path.dirname(file));
app.disableHardwareAcceleration();

function measure() {
  const check = (condition, message) => { if (!condition) throw Error(message); };
  const controls = document.querySelectorAll("#weather-settings-form label input, #weather-settings-form label textarea");
  check(controls.length > 0, "weather controls missing");
  for (const field of controls) {
    const label = field.closest("label");
    const rect = field.getBoundingClientRect();
    check(rect.width > 0 && rect.right <= innerWidth + 1 && label.scrollWidth <= label.clientWidth + 1,
      "weather field overflow: " + [field.id,rect.x, rect.width,innerWidth,label.scrollWidth,label.clientWidth,field.closest("section")?.id]);
  }
  const row = document.querySelector(".notification-timeline-title");
  const title = row.querySelector("strong");
  check(title.clientWidth > 0 && title.scrollWidth > title.clientWidth && getComputedStyle(title).textOverflow === "ellipsis",
    "long titles should truncate");
  let edge = title.getBoundingClientRect().right;
  const badges = row.querySelectorAll(".notification-update-count");
  const dot = row.closest("button").querySelector(".unread-badge");
  check(badges.length === 1 && dot?.clientWidth > 0, "missing notification badges");
  const inbox = row.closest(".notification-timeline");
  check(inbox.scrollWidth <= inbox.clientWidth + 1, "notification list overflow");
  for (const badge of badges) {
    const rect = badge.getBoundingClientRect();
    check(rect.left >= edge && rect.right <= row.getBoundingClientRect().right + 1 && rect.width > 0,
      "status badge is obscured");
    edge = rect.right;
  }
  for (const part of document.querySelectorAll(".notification-inline-summary-body, .notification-inline-summary-body p")) {
    check(part.clientHeight > 40 && part.scrollHeight <= part.clientHeight + 1 && part.scrollWidth <= part.clientWidth + 1,
      "expanded notification clipped: " + part.className);
  }
}

app.whenReady().then(async () => {
  const { width, height, minWidth } = getMainWindowOptions({});
  for (const size of [width, minWidth]) {
    const win = new BrowserWindow({ show: false, useContentSize: true, width: size, height,
      webPreferences: { sandbox: true, contextIsolation: true, nodeIntegration: false } });
    await win.loadFile(file);
    const error = await win.webContents.executeJavaScript(
      `(() => { try { (${measure.toString()})(); } catch (err) { return err.message; } })()`
    );
    if (error) throw Error(`${size}px: ${error}`);
    win.destroy();
  }
  app.exit(0);
}).catch(error => { console.error(error); app.exit(1); });
