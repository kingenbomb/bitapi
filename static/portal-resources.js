/* 管理后台独立按需加载。所有曲线共用同一份服务端快照和时间游标。 */
(function () {
  "use strict";
  const { ref, computed, onMounted } = Vue;
  const P = window.BitPortal;
  const valid = n => Number.isFinite(n) && n >= 0;
  const clock = at => P.absTime(at).slice(-8);
  const windows = [
    { key:"5m", label:"5M", seconds:300 },
    { key:"1h", label:"1H", seconds:3600 },
    { key:"24h", label:"24H", seconds:86400 },
  ];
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
    const range = Vue.shallowRef(windows[0]);
    let displayed = windows[0];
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
      range.value = displayed;
      busy.value = false;
    }
    function changeRange(next) {
      stop();
      range.value = next;
      refresh();
    }
    async function refresh() {
      if (request || document.hidden || !currentSession()) return;
      clearTimeout(timer);
      const controller = request = new AbortController();
      busy.value = true;
      try {
        const query = range.value === windows[0] ? "" : "?window=" + range.value.key;
        const result = await P.api("GET", "/admin/resources" + query, undefined, {
          timeout:8000, timeoutMessage:"读取服务器资源超时", signal:controller.signal,
        });
        if (!currentSession() || controller.signal.aborted) return;
        if (!Array.isArray(result?.samples) || !valid(result.server_time) ||
            !(result.interval_secs > 0) || result.window_secs !== range.value.seconds ||
            !result.samples.every((s,i,a) => valid(s?.at) && (!i || s.at > a[i-1].at)))
          throw Error("采样数据不完整");
        displayed = range.value;
        data.value = result;
        error.value = "";
      } catch (e) {
        if (!currentSession() || controller.signal.aborted) return;
        range.value = displayed;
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
    return { data, paused, busy, error, refresh, toggle, range, changeRange };
  }

  // Scale both directions together. Missing points and sampling gaps break the path.
  function trends(samples, interval, daily) {
    const start = samples[0].at, span = samples.at(-1).at - start;
    const x = at => span ? 100 * (at - start) / span : 100;
    const tick = at => daily && span >= 120 ? P.absTime(at).slice(5,16) : clock(at);
    const ticks = span ? [tick(start), tick(start + span / 2), tick(start + span)] : [];
    const peak = Math.max(...samples.flatMap(s => [s.rx_bps, s.tx_bps]).filter(valid));
    const ceiling = peak > 0 ? peak : 1;
    function line(key, name, get, max = 100) {
      let path = "", area = "", last = null;
      function closeArea() {
        if (last !== null) area += "V100Z";
        last = null;
      }
      const points = samples.map(s => {
        const value = get(s);
        if (!valid(value)) { closeArea(); return null; }
        const y = 100 - Math.min(100, 100 * value / max);
        // For a partial last bucket the interval alone cannot detect a skipped bucket.
        if (last !== null && (interval === 5 ? s.at - last >= 2 * interval :
            Math.floor(s.at / interval) - Math.floor(last / interval) > 1)) closeArea();
        const left = (x(s.at) * 10).toFixed(2), point = left + " " + y.toFixed(2);
        // Round line caps keep isolated readings visible between two gaps.
        path += last === null ? "M" + point + "h0" : "L" + point;
        area += (last === null ? "M" + left + " 100" : "") + "L" + point;
        last = s.at;
        return { value, y };
      });
      closeArea();
      return { key, name, points, path, area };
    }
    const cpu = line("cpu", "CPU", s => s.cpu_percent);
    const ram = line("ram", "内存", s => ratio(s.memory_used, s.memory_total));
    const rx = line("rx", "接收", s => s.rx_bps, ceiling);
    const tx = line("tx", "发送", s => s.tx_bps, ceiling);
    return {
      x, ticks, groups: [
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
      const selected = ref(null), hovered = ref(null);
      const index = computed(() => {
        const at = hovered.value ?? selected.value;
        const i = samples.value.findIndex(s => s.at === at);
        return i < 0 ? samples.value.length - 1 : i;
      });
      const sample = computed(() => samples.value[index.value]);
      const atLatest = computed(() => sample.value === latest.value);
      const daily = computed(() => data.value?.window_secs === 86400);
      const step = computed(() => data.value?.sample_secs || data.value?.interval_secs);
      const resolution = computed(() => step.value === data.value.interval_secs ? "原始采样" :
        (step.value < 60 ? step.value + " 秒" : step.value / 60 + " 分钟") + "均值");
      const plot = computed(() => trends(samples.value, step.value, daily.value));
      const timeLabel = at => daily.value ? P.absTime(at).slice(5) : clock(at);
      const partial = computed(() => latest.value.at - samples.value[0].at + step.value < data.value.window_secs);
      function select(at) {
        hovered.value = null;
        selected.value = at === latest.value.at ? null : at;
      }
      function switchRange(next) {
        if (polling.range.value === next) return;
        hovered.value = selected.value = null;
        polling.changeRange(next);
      }
      function seek(event) {
        const { left, width } = event.currentTarget.getBoundingClientRect();
        const pos = 100 * (event.clientX - left) / width;
        const distance = s => Math.abs(plot.value.x(s.at) - pos);
        const at = samples.value.reduce((a,b) => distance(a) < distance(b) ? a : b).at;
        if (event.pointerType === "mouse") hovered.value = at;
        else select(at);
      }
      const capacity = computed(() => {
        const s = atLatest.value && data.value.latest ? data.value.latest : sample.value;
        const disk = valid(s.disk_available) && s.disk_total > 0 ? Math.max(0, s.disk_total - s.disk_available) : null;
        return [
          { name:"物理内存", used:s.memory_used, total:s.memory_total },
          { name:"磁盘空间", used:disk, total:s.disk_total, hint:"工作目录所在卷", available:s.disk_available },
          { name:"交换空间", used:s.swap_used, total:s.swap_total },
        ].map(item => ({ ...item, percent:ratio(item.used, item.total) }));
      });
      return { ...polling, windows, switchRange, samples, latest, sample, hovered, index, stale, plot,
        capacity, seek, select, timeLabel, partial, resolution, atLatest,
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
  <div v-if="latest && data.history_persistent===false" class="rs-warning" role="alert">
    资源历史暂时无法保存。新读数仅保留在内存中，请检查磁盘余量和文件写入权限。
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
  <section class="rs-sheet" aria-label="资源趋势" :aria-busy="busy && range.seconds!==data?.window_secs">
    <header class="rs-top">
      <h2>资源趋势</h2>
      <span v-if="busy && range.seconds!==data?.window_secs" class="rs-state" role="status">正在读取 {{range.label}}…</span>
      <span v-else-if="data" class="rs-state" :class="{'is-live':latest && !paused && !error && !stale}">
        {{paused?'已暂停':error || stale || !latest?'等待更新':'每 '+data.interval_secs+' 秒刷新'}} · {{resolution}}
      </span>
      <div class="rubber-segment rs-ranges" role="group" aria-label="趋势时间范围">
        <button v-for="item in windows" :key="item.key" type="button"
          :aria-pressed="range===item" @click="switchRange(item)">{{item.label}}</button>
      </div>
    </header>
    <div v-if="!latest" class="rs-empty" role="status">
      {{error?'暂无可用读数，请点击刷新。':!data?'正在读取服务器资源…':'等待首次采样'}}
    </div>
    <template v-else>
      <div class="rs-plots">
        <article v-for="group in plot.groups" :key="group.title">
          <div class="rs-label">
            <h3>{{group.title}}</h3>
            <div class="rs-values">
              <div v-for="line in group.lines" :key="line.key" :class="['rs-reading','rs-'+line.key]">
                <span v-if="group.lines.length>1">{{line.name}}</span>
                <strong>{{group.format(line.points[index]?.value)}}</strong>
              </div>
            </div>
          </div>
          <div class="rs-chart" @pointermove="seek" @pointerdown="seek"
            @pointerleave="hovered=null" aria-hidden="true">
            <span class="rs-limit">{{group.limit}}</span>
            <svg viewBox="0 0 1000 100" preserveAspectRatio="none">
              <g v-for="line in group.lines" :key="line.key" :class="'rs-'+line.key">
                <defs>
                  <linearGradient :id="'rs-fill-'+line.key" x1="0" y1="0" x2="0" y2="1">
                    <stop offset="0%" stop-color="var(--trace)" stop-opacity=".2"/>
                    <stop offset="100%" stop-color="var(--trace)" stop-opacity=".02"/>
                  </linearGradient>
                </defs>
                <path :d="line.area" :fill="'url(#rs-fill-'+line.key+')'"/>
                <path class="rs-line" :d="line.path" vector-effect="non-scaling-stroke"/>
              </g>
            </svg>
            <div class="rs-guide" :class="{'is-past':!atLatest}" :style="{left:plot.x(sample.at)+'%'}">
              <template v-for="line in group.lines" :key="line.key">
                <i v-if="line.points[index]" :class="'rs-'+line.key" :style="{top:line.points[index].y+'%'}"></i>
              </template>
            </div>
          </div>
          <div class="rs-ticks" aria-hidden="true">
            <template v-if="plot.ticks.length"><span v-for="(tick,i) in plot.ticks" :key="i">{{tick}}</span></template>
            <span v-else>{{timeLabel(sample.at)}}</span>
          </div>
        </article>
      </div>
      <footer class="rs-time">
        <span>{{atLatest?'最新':'回看'}} <strong>{{timeLabel(sample.at)}}</strong></span>
        <input v-if="samples.length>1" type="range" min="0" :max="samples.length-1" :value="index"
          :aria-valuetext="absTime(sample.at)" aria-label="查看历史采样时间"
          @input="select(samples[$event.target.value].at)" @keydown.esc="select(latest.at)"/>
        <button v-if="samples.length>1" type="button" :disabled="atLatest" @click="select(latest.at)">回到最新</button>
        <span v-if="samples.length===1">等待下一个采样点</span>
        <span v-else-if="partial">仅显示已采集的时段</span>
      </footer>
    </template>
  </section>
  <template v-if="latest">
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
