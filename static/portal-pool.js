/* Account management: interaction structure adapted from sub2api AccountsView.
   Uses bit-api's Vue/Naive UI shell and account-management APIs. */
(function () {
  "use strict";
  const { h, ref, reactive, computed, watch, onMounted, onUnmounted } = Vue;
  const P = window.BitPortal;
  const { api, qs, msg, nf, usd, MONO, C, stack, tag, absTime, relTime, BarChart, ic, Ic, usageHint } = P;
  const { Load } = window.BitPortalPages;
  const naive = window.naive;
  const {AdminIntro, Channels, AccountSetup, importedIds} = window.BitPortalAdmin;
  const { Settings: GPTSettings, Operations: GPTOperations, PAT: GPTPAT } = window.BitPortalGPT;
  const root = "/admin/pool";
  const TYPE = { oauth: "OAuth", apikey: "API Key", password: "邮箱密码", token: "Token / Cookie" };
  const ACTION = { pause: "停用调度", resume: "启用调度", reset: "重置为待检", recover: "恢复状态",
    refresh: "刷新凭据", test: "测试账号", delete: "删除账号", edit: "批量编辑", reset_quota: "重置额度", balance: "查询余额",
    usage: "刷新上游用量", privacy: "关闭上游训练", sync: "同步 GPT 账号" };
  const STATUS = { active: "可用", cooldown: "冷却", exhausted: "耗尽", dead: "失效", unchecked: "待检",
    paused: "已停用", temporary: "临时暂停", expired: "已到期", upstream: "上游限流" };
  const POOL_STATUS = {
    active: { label: "可用", type: "success" }, cooldown: { label: "冷却", type: "warning" },
    exhausted: { label: "耗尽", type: "warning" }, dead: { label: "失效", type: "error" },
    unchecked: { label: "待检", type: "default" }, paused: { label: "已停用", type: "info" },
  };
  const readPreference = (key, fallback) => {
    try { return JSON.parse(localStorage.getItem("bitapi-pool-" + key)) ?? fallback; }
    catch (_) { return fallback; }
  };
  const writePreference = (key, value) => localStorage.setItem("bitapi-pool-" + key, JSON.stringify(value));
  // Keep searches and account IDs in the active session, never in shared
  // preferences or history.state. An expired entry must not replay a previous
  // operator's deep link when the same document changes identity.
  const positions = new Map();
  let positionSession;
  function poolPosition() {
    const history = window.history;
    if (!history) return {};
    const session = P.sessionSignal();
    if (positionSession !== session) {
      positionSession = session;
      session.addEventListener("abort", () => {
        for (const id of positions.keys()) positions.set(id, null);
      }, { once:true });
    }
    const previous = history.state?.poolPositionId, position = positions.get(previous);
    const current = position?.owns();
    if (current && position.hash === location.hash) return position;
    const owns = P.captureSession();
    const next = { hash:location.hash, owns:()=>!session.aborted && owns(), expired:positions.has(previous) && !current };
    const id = crypto.getRandomValues(new Uint32Array(4)).join("-");
    history.replaceState({ ...history.state, poolPositionId:id }, "");
    positions.set(id, next);
    return next;
  }
  const compact = (n) => n >= 1e6 ? (n / 1e6).toFixed(2) + "M" : n >= 1e3 ? (n / 1e3).toFixed(1) + "K" : nf(n || 0);
  const clock = (v) => v ? absTime(v) : "—";
  async function imageTest(path, body, progress, controller) {
    let timer, expired = false, reader;
    const renew = () => { clearTimeout(timer); timer = setTimeout(() => { expired = true; controller.abort(); }, 150000); };
    renew();
    try {
      const response = await fetch(P.BASE + "/api" + path, { method: "POST", signal: controller.signal,
        headers: { "Content-Type": "application/json", ...P.authHeaders() }, credentials: "same-origin", body: JSON.stringify(body) });
      if (!response.ok) {
        const data = await response.json().catch(() => ({}));
        if (response.status === 401) { P.clearToken(); location.hash = "#/login"; }
        throw new Error(typeof data.detail === "string" ? data.detail : "生图测试请求失败（" + response.status + "）");
      }
      reader = response.body.getReader();
      const decoder = new TextDecoder();
      let pending = "";
      while (true) {
        const { done, value } = await reader.read();
        if (done) break;
        pending += decoder.decode(value, { stream: true }).replace(/\r\n/g, "\n");
        let end;
        while ((end = pending.indexOf("\n\n")) >= 0) {
          const frame = pending.slice(0, end); pending = pending.slice(end + 2);
          const lines = frame.split("\n"), kind = lines.find(line => line.startsWith("event:"))?.slice(6).trim();
          const data = lines.filter(line => line.startsWith("data:")).map(line => line.slice(5).trimStart()).join("\n");
          if (!data) continue; // Proxy keepalives do not extend the output-idle timer.
          const event = JSON.parse(data);
          if (kind === "progress") { renew(); progress(event.message); }
          if (kind === "result") return event;
        }
      }
      throw new Error("生图连接已结束，未收到测试结果，请重试");
    } catch (error) {
      if (expired) throw new Error("长时间未收到生图进度，请稍后重试");
      throw error;
    } finally {
      clearTimeout(timer);
      if (reader) reader.cancel().catch(() => {});
      controller.abort();
    }
  }
  const planLabel = (value) => {
    const key = String(value || "").toLowerCase().replace(/[\s_-]+/g, "");
    return { free: "Free", go: "Go", plus: "Plus", prolite: "Pro 100", pro: "Pro 200", promax: "Pro 500",
      team: "Business", selfservebusinessusagebased: "Business", business: "Enterprise",
      selfservebusinessprolite: "Business Premium", enterprise: "Enterprise", ent26: "Enterprise",
      enterprisecbpusagebased: "Enterprise", enterprisecbpautomation: "Enterprise (Automation)", edu: "Edu", eduplus: "Edu Plus", edupro: "Edu Pro" }[key] || value || "套餐未同步";
  };
  const blankForm = () => ({ channel: "", identity: "", name: "", account_type: "apikey", priority: 50,
    concurrency: 0, rate_multiplier: 1, group_ids: [], account_expires_at: 0, auto_pause_on_expired: true,
    proxy_id: null, quota_limit: 0, quota_daily_limit: 0, quota_weekly_limit: 0, base_rpm: 0, window_cost_limit: 0,
    paused: false, note: "", credentials: "" });

  // A new account's defaults are not a request to remove existing limits
  // or confirm the unit cost of every selected account.
  const batchNumbers = [
    { key:"priority", label:"优先级", integer:true, max:100000, hint:"0 到 100000 的整数，越小越优先" },
    { key:"concurrency", label:"最大并发", integer:true, max:10000, hint:"0 到 10000 的整数，0 为不限" },
    { key:"base_rpm", label:"每分钟请求上限", integer:true, max:100000, hint:"0 到 100000 的整数，0 为不限" },
    { key:"rate_multiplier", label:"账号倍率", max:10000, hint:"0 到 10000，支持小数" },
    { key:"quota_daily_limit", label:"每日成本额度", hint:"非负数，0 为不限" },
  ];
  const blankBatchForm = () => ({ ...Object.fromEntries(batchNumbers.map(field => [field.key, null])),
    group_ids: [], proxy_id: null, note: "", account_expires_at: 0, auto_pause_on_expired: true });
  // Keep the draft text until validation. Clamping -1 or rounding 0.1 to 0
  // on blur would silently remove a limit from every selected account.
  const batchNumberValue = (field, raw) => {
    const text = String(raw ?? "").trim();
    if (!(field.integer ? /^\d+$/ : /^(?:\d+(?:\.\d+)?|\.\d+)$/).test(text)) return NaN;
    const n = Number(text);
    if (!Number.isFinite(n) || (field.max != null && n > field.max) || (n===0 && /[1-9]/.test(text))) return NaN;
    return n;
  };

  const Pool = {
    components: { Load, AdminIntro, Channels, AccountSetup, BarChart, Ic, GPTSettings, GPTOperations, GPTPAT, SiteUsage: P.LiveUsageMetrics },
    setup() {
      const query = new URLSearchParams(typeof location==="undefined" ? "" : location.hash.split("?")[1] || "");
      const connect = query.get("connect")==="1" || query.has("provider");
      const position = connect ? {} : poolPosition(), saved = position.list;
      const useLink = !saved && !position.expired;
      const channelPanel = ref(null);
      const rows = ref([]), total = ref(0), summary = ref({ totals: {}, channels: [] });
      const options = ref({ channels: [], groups: [], proxies: [] });
      const filters = reactive({ q: "", pool_kind: "account", channel: null, account_type: null, status: null,
        group_id: null, schedulable: null, privacy_mode: null, ...saved?.filters });
      const page = ref(saved?.page || 1), pageSize = ref(saved?.size || 20);
      const defaultSort = { key: "id", order: "desc" };
      const sort = reactive({ ...defaultSort, ...saved?.sort });
      const hasSort = computed(() => sort.key !== defaultSort.key || sort.order !== defaultSort.order);
      const selected = ref([]), allResults = ref(false), loading = ref(true), error = ref(""), updatedAt = ref(0);
      const busy = reactive(new Set()), autoSecs = ref(readPreference("auto", 0)), countdown = ref(autoSecs.value);
      const defaultHidden = kind => ["id","week","groups","proxy","rate","created","note","last_used_at","priority",
        ...(kind==="key"?["account_expires_at","usage"]:[])];
      const layout = ref(readPreference("layout",window.innerWidth <= 760 ? "cards" : "list"));
      watch(layout,v=>writePreference("layout",v));
      const hasFilters = computed(()=>Object.keys(filters).some(k=>k!=="pool_kind" && !!filters[k]));
      const expanded = ref(saved?.expanded ?? false);
      let preferInventory = !saved;
      const hidden = ref(readPreference("hidden-v2-" + filters.pool_kind, defaultHidden(filters.pool_kind)));
      const syncing = reactive({}), syncErrors = reactive({}), now = ref(Math.floor(Date.now() / 1000));
      const syncQueue = [], syncPending = new Map();
      let syncActive = 0;
      const editor = reactive({ show: false, id: null, sourceId: null, form: blankForm(), error: "", saving: false });
      const setupIds=ref([]);
      const setupImported=result=>{ setupIds.value=importedIds(result); };
      const syncMappings=async id=>{
        delete modelCatalog[id];
        await Promise.all([reload(),loadOptions()]);
        if (showingAccount(id)) await readDetailAccount(id);
      };
      const patShow = ref(false), editKey = ref(0), resetRow = ref(null);
      const detail = reactive({ show: false, row: null, tab: "info", loading: false, error: "", stats: null, history: [], plan: null });
      const test = reactive({ show: false, checking: false, row: null, model: null, kind: "chat", prompt: "画一只坐在窗边的橘猫，柔和自然光，简洁插画风格，不要文字。", result: null, running: false, elapsed: 0, progress: "", error: "" });
      let testTimer, testAbort;
      const planForm = reactive({ model: "", interval_seconds: 3600, enabled: false });
      const modelCatalog = reactive({}), modelLoading = reactive({}), modelPending = new Map(), modelTimers = new Map();
      // The GET catalog already reflects channel pauses and account policy.
      // A detection POST returns the raw manifest. When a newer account read
      // follows either request it decides which options are still eligible.
      const configuredChoices = (row, models = []) => {
        const labels = new Map(models.map(model => [model.id, model]));
        return (row.test_models ?? row.models).map(id => labels.get(id) || { id, name: id });
      };
      const chatChoices = row => row.channel_type === "gpt" ? modelCatalog[row.id]?.models || [] : configuredChoices(row);
      const modelsFor = (row, kind = "chat") => row ? [
        ...(kind === "image" ? ((modelCatalog[row.id] || {}).image_models || []) : []),
        ...chatChoices(row)]
        .map((model) => ({ label: (model.backend === "web" ? model.name : model.id + (kind === "image" ? " · Codex 生图工具" : "")) + (model.hidden ? " · 隐藏" : "") +
          (model.test_status ? " · " + ({ verified: "已验证", busy: "上次繁忙", failed: "上次失败", untested: "未测试" }[model.test_status] || "未测试") : ""), value: model.id })) : [];
      // An open plan retains its own account snapshot and unsaved choices.
      const planOptions = computed(() => {
        const row = detail.row;
        if (!row) return [];
        const labels = new Map(modelsFor(row).map(option => [option.value, option]));
        return (row.test_models ?? row.models).map(id => labels.get(id) || { label: id, value: id });
      });
      const modelScan = (row) => (row && modelCatalog[row.id] || {}).scan || {};
      // A detection can complete after closing either dialog. Refresh the
      // visible list row independently of the lifetime of the detail drawer.
      const accountReads = new Map();
      let pendingPage;
      const showingAccount = id => !destroyed && detail.show && detail.row?.id === id;
      // Detail reads and completed syncs share one slot per account. Either
      // can finish last while an older page request is still outstanding.
      const rememberAccount = (id, account, synced) => pendingPage?.updates.set(id, { account, synced });
      const sameIds = (a, b) => a === b || (Array.isArray(a) && a.length === b?.length && a.every((id, i) => id === b[i]));
      const editKeys = Object.keys(blankForm()).filter(k => !["credentials", "channel", "identity"].includes(k));
      const savedKeys = [...editKeys, "identity", "model_routes", "gpt_settings", "privacy_mode", "temp_reason"];
      const sameField = (a, b, key) => a[key] === b[key] ||
        (key === "group_ids" && sameIds(a[key], b[key])) ||
        ((key === "gpt_settings" || key === "model_routes") && JSON.stringify(a[key]) === JSON.stringify(b[key]));
      const editorFields = [...Object.keys(blankForm()), "gpt_settings"];
      const editorDirty = computed(() => editor.show && editorFields.some(key => !sameField(editor.form, editor.initial, key)));
      P.useAdminDraftGuard(editorDirty);
      // Edits, syncs, probes and settlements advance independently. A full explicit subset
      // and inheritance can have identical models and channel versions.
      const accountOrder = (listed, received) => {
        const edit = (listed.updated_at || 0) - (received.updated_at || 0);
        const sync = (listed.gpt_sync?.attempted_at || 0) - (received.gpt_sync?.attempted_at || 0);
        const check = (listed.last_check || 0) - (received.last_check || 0);
        const used = (listed.last_used_at || 0) - (received.last_used_at || 0);
        const pageNewer = Math.max(edit, sync, check, used) > 0;
        const detailNewer = Math.min(edit, sync, check, used) < 0;
        if (pageNewer || detailNewer) {
          // Conflicting clocks or independent same-second updates cannot
          // be ordered by a larger counter or by the response arrival time.
          if ((pageNewer && detailNewer) || (!check && listed.last_error !== received.last_error) ||
              (!edit && savedKeys.some(k => !sameField(listed, received, k))) ||
              (!used && ["today", "week", "total_usage"].some(
                k => JSON.stringify(listed[k]) !== JSON.stringify(received[k])))) return "retry";
          return pageNewer ? "page" : "account";
        }
        // Manual upstream actions and same-second writes can change any
        // persisted field without advancing a clock. Compare only colliding
        // snapshots, ignoring live counters and the token countdown.
        const keys = new Set([...Object.keys(listed), ...Object.keys(received)]);
        for (const k of keys) {
          if (k === "inflight" || k === "current_rpm" || k === "expires_in" || listed[k] === received[k]) continue;
          if (JSON.stringify(listed[k]) !== JSON.stringify(received[k])) return "retry";
        }
        return "same";
      };
      // A detail may cross a change made in another window after the page
      // settled. Re-evaluate membership, totals and stock only when affected.
      const differentModels = (old, next) => !sameIds(old.models, next.models) || !sameIds(old.test_models, next.test_models);
      // A page-only response can already show a new GPT catalog while the
      // embedded probe plan still belongs to the previous report.
      const refreshReport = (batch) => {
        if (pendingPage?.full) pendingPage.stale = true;
        else if (batch) batch.refresh = true;
        else {
          channelRevision++;
          queueReload();
        }
      };
      const refreshChangedCatalog = (before, after, revision, batch) => {
        if (!before || !channelPanel.value?.loadDashboard || revision !== channelRevision ||
            (after && !differentModels(before, after))) return;
        refreshReport(batch);
      };
      const affectsPage = (old, next, overlapping = false) => {
        const order = sort.key === "token_exp" ? "expires_at" : sort.key;
        // An overlapping pause can mask a limit in both label and readiness.
        // Compare the snapshot flag so clearing an expired limit stays local.
        if ([order, "channel", "account_type", "status", "paused", "expired", "expiry_warning",
              "schedulable", "temp_until", "status_label", "upstream_limited"].some(k => old[k] !== next[k])) return true;
        if (filters.q && (old.name !== next.name || old.note !== next.note || old.identity !== next.identity)) return true;
        if (filters.privacy_mode && old.privacy_mode !== next.privacy_mode) return true;
        if (filters.group_id && !sameIds(old.group_ids, next.group_ids)) return true;
        // The channel editor versions the raw selection, including a switch
        // from an explicit full list to inheritance with identical models.
        if (channelPanel.value && next.channel_type !== "gpt" &&
            (!sameField(old, next, "model_routes") || !sameIds(old.group_ids, next.group_ids))) return true;
        // Offline channels still offer manual probes. Their online scheduling
        // flag stays false even when an account starts contributing to stock.
        const modelsChanged = differentModels(old, next);
        if (next.channel_type === "gpt" && !overlapping) return !!channelPanel.value?.loadDashboard && modelsChanged;
        return ["model_version", "auto_pause_on_expired", "proxy_id", "has_api_key", "quota_limit",
          "quota_daily_limit", "quota_weekly_limit", "window_cost_limit"].some(k => old[k] !== next[k]) ||
          modelsChanged;
      };
      const readDetailAccount = (id, updateList = false, batch) => {
        const drawer = showingAccount(id) ? detailRequestSeq : null;
        const listSeq = requestSeq, listAtStart = rows.value;
        // Keep the winner until all overlapping reads for this account settle.
        // A superseded caller (including a model detection) needs that result too.
        const reads = accountReads.get(id) || { pending: 0, updateList: false };
        accountReads.set(id, reads);
        reads.pending++;
        reads.updateList ||= updateList;
        const request = api("GET", root + "/accounts/" + id).then(({ account }) => {
          if (destroyed) return;
          if (reads.latest !== request) return reads.latest;
          const currentDrawer = drawer === detailRequestSeq && showingAccount(id);
          if (!currentDrawer && !reads.updateList) return;
          const index = rows.value.findIndex(r => r.id === id);
          const visible = rows.value[index];
          if (visible && listAtStart !== rows.value) {
            const order = accountOrder(visible, account);
            if (order === "retry" || (order === "same" && affectsPage(visible, account, true))) {
              return readDetailAccount(id, reads.updateList, batch);
            }
            if (order === "page") account = visible;
          }
          if (currentDrawer) detail.row = account;
          if (listSeq === requestSeq || currentDrawer) {
            rememberAccount(id, account, false);
            if (visible) {
              if (!pendingPage?.full && affectsPage(visible, account)) refreshReport(batch);
              rows.value[index] = account;
            }
          }
          return account;
        }, error => {
          if (reads.latest !== request) return reads.latest;
          throw error;
        }).finally(() => {
          if (--reads.pending === 0) accountReads.delete(id);
        });
        reads.latest = request;
        return request;
      };
      let testOpenSeq = 0, historyRequestSeq = 0;
      const loadTestModels = (row, detect = false, mode = "cached") => {
        if (!row || row.channel_type !== "gpt") return Promise.resolve();
        const seq = testOpenSeq;
        const sameTest = () => !destroyed && seq === testOpenSeq && test.show && test.row?.id === row.id;
        const prior = modelPending.get(row.id);
        if (prior && mode !== "open") return prior.promise;
        // Each opening needs a new filtered catalog. Let a detection finish
        // writing the manifest first, but never reuse an earlier GET.
        if (prior?.detect) return prior.promise.then(() => {
          if (sameTest()) return loadTestModels(row, false, "open");
        });
        if (!sameTest() && !detect && mode === "cached" && modelCatalog[row.id] && !modelScan(row).running) return Promise.resolve();
        if (sameTest() && detect) test.checking = true;
        clearTimeout(modelTimers.get(row.id));
        modelLoading[row.id] = true;
        const task = { detect };
        const current = () => !destroyed && modelPending.get(row.id) === task;
        task.promise = api(detect ? "POST" : "GET", root + "/accounts/" + row.id + "/models" + (detect ? "/detect" : ""))
          .then(async (data) => {
            if (!current()) return;
            if (data.scan?.running) modelTimers.set(row.id, setTimeout(() => loadTestModels(row, false, "refresh"), 1500));
            else if ((detect || mode === "refresh" || data.allow_custom === false) &&
                !data.error && !data.scan?.error &&
                (showingAccount(row.id) || (detect && data.allow_custom === false))) {
              let account;
              // Opening a plan starts its account and catalog reads together.
              // Reuse the account if the selections agree, otherwise reconcile
              // them after both responses instead of trusting arrival order.
              if (!detect && mode === "plan") {
                await accountReads.get(row.id)?.latest;
                if (!current() || !showingAccount(row.id)) return;
                const visible = detail.row;
                const ids = visible.test_models ?? visible.models;
                if (ids && ids.length === data.models?.length && ids.every((id, i) => id === data.models[i].id))
                  account = visible;
              }
              // The detection committed before this detail read. A sort can
              // already show the new row without refreshing the channel plan.
              const revision = channelRevision;
              try {
                account ??= await readDetailAccount(row.id, true);
              } finally {
                if (detect && current()) refreshChangedCatalog(row, account, revision);
              }
              if (!current() || !account) return;
              if (data.allow_custom === false) data = { ...data, models: configuredChoices(account, data.models) };
              if (sameTest()) test.row = account;
              if (showingAccount(row.id) && !detail.plan && !planOptions.value.some(o => o.value === planForm.model))
                planForm.model = planOptions.value[0]?.value || "";
            }
            modelCatalog[row.id] = data;
            if (sameTest() && !test.running) {
              const choices = modelsFor(test.row, test.kind);
              if (!test.model || (data.allow_custom === false && !choices.some(o => o.value === test.model)))
                test.model = choices[0]?.value || null;
            }
          })
          .catch((e) => {
            if (!current()) return;
            if (sameTest() && test.checking) test.model = null;
            const previous = mode === "refresh" && sameTest() ? modelCatalog[row.id] : null;
            modelCatalog[row.id] = { ...previous, error: e.message };
          })
          .finally(() => {
            if (!current()) return;
            if (sameTest()) test.checking = false;
            modelLoading[row.id] = false;
            modelPending.delete(row.id);
          });
        modelPending.set(row.id, task); return task.promise;
      };
      const modelHint = (row) => {
        if (row?.shared_key) return "共享 Key · 仅测试所选账号，会使用贡献者的上游额度";
        if (!row || row.channel_type !== "gpt") return "使用此渠道配置的对话模型";
        const catalog = modelCatalog[row.id] || {};
        const scan = catalog.scan || {};
        if (scan.running) return "检测 " + scan.done + " / " + scan.total + (scan.current ? " · " + scan.current : " · 正在同步候选型号");
        if (catalog.error || scan.error) return catalog.error || scan.error;
        const choices = chatChoices(row), count = choices.length;
        const verified = choices.filter(model => model.test_status === "verified").length;
        if (!count && catalog.allow_custom === false) return "此账号当前没有可测试的对话模型。";
        return count ? "可选 " + count + " 个型号 · " + verified + " 个已验证。" + (catalog.allow_custom ? "可选择或输入模型 ID 测试。" : "") : "暂无模型目录，点击“检测可用模型”同步上游。";
      };
      const batch = reactive({ show: false, action: "", model: null, pool_kind: null, targets: [], ready: false, submitted: false, running: false, error: "", done: 0, singleDelete: false, edit: false });
      const batchModelOptions = computed(() => {
        const counts = new Map();
        for (const row of batch.targets) {
          for (const id of new Set(row.test_models || [])) counts.set(id, (counts.get(id) || 0) + 1);
        }
        return Array.from(counts, ([id, count]) => ({
          value: id, label: id + "  ·  " + nf(count) + " / " + nf(batch.targets.length) + " 个账号", count,
        })).sort((a, b) => b.count - a.count || a.value.localeCompare(b.value));
      });
      const matchesBatchModel = row => !batch.model || row.test_models?.includes(batch.model);
      const batchTargets = computed(() => batch.action === "test" && batch.model
        ? batch.targets.filter(matchesBatchModel) : batch.targets);
      const canRunBatch = computed(() => batch.show && batch.ready && !batch.submitted && batchTargets.value.length > 0);
      const failedResults = ref([]);
      const canReviewFailedEdits = computed(() => batch.show && batch.edit && batch.ready && batch.submitted &&
        !batch.running && batch.done === batch.targets.length && failedResults.value.length > 0 &&
        batch.pool_kind === filters.pool_kind && sameIds(selected.value, failedResults.value.map(row => row.id)));
      const batchPageSize = 100, targetPage = ref(1), failurePage = ref(1);
      const batchPage = (items, page) => items.slice((page - 1) * batchPageSize, page * batchPageSize);
      const visibleTargets = computed(() => batchPage(batch.targets, targetPage.value));
      const batchForm = reactive(blankBatchForm());
      const batchFields = reactive(Object.fromEntries(Object.keys(batchForm).map(key => [key, false])));
      const pausing = reactive({ show: false, row: null, minutes: 60, reason: "", saving: false });
      const proxy = reactive({ show: false, name: "", url: "", running: false, error: "" });
      const proxyTests = reactive({});
      const oauth = reactive({ show: false, row: null, proxy_id: null, session_id: "", auth_url: "", callback_url: "", running: false, error: "" });
      let requestSeq = 0, batchRequestSeq = 0, detailRequestSeq = 0, reloadTimer, autoTimer, destroyed = false;
      const params = () => Object.assign({}, filters, { sort: sort.key, order: sort.order,
        limit: pageSize.value, offset: (page.value - 1) * pageSize.value });
      let optionsRead;
      const loadOptions = () => {
        // A channel edit or import may supersede a manual refresh. Its options
        // must also be the ones used by callers waiting to focus a channel.
        const request = api("GET", root + "/options").then(data => {
          if (optionsRead !== request) return optionsRead;
          if (!destroyed) options.value = data;
        }, error => {
          if (optionsRead !== request) return optionsRead;
          throw error;
        });
        optionsRead = request;
        return request;
      };
      let initialized = false, channelRefresh;
      let channelRevision = 1, receivedRevision = 0, forcePending = false;
      const initPool = async () => {
        await loadOptions();
        const requested = useLink && query.get("channel");
        const channels = options.value.channels;
        if (connect || useLink && query.get("section")==="channels") {
          resetFilters();
          switchPool("key");
        }
        const target = channels.find(c => c.name === (requested || filters.channel));
        if (requested) { preferInventory = false; resetFilters(); }
        if (filters.channel && !target) {
          filters.account_type = null;
          filters.privacy_mode = null;
        }
        if (target?.pool_kinds?.length && !target.pool_kinds.includes(filters.pool_kind))
          switchPool(target.pool_kinds[0]);
        else if (!channelOptions.value.length && channels.some(c => c.pool_kinds?.length))
          switchPool(channels.find(c => c.pool_kinds?.length).pool_kinds[0]);
        filters.channel = channelOptions.value.some(c => c.value === target?.name) ? target.name : null;
        if (requested && !filters.channel) msg.warning("此渠道不在号池中，已显示全部渠道");
        await Vue.nextTick();
        clearTimeout(reloadTimer);
        initialized = true;
      };
      const reconcileDetails = (accounts, { updates }) => {
        if (!updates.size) return false;
        for (const [i, row] of accounts.entries()) {
          const update = updates.get(row.id);
          if (!update) continue;
          updates.delete(row.id);
          const { account, synced } = update;
          const order = accountOrder(row, account);
          if (order === "page") continue;
          if (order === "retry" || affectsPage(row, account, true)) return true;
          if (synced && order === "same") continue;
          // A live RPM counter or token countdown need not restart a report.
          accounts[i] = account;
        }
        // Off-page background syncs do not affect the current selection.
        return Array.from(updates.values()).some(update => !update.synced);
      };
      const reload = async (forceSync = false, refreshChannels = true) => {
        clearTimeout(reloadTimer);
        const seq = ++requestSeq;
        // The winning page inherits outstanding refreshes, even if a new
        // filter takes over while options or channel groups are loading.
        if (refreshChannels) channelRevision++;
        if (forceSync === true) forcePending = true;
        loading.value = true; error.value = "";
        try {
          if (!initialized) await initPool();
          else if (refreshChannels && forceSync === true) await loadOptions();
          if (seq !== requestSeq || destroyed) return;
          const panel = channelPanel.value;
          const revision = channelRevision;
          const full = panel?.loadDashboard && (revision !== receivedRevision || panel.error);
          const query = params(), summaryPath = root + "/summary" + qs({...filters,status:null});
          query.view = full ? "dashboard" : "page";
          const path = root + qs(query);
          // A newer account read can affect membership, totals and the channel
          // report. Only repeat an overlapping read, using the same filters.
          const readPage = async () => {
            const read = { full: !!full, channel: query.channel, stale: false, updates: new Map() };
            pendingPage = read;
            let list;
            do {
              read.stale = false;
              read.updates.clear();
              list = await api("GET", path);
              list.summary ??= await api("GET", summaryPath);
            } while (seq === requestSeq && !destroyed && revision === channelRevision &&
                (read.stale || reconcileDetails(list.accounts, read)));
            return list;
          };
          const pending = readPage();
          if (full) channelRefresh = panel.loadDashboard(pending, revision);
          const list = await pending;
          if (seq !== requestSeq || destroyed || revision !== channelRevision) return;
          // The report covers every page. The panel can finish loading its
          // groups independently while later pages reuse this report.
          if (full) receivedRevision = revision;
          const counts = list.summary;
          if (preferInventory && !hasFilters.value && !list.total && filters.pool_kind==="account" &&
              (counts.categories?.key || options.value.channels.some(c=>c.pool_kinds?.includes("key")))) {
            preferInventory=false;
            switchPool("key");
            return;
          }
          preferInventory=false;
          const maxPage = Math.max(1, Math.ceil(list.total / pageSize.value));
          if (page.value > maxPage) { page.value = maxPage; return; }
          rows.value = list.accounts; total.value = list.total; summary.value = counts;
          if (detail.show) {
            const refreshed = rows.value.find(row => row.id === detail.row?.id);
            if (refreshed) detail.row = refreshed;
          }
          updatedAt.value = list.generated_at;
          queueVisibleSync(list.accounts, forcePending);
          forcePending = false;
        } catch (e) { if (seq === requestSeq) error.value = e.message; }
        finally {
          if (seq === requestSeq) {
            pendingPage = null;
            loading.value = false;
            drainSync();
          }
        }
      };
      const queueReload = (delay = 0) => { clearTimeout(reloadTimer); reloadTimer = setTimeout(()=>reload(false,false), delay); };
      const clearSelection = () => { selected.value = []; allResults.value = false; };
      // Invalidate the old page immediately. Only the next network read is
      // debounced, so neither layout can select rows outside the new filters.
      watch(() => ({ ...filters }), (next, before) => {
        page.value = 1;
        clearSelection();
        if (!initialized) return;
        requestSeq++;
        pendingPage = null;
        rows.value = []; total.value = 0;
        loading.value = true; error.value = "";
        if (Object.keys(next).some(key => key !== "status" && next[key] !== before[key])) {
          summary.value = { totals: {}, categories: summary.value.categories, channels: [] };
          updatedAt.value = 0;
        }
        queueReload(300);
      }, { flush: "sync" });
      watch(pageSize, () => { page.value = 1; });
      watch([page, pageSize], () => queueReload());
      watch(() => JSON.stringify(sort), () => { page.value = 1; queueReload(); });
      watch([filters,page,pageSize,sort,expanded,()=>detail.show,()=>detail.row?.id,()=>detail.tab], () => {
        if (!initialized || destroyed || !position.owns?.() || position.hash!==location.hash) return;
        position.list = { filters:{...filters}, page:page.value, size:pageSize.value, sort:{...sort}, expanded:expanded.value,
          detail:detail.show && detail.row ? { id:detail.row.id, channel:detail.row.channel, tab:detail.tab } : null };
      });
      watch(autoSecs, (v) => { countdown.value = v; writePreference("auto", v); });
      watch(hidden, (v) => writePreference("hidden-v2-" + filters.pool_kind, v), { deep: true });
      const focusChannel = (name) => {
        const target=options.value.channels.find(c=>c.name===name);
        if (target?.pool_kinds?.length && !target.pool_kinds.includes(filters.pool_kind)) switchPool(target.pool_kinds[0]);
        resetFilters();
        filters.channel=name;
        page.value=1;
        clearSelection();
      };
      const filterInventory = name => {
        // A Key filter composes with the current search, just like the channel
        // selector. Imports still focus the new inventory without old filters.
        if (filters.pool_kind === "key") filters.channel = name;
        else focusChannel(name);
      };
      const channelsChanged = async (name) => {
        try {
          await loadOptions();
          if (name) focusChannel(name);
          else if (!channelOptions.value.some(o=>o.value===filters.channel)) filters.channel=null;
          await Vue.nextTick();
          clearTimeout(reloadTimer);
          await reload();
          // The panel applies its inventory only after groups arrive. If
          // another refresh took over, use that row for the post-import test.
          let pending;
          do {
            pending = channelRefresh;
            await pending;
          } while (pending !== channelRefresh);
          return !destroyed && !error.value;
        } catch(e) { error.value=e.message; return false; }
      };
      const closeConnect = name => {
        if (connect) location.replace("#/"+P.adminPath("pool",name ? {channel:name} : {}));
      };
      const channelsOnly = computed(()=>!loading.value && !error.value && !total.value && channelPanel.value?.view?.length &&
        !filters.status && !filters.account_type && !filters.group_id && !filters.schedulable && !filters.privacy_mode && !filters.q);
      const modalOpen = computed(() => channelPanel.value?.busy || editor.show || detail.show || test.show || batch.show || proxy.show || pausing.show || oauth.show);
      watch(() => detail.tab, (tab) => { if (tab === "tests" && detail.show) loadTestModels(detail.row, false, "refresh"); });
      onMounted(async () => {
        await reload();
        if (destroyed) return;
        if (!connect && !detailRequestSeq && (saved?.detail || useLink && query.has("account_id")))
          openLinkedAccount(saved?.detail);
        autoTimer = setInterval(() => {
          const currentTime = Math.floor(Date.now() / 1000);
          if (currentTime - now.value >= 60) now.value = currentTime;
          if (!autoSecs.value || loading.value || modalOpen.value || document.hidden) return;
          countdown.value -= 1;
          if (countdown.value <= 0) { countdown.value = autoSecs.value; reload(); }
        }, 1000);
      });
      onUnmounted(() => { destroyed = true; requestSeq++; clearTimeout(reloadTimer); clearInterval(autoTimer); clearInterval(testTimer); testAbort?.abort(); modelTimers.forEach(clearTimeout); });
      const channelOptions = computed(() => options.value.channels.filter((c) => !c.pool_kinds || c.pool_kinds.includes(filters.pool_kind))
        .map((c) => ({ label: c.name + (c.loaded ? "" : "（未加载）"), value: c.name })));
      const typeOptions = computed(() => Object.keys(TYPE).filter((key) => filters.pool_kind === "key" ? key === "apikey" : key !== "apikey")
        .map((key) => ({ label: TYPE[key], value: key })));
      const groupOptions = computed(() => options.value.groups.map(g=>({label:g.name+(g.key_access==="exclusive"?" · 专属":""),value:g.id})));
      const proxyOptions = computed(() => options.value.proxies.map((p) => ({ label: p.address ? p.name + " · " + p.address : p.name, value: p.id, disabled: !p.enabled })));
      const groupNames = (ids) => ids.length ? ids.map((id) => (options.value.groups.find((g) => g.id === id) || {}).name || "#" + id).join("、") : "未绑定分组";
      const selectedChannel = computed(() => options.value.channels.find((c) => c.name === editor.form.channel));
      const editorGroups=computed(()=>{
        const ids=selectedChannel.value?.group_ids;
        return ids?groupOptions.value.filter(o=>ids.includes(o.value)):groupOptions.value;
      });
      const batchGroups=computed(()=>{
        const names=new Set(batch.targets.map(row=>row.channel));
        const limits=options.value.channels.filter(c=>names.has(c.name) && c.group_ids).map(c=>new Set(c.group_ids));
        return groupOptions.value.filter(o=>limits.every(ids=>ids.has(o.value)));
      });
      const batchEditIssue = computed(() => {
        if (!batch.edit || !canRunBatch.value) return "";
        if (!Object.values(batchFields).some(Boolean)) return "请选择至少一个要修改的字段，其他设置保持原值。";
        for (const field of batchNumbers) {
          if (!batchFields[field.key]) continue;
          if (!Number.isFinite(batchNumberValue(field, batchForm[field.key])))
            return "请填写" + field.label + "（" + field.hint + "）。";
        }
        if (batchFields.group_ids && batchForm.group_ids?.some(id=>!batchGroups.value.some(g=>g.value===id)))
          return "只能选择所有目标渠道都允许的用户分组";
        return "";
      });
      const editingGpt = computed(() => (editor.id || editor.sourceId ? editor.form : selectedChannel.value)?.channel_type === "gpt");
      watch(() => editor.form.channel, () => {
        if (!editor.id && !editor.sourceId) {
          editor.form.account_type = filters.pool_kind === "key" ? "apikey" : editingGpt.value ? "oauth" : "token";
          editor.form.group_ids=[...(selectedChannel.value?.group_ids||[])];
        }
      });
      const counts = computed(() => summary.value.totals || {});
      const setFilterStatus = (s) => { filters.status = filters.status === s ? null : s; };
      const resetFilters = () => Object.keys(filters).forEach((k) => { if (k !== "pool_kind") filters[k] = k === "q" ? "" : null; });
      const switchPool = (kind) => {
        if (filters.pool_kind === kind) return;
        resetFilters(); filters.pool_kind = kind;
        hidden.value = readPreference("hidden-v2-" + kind, defaultHidden(kind));
      };
      const drainSync = () => {
        while (!destroyed && syncActive < 2 && syncQueue.length) {
          const job = syncQueue.shift(); syncActive++; syncing[job.id] = true;
          const original = rows.value.find(r => r.id === job.id);
          const originalDetail = showingAccount(job.id) ? detail.row : null;
          api("POST", root + "/accounts/" + job.id + "/sync", { force: job.force }).then(async (data) => {
            if (destroyed || !data.account) return data;
            syncErrors[job.id] = Object.values(data.errors || {}).join("；");
            // A drawer read or model change can overlap the sync commit.
            // Reconcile both views from the server only on that collision.
            const index = rows.value.findIndex(r => r.id === job.id);
            const inDrawer = showingAccount(job.id);
            const revision = channelRevision, before = original || originalDetail || job.catalog;
            if ((index >= 0 && rows.value[index] !== original) || (inDrawer && detail.row !== originalDetail) ||
                accountReads.has(job.id)) {
              let current;
              try {
                current = await readDetailAccount(job.id, true, job.batch);
              } finally {
                if (!destroyed) refreshChangedCatalog(before, current || data.account, revision, job.batch);
              }
            } else {
              if (index >= 0) {
                const old = rows.value[index];
                const unrelated = pendingPage && !pendingPage.full && pendingPage.channel &&
                  pendingPage.channel !== old.channel && pendingPage.channel !== data.account.channel;
                if (pendingPage && !unrelated) {
                  if (affectsPage(old, data.account, true)) pendingPage.stale = true;
                  else rememberAccount(job.id, data.account, true);
                } else if (!pendingPage && affectsPage(old, data.account)) {
                  refreshReport(job.batch);
                }
                rows.value[index] = data.account;
              }
              if (inDrawer) detail.row = data.account;
              refreshChangedCatalog(before, data.account, revision, job.batch);
            }
            return data;
          }).catch((e) => { if (!destroyed) syncErrors[job.id] = e.message; }).then((data) => {
            syncActive--; syncing[job.id] = false; syncPending.delete(job.id); job.resolve(data);
            // Let active syncs finish. Resume queued jobs after publishing the page,
            // so the old page cannot invalidate every successive list request.
            if (!pendingPage || destroyed) drainSync();
          });
        }
        if (destroyed) while (syncQueue.length) { const job = syncQueue.shift(); syncPending.delete(job.id); job.resolve(); }
      };
      const syncAccount = (row, force = false, batch) => {
        if (row.channel_type !== "gpt") return Promise.resolve();
        if (syncPending.has(row.id)) return syncPending.get(row.id);
        const catalog = { models: row.models, test_models: row.test_models };
        const promise = new Promise((resolve) => { syncQueue.push({ id: row.id, catalog, force, batch, resolve }); });
        syncPending.set(row.id, promise); drainSync(); return promise;
      };
      const queueVisibleSync = async (list, force = false) => {
        // Update each row as soon as it completes. Recompute shared totals
        // and the channel report once for this page of syncs.
        const batch = { refresh: false }, jobs = [];
        for (const row of list) {
          if (row.channel_type !== "gpt") continue;
          const snapshot = row.gpt_sync || {};
          const delay = Object.keys(snapshot.errors || {}).length ? 60 : 300;
          if (force || !snapshot.attempted_at || Date.now() / 1000 - snapshot.attempted_at >= delay)
            jobs.push(syncAccount(row, force, batch));
        }
        await Promise.all(jobs);
        if (!destroyed && batch.refresh) refreshReport();
      };
      const syncMessage = (row) => syncErrors[row.id] || Object.values((row.gpt_sync || {}).errors || {}).join("；");
      const resetText = (value) => {
        if (!value) return "—";
        const seconds = Math.max(0, value - now.value);
        if (!seconds) return "到期";
        return seconds >= 86400 ? Math.ceil(seconds / 86400) + "d" : seconds >= 3600 ? Math.ceil(seconds / 3600) + "h" : Math.ceil(seconds / 60) + "m";
      };
      // costed counts recorded account_cost values, including an explicit zero.
      const accountCost = u => !(u.costed > 0) ? "—" :
        (u.costed < u.requests ? "部分 " : "") + usd(u.cost);
      const costCoverage = u => !u.requests ? "暂无请求" : "已记录 " + nf(u.costed) + " / " + nf(u.requests) + " 次";
      const gptTotal = (r) => {
        const u = r.total_usage || {};
        const std = u.standard_cost || 0;
        const pct = (v) => std > 0 ? " (" + (v / std * 100).toFixed(1) + "%)" : "";
        const cost = accountCost(u) + (u.costed > 0 && u.costed === u.requests ? pct(u.cost) : "");
        return h("div", { class: "pool-gpt-metrics", role: "group", "aria-label": "GPT 累计用量" }, [
          ["response", "请求", nf(u.requests), "requests",
           "累计请求 " + nf(u.requests)],
          ["database", "Token（含缓存读写）", compact(u.tokens), "tokens",
           "累计Token " + nf(u.tokens) + " · 含缓存读写,缓存单价通常仅为输入价的 1/10"],
          ["wallet", "账号计费", cost, "account",
           "累计账号计费 " + cost + " · " + costCoverage(u) + " · 官方原价 " + usd(std)],
          ["user", "用户计费", usd(u.user_cost) + pct(u.user_cost), "user",
           "累计用户计费 " + usd(u.user_cost) + pct(u.user_cost) + " · 官方原价 " + usd(std)],
        ].map(([icon, label, value, tone, tip]) => usageHint(tip,
          [ic(icon, 16), h("b", value)], { class: "pool-gpt-metric pool-gpt-metric-" + tone })));
      };
      const gptWindow = (r, key) => {
        const window = (r.upstream_usage || {})[key], label = key === "five_hour" ? "5h" : "7d";
        const value = window && window.utilization;
        const stale = !!(window && window.reset_at && window.reset_at <= now.value);
        const percent = stale ? "↻" : value == null ? "—" : Math.round(value * 10) / 10 + "%";
        const tone = stale || value == null ? "unknown" : value >= 90 ? "danger" : value >= 75 ? "warning" : key;
        const stats = (r.usage_windows || {})[key] || (window && window.window_stats);
        const description = label + " 窗口：" + (stale ? "已到重置时间，等待同步" : value == null ? "上游未提供用量" : percent + " 已用") +
          "；" + (window && window.reset_at ? "重置于 " + clock(window.reset_at) : "重置时间未知");
        return usageHint(description, [
          h("span", { class: "pool-window-label " + key }, label),
          h("span", { class: "pool-quota-track" + (tone === "unknown" ? " is-unknown" : "") }, [
            h("i", { class: tone, style: { width: value == null || stale ? "0%" : Math.min(100, Math.max(0, value)) + "%" } })]),
          h("b", { class: "pool-window-percent " + tone }, percent),
          h("span", { class: "pool-window-reset" }, [ic("clock", 12), resetText(window && window.reset_at)]),
        ], { class: "pool-gpt-window-hint", tip: [h("div", description), stats && (stats.requests || stats.tokens || stats.cost || stats.user_cost) ? h("div", { class: "pool-window-tip-stats" }, [
          h("span", "本站已记录请求 " + nf(stats.requests) + " · Token " + nf(stats.tokens)),
          h("span", "账号计费 " + accountCost(stats) + " · " + costCoverage(stats) +
            " · 用户计费 " + usd(stats.user_cost) + " · 官方原价 " + usd(stats.standard_cost)),
        ]) : null] });
      };
      const creditsValue = (r) => {
        const credits = (r.upstream_usage || {}).credits;
        return !credits ? "—" : credits.unlimited === true ? "∞" : credits.has_credits === false ? "0" : credits.balance == null ? "—" : credits.balance;
      };
      const gptQuota = (r) => {
        const message = syncMessage(r), sync = r.gpt_sync || {}, pending = !!syncing[r.id], usage = r.upstream_usage || {};
        const status = pending ? "同步中" : message ? (sync.updated_at ? "部分同步" : "同步失败") : sync.updated_at ? relTime(sync.updated_at) : "未同步";
        const tone = pending ? "pending" : message ? (sync.updated_at ? "warning" : "danger") : sync.updated_at ? "success" : "unknown";
        const description = message || (sync.updated_at ? "上游数据更新于 " + clock(sync.updated_at) : "尚未同步 GPT 上游资料与用量");
        const windows = ["five_hour", "seven_day"].filter((key) => usage[key] && usage[key].utilization != null);
        const missing = ["five_hour", "seven_day"].filter((key) => !windows.includes(key)).map((key) => key === "five_hour" ? "5h" : "7d");
        const resets = r.gpt_reset_credits;
        const expires = resets && (resets.expirations || []).map(clock).join("；");
        const canReset = !r.parent_account_id && resets && resets.available_count > 0;
        return h("div", { class: "pool-quota-cell pool-gpt-quota" }, [
          ...windows.map((key) => gptWindow(r, key)),
          h("div", { class: "pool-quota-badges" }, [
            usageHint("Codex 积分余额：" + creditsValue(r) + "（积分，与本站费用和额度重置券分别计算）",
              [ic("coins", 13), h("b", creditsValue(r))], { class: "pool-quota-badge credits" }),
            usageHint("可用额度重置券：" + (resets ? resets.available_count + " 张" : "尚未查询") + (expires ? "；到期：" + expires : "") + (canReset ? "；点击使用 1 张重置券" : ""),
              [ic("gift", 13), h("b", resets ? String(resets.available_count) : "—")], {
                class: "pool-quota-badge resets", activate: canReset ? () => { resetRow.value = r; } : undefined }),
            typeof usage.allowed === "boolean" ? usageHint(usage.limit_reached ? "上游报告额度已用尽" : usage.allowed ? "上游额度允许请求" : "上游额度暂不允许请求",
              [ic(usage.allowed && !usage.limit_reached ? "circleCheck" : "alert", 13)],
              { class: "pool-quota-badge " + (usage.allowed && !usage.limit_reached ? "allowed" : "limited") }) : null,
            missing.length ? usageHint("本账号上游未返回 " + missing.join(" / ") + " 用量，未绘制对应进度条；未知不代表用量为 0 或已耗尽。",
              [h("span", missing.join("/") + " —")], { class: "pool-quota-badge missing" }) : null,
          ]),
          h("div", { class: "pool-quota-actions" }, [
            usageHint(description, [ic(pending ? "clock" : message ? "alert" : sync.updated_at ? "circleCheck" : "clock", 13), h("span", status)],
              { class: "pool-sync-status " + tone }),
            h(naive.NButton, { size: "tiny", quaternary: true, circle: true, loading: pending,
              "aria-label": "同步 " + r.name + " 的 GPT 资料与用量", title: "同步 GPT 资料与用量",
              onClick: () => syncAccount(r, true) }, () => ic("refresh", 15)),
          ]),
        ]);
      };
      const changeColumn = (key, checked) => { hidden.value = checked ? hidden.value.filter((k) => k !== key) : hidden.value.concat(key); };
      const updateSort = s => Object.assign(sort, s?.order
        ? {key:s.columnKey, order:s.order === "ascend" ? "asc" : "desc"} : defaultSort);
      const sortChoice = computed({
        get: () => sort.key + "." + sort.order,
        set: value => {
          if (!value) return updateSort(null);
          const [key, order] = value.split(".");
          Object.assign(sort, {key, order});
        },
      });
      const resetList = () => { resetFilters(); updateSort(null); };
      const selectionAction = ref("");
      const selectingAll = computed(() => !!selectionAction.value);
      let selectionSeq = 0;
      // Clear, manual checks and failed-only retries all replace the selection.
      // Invalidate synchronously, even if a preview has already resolved.
      watch(selected, () => {
        selectionSeq++;
        selectionAction.value = "";
        if (batch.show && !batch.singleDelete && !batch.submitted) {
          batch.ready = false;
          batch.error = "已选账号发生变化，请关闭预览并重新选择。";
        }
      }, { flush: "sync" });
      const selectAllResults = async action => {
        if (batch.show || selectingAll.value) return;
        const edit = action === "edit", count = total.value;
        if (edit && (selected.value.length || !count || loading.value || error.value || modalOpen.value)) return;
        const seq = ++selectionSeq, snapshot = JSON.stringify(filters);
        const current = () => !destroyed && seq === selectionSeq && snapshot === JSON.stringify(filters);
        selectionAction.value = edit ? "edit" : "select";
        try {
          const r = await api("POST", root + "/preview", { filters: { ...filters }, ids_only: true });
          if (!current()) return;
          if (edit) {
            if (modalOpen.value || error.value) return;
            const ids = new Set(r.ids);
            if (ids.size !== count || total.value !== count || rows.value.some(row => !ids.has(row.id))) {
              msg.warning("筛选结果已变化，请核对刷新后的列表再试。");
              await reload();
              return;
            }
            // Preview the full scope without leaving it checked on cancel.
            selectionAction.value = "";
            return openBatch("edit", r.ids);
          }
          selected.value = r.ids; allResults.value = r.ids.length > 0;
        } catch (e) {
          if (current()) msg.error(e.message);
        } finally {
          if (seq === selectionSeq) selectionAction.value = "";
        }
      };
      const closeEditor = () => {
        if (editor.saving || (editorDirty.value && !window.confirm("放弃尚未保存的账号修改？"))) return false;
        editor.form.credentials = "";
        editor.show = false;
        return true;
      };
      const openEditor = (row, duplicate = false) => {
        if (editor.saving || (editor.show && !closeEditor())) return;
        editor.id = row && !duplicate ? row.id : null;
        editor.sourceId = duplicate ? row.id : null;
        editor.error = "";
        const initial = Object.assign(blankForm(), row, { credentials: "", group_ids: [...(row?.group_ids || [])], gpt_settings: row?.gpt_settings || {} });
        // A displayed default of 1 is not confirmation of the provider's cost.
        if(!row || (row.rate_multiplier===1 && row.cost_rate_confirmed===false))initial.rate_multiplier=null;
        editor.before = initial;
        editor.form = { ...initial, group_ids: [...initial.group_ids], gpt_settings: JSON.parse(JSON.stringify(initial.gpt_settings)) };
        editKey.value++;
        if (!row) {
          editor.form.channel = filters.channel || channelOptions.value[0]?.value || "";
          editor.form.group_ids=[...(selectedChannel.value?.group_ids||[])];
          editor.form.account_type = filters.pool_kind === "key" ? "apikey" : editingGpt.value ? "oauth" : "token";
        } else if (duplicate) {
          if (row.can_proxy === false || selectedChannel.value?.can_proxy === false) editor.form.proxy_id = null;
          editor.form.identity = "";
          editor.form.name = row.name + "（副本）";
        }
        // Creation and copying prefill fields. The discard check compares the
        // displayed defaults, while writes still use the source snapshot.
        editor.initial = { ...editor.form, group_ids:[...editor.form.group_ids], gpt_settings:initial.gpt_settings };
        editor.show = true;
      };
      const keyExpectations = (row) => (row.managed || row.can_map_models) && row.channel_type !== "gpt"
        ? { expected_model_routes: row.model_routes ?? null, expected_model_version: row.model_version }
        : {};
      const saveEditor = async () => {
        if (!editor.show || editor.saving) return;
        const id = editor.id, seq = detailRequestSeq;
        editor.saving = true; editor.error = "";
        try {
          const body = {};
          if (editor.id || editor.sourceId) {
            body.expected_group_ids = editor.before.group_ids;
            body.expected_paused = editor.before.paused;
            Object.assign(body, keyExpectations(editor.form));
          }
          if (editingGpt.value && editor.id && !sameField(editor.form, editor.before, "gpt_settings"))
            body.gpt_settings = editor.form.gpt_settings;
          for (const k of editKeys) {
            if(k==="rate_multiplier" && editor.form[k]==null && editor.before[k]==null)continue;
            if (!editor.id || !sameField(editor.form, editor.before, k)) body[k] = editor.form[k];
          }
          if (editor.form.credentials.trim()) {
            const text = editor.form.credentials.trim();
            body.credentials = text.startsWith("{") ? JSON.parse(text) : { [editingGpt.value ? "access_token" : "api_key"]: text };
          }
          if (!editor.id) {
            if (!editor.sourceId) body.channel = editor.form.channel;
            body.identity = editor.form.identity.trim();
            if (!body.name.trim()) body.name = body.identity;
            body.pool_kind = filters.pool_kind;
          }
          const path = editor.sourceId ? "/accounts/" + editor.sourceId + "/duplicate" : "/accounts" + (editor.id ? "/" + editor.id : "");
          await api(editor.id ? "PATCH" : "POST",root+path,body);
        } catch (e) { editor.error = e.message; return; }
        finally { editor.saving = false; }
        editor.form.credentials = "";
        editor.show = false;
        if (destroyed) return;
        msg.success("账号已保存");
        const sameDetail = () => id != null && seq === detailRequestSeq && showingAccount(id);
        if (!sameDetail()) return reload();
        detail.loading = true;
        try {
          await reload();
          if (sameDetail()) await readDetailAccount(id);
        } catch (e) {
          if (sameDetail())
            detail.error = "账号已保存，详情刷新失败。请重新打开账号详情。" + e.message;
        } finally { if (seq === detailRequestSeq) detail.loading = false; }
      };
      const scheduleDisabled = row => busy.has(row.id) || loading.value || !!error.value;
      const setPaused = async (row, paused) => {
        if (scheduleDisabled(row)) return;
        busy.add(row.id);
        const body = { paused, expected_paused: row.paused, expected_group_ids: row.group_ids, ...keyExpectations(row) };
        try { await api("PATCH", root + "/accounts/" + row.id, body); }
        catch (e) { msg.error(e.message); }
        finally {
          // The old row still supplies expected_paused until the list refreshes.
          try { if (!destroyed) await reload(); }
          finally { busy.delete(row.id); }
        }
      };
      const scheduleProps = row => {
        const disabled = scheduleDisabled(row);
        return {
          size: "small", value: !row.paused, "aria-label": row.name + "的调度开关",
          loading: busy.has(row.id), disabled, "aria-disabled": disabled,
          onUpdateValue: enabled => setPaused(row, !enabled),
        };
      };
      const readBatchPreview = async (chosen, current) => {
        const targets = [];
        for (let start = 0; start < chosen.length; start += 500) {
          const page = await api("POST", root + "/preview", {
            ids: chosen.slice(start, start + 500), filters: { pool_kind: batch.pool_kind },
            ...(batch.action === "test" ? { action: "test" } : {}),
          });
          if (!current()) return;
          targets.push(...page.targets);
        }
        // Preview joins against live accounts. A deletion while choosing
        // across pages must not silently shrink the confirmed operation.
        const remaining = new Set(chosen.map(String));
        const complete = remaining.size === chosen.length && targets.length === chosen.length &&
          targets.every(row => remaining.delete(String(row.id)));
        return { targets, error: complete ? "" : "已选择 " + nf(chosen.length) + " 个账号，预览返回 " +
          nf(targets.length) + " 个，账号范围不一致。请关闭预览并重新选择。" };
      };
      const openBatch = async (action, ids = null) => {
        if (batch.running || selectingAll.value) return;
        const chosen = (ids || selected.value).slice();
        if (!chosen.length) return;
        const seq = ++batchRequestSeq;
        const current = () => !destroyed && seq === batchRequestSeq && batch.show;
        batch.action = action; batch.model = null; batch.targets = []; failedResults.value = []; batch.done = 0; batch.error = ""; batch.edit = action === "edit";
        batch.ready = false; batch.submitted = false;
        batch.pool_kind = filters.pool_kind;
        batch.singleDelete = action === "delete" && ids?.length === 1;
        targetPage.value = failurePage.value = 1;
        if (batch.edit) {
          for (const key of Object.keys(batchFields)) batchFields[key] = false;
          Object.assign(batchForm, blankBatchForm());
        }
        batch.show = true; busy.add("preview");
        try {
          const preview = await readBatchPreview(chosen, current);
          if (!preview || !current()) return;
          batch.targets = preview.targets;
          if (preview.error) batch.error = preview.error;
          batch.ready = !batch.error;
        } catch (e) { if (current()) batch.error = e.message; }
        finally { if (seq === batchRequestSeq) busy.delete("preview"); }
      };
      const reviewFailedEdits = async () => {
        if (!canReviewFailedEdits.value || busy.has("preview")) return;
        const seq = ++batchRequestSeq;
        const current = () => !destroyed && seq === batchRequestSeq && canReviewFailedEdits.value;
        busy.add("preview");
        try {
          const preview = await readBatchPreview(selected.value.slice(), current);
          if (!preview || !current()) return;
          // The previous draft is only valid against the versions it reviewed.
          const versions = new Map(batch.targets.map(row => [row.id, row.version]));
          const changed = preview.targets.find(row => !row.version || versions.get(row.id) !== row.version);
          if (preview.error || changed) {
            batch.ready = false;
            batch.error = preview.error || "账号 #" + changed.id + " 已变更，请关闭预览并核对最新设置后重新编辑。";
            return;
          }
          batch.targets = preview.targets;
          batch.done = 0; failedResults.value = []; batch.error = ""; batch.submitted = false;
          targetPage.value = failurePage.value = 1;
        } catch (e) { if (current()) batch.error = e.message; }
        finally { if (seq === batchRequestSeq) busy.delete("preview"); }
      };
      const runBatch = async () => {
        if (!canRunBatch.value) return;
        if (batchEditIssue.value) { batch.error = batchEditIssue.value; return; }
        const changes = {};
        if (batch.edit) {
          for (const key of Object.keys(batchFields)) if (batchFields[key]) {
            const field = batchNumbers.find(f => f.key === key);
            changes[key] = field ? batchNumberValue(field, batchForm[key]) : batchForm[key];
          }
        }
        const succeeded = new Set(), selection = selected.value;
        const targets = batchTargets.value;
        const testConfig = batch.action === "test" && batch.model ? { model: batch.model } : {};
        batch.submitted = true; batch.running = true; batch.error = "";
        try {
          const chunkSize = ["sync", "usage", "refresh", "test", "privacy", "balance"].includes(batch.action) ? 1 : 100;
          for (let start = 0; start < targets.length; start += chunkSize) {
            const part = targets.slice(start, start + chunkSize), versions = {};
            part.forEach((r) => { versions[r.id] = r.version; });
            const r = await api("POST", root + "/bulk", { action: batch.action, pool_kind: batch.pool_kind, ids: part.map((x) => x.id), versions, changes, ...testConfig });
            for (const row of r.results) {
              if (row.ok) succeeded.add(row.id);
              else failedResults.value.push(row);
            }
            batch.done += r.results.length;
          }
        } catch (e) {
          batch.error = e.message;
        } finally {
          if (selection === selected.value) {
            const ids = batch.singleDelete ? selection : batch.targets.map(row => row.id);
            selected.value = ids.filter(id => !succeeded.has(id));
            allResults.value = false;
          }
          await reload();
          batch.running = false;
        }
      };
      const accountLogs = (row, scope) => "#/"+P.adminPath("logs",scope==="switch"
        ? {switched_from:row.id,hours:720}
        : {channel:row.channel,account_id:row.id,hours:720,...(scope==="failed"?{end_reason:"failed"}:{})});
      const openLinkedAccount = async restored => {
        const id = restored?.id ?? P.userIdValue(query.get("account_id")), channel = restored?.channel ?? query.get("channel");
        const seq = requestSeq;
        const current = () => !destroyed && !detailRequestSeq && !modalOpen.value && seq===requestSeq &&
          (!position.owns || position.owns() && position.hash===location.hash);
        if (!current()) return;
        if (id==null || !channel || (filters.channel!==channel && (!restored || filters.channel))) {
          msg.warning("无法定位原账号，请核对渠道和账号编号");
          return;
        }
        const tab = row => restored?.tab==="gpt" && row.channel_type!=="gpt" ? "info" : restored?.tab || "info";
        const visible = rows.value.find(r=>r.id===id && r.channel===channel);
        if (visible) return openDetails(visible,tab(visible));
        try {
          const {account} = await api("GET",root+"/accounts/"+id);
          if (!current()) return;
          if (account?.id!==id || account.channel!==channel) throw new Error("原账号已不在此渠道");
          await openDetails(account,tab(account),true);
        } catch(e) { if (current()) msg.warning(e.message); }
      };
      const openDetails = async (row, tab = "info", loaded = false) => {
        const seq = ++detailRequestSeq, historySeq = ++historyRequestSeq;
        detail.row = row; detail.tab = tab; detail.show = true; detail.stats = null; detail.history = []; detail.plan = null; detail.error = ""; detail.loading = true;
        Object.assign(planForm, { model: "", interval_seconds: 3600, enabled: false });
        const aid = row.id;
        const catalog = tab === "tests" && !modelPending.has(aid) ? loadTestModels(row, false, "plan") : null;
        try {
          const [, s, t] = await Promise.all([loaded ? row : readDetailAccount(aid), api("GET", root + "/accounts/" + aid + "/stats"), api("GET", root + "/accounts/" + aid + "/tests"), catalog]);
          if (!detail.show || detail.row.id !== aid || seq !== detailRequestSeq) return;
          detail.stats = s; detail.plan = t.plan;
          if (historySeq === historyRequestSeq) detail.history = t.history;
          Object.assign(planForm, { model: t.plan ? t.plan.model : (planOptions.value[0]?.value || ""), interval_seconds: t.plan ? t.plan.interval_seconds : 3600, enabled: !!(t.plan && t.plan.enabled) });
        } catch (e) { if (seq === detailRequestSeq) detail.error = e.message; }
        finally { if (seq === detailRequestSeq) detail.loading = false; }
      };
      const openTest = (row, model = null) => {
        if (test.running || !canTest(row)) return;
        testOpenSeq++;
        const checking = row.channel_type === "gpt";
        Object.assign(test, { show: true, checking, row, kind: "chat",
          model: model || (!checking && modelsFor(row)[0]?.value) || null, result: null, error: "" });
        return loadTestModels(row, false, "open");
      };
      const setTestKind = (kind) => {
        if (test.running || test.checking) return;
        test.kind = kind; test.result = null; test.error = "";
        test.model = (modelsFor(test.row, kind)[0] || {}).value || null;
      };
      const closeTestOnEsc = () => {
        // Image preview handles its own Escape; retain the generated result.
        if (!test.running && !document.querySelector(".n-image-preview-container")) test.show = false;
      };
      const runTest = async () => {
        if (test.running || test.checking || !test.model) return;
        if (test.kind === "image" && !test.prompt.trim()) { test.error = "请输入生图描述"; return; }
        test.running = true; test.result = null; test.error = ""; test.elapsed = 0;
        const started = Date.now(), row = test.row, aid = row.id;
        test.progress = "正在准备生图";
        testTimer = setInterval(() => { test.elapsed = Math.floor((Date.now() - started) / 1000); }, 1000);
        try {
          if (test.kind === "image" && row.channel_type === "gpt") {
            testAbort = new AbortController();
            test.result = await imageTest(root + "/accounts/" + aid + "/test-image", { model: test.model, prompt: test.prompt.trim() },
              message => { test.progress = message; }, testAbort);
          } else {
            test.result = await api("POST", root + "/accounts/" + aid + "/test", { model: test.model }, { timeout: 35000 });
          }
          if (!test.result || typeof test.result.ok !== "boolean") throw new Error("测试接口未返回有效结果，请稍后重试");
        }
        catch (e) { test.error = e.message; }
        finally { test.running = false; clearInterval(testTimer); testAbort = null; }
        if (destroyed) return;
        // Refreshes must not hold the test button or hide a completed answer.
        loadTestModels(row, false, "refresh");
        reload();
        if (!showingAccount(aid)) return;
        const historySeq = ++historyRequestSeq;
        const current = () => historySeq === historyRequestSeq && showingAccount(aid);
        try {
          const history = await api("GET", root + "/accounts/" + aid + "/tests");
          if (current()) detail.history = history.history;
        }
        catch (e) { if (current()) detail.error = e.message; }
      };
      const savingPlan = ref(false);
      const planBusy = computed(() => detail.loading || !!modelLoading[detail.row?.id] || !!modelScan(detail.row).running);
      const planError = computed(() => modelCatalog[detail.row?.id]?.error || modelScan(detail.row).error);
      const planTestable = computed(() => !!planForm.model && !!canTest(detail.row) &&
        planOptions.value.some(option => option.value === planForm.model));
      const stopOnly = computed(() => !planTestable.value && !!detail.plan?.enabled && !planForm.enabled);
      const savePlan = async () => {
        if (savingPlan.value || planBusy.value || (!planTestable.value && !stopOnly.value)) return;
        const row = detail.row, seq = detailRequestSeq;
        const previous = detail.plan;
        const expected_plan = previous ? { model: previous.model, interval_seconds: previous.interval_seconds, enabled: previous.enabled } : null;
        const body = stopOnly.value ? { ...expected_plan, enabled: false } : { ...planForm };
        savingPlan.value = true;
        try {
          await api("PUT", root + "/accounts/" + row.id + "/plan", { ...body, expected_plan });
          msg.success("测试计划已保存");
          if (detail.show && seq === detailRequestSeq) await openDetails(row, "tests");
        } catch (e) { if (seq === detailRequestSeq) detail.error = e.message; }
        finally { savingPlan.value = false; }
      };
      const runAction = async (row, action) => {
        if (busy.has(row.id)) return;
        busy.add(row.id);
        try { await api("POST", root + "/accounts/" + row.id + "/action/" + action); msg.success(ACTION[action] + "完成"); await reload(); }
        catch (e) { msg.error(e.message); } finally { busy.delete(row.id); }
      };
      const rowAction = (key, row) => {
        if (key === "sync") return syncAccount(row, true);
        if (key === "duplicate") return openEditor(row, true);
        if (key === "oauth") return openOAuth(row);
        if (key === "edit") return openEditor(row);
        if (key === "stats") return openDetails(row, "stats");
        if (key === "test") return openTest(row);
        if (key === "plan") return openDetails(row, "tests");
        if (key === "gpt") return openDetails(row, "gpt");
        if (key === "pause_temp") {
          if (!pausing.saving) Object.assign(pausing, { show: true, row, minutes: 60, reason: "" });
          return;
        }
        if (key === "delete") return openBatch("delete", [row.id]);
        runAction(row, key);
      };
      const saveTemporary = async () => {
        if (pausing.saving || !pausing.show) return;
        if (!Number.isInteger(pausing.minutes) || pausing.minutes < 1 || pausing.minutes > 43200)
          return msg.error("请输入 1 至 43200 之间的整数分钟数");
        pausing.saving = true;
        try { await api("PATCH", root + "/accounts/" + pausing.row.id, { temp_until: Math.floor(Date.now() / 1000) + pausing.minutes * 60, temp_reason: pausing.reason }); pausing.show = false; await reload(); }
        catch (e) { msg.error(e.message); } finally { pausing.saving = false; }
      };
      const exportAccounts = async () => {
        if (busy.has("export") || selectingAll.value) return;
        busy.add("export");
        try {
          const body = selected.value.length ? { ids: selected.value.slice(), filters: { pool_kind: filters.pool_kind } } : { filters: { ...filters } };
          const data = await api("POST", root + "/export", body);
          const url = URL.createObjectURL(new Blob([JSON.stringify(data, null, 2)], { type: "application/json" }));
          const a = document.createElement("a"); a.href = url; a.download = "bit-api-accounts.json"; a.click();
          setTimeout(() => URL.revokeObjectURL(url), 1000); msg.success("已导出 " + data.accounts.length + " 个账号");
        } catch (e) { msg.error(e.message); } finally { busy.delete("export"); }
      };
      const canTest = (r) => r?.capabilities?.includes("chat") && (r.test_models ? r.test_models.length > 0 : r.channel_type === "gpt" || r.models.length > 0);
      const saveProxy = async () => {
        if (proxy.running) return;
        const { name, url } = proxy;
        proxy.running = true; proxy.error = "";
        try {
          await api("POST", root + "/proxies", { name: name.trim(), url });
          if (proxy.name === name && proxy.url === url) { proxy.name = ""; proxy.url = ""; }
          await loadOptions();
        }
        catch (e) { proxy.error = e.message; } finally { proxy.running = false; }
      };
      const testProxy = async (id) => {
        if (proxyTests[id] && proxyTests[id].running) return;
        proxyTests[id] = { running: true };
        try { proxyTests[id] = { ...await api("POST", root + "/proxies/" + id + "/test", {}, { timeout: 15000 }), running: false }; }
        catch (e) { proxyTests[id] = { running: false, ok: false,
          message: e.message.includes("测试请求等待超时") ? "代理测试请求超时，请稍后重试" : e.message }; }
      };
      const openOAuth = (row = null) => {
        Object.assign(oauth, { show: true, row, proxy_id: row ? row.proxy_id : null, session_id: "", auth_url: "", callback_url: "", error: "" });
      };
      const startOAuth = async () => {
        oauth.running = true; oauth.error = "";
        try {
          const data = await api("POST", root + "/oauth/gpt/start", { account_id: oauth.row ? oauth.row.id : null, proxy_id: oauth.proxy_id });
          oauth.session_id = data.session_id; oauth.auth_url = data.auth_url;
        } catch (e) { oauth.error = e.message; } finally { oauth.running = false; }
      };
      const finishOAuth = async () => {
        oauth.running = true; oauth.error = "";
        try {
          const data = await api("POST", root + "/oauth/gpt/finish", { setup_models:true,session_id: oauth.session_id, callback_url: oauth.callback_url });
          oauth.show = false; oauth.callback_url = "";
          if(data.action!=="skipped" && data.account?.id)setupIds.value=[data.account.id];
          msg.success(data.action === "skipped" ? "此账号已存在" : "授权凭据已保存"); await reload();
        } catch (e) { oauth.error = e.message; } finally { oauth.running = false; }
      };
      const menuOptions = (r, compact=false) => [
        ...(compact ? [{ key:"edit", label:"编辑" }, { key:"test", label:"测试", disabled:!canTest(r) }] : []),
        { key: "gpt", label: "重置券 / 邀请 / Spark", disabled: r.channel_type !== "gpt" },
        { key: "sync", label: "同步 GPT 账号资料与用量", disabled: r.channel_type !== "gpt" },
        { key: "duplicate", label: "复制账号", disabled: !r.can_duplicate },
        { key: "stats", label: "用量统计" }, { key: "plan", label: "定时测试" },
        { key: "refresh", label: "刷新凭据", disabled: !r.capabilities.includes("refresh_token") },
        { key: "oauth", label: "重新 OAuth 授权", disabled: r.channel_type !== "gpt" || !!r.parent_account_id || r.auth_mode==='agentIdentity' },
        { key: "recover", label: "恢复状态 / 清除临时暂停" }, { key: "balance", label: "查询余额", disabled: !r.capabilities.includes("balance") },
        { key: "usage", label: "刷新上游用量窗口", disabled: !r.can_usage },
        { key: "privacy", label: "关闭上游模型训练", disabled: !r.can_privacy },
        { key: "pause_temp", label: "临时暂停调度" }, { key: "reset_quota", label: "重置本站额度" },
        { type: "divider", key: "divider" }, { key: "delete", label: "删除账号", disabled: selectingAll.value },
      ];
      const stateLabel = P.poolStateLabel;
      const capacity = (used, limit) => (used ?? 0) + " / " + (limit || "不限");
      const atLimit = (used, limit) => limit > 0 && used >= limit;
      const limitReason = r => r.upstream_reason || "上游限流";
      const renderStatus = r => {
        const tone = r.channel_loaded === false ? "warning" : r.paused ? "info" :
          r.expired || r.status === "dead" ? "error" : r.upstream_limited || r.status_label === "临时暂停" ? "warning" :
          (POOL_STATUS[r.status] || {}).type || "default";
        const hint = r.upstream_limited ? limitReason(r) + " · 限流至 " + clock(r.upstream_until) :
          r.last_error || r.temp_reason || stateLabel(r);
        return h("div", { title: hint }, [
          tag(tone, stateLabel(r)),
          r.upstream_limited ? h("div", { class:"admin-warning" }, [
            h("small", limitReason(r)), h("br"), h("small", "至 " + P.dayTime(r.upstream_until))
          ]) : r.last_error ? h("div", { class: ["pool-error-snippet", { "is-capacity": r.last_error_kind === "capacity" }] },
            r.last_error_kind === "capacity" ? "上游繁忙" : r.last_error) : null
        ]);
      };
      const allColumns = computed(() => [
        { type: "selection", key: "select", width: 38, fixed: "left" },
        { title: filters.pool_kind==="key"?"Key 名称":"账号名称", key: "name", width: 220, fixed: P.narrow.value ? undefined : "left", sorter: true, render: (r) =>
          h("button", { class: "pool-account-name", onClick: () => openDetails(r), title: r.identity }, [
            h("strong", r.name), r.email && r.email !== r.name ? h("span", r.email) : null,
            h("span", "#" + r.id)]) },
        { title: "ID", key: "id", width: 70, sorter: true },
        { title: "渠道 / 类型", key: "platform", width: 150, render: (r) => h("div", { class: "pool-platform-cell" }, [
          h("div", { class: "pool-platform-badges" }, [h("strong", r.channel_type === "gpt" ? "OpenAI" : r.channel),
            h("span", { class: "pool-auth-badge" }, r.parent_account_id ? "Spark" : r.auth_mode==='personal_access_token'?'PAT':r.auth_mode==='agentIdentity'?'Agent':TYPE[r.account_type] || r.account_type)]),
          r.channel_type === "gpt" ? h("span", { class: "pool-plan-badge", title: "订阅到期：" + clock(r.subscription_expires_at) }, planLabel(r.plan_type)) : null,
          r.privacy_mode === "training_off" ? h("span", { class: "pool-privacy-badge" }, "Privacy") : null]) },
        { title: "状态", key: "status", width: 146, sorter: true, render: renderStatus },
        { title: "并发 / 上限", key: "concurrency", width: 140, sorter: true, render: r => stack(
          h("span", { style: MONO, class: { "admin-warning": atLimit(r.inflight,r.concurrency) } }, capacity(r.inflight,r.concurrency)),
          h("small", { class: { "admin-warning": atLimit(r.current_rpm,r.base_rpm) } }, "RPM " + capacity(r.current_rpm,r.base_rpm))) },
        { title: "调度开关", key: "schedulable", width: 92, render: r => h(naive.NSwitch, scheduleProps(r)) },
        { title: "累计用量", key: "total_usage", width: 190, render: (r) => r.channel_type === "gpt" ? gptTotal(r) : h("div", { class: "pool-usage-cell" }, [
          h("span", [h("small", "请求"), h("b", nf(r.total_usage.requests))]), h("span", [h("small", "Token"), h("b", compact(r.total_usage.tokens))]),
          h("span", { title: costCoverage(r.total_usage) + " · 官方原价 " + usd(r.total_usage.standard_cost) },
            [h("small", "账号计费"), h("b", accountCost(r.total_usage))]),
          h("span", [h("small", "用户计费"), h("b", usd(r.total_usage.user_cost))])]) },
        { title: "近 7 天", key: "week", width: 130, render: (r) => stack(nf(r.week.requests) + " 次 · " + compact(r.week.tokens),
          h("small", { title: costCoverage(r.week) }, accountCost(r.week))) },
        { title: "用量窗口", key: "usage", width: 250, render: (r) => {
          if (!r.can_usage) return h("span", { class: "pool-stat-note" }, "上游未提供");
          return gptQuota(r);
        } },
        { title: "分组", key: "groups", width: 140, render: (r) => h("span", { title: groupNames(r.group_ids || []) }, groupNames(r.group_ids || [])) },
        { title: "代理", key: "proxy", width: 130, render: (r) => (options.value.proxies.find((p) => p.id === r.proxy_id) || {}).name || "直连" },
        { title: "优先级", key: "priority", width: 88, sorter: true, render: (r) => h("span", { style: MONO, title: "数字越小优先级越高" }, r.priority) },
        { title: "账号倍率", key: "rate", width: 96, render: (r) => r.cost_rate_confirmed===false && r.rate_multiplier!==0 ? "未确认" : r.rate_multiplier + "×" },
        { title: "最后使用", key: "last_used_at", width: 120, sorter: true, render: (r) => h("span", { title: clock(r.last_used_at) }, r.last_used_at ? relTime(r.last_used_at) : "尚未记录") },
        { title: "到期时间", key: "account_expires_at", width: 166, sorter: true, render: (r) => h("div", { class: "pool-expiry-cell" }, [
          h("span", r.account_expires_at ? clock(r.account_expires_at) : "账号未设到期"),
          r.subscription_expires_at ? h("small", "订阅：" + clock(r.subscription_expires_at)) : null,
          h("small", r.expires_at ? "凭据：" + clock(r.expires_at) : "凭据未提供到期")]) },
        { title: "创建时间", key: "created", width: 150, render: (r) => clock(r.created_at) },
        { title: "备注", key: "note", width: 170, ellipsis: { tooltip: true }, render: (r) => r.note || "—" },
        { title: "操作", key: "actions", width: P.narrow.value ? 144 : 234, fixed: "right", render: (r) => h(naive.NSpace, { size: 5, wrap: false }, () => [
          r.can_map_models ? h(naive.NButton, { size:"tiny", secondary:true,type:"primary", onClick:()=>{setupIds.value=[r.id]} },()=>P.narrow.value?"模型与分组":"模型 · "+r.models.length):null,
          !P.narrow.value && h(naive.NButton, { size: "tiny", secondary: true, onClick: () => openEditor(r) }, () => "编辑"),
          !P.narrow.value && h(naive.NButton, { size: "tiny", secondary: true, disabled: !canTest(r), onClick: () => openTest(r) }, () => "测试"),
          h(naive.NDropdown, { trigger: "click", options: menuOptions(r,P.narrow.value), onSelect: (key) => rowAction(key, r) }, () =>
            h(naive.NButton, { size: "tiny", quaternary: true, disabled: busy.has(r.id), "aria-label": r.name + "的更多操作" }, () => "•••"))]) },
      ]);
      const columns = computed(() => allColumns.value.filter((c) => c.key === "platform" || !hidden.value.includes(c.key)).map((c) => Object.assign({}, c,
        c.sorter ? { sortOrder: sort.key === c.key ? sort.order === "asc" ? "ascend" : "descend" : false } : {})));
      // Sorting is server-side even when the current layout hides the column.
      const sortOptions = computed(() => allColumns.value.filter(c => c.sorter).flatMap(({ key, title }) => {
        const label = key === "concurrency" ? "并发上限" : key === "priority" ? "优先级数值" : key === "id" ? "ID " : title;
        return [{ label:label+"升序", value:key+".asc" }, { label:label+"降序", value:key+".desc" }];
      }));
      const columnOptions = computed(() => allColumns.value.filter((c) => !["select", "name", "platform", "actions"].includes(c.key)));
      const scrollWidth = computed(() => columns.value.reduce((n, c) => n + (c.width || 120), 0));
      const chartItems = computed(() => ((detail.stats || {}).series || []).map((r) => ({ label: r.day, value: r.requests })));
      const hasStats = computed(() => !!(detail.stats && detail.stats.summary.requests));
      const detailSections = (r) => [
        { title: "账号资料", icon: "user", fields: [
          ["账号标识", r.identity, true], ["认证方式", TYPE[r.account_type]],
          [r.channel_type === "gpt" ? "工作区" : "上游余额", r.channel_type === "gpt" ? r.workspace_name || "—" : r.balance == null ? "上游未提供" : String(r.balance)], ["备注", r.note || "未填写", true]] },
        { title: "调度设置", icon: "sliders", fields: [
          ...(r.upstream_limited ? [["上游限流", limitReason(r) + " · 限流至 " + clock(r.upstream_until), true]] : []),
          ["当前并发 / 上限", capacity(r.inflight,r.concurrency)], ["当前 RPM / 上限", capacity(r.current_rpm,r.base_rpm)],
          ["优先级", r.priority + " · 数值越小越优先"], ["计费倍率", r.cost_rate_confirmed===false && r.rate_multiplier!==0 ? "未确认" : r.rate_multiplier + "×"],
          ["用户分组", groupNames(r.group_ids || [])], ["账号代理", (options.value.proxies.find((p) => p.id === r.proxy_id) || {}).name || "直连"]] },
        { title: "有效期与活动", icon: "clock", fields: [
          ["账号到期", r.account_expires_at ? clock(r.account_expires_at) : "未设置"], ["凭据到期", clock(r.expires_at)],
          ["创建时间", clock(r.created_at)], ["最后使用", r.last_used_at ? clock(r.last_used_at) : "尚未记录"],
          ["最近检查", clock(r.last_check)], ["订阅到期", clock(r.subscription_expires_at)]] },
      ];
      const quotaWindows = (r) => {
        const usage = r.upstream_usage || {}, items = [];
        const append = (value, prefix = "") => ["five_hour", "seven_day"].forEach((key) => {
          const window = value && value[key];
          if (window) items.push({ label: prefix + (key === "five_hour" ? "5h" : "7d"),
            value: window.utilization, width: Math.max(0, Math.min(100, window.utilization || 0)),
            reset: window.reset_at, tone: window.utilization >= 90 ? "danger" : window.utilization >= 75 ? "warning" : key });
        });
        append(usage); append(usage.code_review, "代码审查 · ");
        (usage.additional_limits || []).forEach((limit) => append(limit, limit.name + " · "));
        return items;
      };
      const visibleFailures = computed(() => batchPage(failedResults.value, failurePage.value));
      const expiryMillis = computed({ get: () => editor.form.account_expires_at ? editor.form.account_expires_at * 1000 : null,
        set: (v) => { editor.form.account_expires_at = v ? Math.floor(v / 1000) : 0; } });
      return { rows, total, summary, filters, page, pageSize, sort, selected, allResults, loading, error, updatedAt, busy,
        channelPanel,channelsChanged,closeConnect,focusChannel,filterInventory,channelsOnly,setupIds,syncMappings,setupImported,patShow, editKey, resetRow, layout, expanded, hasFilters, rowAction, menuOptions, stateLabel,
        autoSecs, countdown, hidden, options, editor, detail, test, planForm, batch, batchFields, batchForm, batchNumbers, batchEditIssue, proxy, pausing,
        showGpt: computed(() => filters.pool_kind === "account" && options.value.channels.some(c =>
          c.channel_type === "gpt" && (!filters.channel || filters.channel === c.name))),
        channelOptions, typeOptions, groupOptions, editorGroups, batchGroups, proxyOptions, selectedChannel, editingGpt, counts, columns, columnOptions, scrollWidth, chartItems,
        batchModelOptions, batchTargets, matchesBatchModel, failedResults, canReviewFailedEdits, reviewFailedEdits, batchPageSize, targetPage, failurePage, visibleTargets, visibleFailures,
        expiryMillis, TYPE, STATUS, ACTION, POOL_STATUS, nf, usd, compact, clock, relTime, groupNames, canTest,
        capacity, atLimit, limitReason, accountCost, costCoverage,
        syncing, syncErrors, switchPool, syncAccount, queueVisibleSync, planLabel, creditsValue,
        modelCatalog, modelLoading, modelScan, modelsFor, loadTestModels, modelHint, detailSections, quotaWindows, hasStats,
        reload, clearSelection, selectAllResults, selectingAll, selectionAction, setFilterStatus, resetFilters, resetList, changeColumn, updateSort, sortChoice, sortOptions, hasSort, openEditor, closeEditor, editorDirty, saveEditor,
        openBatch, runBatch, canRunBatch, openDetails, accountLogs, openTest, setTestKind, closeTestOnEsc, runTest, savePlan, savingPlan, planOptions, planBusy, planError, planTestable, stopOnly, saveTemporary, exportAccounts,
        saveProxy, testProxy, proxyTests, scheduleProps, setPaused, runAction, oauth, openOAuth, startOAuth, finishOAuth };
    },
    template: `
<div class="pool-manager">
  <AdminIntro title="号池管理" :note="filters.pool_kind==='account' ? '管理账号、调度与上游用量。点击名称可查看账号资料。' : '管理 API Key 的库存与调度。点击名称可查看用量和调用详情。'">
    <n-button secondary :loading="loading" @click="reload(true)">刷新</n-button>
    <n-button v-if="showGpt" secondary @click="queueVisibleSync(rows,true)">同步当前页 GPT 账号</n-button>
    <n-popconfirm @positive-click="exportAccounts"><template #trigger><n-button secondary :disabled="selectingAll" :loading="busy.has('export')">导出</n-button></template>
      导出{{ selected.length ? '选中的 '+selected.length+' 个账号' : '当前筛选的全部账号' }}，文件包含访问凭据，请妥善保管。
    </n-popconfirm>
    <n-button v-if="showGpt" secondary @click="openOAuth()">GPT OAuth 授权</n-button>
    <n-button v-if="showGpt" secondary @click="patShow=true">Codex PAT</n-button>
    <n-button v-if="filters.pool_kind==='account' && !showGpt" secondary :disabled="!channelOptions.length" @click="openEditor(null)">新建账号</n-button>
    <n-button type="primary" @click="channelPanel.openNew()">接入上游渠道</n-button>
  </AdminIntro>
  <div class="pool-category-tabs" role="tablist" aria-label="池分类">
    <button v-for="kind in ['account','key']" :key="kind" role="tab" :aria-selected="filters.pool_kind===kind" :class="{active:filters.pool_kind===kind}" @click="switchPool(kind)">
      <strong>{{ kind==='account' ? '账号池' : 'Key 池' }}</strong><span>{{ summary.categories ? nf(summary.categories[kind]) : '—' }}</span>
      <small>{{ kind==='account' ? 'OAuth · 密码 · 会话账号' : 'API Key 凭据' }}</small>
    </button>
  </div>

  <MetricSection class="pool-metrics" label="账号状态" :items="[
    {label:filters.pool_kind==='key'?'全部 Key':'全部账号',icon:'layers',value:nf(counts.total),selected:!filters.status,select:()=>filters.status=null},
    ...['active','unchecked','cooldown','exhausted','dead','paused'].map((s,i)=>({
      label:s==='active'?'正常':STATUS[s],icon:['circleCheck','search','clock','gauge','circleX','ban'][i],value:nf(counts[s]),
      selected:filters.status===s,select:()=>setFilterStatus(s)
    }))
  ]">
    <n-button size="small" :secondary="filters.status!=='upstream'" :aria-pressed="filters.status==='upstream'"
      :type="filters.status==='upstream'?'primary':counts.upstream?'warning':'default'" @click="setFilterStatus('upstream')">
      上游限流 {{ nf(counts.upstream) }}
    </n-button>
    <span class="pool-sync"><span class="pool-live-dot"></span>可调度 {{nf(counts.schedulable)}} · {{updatedAt?'更新于 '+clock(updatedAt):'正在读取'}}</span>
  </MetricSection>
  <n-alert v-if="error" type="error" :show-icon="false" style="margin-bottom:12px">{{ error }} <n-button text @click="reload">重试</n-button></n-alert>
  <div class="pool-table-surface">
    <div class="pool-filters">
      <n-input v-model:value="filters.q" clearable placeholder="搜索名称、账号、ID 或备注" aria-label="搜索账号"/>
      <n-select v-model:value="filters.channel" clearable filterable placeholder="全部渠道" :options="channelOptions"
        :aria-label="filters.pool_kind==='key'?'按渠道筛选 Key':'按渠道筛选账号'"/>
      <n-button secondary :aria-expanded="expanded" @click="expanded=!expanded">{{expanded?'收起筛选':'更多筛选'}}</n-button>
      <n-button quaternary :disabled="!hasFilters && !hasSort" @click="resetList">重置</n-button>
      <template v-if="expanded">
      <n-select v-if="filters.pool_kind==='account'" v-model:value="filters.account_type" clearable placeholder="全部类型" :options="typeOptions"/>
      <n-select v-model:value="filters.status" clearable placeholder="全部状态" :options="Object.keys(STATUS).map(k=>({label:k==='active'?'正常':STATUS[k],value:k}))"/>
      <n-select v-model:value="filters.group_id" clearable placeholder="全部分组" :options="[{label:'未限定分组',value:'ungrouped'},...groupOptions]"/>
      <n-select v-model:value="filters.schedulable" clearable placeholder="全部调度状态" :options="[{label:'可调度',value:'true'},{label:'不可调度',value:'false'}]"/>
      <n-select v-if="showGpt || filters.privacy_mode" v-model:value="filters.privacy_mode" clearable placeholder="全部隐私状态" :options="[{label:'已关闭模型训练',value:'training_off'},{label:'尚未设置',value:'__unset__'}]"/>
      </template>
    </div>

    <Channels ref="channelPanel" :pool-kind="filters.pool_kind" :channel="filters.channel" :layout="layout"
      :refresh-pool="channelsChanged" @close="closeConnect" @focus-channel="filterInventory"/>
    <template v-if="!channelsOnly">
    <div class="pool-table-toolbar">
      <n-space :size="10" align="center">
        <n-button v-if="filters.pool_kind==='key' && filters.channel" size="small" type="primary" secondary
          :aria-label="'清除 Key 渠道筛选 · '+filters.channel" @click="filterInventory(null)">
          <span class="pool-channel-label">{{filters.channel}}</span><Ic name="xCircle" :size="14"/>
        </n-button>
        <n-text v-if="loading && !total" depth="3" role="status">正在查询…</n-text>
        <n-text v-else depth="3">匹配 {{ nf(total) }} {{filters.pool_kind==='key'?'把 Key':'个账号'}} <span v-if="selected.length">· 已选 {{ nf(selected.length) }} 个</span></n-text>
        <n-button v-if="!selected.length && total" size="small" secondary type="primary"
          :disabled="loading || !!error || selectingAll" :loading="selectionAction==='edit'" @click="selectAllResults('edit')">批量修改筛选结果</n-button>
        <n-button v-if="!allResults && total>selected.length" text size="small" type="primary"
          :disabled="loading || !!error || selectingAll" :loading="selectionAction==='select'" @click="selectAllResults()">全选筛选结果</n-button>
      </n-space>
      <n-space :size="8" align="center">
        <n-select v-model:value="sortChoice" :clearable="hasSort" aria-label="接入排序" :options="sortOptions" size="small" style="width:148px"/>
        <n-select v-model:value="autoSecs" size="small" style="width:142px" :options="[{label:'不自动刷新',value:0},...[5,10,15,30,60].map(n=>({label:n+' 秒自动刷新',value:n}))]"/>
        <n-text v-if="autoSecs" depth="3" style="font-size:11px">{{ countdown }}s</n-text>
        <div class="admin-segments rubber-segment"><button :aria-pressed="layout==='list'" @click="layout='list'">列表</button><button :aria-pressed="layout==='cards'" @click="layout='cards'">卡片</button></div>
        <n-popover v-if="layout==='list'" trigger="click" placement="bottom-end"><template #trigger><ColumnButton/></template>
          <div class="pool-column-picker"><n-checkbox v-for="col in columnOptions" :key="col.key" :checked="!hidden.includes(col.key)" @update:checked="v=>changeColumn(col.key,v)">{{ col.title }}</n-checkbox></div>
        </n-popover>
      </n-space>
    </div>
    <div v-if="selected.length" class="pool-selection-bar">
      <div><strong>{{ allResults ? '已选择全部筛选结果' : '已选择' }} {{ nf(selected.length) }} 个账号</strong>
        <n-button text size="small" @click="clearSelection">清空</n-button></div>
      <n-space :size="6"><n-button size="small" :disabled="selectingAll" @click="openBatch('resume')">启用</n-button><n-button size="small" :disabled="selectingAll" @click="openBatch('pause')">停用</n-button>
        <n-button size="small" :disabled="selectingAll" @click="openBatch('refresh')">刷新凭据</n-button><n-button size="small" :disabled="selectingAll" @click="openBatch('recover')">恢复状态</n-button>
        <n-button size="small" :disabled="selectingAll" @click="openBatch('test')">测试</n-button><n-button size="small" type="primary" secondary :disabled="selectingAll" @click="openBatch('edit')">批量编辑</n-button>
        <n-button v-if="showGpt" size="small" :disabled="selectingAll" @click="openBatch('sync')">同步 GPT 账号</n-button>
        <n-button size="small" type="error" secondary :disabled="selectingAll" @click="openBatch('delete')">删除</n-button></n-space>
    </div>
    <n-empty v-if="!rows.length && !loading && !error" style="padding:44px 0"
      :description="hasFilters?'没有匹配的记录':filters.pool_kind==='key'?'还没有添加 Key':'还没有添加账号'">
      <template #extra>
        <n-button v-if="showGpt && (!hasFilters || filters.channel && !channelPanel?.upstreams?.length)" @click="channelPanel.openGPT()">导入 GPT / Codex 账号</n-button>
        <n-button v-else-if="hasFilters" @click="resetFilters">清空筛选</n-button>
        <n-button v-else-if="filters.pool_kind==='account' && summary.categories?.key" @click="switchPool('key')">查看 {{summary.categories.key}} 把 Key</n-button>
        <n-button v-else-if="filters.pool_kind==='key' && summary.categories?.account" @click="switchPool('account')">查看 {{summary.categories.account}} 个账号</n-button>
        <n-button v-else-if="!channelOptions.length" @click="channelPanel.openNew()">接入上游渠道</n-button>
      </template>
    </n-empty>
    <div v-else-if="layout==='cards' && rows.length" class="admin-channel-cards pool-cards">
      <article v-for="r in rows" :key="r.id">
        <div class="admin-split">
          <n-checkbox :checked="selected.includes(r.id)" :aria-label="'选择 '+r.name" @update:checked="v=>{selected=v?[...selected,r.id]:selected.filter(id=>id!==r.id);allResults=false}"/>
          <button class="admin-identity" @click="openDetails(r)">{{r.name}}</button>
          <n-dropdown trigger="click" :options="menuOptions(r)" @select="k=>rowAction(k,r)"><n-button text :disabled="busy.has(r.id)">更多 ▾</n-button></n-dropdown>
        </div>
        <p>#{{r.id}} · {{r.channel}} · {{TYPE[r.account_type] || r.account_type}}</p>
        <div class="admin-split"><span>{{stateLabel(r)}}</span><b :class="r.schedulable?'':'admin-warning'">{{r.schedulable?'可调度':'不可调度'}}</b></div>
        <div class="admin-split"><span>调度开关</span><n-switch v-bind="scheduleProps(r)"/></div>
        <div v-if="sort.key==='priority'" class="admin-split"><span>优先级（越小越优先）</span><b>{{r.priority}}</b></div>
        <div v-if="sort.key==='account_expires_at'" class="admin-split"><span>到期时间</span><span>{{r.account_expires_at?clock(r.account_expires_at):'账号未设到期'}}</span></div>
        <div v-if="r.upstream_limited" class="admin-split admin-warning"><span>{{limitReason(r)}}</span><span>限流至 {{clock(r.upstream_until)}}</span></div>
        <div class="admin-split">
          <span :class="{'admin-warning':atLimit(r.inflight,r.concurrency)}">并发 {{capacity(r.inflight,r.concurrency)}}</span>
          <span :class="{'admin-warning':atLimit(r.current_rpm,r.base_rpm)}">RPM {{capacity(r.current_rpm,r.base_rpm)}}</span>
        </div>
        <div class="admin-split"><span>近 7 天</span><b>{{nf(r.week.requests)}} 次 · {{compact(r.week.tokens)}} Token</b></div>
        <div class="admin-split"><span>账号计费 · {{costCoverage(r.week)}}</span><b>{{accountCost(r.week)}}</b></div>
        <div class="admin-split"><span>最后使用</span><span>{{r.last_used_at?relTime(r.last_used_at):'暂无记录'}}</span></div>
        <div class="admin-split"><n-button text type="primary" @click="openDetails(r)">详情</n-button>
          <n-space><n-button text type="primary" v-if="r.can_map_models" @click="setupIds=[r.id]">模型与分组 · {{r.models.length}}</n-button><n-button text @click="openEditor(r)">编辑</n-button><n-button v-if="canTest(r)" text @click="openTest(r)">测试</n-button></n-space></div>
      </article>
    </div>
    <n-data-table v-else remote :columns="columns" :data="rows" :loading="loading" :bordered="false" size="small" :row-key="r=>r.id"
      :scroll-x="scrollWidth" :checked-row-keys="selected" @update:checked-row-keys="v=>{selected=v;allResults=false}" @update:sorter="updateSort"/>
    <div class="pool-table-footer"><InfoTip label="号池统计说明">逐号用量从 {{clock(summary.tracking_since)}} 起记录。今天有 {{nf(summary.unassigned_today)}} 条日志未归属账号。最后使用与巡检时间分别记录。账号倍率用于统计成本和计算切号补贴上限。未确认的倍率按 1 倍统计，未确认或为 0 时不补贴。用户基础费用按分组规则计算。</InfoTip>
      <n-pagination v-model:page="page" v-model:page-size="pageSize" :item-count="total" :page-slot="5" show-size-picker :page-sizes="[20,50,100,200]"/>
    </div>
    </template>
  </div>


  <n-modal :show="editor.show" @update:show="v=>{if(!v)closeEditor()}" preset="card" :title="editor.id ? '编辑账号 · #'+editor.id : editor.sourceId ? '复制账号 · #'+editor.sourceId : '新建账号'" class="pool-editor-modal" :mask-closable="false" :close-on-esc="!editor.saving" :closable="!editor.saving">
    <n-alert v-if="editor.error" type="error" :show-icon="false" style="margin-bottom:16px">{{ editor.error }}</n-alert>
    <n-form label-placement="top" :show-feedback="false" class="pool-form-grid" :disabled="editor.saving" :inert="editor.saving || undefined">
      <n-form-item label="渠道"><n-select v-model:value="editor.form.channel" :options="channelOptions" :disabled="!!editor.id || !!editor.sourceId" placeholder="选择已有渠道"/></n-form-item>
      <n-form-item label="认证类型"><n-select v-model:value="editor.form.account_type" :options="editingGpt ? typeOptions.filter(o=>o.value==='oauth') : typeOptions"/></n-form-item>
      <n-form-item label="账号标识"><n-input v-model:value="editor.form.identity" :disabled="!!editor.id" :placeholder="editor.sourceId?'请填写唯一标识':'留空按 Key 自动生成'"/></n-form-item>
      <n-form-item label="显示名称"><n-input v-model:value="editor.form.name" placeholder="便于识别的账号名称" maxlength="100"/></n-form-item>
      <n-form-item label="优先级（越小越优先）"><n-input-number v-model:value="editor.form.priority" :min="0" :precision="0"/></n-form-item>
      <n-form-item label="最大并发（0 为不限）"><n-input-number v-model:value="editor.form.concurrency" :min="0" :precision="0"/></n-form-item>
      <n-form-item label="账号计费倍率"><n-input-number v-model:value="editor.form.rate_multiplier" :min="0" :max="10000" :step="0.1" placeholder="未确认，统计按 1 倍"/></n-form-item>
      <n-form-item label="允许的用户分组"><n-select v-model:value="editor.form.group_ids" multiple clearable filterable :options="editorGroups" :disabled="selectedChannel?.group_ids?.length===0 && !editor.form.group_ids.length" aria-label="允许的用户分组" :placeholder="selectedChannel?.group_ids?.length===0?'请先在渠道中设置分组':'请选择分组，留空不对用户开放'"/></n-form-item>
      <n-form-item label="账号到期时间"><n-date-picker v-model:value="expiryMillis" type="datetime" clearable/></n-form-item>
      <n-form-item label="到期策略"><n-checkbox v-model:checked="editor.form.auto_pause_on_expired">到期自动暂停调度</n-checkbox></n-form-item>
      <n-form-item label="总成本额度（0 为不限）"><n-input-number v-model:value="editor.form.quota_limit" :min="0"/></n-form-item>
      <n-form-item label="每日成本额度"><n-input-number v-model:value="editor.form.quota_daily_limit" :min="0"/></n-form-item>
      <n-form-item label="近 7 天成本额度"><n-input-number v-model:value="editor.form.quota_weekly_limit" :min="0"/></n-form-item>
      <n-form-item label="近 5 小时成本额度"><n-input-number v-model:value="editor.form.window_cost_limit" :min="0"/></n-form-item>
      <n-form-item label="每分钟请求上限（0 为不限）"><n-input-number v-model:value="editor.form.base_rpm" :min="0" :precision="0"/></n-form-item>
      <n-form-item label="代理"><n-select v-model:value="editor.form.proxy_id" clearable :disabled="!selectedChannel || !selectedChannel.can_proxy" :options="proxyOptions" placeholder="直连"/><n-button v-if="selectedChannel?.can_proxy" secondary style="margin-left:8px" @click="proxy.show=true">添加或测试</n-button><n-button v-else-if="editor.id && selectedChannel && editor.form.proxy_id!=null" secondary style="margin-left:8px" @click="editor.form.proxy_id=null">恢复直连</n-button></n-form-item>
      <n-form-item label="调度开关"><n-checkbox v-model:checked="editor.form.paused">管理员停用调度</n-checkbox></n-form-item>
      <n-form-item label="备注" class="pool-span-2"><n-input v-model:value="editor.form.note" type="textarea" :autosize="{minRows:2,maxRows:4}" maxlength="2000"/></n-form-item>
      <n-form-item v-if="!editor.form.parent_account_id" :label="editor.id ? '更新凭据（留空保留现有凭据）' : editor.sourceId ? '访问凭据（留空复制来源账号的静态凭据）' : '访问凭据'" class="pool-span-2"><n-input v-model:value="editor.form.credentials" type="textarea" :autosize="{minRows:4,maxRows:9}" placeholder='粘贴 API Key、access_token，或完整 JSON 凭据对象；支持 Agent Identity' :input-props="{spellcheck:false,autocomplete:'off'}"/></n-form-item>
      <GPTSettings v-if="editingGpt && editor.id" :key="editKey" v-model:value="editor.form.gpt_settings" :shadow="editor.form.parent_account_id" class="pool-span-2"/>
    </n-form>
    <template #footer><n-space justify="end"><n-button :disabled="editor.saving" @click="closeEditor">取消</n-button><n-button type="primary" :disabled="!!editor.id && !editorDirty" :loading="editor.saving" @click="saveEditor">保存账号</n-button></n-space></template>
  </n-modal>

  <n-modal v-model:show="batch.show" preset="card" :title="ACTION[batch.action]+' · 操作预览'" class="pool-editor-modal" :mask-closable="!batch.running" :close-on-esc="!batch.running" :closable="!batch.running">
    <div v-if="batch.action==='test' && batch.ready" class="pool-batch-test">
      <div class="admin-split">
        <strong>测试模型</strong>
        <span aria-live="polite">{{ batch.submitted ? '本次测试' : '将测试' }} {{ nf(batchTargets.length) }} / {{ nf(batch.targets.length) }} 个账号</span>
      </div>
      <n-select v-if="!batch.submitted" v-model:value="batch.model" :options="batchModelOptions"
        :disabled="!batchModelOptions.length" filterable clearable aria-label="批量测试模型"
        placeholder="自动选择各账号的默认模型"/>
      <strong v-else>{{ batch.model || '自动选择各账号的默认模型' }}</strong>
      <p v-if="batchTargets.length<batch.targets.length" class="pool-batch-skip" role="status">
        {{ nf(batch.targets.length-batchTargets.length) }} 个账号不支持此模型，将跳过并保留勾选。
      </p>
      <p v-else-if="!batchModelOptions.length">未找到可指定的模型，仅支持按账号默认配置测试。</p>
      <p v-if="!batch.submitted">逐个测试所选账号，含共享 Key。测试会消耗上游额度。{{ batch.model ? '清空选择可恢复默认模型。' : '可搜索并指定同一个模型。' }}</p>
    </div>
    <n-alert v-else-if="canRunBatch" :type="batch.action==='delete' ? 'error' : 'info'" :show-icon="false">将对预览中的 {{ nf(batch.targets.length) }} 个账号执行「{{ ACTION[batch.action] }}」。<span v-if="batch.action==='delete'">账号将永久移除，历史用量保留。</span></n-alert>
    <n-alert v-if="batch.error && !canRunBatch" type="error" :show-icon="false" style="margin-top:12px">{{ batch.error }}</n-alert>
    <div v-if="batch.edit && canRunBatch" class="pool-batch-fields">
      <p aria-live="polite">{{ batchEditIssue || '只修改勾选的字段。并发、每分钟请求上限或每日成本额度填 0 表示不限。' }}</p>
      <div v-for="field in batchNumbers" :key="field.key">
        <n-checkbox v-model:checked="batchFields[field.key]">{{ field.label }}</n-checkbox>
        <n-input v-model:value="batchForm[field.key]" :input-props="{'aria-label':field.label,inputmode:field.integer?'numeric':'decimal'}"
          :disabled="!batchFields[field.key]" :placeholder="field.hint"/>
      </div>
      <div><n-checkbox v-model:checked="batchFields.group_ids">用户分组</n-checkbox><n-select v-model:value="batchForm.group_ids" multiple filterable clearable :disabled="!batchFields.group_ids" :options="batchGroups" placeholder="仅可选各渠道共有分组，留空清除绑定"/></div>
      <div><n-checkbox v-model:checked="batchFields.proxy_id">代理</n-checkbox><n-select v-model:value="batchForm.proxy_id" clearable :disabled="!batchFields.proxy_id" :options="proxyOptions" placeholder="直连"/></div>
      <div><n-checkbox v-model:checked="batchFields.note">备注</n-checkbox><n-input v-model:value="batchForm.note" :disabled="!batchFields.note"/></div>
    </div>
    <n-spin :show="busy.has('preview')"><div class="pool-target-list"><div v-for="r in visibleTargets" :key="r.id"><span>#{{ r.id }}</span><strong>{{ r.name }}</strong><span>{{ r.channel }}<b v-if="batch.action==='test' && !matchesBatchModel(r)" class="pool-batch-skip">跳过</b></span></div></div></n-spin>
    <n-pagination v-if="batch.targets.length>batchPageSize" v-model:page="targetPage" :page-size="batchPageSize" :item-count="batch.targets.length" :page-slot="5" aria-label="操作预览分页"/>
    <n-progress v-if="batch.running || batch.done" type="line" :percentage="batchTargets.length ? Math.round(batch.done/batchTargets.length*100) : 0"/>
    <p v-if="batch.done">已完成 {{ nf(batch.done) }} / {{ nf(batchTargets.length) }} · 成功 {{ nf(batch.done-failedResults.length) }} · 失败 {{ nf(failedResults.length) }}</p>
    <p v-if="batch.submitted && !batch.running && batch.done<batchTargets.length">还有 {{ nf(batchTargets.length-batch.done) }} 个账号未确认执行结果，请先核对账号状态再重新预览。</p>
    <div v-if="failedResults.length" class="pool-operation-results"><div v-for="r in visibleFailures" :key="r.id">#{{ r.id }} · {{ r.message }}</div></div>
    <n-pagination v-if="failedResults.length>batchPageSize" v-model:page="failurePage" :page-size="batchPageSize" :item-count="failedResults.length" :page-slot="5" aria-label="失败结果分页"/>
    <template #footer><n-space justify="end">
      <n-button :disabled="batch.running" @click="batch.show=false">{{ batch.submitted ? '关闭' : '取消' }}</n-button>
      <n-button v-if="canReviewFailedEdits" type="primary" :loading="busy.has('preview')" @click="reviewFailedEdits">重新预览失败项</n-button>
      <n-button v-if="!batch.submitted || batch.running" :type="batch.action==='delete' ? 'error' : 'primary'" :loading="batch.running" :disabled="!canRunBatch || !!batchEditIssue" @click="runBatch">{{ batch.action==='test' && batch.model ? '确认测试 '+nf(batchTargets.length)+' 个账号' : '确认'+ACTION[batch.action] }}</n-button>
    </n-space></template>
  </n-modal>

  <n-modal v-model:show="test.show" preset="card" title="账号测试" class="pool-editor-modal" :mask-closable="!test.running" :close-on-esc="false" @esc="closeTestOnEsc" :closable="!test.running">
    <div v-if="test.row" class="pool-test-identity"><Ic name="user" :size="18"/><strong>{{ test.row.name }}</strong><span>#{{ test.row.id }}</span></div>
    <div v-if="test.row && test.row.channel_type==='gpt'" class="pool-test-modes" role="group" aria-label="测试方式">
      <button type="button" :aria-pressed="test.kind==='chat'" :disabled="test.running || test.checking" @click="setTestKind('chat')"><Ic name="response" :size="16"/>对话测试</button>
      <button type="button" :aria-pressed="test.kind==='image'" :disabled="test.running || test.checking" @click="setTestKind('image')"><Ic name="image" :size="16"/>生图测试</button>
    </div>
    <div class="pool-model-picker"><n-select v-model:value="test.model" filterable :tag="test.row && modelCatalog[test.row.id]?.allow_custom === true" :disabled="test.running || test.checking" :loading="test.row && modelLoading[test.row.id]" :options="test.checking ? [] : modelsFor(test.row,test.kind)" placeholder="选择上游模型"/><n-button v-if="test.kind==='chat' && test.row && test.row.channel_type==='gpt'" secondary :disabled="test.running || test.checking || modelLoading[test.row.id] || modelScan(test.row).running" :loading="modelScan(test.row).running" @click="loadTestModels(test.row,true)" aria-label="检测可用模型">检测可用模型</n-button></div>
    <p class="pool-field-hint">{{ test.kind==='image' ? 'Web 生图使用此账号的 ChatGPT 登录凭据；Codex 生图使用所选对话模型的图片工具。' : test.checking ? '正在读取可测模型…' : modelHint(test.row) }}</p>
    <n-progress v-if="modelScan(test.row).running" type="line" :percentage="modelScan(test.row).total ? Math.round(100*modelScan(test.row).done/modelScan(test.row).total) : 0" :show-indicator="false" :height="3"/>
    <div v-if="test.kind==='image'" class="pool-image-prompt"><label for="pool-image-prompt">生图描述</label><n-input id="pool-image-prompt" v-model:value="test.prompt" type="textarea" :disabled="test.running || test.checking" :autosize="{minRows:2,maxRows:5}" maxlength="2000" placeholder="描述想生成的图片"/></div>
    <div class="pool-test-conversation" aria-live="polite">
      <div v-if="test.kind==='chat'" class="pool-chat-question"><span>发送内容</span><p>hi</p></div>
      <div v-if="test.running" class="pool-chat-answer" role="status"><span>测试中 · {{ test.elapsed }} 秒</span><p class="pool-waiting">{{ test.kind==='image' ? test.progress+'…' : '正在等待上游回答…' }}</p><small v-if="test.kind==='image'">有生成进度会继续等待；长时间无输出才会超时。</small><small v-else-if="test.row.channel_type==='gpt'">包含账号排队，最多等待 30 秒；账号正忙会提前提示。</small></div>
      <div v-else-if="test.result && test.result.ok" class="pool-chat-answer"><span>{{ test.result.kind==='image' ? '生成结果' : '模型回答' }} <small>{{ test.result.model }} · {{ (test.result.elapsed_ms/1000).toFixed(2) }} s</small></span>
        <div v-if="test.result.kind==='image'" class="pool-image-preview"><n-image v-for="(image,index) in test.result.images" :key="index" :src="'data:'+image.mime_type+';base64,'+image.b64_json" :alt="'生图测试结果 '+(index+1)" object-fit="contain"/><small>点击图片放大查看</small></div>
        <pre v-else>{{ test.result.reply }}</pre>
      </div>
    </div>
    <p class="pool-field-hint">{{ test.kind==='image' ? '生成一张测试图片，会使用上游额度；本站不扣用户余额。' : '发送一次 hi，会使用上游额度；回答保存在测试记录中，本站不扣用户余额。' }}</p>
    <n-alert v-if="test.error" type="error" :show-icon="false">{{ test.error }}</n-alert>
    <n-alert v-if="test.result && !test.result.ok" :type="test.result.error_kind==='capacity' ? 'warning' : 'error'" :show-icon="false">{{ test.result.error }}</n-alert>
    <template #footer><n-button type="primary" :loading="test.running" :disabled="test.checking || !test.model || (test.kind==='image' && !test.prompt.trim())" @click="runTest">{{ test.kind==='image' ? '生成测试图片' : '发送测试请求' }}</n-button></template>
  </n-modal>

  <GPTOperations v-if="resetRow" :key="resetRow.id" :row="resetRow" :reset-only="true" @close="resetRow=null" @saved="reload()"/>

  <n-drawer v-model:show="detail.show" :width="'min(920px,100vw)'" class="pool-detail-drawer"><n-drawer-content title="账号详情" closable>
    <n-alert v-if="detail.error" type="error" :show-icon="false">{{ detail.error }}</n-alert>
    <div v-if="detail.row" class="pool-detail-identity">
      <div class="pool-identity-mark"><Ic name="user" :size="23"/></div>
      <div class="pool-identity-copy"><h2>{{ detail.row.name }}</h2><div><span>#{{ detail.row.id }}</span><span>{{ detail.row.channel_type==='gpt' ? 'OpenAI' : detail.row.channel }} · {{ TYPE[detail.row.account_type] }}</span><n-tag size="small" :type="detail.row.schedulable ? 'success' : 'warning'" :bordered="false">{{ stateLabel(detail.row) }}</n-tag></div></div>
      <n-button v-if="detail.row?.can_map_models" secondary type="primary" size="small" @click="setupIds=[detail.row.id]">模型与分组</n-button>
      <n-button secondary size="small" :disabled="detail.loading" @click="openEditor(detail.row)"><template #icon><Ic name="pencil" :size="14"/></template>编辑</n-button>
    </div>
    <div v-if="detail.row" class="admin-related">
      <a :href="accountLogs(detail.row)">近 30 天调用</a>
      <a :href="accountLogs(detail.row,'failed')">近 30 天异常</a>
      <a :href="accountLogs(detail.row,'switch')">近 30 天切出记录</a>
    </div>
    <n-spin :show="detail.loading"><n-tabs v-model:value="detail.tab" type="line" animated>
      <n-tab-pane v-if="detail.row?.channel_type==='gpt'" name="gpt" tab="上游操作"><GPTOperations v-if="detail.show && detail.tab==='gpt'" :key="detail.row.id" :row="detail.row" @saved="reload();openDetails(detail.row,'gpt')"/></n-tab-pane>
      <n-tab-pane name="info" tab="基本信息"><template v-if="detail.row">
        <section v-if="detail.row.channel_type==='gpt'" class="pool-upstream-panel" aria-label="GPT 上游资料与额度">
          <div class="pool-section-heading"><h3><Ic name="gauge" :size="17"/>上游套餐与额度</h3><n-button text size="small" :loading="!!syncing[detail.row.id]" @click="syncAccount(detail.row,true)">同步上游</n-button></div>
          <div class="pool-upstream-summary">
            <div class="pool-upstream-plan"><strong>{{ planLabel(detail.row.plan_type) }}</strong><span>{{ detail.row.workspace_name || 'GPT 账号' }}</span><small>订阅至 {{ clock(detail.row.subscription_expires_at) }}</small></div>
            <div><Ic name="coins" :size="18"/><strong>{{ creditsValue(detail.row) }}</strong><span>Codex 积分</span></div>
            <div><Ic name="gift" :size="18"/><strong>{{ detail.row.gpt_reset_credits ? detail.row.gpt_reset_credits.available_count : '—' }}</strong><span>可用重置券</span></div>
          </div>
          <div v-for="window in quotaWindows(detail.row)" :key="window.label" class="pool-detail-window">
            <b>{{ window.label }}</b><span class="pool-quota-track"><i :class="window.tone" :style="{width:window.width+'%'}"></i></span><strong>{{ window.value==null ? '—' : window.value+'%' }}</strong><small :title="clock(window.reset)">{{ window.reset ? clock(window.reset)+' 重置' : '重置时间未提供' }}</small>
          </div>
          <p v-if="!quotaWindows(detail.row).length" class="pool-field-hint">上游尚未返回用量窗口</p>
          <p v-if="detail.row.gpt_reset_credits && detail.row.gpt_reset_credits.expirations.length" class="pool-field-hint">重置券到期：{{ detail.row.gpt_reset_credits.expirations.map(clock).join('、') }}</p>
        </section>
        <div class="pool-info-sections"><section v-for="section in detailSections(detail.row)" :key="section.title" class="pool-info-section">
          <h3><Ic :name="section.icon" :size="17"/>{{ section.title }}</h3><dl><div v-for="field in section.fields" :key="field[0]" :class="{'pool-fact-wide':field[2]}"><dt>{{ field[0] }}</dt><dd>{{ field[1] }}</dd></div></dl>
        </section></div>
        <details class="pool-credential-details"><summary><Ic name="key" :size="15"/>认证字段</summary><p>{{ detail.row.credential_fields.join(' · ') || '无' }}</p></details>
        <n-alert v-if="detail.row.last_error" type="warning" :show-icon="false" style="margin-top:16px">{{ detail.row.last_error }}</n-alert>
      </template></n-tab-pane>
      <n-tab-pane name="stats" tab="用量统计"><template v-if="detail.stats">
        <div class="pool-section-heading pool-stats-heading"><h3>本站调用概览</h3><span>近 30 天 · 此账号</span></div>
        <div class="pool-detail-metrics">
          <div><span><Ic name="response" :size="15"/>请求</span><strong>{{ nf(detail.stats.summary.requests) }}</strong></div>
          <div><span><Ic name="database" :size="15"/>Token</span><strong :title="nf(detail.stats.summary.tokens)">{{ compact(detail.stats.summary.tokens) }}</strong><small>含已记录缓存读写</small></div>
          <div><span><Ic name="wallet" :size="15"/>账号计费</span><strong :title="'官方原价 ' + usd(detail.stats.summary.standard_cost)">{{ accountCost(detail.stats.summary) }}</strong><small>{{ costCoverage(detail.stats.summary) }}</small></div>
          <div><span><Ic name="user" :size="15"/>用户计费</span><strong>{{ usd(detail.stats.summary.user_cost) }}</strong><small>官方原价 {{ usd(detail.stats.summary.standard_cost) }}</small></div>
        </div>
        <div v-if="!hasStats" class="pool-detail-empty"><span class="pool-empty-mark"><Ic name="bars" :size="28"/></span><h3>还没有本站调用记录</h3><p>通过网关调用后，趋势、模型分布与请求明细会显示在这里。<br>账号测试单独保存在“测试与计划”，不计入调用统计。</p><n-button v-if="canTest(detail.row)" secondary @click="openTest(detail.row)">发送 hi 测试账号</n-button></div>
        <template v-else>
          <section class="pool-detail-section"><div class="pool-section-heading"><h3>每日请求</h3><span>近 30 天</span></div><BarChart :items="chartItems" color="var(--console-accent)" :height="130"/></section>
          <div class="pool-window-totals"><div v-for="key in ['5h','7d']" :key="key"><span><Ic name="clock" :size="14"/>近 {{ key }}</span><b>{{ nf(detail.stats.windows[key].requests) }} 次</b><small>{{ compact(detail.stats.windows[key].tokens) }} Token · 账号计费 {{ accountCost(detail.stats.windows[key]) }} · {{costCoverage(detail.stats.windows[key])}}</small></div></div>
          <section v-if="detail.stats.models.length" class="pool-detail-section"><div class="pool-section-heading"><h3>模型分布</h3><span>{{ detail.stats.models.length }} 个模型</span></div><n-table size="small" :bordered="false"><thead><tr><th>模型</th><th>请求</th><th>Token</th><th>账号计费</th></tr></thead><tbody><tr v-for="r in detail.stats.models" :key="r.model"><td>{{ r.model }}</td><td>{{ nf(r.requests) }}</td><td>{{ compact(r.tokens) }}</td><td :title="costCoverage(r)">{{ accountCost(r) }}</td></tr></tbody></n-table></section>
          <section v-if="detail.stats.recent.length" class="pool-detail-section"><div class="pool-section-heading"><h3>最近请求</h3><span>最近 {{ detail.stats.recent.length }} 条</span></div><n-table size="small" :bordered="false"><thead><tr><th>时间</th><th>模型</th><th>输入 / 输出</th><th>耗时</th></tr></thead><tbody><tr v-for="r in detail.stats.recent" :key="r.id"><td>{{ clock(r.created_at) }}</td><td>{{ r.model }}</td><td>{{ nf(r.input_tokens) }} / {{ nf(r.output_tokens) }}</td><td>{{ (r.duration_ms/1000).toFixed(2) }} s</td></tr></tbody></n-table></section>
          <p class="pool-field-hint">仅统计已归属此账号的本站请求；上游用量与订阅额度见“基本信息”。</p>
        </template>
      </template></n-tab-pane>
      <n-tab-pane name="tests" tab="测试与计划"><template v-if="detail.row">
        <section class="pool-plan-panel"><div class="pool-section-heading"><h3><Ic name="clock" :size="17"/>测试计划</h3><span>固定发送 hi，保存原文回答</span></div>
        <n-form label-placement="top" :show-feedback="false" class="pool-plan-form">
          <n-form-item label="测试模型"><div class="pool-model-picker"><n-select v-model:value="planForm.model" filterable :loading="!!modelLoading[detail.row.id]" :options="planOptions" placeholder="选择上游模型"/><n-button v-if="detail.row.channel_type==='gpt'" secondary :disabled="planBusy || savingPlan" :loading="!!modelLoading[detail.row.id] || !!modelScan(detail.row).running" @click="loadTestModels(detail.row,true)" aria-label="检测可用模型">检测可用模型</n-button></div></n-form-item>
          <n-form-item label="间隔"><n-select v-model:value="planForm.interval_seconds" :options="[{label:'5 分钟',value:300},{label:'30 分钟',value:1800},{label:'1 小时',value:3600},{label:'6 小时',value:21600},{label:'24 小时',value:86400}]"/></n-form-item>
        </n-form>
        <n-alert v-if="planError" type="error" :show-icon="false">{{ planError }}</n-alert>
        <p v-if="detail.plan?.enabled && !planTestable" class="pool-field-hint">当前模型不可测试。可以关闭原计划，或选择可用模型后保存。</p>
        <p v-else class="pool-field-hint">{{ detail.row.channel_type==='gpt' ? '此账号当前有 ' + planOptions.length + ' 个可用于计划的模型' : modelHint(detail.row) }}</p>
    <n-progress v-if="modelScan(detail.row).running" type="line" :percentage="modelScan(detail.row).total ? Math.round(100*modelScan(detail.row).done/modelScan(detail.row).total) : 0" :show-indicator="false" :height="3"/>
        <div class="pool-plan-actions"><label><n-switch v-model:value="planForm.enabled" size="small" aria-label="启用定时测试"/><span>定时测试</span></label><n-space><n-button secondary :disabled="planBusy || !planTestable" @click="openTest(detail.row,planForm.model)">测试一次</n-button><n-button type="primary" :loading="savingPlan" :disabled="planBusy || (!planTestable && !stopOnly)" @click="savePlan">保存计划</n-button></n-space></div>
        <p class="pool-field-hint">{{ detail.plan && detail.plan.enabled ? '下次测试：'+clock(detail.plan.next_run)+' · ' : '' }}测试使用上游额度，本站不扣用户余额。</p></section>
        <section class="pool-detail-section"><div class="pool-section-heading"><h3>最近测试</h3><span>{{ detail.history.length }} 条记录</span></div>
          <div v-if="!detail.history.length" class="pool-history-empty"><Ic name="response" :size="21"/><span>测试后，这里会保留模型的实际回答</span></div>
          <details v-for="(r,index) in detail.history" :key="r.id" class="pool-test-record" :open="index===0"><summary><Ic :name="r.ok ? 'circleCheck' : 'alert'" :size="17" :class="r.ok ? 'is-success' : 'is-error'"/><strong>{{ r.kind==='image' ? '生图 · ' : '' }}{{ r.model }}</strong><time>{{ clock(r.created_at) }}</time><span>{{ (r.elapsed_ms/1000).toFixed(2) }} s</span><Ic name="chevronDown" :size="14"/></summary><div class="pool-test-record-body"><small>{{ r.prompt ? '发送：'+r.prompt : '旧版测试请求' }}</small><pre>{{ r.ok ? r.reply || '此条旧记录没有保存文本回答' : r.error }}</pre></div></details>
        </section>
      </template></n-tab-pane>
    </n-tabs></n-spin>
  </n-drawer-content></n-drawer>

  <n-modal v-model:show="proxy.show" preset="card" title="添加或测试代理" class="pool-editor-modal">
    <p class="pool-stat-note">名称可选填，地址自动识别格式；未带协议时使用 HTTP。</p>
    <n-alert v-if="proxy.error" type="error" :show-icon="false">{{ proxy.error }}</n-alert>
    <div class="pool-form-grid">
      <n-input v-model:value="proxy.name" placeholder="代理名称（选填）" maxlength="100" :input-props="{'aria-label':'代理名称'}"/>
      <n-input v-model:value="proxy.url" type="password" show-password-on="click" placeholder="粘贴代理地址（自动识别格式）" :input-props="{'aria-label':'代理地址'}" @keydown.enter="proxy.url.trim() && !proxy.running && saveProxy()"/>
    </div>
    <n-button type="primary" :loading="proxy.running" :disabled="!proxy.url.trim()" @click="saveProxy" style="margin:14px 0">保存代理</n-button>
    <p class="pool-stat-note">测试代理到 GPT 接口的网络连通性，延迟为收到接口响应的耗时。</p>
    <n-table size="small" :bordered="false"><thead><tr><th>名称</th><th>地址</th><th>账号数</th><th>GPT 连通性</th><th>操作</th></tr></thead>
      <tbody><tr v-for="p in options.proxies" :key="p.id"><td>{{ p.name }}</td><td>{{ p.address }}</td><td>{{ p.accounts }}</td>
        <td><template v-if="proxyTests[p.id] && !proxyTests[p.id].running">
          <n-tooltip v-if="proxyTests[p.id].ok"><template #trigger><n-tag type="success" size="small" :bordered="false">已连通 · {{ nf(proxyTests[p.id].latency_ms) }} ms</n-tag></template>{{ proxyTests[p.id].message }}</n-tooltip>
          <template v-else><n-tag type="error" size="small" :bordered="false">连接失败</n-tag><p class="pool-stat-note" style="max-width:220px;margin:6px 0 0">{{ proxyTests[p.id].message }}</p></template>
        </template><n-text v-else depth="3">{{ proxyTests[p.id] ? '连接中…' : '未测试' }}</n-text></td>
        <td><n-space :size="12"><n-button text type="primary" :loading="!!(proxyTests[p.id] && proxyTests[p.id].running)" @click="testProxy(p.id)">测试 GPT</n-button></n-space></td>
      </tr></tbody>
    </n-table>
  </n-modal>
  <AccountSetup v-if="setupIds.length" :ids="setupIds" @close="setupIds=[]" @saved="syncMappings"/>
  <GPTPAT v-model:show="patShow" :proxies="proxyOptions" @saved="r=>{setupImported(r);reload()}"/>
  <n-modal v-model:show="pausing.show" preset="card" title="临时暂停调度" class="pool-editor-modal"
    :mask-closable="!pausing.saving" :close-on-esc="!pausing.saving" :closable="!pausing.saving">
    <n-space vertical :size="16">
      <strong>{{pausing.row?.name || pausing.row?.identity}} · #{{pausing.row?.id}}</strong>
      <n-input-number v-model:value="pausing.minutes" :min="1" :max="43200" :disabled="pausing.saving"
        :input-props="{'aria-label':'暂停分钟数'}"><template #suffix>分钟</template></n-input-number>
      <n-input v-model:value="pausing.reason" placeholder="暂停原因" maxlength="500" :disabled="pausing.saving"/>
      <n-space justify="end">
        <n-button :disabled="pausing.saving" @click="pausing.show=false">取消</n-button>
        <n-button type="primary" :loading="pausing.saving" @click="saveTemporary">确认暂停</n-button>
      </n-space>
    </n-space>
  </n-modal>
  <n-modal v-model:show="oauth.show" preset="card" :title="oauth.row ? '重新授权 · '+oauth.row.name : '添加 GPT OAuth 账号'" class="pool-editor-modal" :mask-closable="!oauth.running" :close-on-esc="!oauth.running" :closable="!oauth.running">
    <n-space vertical :size="16">
      <n-alert v-if="oauth.error" type="error" :show-icon="false">{{ oauth.error }}</n-alert>
      <n-select v-model:value="oauth.proxy_id" clearable :disabled="!!oauth.session_id" :options="proxyOptions" placeholder="凭据交换使用的代理（默认直连）"/>
      <n-button :loading="oauth.running" @click="startOAuth">{{ oauth.session_id ? '重新生成授权链接' : '生成授权链接' }}</n-button>
      <template v-if="oauth.auth_url"><n-alert type="info" :show-icon="false">打开授权页并完成登录。浏览器跳到 localhost:1455 后，即使显示无法连接，也请复制地址栏里的完整地址粘贴到下面。授权会话 30 分钟内有效。</n-alert>
        <a :href="oauth.auth_url" target="_blank" rel="noreferrer noopener" class="pool-oauth-link">打开 OpenAI 授权页 ↗</a>
        <n-input v-model:value="oauth.callback_url" type="textarea" :autosize="{minRows:3,maxRows:6}" placeholder="http://localhost:1455/auth/callback?code=...&state=..."/>
        <n-button type="primary" :loading="oauth.running" :disabled="!oauth.callback_url.trim()" @click="finishOAuth">交换凭据并保存账号</n-button>
      </template>
    </n-space>
  </n-modal>
</div>`,
  };
  window.BitPortalPool = { Pool };
  window.BitPortalAdmin.Admin.components.Pool = Pool;
})();
