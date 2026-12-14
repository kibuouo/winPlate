const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const test = require('node:test');

const repositoryRoot = path.resolve(__dirname, '..');

const architectureDocs = [
  'docs/architecture.md',
  'docs/notification-center.md',
  'docs/platform-roadmap.md',
];

test('README links every required architecture document', () => {
  const readme = fs.readFileSync(path.join(repositoryRoot, 'README.md'), 'utf8');
  for (const document of architectureDocs) {
    assert.equal(fs.existsSync(path.join(repositoryRoot, document)), true, `missing ${document}`);
    assert.match(readme, new RegExp(document.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')));
  }
});
