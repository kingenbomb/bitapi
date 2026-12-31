'use strict';

const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const { execFileSync } = require('node:child_process');
const verifyAssets = require('./support/assets.cjs');
const verifyPlaza = require('./support/plaza.cjs');
const root = path.resolve(__dirname, '..');
const git = (...args) => execFileSync('git', args, { cwd: root, encoding: 'utf8' }).split('\0').filter(Boolean);
const read = name => fs.readFileSync(path.join(root, name), 'utf8');

test('public pages, lazy modules and their assets ship together', () => {
  const tracked = new Set(git('ls-files', '-z'));
  verifyAssets(root, tracked);
});

test('plaza combines channel filters with other facets without duplicating models', () => verifyPlaza(root));

test('homepage routing controls share the SDK picker and each have a signal path', () => {
  const home = read('home.html');
  assert.match(home, /src="\/static\/landing\.js\?v=2"[\s\S]+src="\/static\/ui\/home\.js"/);
  assert.equal((home.match(/id="guide-model"/g) || []).length, 1);
  const nodes = [...home.matchAll(/data-model="(\w+)"/g)];
  assert.ok(nodes.length);
  for (const [, key] of nodes) {
    assert.ok(home.includes('id="' + key + '-wire"'), key);
    assert.ok(home.includes('href="#' + key + '-wire"'), key);
  }
});

test('deployment and CI use the Rust service', () => {
  const image = read('Dockerfile');
  const service = read('deploy/bit-api.service');
  const compose = read('docker-compose.yml');
  const ci = read('.github/workflows/assurance.yml');
  assert.match(compose, /^    logging:\s+driver: json-file\s+options:\s+max-size: "10m"\s+max-file: "3"$/m);
  assert.match(service, /^LogRateLimitIntervalSec=30s$/m);
  assert.match(service, /^LogRateLimitBurst=1000$/m);
  assert.match(image, /cargo build --release --locked/);
  assert.match(image, /ENTRYPOINT \["\/usr\/local\/bin\/bit-api"\]/);
  assert.match(service, /^ExecStart=\/opt\/bit-api\/target\/release\/bit-api\s*$/m);
  assert.match(ci, /cargo test --locked/);
  assert.match(ci, /node --test tests\/\*\.cjs/);
  const legacy = git('ls-files', '-z', '--', '*.py', 'requirements*.txt').filter(f => fs.existsSync(path.join(root, f)));
  assert.deepEqual(legacy, []);
});
