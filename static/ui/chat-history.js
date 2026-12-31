// 对话上下文与本机记录都限定在当前项目和计费方式内。
(function () {
  "use strict";
  const { ref, computed, reactive, watch, onUnmounted } = Vue;
  const { UI, Ic, msg } = window.BitPortal;

  function useChatHistory({ project, key, teamKey, missingKey, model, temperature, maxTokens,
    models, allowed, turns, draft, editing, busy, stop, scrollToLatest, resume }) {
    const team = computed(() => !!teamKey.value);
    const storageKey = computed(() => {
      if (!project.value?.id || missingKey.value) return null;
      const payer = team.value ? "team:" + teamKey.value.team_id + ":" + key.value : "personal:" + key.value;
      return "bitapi_playground_sessions_v2:" + project.value.id + ":" + payer;
    });
    const MAX_SESSIONS = 50;
    const sessions = ref([]);
    const activeId = ref(null);
    const historyOpen = ref(false);
    const historySearch = ref("");
    const renamingId = ref(null);
    const renameDraft = ref("");

    let quotaWarned = false;

    const cloneTurns = (list) => (list || []).map((t) => ({
      role: t.role, text: t.text || "", reasoning: t.reasoning || "",
      rid: t.rid || "", model: t.model || "", teamId: t.teamId,
      frt: t.frt ?? null, ms: t.ms ?? null, usage: t.usage || null,
      bill: t.bill || null, err: t.err || "",
    }));
    const readStoredSessions = () => {
      const key = storageKey.value;
      if (!key) return [];
      try {
        const raw = localStorage.getItem(key);
        const parsed = raw ? JSON.parse(raw) : [];
        return Array.isArray(parsed)
          ? parsed.filter((x) => x && typeof x.id === "string" && Array.isArray(x.turns))
              .sort((a, b) => (b.updatedAt || 0) - (a.updatedAt || 0))
              .slice(0, MAX_SESSIONS)
          : null;
      } catch (e) {
        // A failed read is not an empty history and must not be written back.
        return null;
      }
    };
    const writeStoredSessions = (nextList, { trimOldest = false } = {}) => {
      const key = storageKey.value;
      if (!key) return false;
      let list = nextList.slice(0, MAX_SESSIONS);
      if (!list.length) {
        try { localStorage.removeItem(key); } catch { msg.error('未能清空本机对话'); return false; }
        sessions.value = [];
        return true;
      }
      while (list.length) {
        try {
          localStorage.setItem(key, JSON.stringify(list));
          sessions.value = list;
          return true;
        } catch (e) {
          const isQuota = e && (e.name === "QuotaExceededError" || e.code === 22 || e.code === 1014);
          if (!trimOldest || !isQuota || list.length <= 1) {
            if (!quotaWarned) {
              quotaWarned = true;
              msg.warning("未能保存本机对话，请检查浏览器存储空间");
            }
            return false;
          }
          list = list.slice(0, -1);
        }
      }
      return false;
    };
    const enabled = ref(false);
    const preference = () => storageKey.value + ":enabled";
    function readPreference() {
      if (!storageKey.value) return false;
      try {
        const value = localStorage.getItem(preference());
        return value == null ? !team.value : value === "1";
      } catch { return false; }
    }
    function setEnabled(value) {
      if (!storageKey.value || busy.value) return;
      try {
        localStorage.setItem(preference(), value ? "1" : "0");
        enabled.value = value;
      } catch { msg.error("无法更改浏览器存储设置"); }
    }
    function reset() {
      if (busy.value) stop();
      activeId.value = null;
      turns.value = [];
      draft.value = "";
      editing.value = null;
      renamingId.value = null;
      renameDraft.value = "";
    }
    function clear() {
      if (busy.value) return;
      reset();
      historyOpen.value = false;
    }
    function refresh() {
      sessions.value = readStoredSessions() ?? [];
      if (activeId.value && !sessions.value.some(s => s.id === activeId.value)) {
        reset();
        return false;
      }
      return true;
    }
    function onStorageSync(e) {
      if (!storageKey.value) return;
      if (e.key === null || e.key === preference()) enabled.value = readPreference();
      if (e.key === null || e.key === storageKey.value) refresh();
    }
    window.addEventListener("storage", onStorageSync);
    onUnmounted(() => window.removeEventListener("storage", onStorageSync));

    const defaultTitle = (list) => {
      const first = (list || []).find((t) => t.role === "user" && t.text?.trim());
      if (!first) return "未命名对话";
      const clean = first.text.trim().replace(/\s+/g, " ");
      return clean.length > 28 ? clean.slice(0, 28) + "…" : clean;
    };
    // An existing id disappearing is a deletion, including when a storage event is still queued.
    const ticket = () => ({ scope:storageKey.value, id:activeId.value });
    const current = t => t && t.scope === storageKey.value && t.id === activeId.value;
    function save(previous) {
      if ((previous && !current(previous)) || !turns.value.length || !enabled.value || !readPreference()) return null;
      const latest = readStoredSessions();
      if (!latest) { msg.warning("未能读取本机对话，本轮未保存"); return null; }
      const prior = latest.find(item => item.id === activeId.value);
      if (activeId.value && !prior) { reset(); return null; }
      const now = Date.now();
      const item = {
        id: prior?.id || ("s_" + now + "_" + Math.random().toString(36).slice(2, 10)),
        title: prior?.customTitle ? prior.title : defaultTitle(turns.value),
        customTitle: !!prior?.customTitle, model: model.value,
        temperature: temperature.value, maxTokens: maxTokens.value,
        updatedAt: now, turns: cloneTurns(turns.value),
      };
      if (!writeStoredSessions([item, ...latest.filter(s => s.id !== item.id)], {trimOldest:true})) return null;
      activeId.value = item.id;
      return ticket();
    }
    function attachBill(t, rid, bill) {
      if (!t?.id || t.scope !== storageKey.value) return;
      // Reopening a conversation replaces its turn objects while a bill can still be in flight.
      if (current(t)) {
        const visible = turns.value.find(x => x.rid === rid);
        if (visible) visible.bill = bill;
      }
      if (!enabled.value || !readPreference()) return;
      const latest = readStoredSessions();
      const turn = latest?.find(item => item.id === t.id)?.turns.find(x => x.rid === rid);
      if (!turn) return;
      turn.bill = bill;
      writeStoredSessions(latest);
    }

    const selectSession = (item) => {
      if (busy.value || !item) return;
      item = readStoredSessions()?.find(s => s.id === item.id);
      if (!item) { refresh(); return; }
      activeId.value = item.id;
      turns.value = cloneTurns(item.turns);
      if (item.model && models.value.some((m) => m.model === item.model) && allowed(item.model)) {
        model.value = item.model;
      }
      temperature.value = item.temperature ?? null;
      maxTokens.value = item.maxTokens ?? null;
      draft.value = "";
      editing.value = null;
      renamingId.value = null;
      historyOpen.value = false;
      scrollToLatest();
    };
    const startRename = (item) => {
      renamingId.value = item.id;
      renameDraft.value = item.title || "";
    };
    const cancelRename = () => {
      renamingId.value = null;
      renameDraft.value = "";
    };
    const commitRename = (item) => {
      const next = renameDraft.value.trim();
      if (next) {
        const latest = readStoredSessions();
        const target = latest?.find((x) => x.id === item.id);
        if (target) {
          target.title = next.slice(0, 60);
          target.customTitle = true;
          writeStoredSessions(latest);
        }
      }
      cancelRename();
    };
    function removeSession(id) {
      if (busy.value) return;
      const latest = readStoredSessions();
      if (!latest) return msg.warning("未能读取本机对话，请重试");
      if (!writeStoredSessions(latest.filter(x => x.id !== id))) return;
      if (activeId.value === id) reset();
      if (renamingId.value === id) cancelRename();
    }
    function clearAllSessions() {
      if (busy.value || !writeStoredSessions([])) return;
      reset();
      msg.success("已清空本机对话");
    }
    const filteredSessions = computed(() => {
      const q = historySearch.value.trim().toLowerCase();
      if (!q) return sessions.value;
      return sessions.value.filter((s) =>
        (s.title || "").toLowerCase().includes(q)
        || (s.model || "").toLowerCase().includes(q)
        || (s.turns || []).some((t) => (t.text || "").toLowerCase().includes(q))
      );
    });
    const formatRelTime = (ts) => {
      if (!ts) return "";
      const diff = Math.max(0, Date.now() - ts);
      if (diff < 60000) return "刚刚";
      if (diff < 3600000) return Math.floor(diff / 60000) + " 分钟前";
      if (diff < 86400000) return Math.floor(diff / 3600000) + " 小时前";
      const d = new Date(ts);
      const pad = (n) => String(n).padStart(2, "0");
      return pad(d.getMonth() + 1) + "-" + pad(d.getDate()) + " " + pad(d.getHours()) + ":" + pad(d.getMinutes());
    };
    let first = true;
    watch(storageKey, next => {
      reset();
      historyOpen.value = false;
      historySearch.value = "";
      enabled.value = readPreference();
      refresh();
      if (next) {
        if (first && resume && enabled.value && sessions.value.length) selectSession(sessions.value[0]);
        first = false;
      }
    }, { immediate:true, flush:"sync" });
    return reactive({ team, storageKey, enabled, setEnabled, activeId, sessions, filteredSessions, historySearch, historyOpen,
      renameDraft, renamingId, clear, startRename, cancelRename, commitRename, removeSession, clearAllSessions,
      selectSession, formatRelTime, ticket, attachBill, refresh, save });
  }

  UI.useChatHistory = useChatHistory;
  UI.components.ChatHistory = {
    components:{ Ic }, props:{ history:Object, busy:Boolean },
    setup(props) { return Vue.toRefs(props.history); },
    template:`
  <n-drawer v-model:show="historyOpen" placement="left" width="min(340px,100vw)">
    <n-drawer-content :title="team ? '团队对话' : '历史对话'" closable>
      <div class="studio-history-bar">
        <label for="studio-save-history">在本机保存对话</label>
        <n-switch id="studio-save-history" :value="enabled" :disabled="!storageKey || busy"
          aria-label="在本机保存对话" @update:value="setEnabled"/>
      </div>
      <div class="studio-history-bar">
        <n-button type="primary" secondary size="small" :disabled="busy" @click="clear">
          <template #icon><Ic name="compose" :size="15"/></template>新对话
        </n-button>
        <n-popconfirm v-if="sessions.length" v-bind="$dangerConfirm" @positive-click="clearAllSessions">
          <template #trigger><n-button quaternary size="small" type="error" :disabled="busy">清空全部</n-button></template>
          删除当前计费方式的 {{sessions.length}} 条本机对话？
        </n-popconfirm>
      </div>
      <n-input v-if="sessions.length" v-model:value="historySearch" size="small" clearable placeholder="搜索历史对话…" class="studio-history-search">
        <template #prefix><Ic name="search" :size="14"/></template>
      </n-input>
      <div v-if="!filteredSessions.length" class="studio-history-empty">
        {{ sessions.length ? '没有匹配的历史对话' : enabled ? '暂无历史对话' : '本机保存已关闭' }}
      </div>
      <ul v-else class="studio-history-list">
        <li v-for="item in filteredSessions" :key="item.id" :class="['studio-history-item', {'is-active': item.id === activeId}]">
          <div v-if="renamingId === item.id" class="studio-history-rename">
            <n-input v-model:value="renameDraft" size="small" maxlength="60" placeholder="输入对话标题"
              @keyup.enter="commitRename(item)" @keyup.esc="cancelRename"/>
            <button type="button" title="保存" aria-label="保存" @click="commitRename(item)"><Ic name="check" :size="15"/></button>
            <button type="button" title="取消" aria-label="取消" @click="cancelRename"><Ic name="circleX" :size="15"/></button>
          </div>
          <template v-else>
            <button type="button" class="studio-history-main" :disabled="busy" @click="selectSession(item)">
              <span class="studio-history-title">{{ item.title || '未命名对话' }}</span>
              <span class="studio-history-meta">
                <span v-if="item.model">{{ item.model }}</span>
                <span>{{ Math.max(1, Math.ceil((item.turns?.length || 0) / 2)) }} 轮</span>
                <time>{{ formatRelTime(item.updatedAt) }}</time>
              </span>
            </button>
            <div class="studio-history-ops">
              <button type="button" title="重命名" aria-label="重命名" :disabled="busy" @click.stop="startRename(item)"><Ic name="pencil" :size="14"/></button>
              <n-popconfirm v-bind="$dangerConfirm" @positive-click="removeSession(item.id)">
                <template #trigger><button type="button" title="删除" aria-label="删除" :disabled="busy" @click.stop><Ic name="trash" :size="14"/></button></template>
                删除这条历史对话？
              </n-popconfirm>
            </div>
          </template>
        </li>
      </ul>
      <p v-if="sessions.length" class="studio-history-note">仅在本机保存，最多 50 条</p>
    </n-drawer-content>
  </n-drawer>`,
  };
})();
