const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const test = require('node:test');

const repositoryRoot = path.resolve(__dirname, '..');

const requiredBoundaries = [
  'apps/Windows',
  'apps/macOS',
  'apps/macOS/WinPlate',
  'apps/iOS',
  'apps/watchOS',
  'packages/core',
  'packages/shared-types',
  'packages/icons',
  'backend/local-api',
];

const expectedWorkspaces = [
  'apps/Windows',
  'packages/core',
  'packages/shared-types',
  'packages/icons',
];

const expectedWorkspaceNames = new Map([
  ['apps/Windows', '@winplate/windows'],
  ['packages/core', '@winplate/core'],
  ['packages/shared-types', '@winplate/shared-types'],
  ['packages/icons', '@winplate/icons'],
]);

const architectureDocs = [
  'docs/architecture.md',
  'docs/notification-center.md',
  'docs/platform-roadmap.md',
];

function readManifest(relativePath) {
  return JSON.parse(
    fs.readFileSync(path.join(repositoryRoot, relativePath, 'package.json'), 'utf8'),
  );
}

test('root declares the exact application and package workspaces', () => {
  const rootManifest = readManifest('.');

  assert.equal(rootManifest.private, true);
  assert.deepEqual(rootManifest.workspaces, expectedWorkspaces);
});

test('every workspace has a private uniquely named manifest', () => {
  const names = [];

  for (const [workspace, expectedName] of expectedWorkspaceNames) {
    const manifest = readManifest(workspace);
    assert.equal(manifest.private, true, `${workspace} must be private`);
    assert.equal(manifest.name, expectedName, `${workspace} has the wrong package name`);
    names.push(manifest.name);
  }

  assert.equal(new Set(names).size, expectedWorkspaceNames.size);
});

test('multi-platform workspace boundaries exist', () => {
  for (const boundary of requiredBoundaries) {
    assert.equal(
      fs.existsSync(path.join(repositoryRoot, boundary)),
      true,
      `missing workspace boundary: ${boundary}`,
    );
  }
});

test('Windows Tauri source and assets live inside their application workspace', () => {
  assert.equal(fs.existsSync(path.join(repositoryRoot, 'Cargo.toml')), true);
  assert.equal(fs.existsSync(path.join(repositoryRoot, 'apps/Windows/src-tauri/src/main.rs')), true);
  assert.equal(fs.existsSync(path.join(repositoryRoot, 'apps/Windows/src-tauri/src/lib.rs')), true);
  assert.equal(fs.existsSync(path.join(repositoryRoot, 'apps/Windows/src-tauri/tauri.conf.json')), true);
  assert.equal(fs.existsSync(path.join(repositoryRoot, 'apps/Windows/src/renderer/tauri-bridge.js')), true);
  assert.equal(fs.existsSync(path.join(repositoryRoot, 'apps/Windows/src/main')), false);
  assert.equal(fs.existsSync(path.join(repositoryRoot, 'apps/Windows/src/preload')), false);
  assert.equal(fs.existsSync(path.join(repositoryRoot, 'apps/Windows/assets/icon.ico')), true);
  assert.equal(fs.existsSync(path.join(repositoryRoot, 'apps/Windows/assets/qweather-icons/icons')), true);
  assert.equal(fs.existsSync(path.join(repositoryRoot, 'apps/Windows/assets/weather-scenes')), true);
});

test('platform clients cannot import each other', () => {
  const windowsRoot = path.join(repositoryRoot, 'apps/Windows');
  const skippedDirs = new Set(['node_modules', '.build', 'dist', 'target', 'gen']);
  const sourceFiles = [];
  const collect = (directory) => {
    for (const entry of fs.readdirSync(directory, { withFileTypes: true })) {
      const target = path.join(directory, entry.name);
      if (entry.isDirectory()) {
        if (!skippedDirs.has(entry.name)) collect(target);
      } else if (/\.(?:js|mjs|json|css|html|rs|toml|ps1)$/.test(entry.name) && !entry.name.endsWith(".test.js")) {
        sourceFiles.push(target);
      }
    }
  };

  collect(windowsRoot);
  for (const file of sourceFiles) {
    const content = fs.readFileSync(file, 'utf8');
    assert.doesNotMatch(content, /macos\/|electron-menubar|createMacMenuBar|platform-darwin|["']darwin["']/);
  }
  assert.equal(fs.existsSync(path.join(repositoryRoot, 'apps/macOS/electron-menubar')), false);
});

test('README links every required architecture document', () => {
  const readme = fs.readFileSync(path.join(repositoryRoot, 'README.md'), 'utf8');
  for (const document of architectureDocs) {
    assert.equal(fs.existsSync(path.join(repositoryRoot, document)), true, `missing ${document}`);
    assert.match(readme, new RegExp(document.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')));
  }
});
