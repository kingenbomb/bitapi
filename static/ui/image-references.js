(function () {
  "use strict";
  const { ref, computed, reactive, watch, onUnmounted } = Vue;
  const { UI, Ic, msg } = window.BitPortal;
  const MAX_REFS = 4, MAX_BYTES = 5 * 1024 * 1024, MAX_TOTAL = 8 * 1024 * 1024;
  const TYPES = new Set(["image/png", "image/jpeg", "image/webp", "image/gif"]);

  async function fromResult(url, signal, remaining) {
    const response = await window.fetch(url, { signal, referrerPolicy:"no-referrer", credentials:"same-origin" });
    if (!response.ok || !response.body) throw new Error("无法读取图片，请保存后上传");
    const type = (response.headers.get("content-type") || "").split(";")[0].trim().toLowerCase();
    if (!TYPES.has(type)) throw new Error("图片格式不支持");
    const reader = response.body.getReader();
    const chunks = [];
    let size = 0;
    while (true) {
      const {done, value} = await reader.read();
      if (done) break;
      size += value.byteLength;
      if (size > MAX_BYTES || size > remaining) {
        await reader.cancel();
        throw new Error(size > MAX_BYTES ? "单张参考图不能超过 5 MB" : "参考图合计不能超过 8 MB");
      }
      chunks.push(value);
    }
    return new File(chunks, "generated." + type.split("/")[1], {type});
  }

  UI.useImageReferences = function (kind, busy) {
    const refs = ref([]), loading = ref(false), dragging = ref(false);
    const remaining = computed(() => MAX_TOTAL - refs.value.reduce((sum, item) => sum + item.size, 0));
    const locked = computed(() => loading.value || busy.value || kind.value !== "image");
    const isEdit = computed(() => kind.value === "image" && refs.value.length > 0);
    let pending = null, id = 0;
    function clear() {
      pending?.abort();
      pending = null;
      loading.value = false;
      dragging.value = false;
      refs.value = [];
    }
    watch(kind, clear, {flush:"sync"});
    onUnmounted(clear);
    async function add(files, url) {
      if (locked.value) return;
      const controller = new AbortController();
      pending = controller;
      loading.value = true;
      try {
        let list;
        if (url) {
          if (!remaining.value) return msg.warning("参考图合计不能超过 8 MB");
          const timer = setTimeout(() => controller.abort(), 20000);
          try {
            list = [await fromResult(url, controller.signal, remaining.value)];
          } finally {
            clearTimeout(timer);
          }
        } else {
          list = Array.from(files || []);
        }
        for (const file of list) {
          if (controller.signal.aborted) break;
          if (refs.value.length >= MAX_REFS) { msg.warning("最多支持 4 张参考图"); break; }
          if (!TYPES.has(file.type.toLowerCase())) { msg.warning("仅支持 PNG、JPEG、WEBP 或 GIF"); continue; }
          if (!file.size || file.size > MAX_BYTES) { msg.warning("请选择不超过 5 MB 的有效图片"); continue; }
          if (file.size > remaining.value) {
            msg.warning("参考图合计不能超过 8 MB");
            continue;
          }
          const preview = await new Promise((resolve, reject) => {
            const reader = new FileReader();
            reader.onload = () => resolve(reader.result);
            reader.onerror = () => reject(new Error("无法读取参考图"));
            reader.readAsDataURL(file);
          });
          if (controller.signal.aborted) break;
          refs.value.push({id:++id, name:file.name, mime:file.type, size:file.size, preview, data:preview.split(",")[1]});
        }
      } catch (error) {
        if (controller !== pending) return;
        if (controller.signal.aborted) msg.error("参考图下载超时，请重试或保存后上传");
        else {
          controller.abort();
          msg.error(error instanceof TypeError ? "无法读取图片，请保存后上传" : error.message);
        }
      } finally {
        if (controller === pending) {
          pending = null;
          loading.value = false;
        }
      }
    }
    function onPick(event) {
      const files = Array.from(event.target.files || []);
      event.target.value = "";
      return add(files);
    }
    function onPaste(event) {
      if (kind.value !== "image") return;
      const files = Array.from(event.clipboardData?.files || []).filter(f => f.type.startsWith("image/"));
      if (!files.length) return;
      event.preventDefault();
      return add(files);
    }
    function onDrop(event) {
      dragging.value = false;
      return add(event.dataTransfer?.files);
    }
    function onDragLeave(event) {
      if (!event.currentTarget.contains(event.relatedTarget)) dragging.value = false;
    }
    return reactive({refs, loading, isEdit, locked, dragging, clear, MAX_REFS, onPick, onPaste, onDrop, onDragLeave,
      remove(id) { refs.value = refs.value.filter(item => item.id !== id); },
      useAsRef(url) { return add(null, url); },
      payload() { return refs.value.map(({name, mime, data}) => ({filename:name, mime, data})); },
    });
  };

  UI.components.ImageReferences = {
    components:{ Ic }, props:{ images:Object },
    setup(props) { return { ...Vue.toRefs(props.images), refInput:ref(null) }; },
    template:`
    <div class="art-field">
      <div class="art-line">
        <b>参考图（可选）</b>
        <div>
          <span>{{refs.length}} / {{MAX_REFS}}</span>
          <button v-if="refs.length" type="button" :disabled="locked" @click="clear">清空</button>
        </div>
      </div>
      <input ref="refInput" type="file" accept="image/png,image/jpeg,image/webp,image/gif" multiple style="display:none" @change="onPick"/>
      <div class="art-dropzone" :class="{'is-drag':dragging,'is-disabled':locked}"
        @click="!locked && refInput?.click()"
        @keydown.enter.prevent="!locked && refInput?.click()"
        @keydown.space.prevent="!locked && refInput?.click()"
        @dragover.prevent="!locked && (dragging=true)"
        @dragleave.prevent="onDragLeave"
        @drop.prevent="onDrop"
        @paste="onPaste"
        :tabindex="locked ? -1 : 0" :aria-disabled="locked" :aria-busy="loading" role="button" aria-label="上传参考图片">
        <Ic name="image" :size="18"/>
        <span aria-live="polite">{{ loading ? '正在读取参考图…' : '点击、拖入或粘贴图片 · 单张 5 MB，合计 8 MB' }}</span>
      </div>
      <div v-if="refs.length" class="art-ref-grid">
        <div v-for="r in refs" :key="r.id" class="art-ref-card">
          <img :src="r.preview" :alt="r.name"/>
          <button type="button" class="art-ref-del" :disabled="locked" title="移除参考图" aria-label="移除参考图" @click.stop="remove(r.id)">
            <Ic name="circleX" :size="16"/>
          </button>
        </div>
      </div>
    </div>`,
  };
})();
