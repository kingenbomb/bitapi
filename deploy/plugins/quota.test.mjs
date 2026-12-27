import assert from 'node:assert/strict';
import test from 'node:test';
import { configure } from './quota.mjs';

const dir = '/data/bitapi.db.magpie';
const profile = dir + '/profile';
const id = '41001';

function fixture(options = {}) {
  const writes = [];
  let tagged = false, capped = false;
  const io = {
    openSync: target => { assert.equal(target, '/data'); return 10; },
    closeSync: fd => assert.equal(fd, 10),
    readFileSync: file => ({
      '/proc/self/mountinfo': '8 1 8:0 / /data rw - xfs /dev/test rw,prjquota' + (options.extra ?? ''),
      '/etc/projects': options.project ?? '',
      '/etc/projid': options.projid ?? '',
    })[file],
    lstatSync: file => ({
      blocks: file === profile ? 8 : 0,
      nlink: options.nlink ?? 1,
      isDirectory: () => file === dir,
      isFile: () => file === profile,
      isSymbolicLink: () => file === dir + '/bin',
    }),
    realpathSync: file => file === dir ? dir : options.link ?? profile,
    readdirSync: () => ['profile', 'bin'],
  };
  const exec = (command, args, fd) => {
    if (command === 'flock') return assert.equal(fd, 10);
    if (command === 'xfs_info') return 'realtime =none extsz=4096';
    if (command === 'lsattr') {
      assert.deepEqual(args, ['-pd', dir, profile]);
      return args.slice(1).map(file => {
        const current = tagged ? id : file === profile ? options.other ?? 0 : 0;
        return `  ${current} --------${tagged && !options.noP ? 'P' : '-'}- ${file}`;
      }).join('\n');
    }
    assert.equal(command, 'xfs_quota');
    assert.deepEqual(args.slice(0, 6), ['-x', '-D', '/dev/null', '-P', '/dev/null', '-c']);
    assert.equal(args.at(-1), '/data');
    const cmd = args[6];
    if (cmd === 'state -p') return 'Project quota state on /data (/dev/test)\n  Accounting: ON\n  Enforcement: ' + (options.enforced ?? 'ON');
    if (cmd.startsWith('report ')) {
      if (cmd.endsWith('-L 0 -U 1')) return `#0 100 0 ${options.defaultLimit ?? 0} 00 [------]\n#1 0 0 0 00 [------]`;
      assert.ok(cmd.endsWith('-L 41001 -U 41001'));
      if (!tagged && !options.used && !options.hard) return '';
      const nodes = cmd.includes(' -i ');
      const used = options.used ?? (nodes ? 2 : 4);
      const hard = capped ? (nodes ? 262144 : 4194304) : options.hard ?? 0;
      return `#41001    ${used} 0 ${hard} 00 [------]`;
    }
    writes.push(cmd);
    if (cmd === 'project -s -p ' + dir + ' 41001') tagged = true;
    else if (cmd === 'limit -p bhard=4096m ihard=262144 41001') capped = !options.ignoreLimit;
    else assert.fail(cmd);
  };
  return { writes, call: (mode, ...args) => configure([mode, dir, id, ...args], io, exec) };
}

test('check is read only, apply covers existing data, repeated apply is a no-op', () => {
  const { call, writes } = fixture();
  const before = call('check');
  assert.equal(before.active, false);
  assert.equal(before.bytes, 4096);
  assert.equal(before.count, 3);
  assert.deepEqual(writes, []);
  assert.equal(call('apply').active, true);
  assert.equal(call('apply').active, true);
  assert.equal(call('check').active, true);
  assert.equal(writes.length, 2);
});

test('conflicts and insufficient capacity stop before any writes', () => {
  for (const [options, error] of [
    [{ project: '8:/data' }, /重叠/], [{ projid: 'other:41001' }, /已登记/],
    [{ extra: '\n9 8 8:1 / ' + dir + '/profiles rw - xfs /dev/x rw' }, /挂载点/],
    [{ enforced: 'OFF' }, /强制执行/], [{ defaultLimit: 100 }, /默认项目/],
    [{ nlink: 2 }, /硬链接/], [{ other: 44 }, /其他项目/], [{ link: '/data/other' }, /目录外/],
    [{ used: 3 }, /目录外/], [{ hard: 1024 }, /其他硬限额/],
  ]) {
    const { writes, call } = fixture(options);
    assert.throws(() => call('apply'), error);
    assert.deepEqual(writes, []);
  }
  const { call, writes } = fixture();
  assert.throws(() => call('apply', '4096', '3'), /上限/);
  assert.deepEqual(writes, []);
  assert.throws(() => configure(['apply', '/data', id]), /用法/);
  assert.throws(() => configure(['apply', dir, '0']), /用法/);
});

test('successful command alone cannot establish inheritance or enforcement', () => {
  const partial = fixture({ noP: true });
  assert.throws(() => partial.call('apply'), /继承/);
  assert.equal(partial.writes.length, 1);
  const failed = fixture({ ignoreLimit: true });
  assert.throws(() => failed.call('apply'), /回读/);
  assert.equal(failed.call('check').active, false);
});
