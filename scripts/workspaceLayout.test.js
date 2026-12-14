const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const test = require('node:test');

const repositoryRoot = path.resolve(__dirname, '..');

const requiredBoundaries = [
  'apps/Windows',
  'apps/Windows/src/main/main.js',
  'apps/Windows/assets/icon.ico',
  'apps/macOS',
  'apps/macOS/WinPlate',
  'apps/iOS',
  'apps/watchOS',
  'packages/core',
  'packages/shared-types',
  'packages/icons',
  'backend/local-api',
];

const expectedWorkspaceNames = new Map([
  ['apps/Windows', '@winplate/windows-electron'],
  ['packages/core', '@winplate/core'],
  ['packages/shared-types', '@winplate/shared-types'],
  ['packages/icons', '@winplate/icons'],
]);

function readManifest(relativePath) {
  return JSON.parse(
    fs.readFileSync(path.join(repositoryRoot, relativePath, 'package.json'), 'utf8'),
  );
}

test('root declares the exact application and package workspaces', () => {
  const rootManifest = readManifest('.');

  assert.equal(rootManifest.private, true);
  assert.deepEqual(rootManifest.workspaces, [...expectedWorkspaceNames.keys()]);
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

test('platform clients cannot import each other', () => {
  const windowsRoot = path.join(repositoryRoot, 'apps/Windows');
  const sourceFiles = [];
  const collect = (directory) => {
    for (const entry of fs.readdirSync(directory, { withFileTypes: true })) {
      const target = path.join(directory, entry.name);
      if (entry.isDirectory() && !['node_modules', 'dist', 'build', 'test-support'].includes(entry.name)) collect(target);
      else if (/\.(?:js|mjs|cjs|json|css|html)$/.test(entry.name) && !entry.name.endsWith(".test.js")) {
        sourceFiles.push(target);
      }
    }
  };

  collect(windowsRoot);
  for (const file of sourceFiles) {
    const content = fs.readFileSync(file, 'utf8');
    assert.doesNotMatch(content, /macos\/|electron-menubar|createMacMenuBar|platform-darwin|menubar:update-temperature|menubar:hide|appPreferences|["']darwin["']/);
  }
  assert.equal(fs.existsSync(path.join(repositoryRoot, 'apps/macOS/electron-menubar')), false);
});
