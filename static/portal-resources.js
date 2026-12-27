/* 管理后台独立按需加载。所有曲线共用同一份服务端快照和时间游标。 */
(function () {
  "use strict";
  const { ref, computed, onMounted } = Vue;
  const P = window.BitPortal;
  const valid = n => Number.isFinite(n) && n >= 0;
  const clock = at => P.absTime(at).slice(-8);
  const percent = n => valid(n) ? n.toFixed(1) + "%" : "—";
  const ratio = (used,total) => valid(used) && total > 0 ? 100 * used / total : null;
  function bytes(n) {
    if (!valid(n)) return "—";
    const units = ["B","KiB","MiB","GiB","TiB","PiB"];
    let unit = 0;
    while (n >= 1024 && unit < units.length - 1) { n /= 1024; unit++; }
    return Number(n.toFixed(n < 10 ? 2 : 1)) + " " + units[unit];
  }
  const rate = n => valid(n) ? bytes(n) + "/s" : "—";
  function uptime(n) {
    if (!valid(n)) return "—";
    const days = Math.floor(n / 86400);
    return (days ? days + " 天 " : "") + Math.floor(n / 3600) % 24 + " 小时 " + Math.floor(n / 60) % 60 + " 分";
  }

  function useReadings() {
    const data = Vue.shallowRef(null), error = ref(""), busy = ref(false), paused = ref(false);
    let timer, request;
    const { currentSession } = P.usePageSession(() => {
      stop();
      data.value = null;
      document.removeEventListener("visibilitychange", visibility);
    });
    function stop() {
      clearTimeout(timer);
      request?.abort();
      request = null;
      busy.value = false;
    }
    async function refresh() {
      if (request || document.hidden || !currentSession()) return;
      clearTimeout(timer);
      const controller = request = new AbortController();
      busy.value = true;
      try {
        const result = await P.api("GET", "/admin/resources", undefined, {
          timeout:8000, timeoutMessage:"读取服务器资源超时", signal:controller.signal,
        });
        if (!currentSession() || controller.signal.aborted) return;
        if (!Array.isArray(result?.samples) || !valid(result.server_time) ||
            !(result.interval_secs > 0) || !(result.window_secs > 0) ||
            !result.samples.every(s => valid(s?.at))) throw Error("采样数据不完整");
        data.value = result;
        error.value = "";
      } catch (e) {
        if (!currentSession() || controller.signal.aborted) return;
        if (e.status === 401 || e.status === 403) {
          data.value = null;
          paused.value = true;
        }
        error.value = "更新失败，" + (e.message || "请稍后重试");
      } finally {
        if (controller === request) {
          request = null;
          busy.value = false;
          if (!paused.value && !document.hidden)
            timer = setTimeout(refresh, (data.value?.interval_secs || 5) * 1000);
        }
      }
    }
    function visibility() {
      if (document.hidden || paused.value) stop();
      else refresh();
    }
    function toggle() {
      paused.value = !paused.value;
      visibility();
    }
    onMounted(() => {
      document.addEventListener("visibilitychange", visibility);
      visibility();
    });
    return { data, paused, busy, error, refresh, toggle };
  }

  // Scale both directions together. Missing points and sampling gaps break the path.
  function trends(samples, interval) {
    const start = samples[0].at, span = samples.at(-1).at - start;
    const x = at => span ? 100 * (at - start) / span : 100;
    const peak = Math.max(...samples.flatMap(s => [s.rx_bps, s.tx_bps]).filter(valid));
    const ceiling = peak > 0 ? peak : 1;
    function line(key, name, get, max = 100) {
      let path = "", last = null;
      const points = samples.map(s => {
        const value = get(s);
        if (!valid(value)) { last = null; return null; }
        const y = 100 - Math.min(100, 100 * value / max);
        const join = last !== null && s.at - last < interval * 2;
        // Round line caps keep isolated readings visible between two gaps.
        path += (join ? "L" : "M") + (x(s.at) * 10).toFixed(2) + " " + y.toFixed(2) + (join ? "" : "h0");
        last = s.at;
        return { value, y };
      });
      return { key, name, points, path };
    }
    const cpu = line("cpu", "CPU", s => s.cpu_percent);
    const ram = line("ram", "内存", s => ratio(s.memory_used, s.memory_total));
    const rx = line("rx", "接收", s => s.rx_bps, ceiling);
    const tx = line("tx", "发送", s => s.tx_bps, ceiling);
    return {
      x, groups: [
        { title:"CPU 使用率", lines:[cpu], limit:"100%", format:percent },
        { title:"内存使用率", lines:[ram], limit:"100%", format:percent },
        { title:"网络速率", lines:[rx,tx], limit:peak > 0 ? rate(peak) : "", format:rate },
      ],
    };
  }

  const Page = {
    inheritAttrs:false,
    components:{ Ic:P.Ic },
    setup() {
      const polling = useReadings();
      const { data } = polling;
      const samples = computed(() => data.value?.samples || []);
      const latest = computed(() => samples.value.at(-1));
      const stale = computed(() => latest.value && data.value.server_time - latest.value.at > 2 * data.value.interval_secs);
      const selected = ref(null);
      const index = computed(() => {
        const i = samples.value.findIndex(s => s.at === selected.value);
        return i < 0 ? samples.value.length - 1 : i;
      });
      const sample = computed(() => samples.value[index.value]);
      const plot = computed(() => trends(samples.value, data.value.interval_secs));
      function select(at) {
        selected.value = at === latest.value.at ? null : at;
      }
      function seek(event) {
        const { left, width } = event.currentTarget.getBoundingClientRect();
        const pos = 100 * (event.clientX - left) / width;
        const distance = s => Math.abs(plot.value.x(s.at) - pos);
        select(samples.value.reduce((a,b) => distance(a) < distance(b) ? a : b).at);
      }
      const capacity = computed(() => {
        const s = sample.value;
        const disk = valid(s.disk_available) && s.disk_total > 0 ? Math.max(0, s.disk_total - s.disk_available) : null;
        return [
          { name:"物理内存", used:s.memory_used, total:s.memory_total },
          { name:"磁盘空间", used:disk, total:s.disk_total, hint:"工作目录所在卷", available:s.disk_available },
          { name:"交换空间", used:s.swap_used, total:s.swap_total },
        ].map(item => ({ ...item, percent:ratio(item.used, item.total) }));
      });
      return { ...polling, samples, latest, sample, selected, index, stale, plot, capacity, seek, select,
        valid, bytes, percent, uptime, clock, absTime:P.absTime };
    },
    template:`
<div class="console-page-stack resource-view">
  <header class="dash-heading">
    <div>
      <h1>服务器资源</h1>
      <p>当前网关<span v-if="latest?.logical_cpus"> · {{latest.logical_cpus}} 个逻辑处理器</span><span v-if="valid(latest?.uptime_secs)" class="rs-uptime">系统已运行 {{uptime(latest.uptime_secs)}}</span></p>
    </div>
    <div class="dash-actions">
      <button type="button" class="rs-pause" @click="toggle">{{paused?'继续刷新':'暂停刷新'}}</button>
      <button type="button" class="rs-refresh" :disabled="busy" @click="refresh"><Ic name="refresh" :size="16"/>刷新</button>
    </div>
  </header>
  <div v-if="error || stale" class="rs-warning" role="alert">
    {{error || '服务器采样延迟'}}<span v-if="latest">，显示 {{absTime(latest.at)}} 的数据</span>
  </div>
  <section v-if="data?.storage" class="rs-storage" aria-label="数据库容量">
    <header>
      <h3>{{data.storage.postgres?'PostgreSQL':'SQLite'}} 数据库</h3>
      <span>{{bytes(data.storage.database_bytes)}} / {{bytes(data.storage.database_max_bytes)}}</span>
      <template v-if="data.storage.postgres">
        <span v-if="valid(data.storage.wal_bytes)">集群 WAL {{bytes(data.storage.wal_bytes)}} / {{bytes(data.storage.wal_max_bytes)}}</span>
        <span v-else>未监测集群 WAL，请核对数据库读取权限</span>
      </template>
      <span v-if="valid(data.storage.available_bytes)">数据卷可用 {{bytes(data.storage.available_bytes)}} · 预留 {{bytes(data.storage.reserve_bytes)}}</span>
      <span v-else>未监测数据库卷余量</span>
      <small>{{clock(data.storage.checked_at)}} 检查</small>
    </header>
    <p v-if="data.storage.blocked" class="rs-warning" role="alert">
      {{valid(data.storage.wal_bytes) && data.storage.wal_bytes>=data.storage.wal_max_bytes ? '集群 WAL 已达保护阈值，请核查归档和复制进度。' : '存储空间已达保护阈值，请检查数据库用量与数据卷余量。'}}已暂停新调用、附件和导出，恢复后将自动开放。
    </p>
    <p v-else-if="data.server_time-data.storage.checked_at>30" class="rs-warning" role="alert">容量检查延迟，以上为上次读数。</p>
  </section>
  <div v-if="!latest" class="console-panel rs-empty" role="status">
    {{error?'暂无可用读数，请点击刷新。':!data?'正在读取服务器资源…':'等待首次采样'}}
  </div>
  <template v-else>
    <section class="rs-sheet" aria-label="资源趋势">
      <header class="rs-top">
        <h2>{{sample===latest?'最近 '+data.window_secs / 60+' 分钟':'回看 '+clock(sample.at)}}</h2>
        <span class="rs-state" :class="{'is-live':!paused && !error && !stale}">
          {{paused?'已暂停':error || stale?'等待更新':'每 '+data.interval_secs+' 秒刷新'}} · {{clock(latest.at)}}
        </span>
      </header>
      <div class="rs-grid rs-row" v-for="group in plot.groups" :key="group.title">
        <div class="rs-label">
          <h3>{{group.title}}</h3>
          <div v-for="line in group.lines" :key="line.key" :class="['rs-reading','rs-'+line.key]">
            <span v-if="group.lines.length>1">{{line.name}}</span>
            <strong>{{group.format(line.points[index]?.value)}}</strong>
          </div>
        </div>
        <div class="rs-chart" @pointermove="seek" @pointerdown="seek"
          @pointerleave="$event.pointerType==='mouse' && (selected=null)" aria-hidden="true">
          <span class="rs-limit">{{group.limit}}</span>
          <svg viewBox="0 0 1000 100" preserveAspectRatio="none">
            <path v-for="line in group.lines" :key="line.key" :class="'rs-'+line.key" :d="line.path" vector-effect="non-scaling-stroke"/>
          </svg>
          <div class="rs-guide" :style="{left:plot.x(sample.at)+'%'}">
            <template v-for="line in group.lines" :key="line.key">
              <i v-if="line.points[index]" :class="'rs-'+line.key" :style="{top:line.points[index].y+'%'}"></i>
            </template>
          </div>
        </div>
      </div>
      <div class="rs-grid rs-time">
        <div>查看时间 <strong>{{clock(sample.at)}}</strong></div>
        <div v-if="samples.length > 1">
          <input type="range" min="0" :max="samples.length-1" :value="index" :aria-valuetext="absTime(sample.at)"
            aria-label="查看历史采样时间" @input="select(samples[$event.target.value].at)" @keydown.esc="selected=null"/>
          <div class="rs-ticks"><span>{{clock(samples[0].at)}}</span>
            <button v-if="index!==samples.length-1" type="button" @click="selected=null">回到最新</button>
            <span>{{clock(latest.at)}}</span></div>
        </div>
        <span v-else>正在采集下一组读数</span>
      </div>
    </section>
    <section class="rs-capacity" aria-label="容量明细">
      <article v-for="item in capacity" :key="item.name">
        <header><h3>{{item.name}}</h3><b>{{item.total===0?'未启用':percent(item.percent)}}</b></header>
        <div class="rs-meter"><i v-if="valid(item.percent)" :style="{width:item.percent+'%'}"></i></div>
        <div v-if="item.total>0">{{bytes(item.used)}} / {{bytes(item.total)}}</div>
        <div v-else>{{item.total===0?'未配置交换空间':'暂无读数'}}</div>
        <small v-if="item.hint">{{item.hint}} · 可用 {{bytes(item.available)}}</small>
      </article>
    </section>
    <p class="rs-note">按运行环境可见范围统计。网络汇总非回环接口，可能包含虚拟网卡。短横线表示尚无读数。</p>
  </template>
</div>`,
  };
  window.BitPortalResources = { Page };
})();
