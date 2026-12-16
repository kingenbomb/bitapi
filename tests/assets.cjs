'use strict';

const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const { execFileSync } = require('node:child_process');
const vm = require('node:vm');
const root = path.resolve(__dirname, '..');
const git = (...args) => execFileSync('git', args, { cwd: root, encoding: 'utf8' }).split('\0').filter(Boolean);
const read = name => fs.readFileSync(path.join(root, name), 'utf8');

test('public pages, lazy modules and their assets ship together', () => {
  const tracked = new Set(git('ls-files', '-z'));
  const files = ['home.html', 'mcp.html', 'portal.html', 'portal-app.js',
    ...fs.readdirSync(path.join(root, 'static'), { recursive: true, withFileTypes: true })
      .filter(e => e.isFile())
      .map(e => path.relative(root, path.join(e.parentPath, e.name)).replaceAll('\\', '/'))];
  const check = file => {
    // The icon renderer appends the supplier name and extension at runtime.
    if (file.endsWith('/')) {
      assert.ok(files.some(f => f.startsWith(file)), 'empty asset directory: ' + file);
      return;
    }
    assert.ok(tracked.has(file), 'asset missing from Git: ' + file);
    assert.ok(fs.statSync(path.join(root, file)).isFile(), file);
  };
  for (const file of files) {
    check(file);
    if (!/\.(html|css|js)$/.test(file)) continue;
    const source = read(file);
    if (file.endsWith('.js')) new vm.Script(source, { filename: file });
    for (const [, asset] of source.matchAll(/["'(]\/(static\/[\w./@-]+|portal-app\.js)(?=[?#"')])/g)) {
      check(asset);
    }
    if (file.endsWith('.css')) {
      for (const [, asset] of source.matchAll(/url\(\s*["']?([^"')\s?#]+)/g)) {
        if (!/^(?:[a-z]+:|\/)/i.test(asset)) check(path.posix.join(path.posix.dirname(file), asset));
      }
    }
  }
  for (const file of tracked) if (file.startsWith('static/')) check(file);
  const modules = [...read('portal.html').matchAll(/<script data-module="([^"]+)"[^>]*>/g)];
  assert.ok(modules.length);
  const names = new Set(modules.map(([, name]) => name));
  assert.equal(names.size, modules.length);
  for (const [tag] of modules) {
    const deps = tag.match(/data-needs="([^"]+)"/)?.[1]?.split(/\s+/) || [];
    for (const dep of deps) assert.ok(names.has(dep), 'missing module ' + dep);
  }
});

test('deployment and CI use the Rust service', () => {
  const image = read('Dockerfile');
  const service = read('deploy/bit-api.service');
  const ci = read('.github/workflows/assurance.yml');
  assert.match(image, /cargo build --release --locked/);
  assert.match(image, /ENTRYPOINT \["\/usr\/local\/bin\/bit-api"\]/);
  assert.match(service, /^ExecStart=\/opt\/bit-api\/target\/release\/bit-api\s*$/m);
  assert.match(ci, /cargo test --locked/);
  assert.match(ci, /node --test tests\/\*\.cjs/);
  const legacy = git('ls-files', '-z', '--', '*.py', 'requirements*.txt').filter(f => fs.existsSync(path.join(root, f)));
  assert.deepEqual(legacy, []);
});
