#!/usr/bin/env node

import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const SCRIPT_PATH = fileURLToPath(import.meta.url);
const DEFAULT_WINDOWS_ROOT = path.resolve(path.dirname(SCRIPT_PATH), "..");

function copyTree(sourceDir, destinationDir, { excludeTests = false } = {}) {
  if (!fs.existsSync(sourceDir)) {
    throw new Error(`Missing source directory: ${sourceDir}`);
  }
  fs.mkdirSync(destinationDir, { recursive: true });

  let copiedFiles = 0;
  for (const entry of fs.readdirSync(sourceDir, { withFileTypes: true })) {
    const sourcePath = path.join(sourceDir, entry.name);
    const destinationPath = path.join(destinationDir, entry.name);

    if (entry.isDirectory()) {
      copiedFiles += copyTree(sourcePath, destinationPath, { excludeTests });
    } else if (entry.isFile()) {
      if (excludeTests && entry.name.endsWith(".test.js")) {
        continue;
      }
      fs.copyFileSync(sourcePath, destinationPath);
      copiedFiles += 1;
    }
  }
  return copiedFiles;
}

export function buildWeb(windowsRoot = DEFAULT_WINDOWS_ROOT) {
  const webRoot = path.join(windowsRoot, ".build", "web");
  fs.rmSync(webRoot, { recursive: true, force: true });
  fs.mkdirSync(webRoot, { recursive: true });

  let fileCount = 0;
  fileCount += copyTree(
    path.join(windowsRoot, "src", "renderer"),
    path.join(webRoot, "src", "renderer"),
    { excludeTests: true }
  );
  fileCount += copyTree(
    path.join(windowsRoot, "src", "shared"),
    path.join(webRoot, "src", "shared"),
    { excludeTests: true }
  );
  fileCount += copyTree(
    path.join(windowsRoot, "assets"),
    path.join(webRoot, "assets"),
    { excludeTests: false }
  );

  const requiredPaths = [
    path.join("src", "renderer", "index.html"),
    path.join("src", "renderer", "tauri-bridge.js"),
    path.join("src", "renderer", "bootstrap.mjs"),
    path.join("src", "renderer", "app.js"),
    path.join("assets", "icon.ico"),
    path.join("assets", "qweather-icons", "icons"),
    path.join("assets", "weather-scenes")
  ];
  for (const relativePath of requiredPaths) {
    const targetPath = path.join(webRoot, relativePath);
    if (!fs.existsSync(targetPath)) {
      throw new Error(`Expected staged web asset is missing: ${targetPath}`);
    }
  }

  return { webRoot, fileCount };
}

if (process.argv[1] && path.resolve(process.argv[1]) === path.resolve(SCRIPT_PATH)) {
  const { webRoot, fileCount } = buildWeb();
  console.log(`Built WinPlate web assets at ${webRoot} (${fileCount} files)`);
}
