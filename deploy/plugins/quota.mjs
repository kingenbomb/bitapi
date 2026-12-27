// Run on the Linux host with writes to the plugin tree stopped.
import fs from 'node:fs';
import { posix as path } from 'node:path';
import { spawnSync } from 'node:child_process';

function requireThat(ok, message) {
  if (!ok) throw new Error(message);
}

function run(command, args, lock) {
  const result = spawnSync(command, args, {
    encoding: 'utf8', env: { LC_ALL: 'C', PATH: '/usr/sbin:/usr/bin:/sbin:/bin' },
    stdio: lock === undefined ? 'pipe' : ['ignore', 'pipe', 'pipe', lock],
  });
  if (result.error) throw result.error;
  const errors = result.stderr.trim().split('\n').filter(line =>
    line && !(args.includes('-c') && line.startsWith('xfs_quota: skipping special file ')));
  requireThat(!result.status && !result.signal && !errors.length,
    errors.join('\n') || `${command} 执行失败，请检查权限或其他配额操作`);
  return result.stdout.trimEnd();
}

const within = (dir, item) => dir === item || item.startsWith(dir === '/' ? '/' : dir + '/');

function mountPoint(dir, io) {
  let mount;
  for (const line of io.readFileSync('/proc/self/mountinfo', 'utf8').trim().split('\n')) {
    const [left, right] = line.split(' - ');
    const fields = left.split(' ');
    const target = fields[4].replace(/\\([0-7]{3})/g, (_, oct) => String.fromCharCode(parseInt(oct, 8)));
    requireThat(target === dir || !within(dir, target), '插件目录内有独立挂载点');
    if (within(target, dir) && (!mount || target.length >= mount.target.length)) {
      mount = { target, root: fields[3], type: right.split(' ')[0] };
    }
  }
  requireThat(mount?.type === 'xfs' && mount.root === '/', '请在宿主机上选择原始 XFS 挂载中的目录');
  return mount.target;
}

function checkMappings(dir, project, io) {
  for (const file of ['/etc/projects', '/etc/projid']) {
    let data;
    try { data = io.readFileSync(file, 'utf8'); }
    catch (error) { if (error.code === 'ENOENT') continue; throw error; }
    for (const line of data.split('\n')) {
      if (!line.trim() || line.trimStart().startsWith('#')) continue;
      const [key, value] = line.trim().split(':');
      const id = (file === '/etc/projects' ? key : value)?.trim();
      requireThat(/^\d+$/.test(id) && Number(id) !== project, `项目编号已登记或 ${file} 格式无效`);
      if (file === '/etc/projects') {
        const other = path.resolve(value.trim());
        requireThat(!within(dir, other) && !within(other, dir), '插件目录与已登记的项目重叠');
      }
    }
  }
}

// Batch lsattr, without invoking a shell or following dependency symlinks.
function inventory(dir, project, io, exec) {
  const pending = [dir];
  let bytes = 0, count = 0, links = 0, owned = 0, ready = true, rootId;
  while (pending.length) {
    const files = [], dirs = new Set();
    while (pending.length && files.length < 128) {
      const file = pending.pop();
      const stat = io.lstatSync(file);
      bytes += stat.blocks * 512;
      count++;
      if (stat.isSymbolicLink()) {
        requireThat(file !== dir && within(dir, io.realpathSync(file)), '插件链接指向目录外');
        links++;
        continue;
      }
      if (stat.isDirectory()) {
        dirs.add(file);
        for (const name of io.readdirSync(file)) {
          requireThat(!/[\r\n\uFFFD]/.test(name), '插件文件名无法安全核对');
          pending.push(path.join(file, name));
        }
      } else requireThat(stat.isFile() && stat.nlink === 1, '插件目录有特殊文件或硬链接');
      files.push(file);
    }
    if (!files.length) continue;
    const rows = exec('lsattr', ['-pd', ...files]).split('\n');
    requireThat(rows.length === files.length, '无法核对项目属性');
    for (const [i, row] of rows.entries()) {
      const match = /^\s*(\d+)\s+(\S+) (.+)$/.exec(row);
      requireThat(match && match[3] === files[i], '项目属性与目标文件不匹配');
      const id = Number(match[1]);
      requireThat(id === 0 || id === project, '插件文件已属于其他项目');
      if (files[i] === dir) rootId = id;
      if (id === project) owned++;
      if (id !== project || (dirs.has(files[i]) && !match[2].includes('P'))) ready = false;
    }
  }
  requireThat(!owned || rootId === project, '插件子目录已单独配置项目');
  return { bytes, count, links, owned, ready };
}

function limits(quota, project, field) {
  // -U 0 would request every project. Also check the default (#0) before
  // touching the tree, since a new project can inherit a volume-wide limit.
  const report = quota(`report -p -n -N -${field} -L ${project} -U ${project || 1}`).trim();
  if (!report && project) return { used: 0, hard: 0 };
  const row = project ? report : report.split('\n')[0];
  const match = /^#(\d+)\s+(\d+)\s+(\d+)\s+(\d+)\b/.exec(row);
  requireThat(!row.includes('\n') && match && Number(match[1]) === project, '无法核对 XFS 项目配额');
  requireThat(Number(match[3]) === 0, '已有软配额，保留原配置');
  return { used: Number(match[2]), hard: Number(match[4]) };
}

export function configure(args, io = fs, exec = run) {
  const [mode, dir, id, size = '4096', files = '262144'] = args;
  requireThat(args.length <= 5 && ['check', 'apply'].includes(mode) && /^\/[\w./-]+\.magpie$/.test(dir)
    && [id, size, files].every(v => /^[1-9]\d{0,8}$/.test(v)) && Number(id) <= 65535,
    '用法 node quota.mjs check|apply /绝对路径/bitapi.db.magpie 项目编号 [MiB] [inode数]');
  requireThat(io.realpathSync(dir) === dir && io.lstatSync(dir).isDirectory(), '要求无链接的规范绝对目录');
  const project = Number(id), mib = Number(size), inodes = Number(files);
  const mount = mountPoint(dir, io);
  const quota = cmd => exec('xfs_quota', ['-x', '-D', '/dev/null', '-P', '/dev/null', '-c', cmd, mount]);
  const fd = io.openSync(mount, 'r');
  try {
    // flock on an inherited open file description serializes allocations on this volume.
    exec('flock', ['-n', '3'], fd);
    checkMappings(dir, project, io);
    const state = quota('state -p');
    requireThat(state.includes(`Project quota state on ${mount} (`) &&
      /Accounting:\s+ON\b/.test(state) && /Enforcement:\s+ON\b/.test(state),
      '需要已启用记账与强制执行的 XFS 项目配额');
    requireThat(/realtime\s*=\s*none\b/.test(exec('xfs_info', [mount])), '不支持 XFS realtime 设备');
    requireThat(!limits(quota, 0, 'i').hard && !limits(quota, 0, 'b').hard, '已有默认项目限额，保留原配置');
    function inspect() {
      const tree = inventory(dir, project, io, exec);
      const blocks = limits(quota, project, 'b'), nodes = limits(quota, project, 'i');
      const capped = blocks.hard === mib * 1024 && nodes.hard === inodes;
      requireThat(capped || (!blocks.hard && !nodes.hard), '已有其他硬限额，保留原配置');
      requireThat(nodes.used === tree.owned || (capped && tree.ready &&
        nodes.used >= tree.owned && nodes.used <= tree.owned + tree.links), '项目编号在目录外有占用或用量不一致');
      requireThat(tree.owned || (!capped && !blocks.used), '项目编号已有配额或占用');
      requireThat(tree.bytes < mib * 1048576 && tree.count < inodes && blocks.used < mib * 1024,
        '现有用量已达目标上限，请先核对容量');
      return { dir, project, mib, inodes, ...tree, capped, active: tree.ready && capped };
    }
    let report = inspect();
    if (mode === 'apply' && !report.active) {
      if (!report.ready) {
        quota(`project -s -p ${dir} ${id}`);
        report = inspect();
        requireThat(report.ready, '项目归属或继承未完全生效');
      }
      if (!report.capped) {
        quota(`limit -p bhard=${mib}m ihard=${inodes} ${id}`);
        report = inspect();
      }
      requireThat(report.active, '硬限额回读失败');
    }
    return report;
  } finally { io.closeSync(fd); }
}

if (import.meta.main) {
  try {
    const result = configure(process.argv.slice(2));
    console.log(JSON.stringify(result));
    if (!result.active) process.exitCode = 2;
  } catch (error) {
    console.error(error.message);
    process.exitCode = 1;
  }
}
