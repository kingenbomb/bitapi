# 如何配定价

bit-api 用**结对单价制**：直接填真实美元单价，不用倍率制。理由是配置时手边是官网价目表，上面写的是 `$4` 而不是"2 倍"；倍率制要人肉做除法，而且同一模型的输入输出倍数常常不一致（比如 gpt-5.6-sol 输入翻倍但输出只 1.5 倍），事后也无法从配置反推真实价格。

**单位**：token 类为 **美元 / 1M token**；`per_request` 类为 **美元 / 次**。

## 解析链

补充价目文件上限 32 MiB。写入前检查目标卷余量，最多保留两个专用暂存槽，加载或保存时回收满 24 小时的中断暂存。写入失败保留上一次成功落盘的文件。

服务从库文件同级的 `litellm_pricing.json` 读取补充价目，可用 `BITAPI_PRICING_PATH` 指定文件。没有可用本地文件时会尝试拉取 `BITAPI_PRICING_URL`，设置空值可禁用联网。默认每 86400 秒刷新，`BITAPI_PRICING_REFRESH=0` 关闭定期刷新。无有效条目时保留上一份价目，刷新不重算已预占或已结算的请求。

查价从上往下，**命中即返回**：

```
1. model_pricing 表 · 分组专属 · 精确模型名
2. model_pricing 表 · 分组专属 · prefix* 通配（多个匹配时取最长前缀）
3. model_pricing 表 · 全局(group_id 为空) · 精确名 → prefix*
4. 关联报价（特定图像和共享型号），再按内置目录、LiteLLM 价目表解析
5. 缺价时在请求上游前拒绝调用
```

路由、查价与记账统一使用模型的规范名称，兼容大小写和 `[1M]` 展示后缀。
**缺价不能隐式免费**：须补齐价格，免费模型也须显式配置 `billing_mode=free`。
缺价模型不在模型广场展示。

计费时先按请求的生效组解析单价，再用该用户在该组的专属倍率计算。未设置专属倍率时使用组默认倍率。两种倍率不相乘。倍率为 0 和清空倍率含义不同。现有订阅覆盖的请求按冻结报价结算，历史扣款保留原倍率。

「模型管理」在同一行显示发布状态、可用路由和分组倍率折算后的价格。点「定价」编辑单个型号，点「定价规则」管理所有自定义规则，包括尚未接入的型号和通配规则。分组价仅适用于该组。其他组不会继承默认组的专属价。即使是免费分组，`/v1/models` 也只列出已授权、有可用路由和有效定价的型号。

渠道或账号映射中的「对外模型」决定调用名、授权和用量归属。「定价」决定计价来源。A 绑定 B 后，各渠道的新请求都按请求所在分组查 B 的最新规则，保留原上游 ID、A 的自身规则和历史账单。绑定通配规则时只匹配同名的分组或全局规则。来源失效时按缺价处理。预览分组只影响查价，绑定对所有分组生效。订阅内的冻结报价沿用原有约定。

`GET /api/admin/pricing` 返回 `links` 和覆盖规则与绑定的 `version`。改动来源定价时，预览包含受影响的关联型号。为 A 单独设置价格时，在预览和保存的规则中传 `use_own_price: true`，同一次保存会解除 A 的绑定，所有组重新按 A 查价。

「批量删除」覆盖当前筛选结果的所有页。先用 `POST /api/admin/pricing/preview` 提交列表 `version` 和非空的规则编号数组 `remove_ids`，检查全部待删规则和合并后的价格影响，再向 `DELETE /api/admin/pricing` 提交相同的 `remove_ids` 和预览返回的 `delete_version`。预览后选择范围、价格或相关分组和路由发生变化时，整批拒绝并返回 409。每条删除写入价格记录，历史账单、定价绑定和内置参考价保留。

### 官方定价

在管理后台的「官方定价」用「一键同步」立即拉取标准价，或选每 1、6、12、24 小时自动更新，也可关闭。首次启用后立即检查，默认每 24 小时同步。页面会显示最近结果和下次时间。「同步详情」列出来源、更新条数、绑定数和未核实报价的排除数量。

同步按精确模型 ID 去重。使用 [LiteLLM](https://github.com/BerriAI/litellm/blob/main/model_prices_and_context_window.json) 收录的厂商直供美元标准价，校验厂商及报价链接域名。[星渡模型广场](https://xingdu.site/model-plaza) 只用于核对型号覆盖，独有报价、平台别名和分组折扣不导入。旧版仅来自星渡或转售平台的自动报价在列表和新绑定中隐藏，保留历史变更和已经生效的价格。来源可能滞后，绑定前可点厂商链接核价。

[OpenAI 图片标准价](https://developers.openai.com/api/docs/pricing?image-pricing-expanded=true) 覆盖 `gpt-image-2` 和 2.5、2.6 各自的 Flare、Sunburst。系列简称没有独立报价。文字输入、文字缓存读、图片输入、图片缓存读、图片输出分别按每百万 Token 5、1.25、8、2、30 美元计费，后续随完整的厂商报价更新。多张图按上游总量结算一次。按张计费仍按自定义的 `per_request` 规则执行。

- 图片生成和编辑沿用 `billing_mode=token`。基础 `input_price` 和 `cache_read_price` 对应文字，`output_price` 对应图片输出。`price_rules.image_tokens` 另存图片的 `input_price` 与 `cache_read_price`。试算用 `in_tok`、`cache_read`、`image_input`、`image_cache_read`、`out_tok` 五项互斥数量，官方价预览的 `image_sample` 不含分组倍率。
- 使用 [Images API 用量](https://developers.openai.com/api/reference/resources/images/methods/generate/) 中的 `input_tokens_details` 区分文字和图片，先扣除缓存命中再按各自单价计算。混合输入部分命中时需要 `cached_tokens_details` 分项。缺失或矛盾导致无法准确结算时返回 502 并释放预占，不按图片编码长度估算。快照记录图文分项和生效价，输入/缓存总数不重复累计。

同步只更新参考价和显式绑定的定价，不自动上架模型。新请求按新价格计费，已有预占、历史账单不变。调价仍受分组规则、个人倍率、长上下文和时段影响。手动编辑默认锁定价格，勾选「允许下次同步覆盖此价格」后才跟随同名来源。手动删除的条目不会自动恢复。来源缺失或请求失败时保留原价，部分来源可用时单独更新，开启自动更新时一小时后重试。

管理员使用 `POST /api/admin/pricing/official/sync` 立即同步，使用 `PUT /api/admin/pricing/official/schedule` 提交 `{"interval_hours":24}` 设置周期，0 关闭。返回的同步状态与列表的 `sync` 相同。时间采用 Unix 秒，`last_at` 为最近尝试，`last_success` 为上次完整成功，`next_at` 为空表示关闭。并行触发返回 409，厂商价格源失败返回 502。`plaza_total` 为对照型号总数，`excluded` 为未核实数量，`missing` 列出删除或冲突项。预览和保存官方价时，`rule.follow_sync` 决定是否允许后续同步覆盖。

初始报价见[官方价目表](../data/official_pricing.json)。[OpenAI](https://developers.openai.com/api/docs/pricing/) 采用标准档及 30 分钟缓存写价。[Anthropic](https://platform.claude.com/docs/en/about-claude/pricing) 采用 5 分钟缓存写价。[Google](https://ai.google.dev/gemini-api/docs/pricing) 采用标准档，不另收缓存写和存储费。[DeepSeek](https://api-docs.deepseek.com/quick_start/pricing/) 采用闲时基价和北京时间工作日高峰倍率，缓存写按未命中输入价计。

新增模型可直接「应用官方价」补全全局价。已有价格从模型的「定价」或渠道映射的「设置新价格或应用官方价」进入。核对选中型号，保存后新请求持续跟随，已有分组价优先。改回手动时保留当前单价供编辑，保存后停止跟随。删除前须解除所有直接绑定，历史账单不变。

- `GET /api/admin/pricing/official` 返回 `pricing` 与 `version`，每行带 `revision` 和 `bound_count`。管理员向 `POST /api/admin/pricing/official/preview` 传入 `{rule,version,removing}`，预览返回 `bound`、`impacts`、`confirmation`。向 `/api/admin/pricing/official` 提交 `{rule,version,confirmation}`，新增或修改用 POST，删除用 DELETE。型号 ID 精确匹配，变更后旧预览返回 409。
- `/api/admin/pricing` 的 `price_rules` 和 `/api/admin/models` 的 `official_binding` 均使用 `{official_model,official_revision}`。单价由服务端读取，保存官方价与更新绑定规则共用事务。型号已有全局价或跟随其他型号时，经模型定价预览修改。

### 广场价格可见性

后台「功能开关 → 官网与模型」控制「展示模型广场价格」和「登录后才能查看价格」。默认公开价格。关闭展示优先于登录限制。广场接口 `GET /api/models` 用 `price_access` 区分 `visible`、`login`、`hidden`。没有查看资格时，主模型和规格都不返回价格、规则或来源，费用试算返回 403。管理员仍可在模型定价页维护价格。

### 按请求参数定价

在「模型管理」设置美元单价并预览，新请求才使用修改后的价格。`price_rules` 可包含以下设置。

- `image` 为按次计价的图片设置 1K、2K、4K 单价。按请求尺寸的短边归类，1024 及以下为 1K，1025 到 2048 为 2K，更大为 4K。未配置的档位回落到基础按次价。
- `tiers` 为 Token 计价设置含上下限的上下文区间。普通输入加缓存读写决定档位，区间不能重叠。配置后替代单一长档，未命中或缓存价留空的项目沿用基础价。
- `effort` 按声明的思考等级调整 Token 计费倍率。`windows` 按北京时间设置时段倍率，含开始、不含结束，允许跨午夜，不允许重叠。倍率与分组倍率相乘。调用开始时冻结这些维度，结算按实际输入量匹配冻结规则。
- 每条 `windows` 的 `calendar` 省略或为 `daily` 时每天生效。`cn_weekday` 仅在北京时间周一至周五、国务院公布的放假日以外生效，调休上班的周末也排除。跨午夜按请求发起时的北京日期判断。后台「试算用量与请求参数」的 `date`（YYYY-MM-DD）和 `clock`（HH:mm）可分别指定，留空使用当日或当前时间。
- DeepSeek V4.1 Flash 1214 可在定价编辑器中填入[官方峰谷价](https://api-docs.deepseek.com/quick_start/pricing/)。2026 年 12 月的美元单价以闲时为基准，缓存写按未命中输入价处理。09:00–12:00、14:00–18:00 两段使用 `cn_weekday` 和两倍倍率。预览并确认后保存，后续官网变价需手动更新。
- 未配置区间时，`gpt-5.6-luna` 内置价格的长档阈值为 272,000。每百万 Token 的输入、输出、缓存读、缓存写普通价分别为 $0.20、$1.20、$0.02、$0.25，长档分别为 $0.40、$1.80、$0.04、$0.50。其他型号及已有自定义规则独立维护。

## 选型与改价预览

- 「模型广场 → 对比费用」调用 `POST /api/models/estimate`。访客使用默认分组，已登录用户使用自己的有效分组。`models` 传 1 至 3 个实际调用名，折叠型号须选择具体规格。该接口无需 API Key，不发起推理，不记用量。
- `in_tok` 为不含缓存的普通输入，`out_tok` 为输出，`cache_read` 为缓存读取，`units` 为按次份数。试算时 `cache_write` 填基础档写入量，`cache_write_1h` 另填 1 小时写入量，两项互不包含。未配置 1 小时价的对比模型按基础写价计算两项之和。`cost` 是原价，`amount` 是倍率后金额，`debit` 是预计扣余额。免费和额度策略下 `debit` 为零，密钥额度仍按实际计量规则统计。
- 管理员从「模型管理」进入分组价或全局价。`POST /api/admin/pricing/preview` 接受 `rule`、上述用量和 `removing`。它在当前规则快照上模拟新增、覆盖或删除，返回授权型号和分组的差异。预览按账号绑定与型号开关筛选，用分组默认倍率试算，不检查实时库存。已下架型号仍可预先配置价格。
- 控制台提交时将预览的 `version` 作为查询参数传给 `POST /api/admin/pricing` 或 `DELETE /api/admin/pricing/{id}`。规则已变化时返回 409，请刷新并核对新价格。原有直接写入接口保留可选版本参数。`GET /api/admin/catalog/history?kind=price` 查看改动，可按 `target` 限定规则名，按 `before` 向前翻页。
- 用户请求在通过计价预检时保留本次报价。后续改价不改写进行中的同型号请求和历史用量。价格与变更记录在同一事务提交，提交成功后清空解析缓存。
- `POST /api/admin/pricing/import` 仅支持合并导入，逐行验证非负价格、计费模式、分组和通配符位置。合法行保留未提供的原字段，错误行在 `skipped` 返回行号与原因。

`gpt-image-2-web` 未单独配置价格时引用同分组 `gpt-image-2.5-flare` 的价格；
修改 Flare 定价也会影响 Web 生图。Web 返回的 Token 用量由实际图片尺寸估算，
账单标注“估算”，快照保留参考模型与尺寸，不会显示为上游实测用量。

## 三种计费模式

| `billing_mode` | 公式 | 适用 |
|---|---|---|
| `token` | 各类 token × 各自单价 / 1e6 | 对话模型 |
| `per_request` | `per_request_price × units` | 图片/视频生成 |
| `free` | 0 | 白名单模型、内部测试 |

```
actual_cost = cost × group.rate_multiplier × effort_multiplier × time_multiplier
```

未命中的倍率按 1 计算。快照的 `rate_multiplier` 为本次实际使用的综合倍率。`usage_logs` 同时存 `cost`（原价）和 `actual_cost`（折后），所以调整倍率后历史账仍能解释。

### Kimi K3.2 Flash 缓存写入

「官方定价」中的 `kimi-k3.2-flash` 采用 [Kimi 美元报价](https://www.kimi.ai/resources/kimi-k3-2-flash-pricing)。每百万 Token 的 5 分钟缓存写价为 $0.30（`cache_write_price`），1 小时为 $0.60（`price_rules.cache_write_1h_price`）。后者是独立单价，未配置时沿用基础写价。官方价预览的 `cache_write_sample` 是完整试算原价，未乘分组倍率。

按 [Kimi 缓存协议](https://platform.kimi.ai/docs/guide/context-caching)，Chat 和 Responses 请求用顶层 `prompt_cache_options.ttl`，Messages 用顶层 `cache_control.ttl`。值为 `5m` 或 `1h`。指定 1 小时时按普通输入与 1 小时写入中较高的费用预占。结算只对实际写入量计费，命中部分只收缓存读费。

上游锁定的时长可能与本次请求不同。结算优先使用响应头 `Msh-Usage-Cache-Write-Tokens-5m`、`Msh-Usage-Cache-Write-Tokens-1h` 或用量中的时长分档。Messages 支持 `cache_creation.ephemeral_5m_input_tokens` 和 `ephemeral_1h_input_tokens`。只报写入合计时采用请求时长，省略时按 5 分钟。分档无效或相互矛盾时按基础写价，未分类的余量也按基础写价。缺少写入计量时不从普通输入推算写入量。

用量快照及 CSV 中的 `cache_write_5m_tokens`、`cache_write_1h_tokens` 都包含在写入合计 `cache_write_tokens` 内。`cache_write_ttl_source` 用 `upstream`、`request`、`default` 区分上游实测、按请求计价和默认档。两档单价、金额和缓存读取计数随账单冻结。

## 长上下文阶梯价

缓存读写按上游实际报告值分别计费。支持 OpenAI Chat 的
`prompt_tokens_details.cached_tokens/cache_write_tokens`、Responses 的
`input_tokens_details.cached_tokens/cache_write_tokens`，以及 Anthropic 的
`cache_read_input_tokens/cache_creation_input_tokens`。OpenAI 总输入包含缓存，
结算先扣除缓存部分再分别计价；转为 Anthropic 响应时同样只把普通输入放进 `input_tokens`。
[DeepSeek 缓存用量](https://api-docs.deepseek.com/zh-cn/guides/kv_cache/)中的 `prompt_cache_hit_tokens` 计入缓存读取。若同时提供 `prompt_cache_miss_tokens`，两项之和须与总输入一致。未命中量不推算为写入量。相同命中量只计一次，兼容字段为零且有有效的正数命中时采用正数。
Responses 顶层的 `cache_read_input_tokens` 和 `cache_creation_input_tokens` 随协议转换保留。若只有时长分档，没有写入总数，分档合计与总输入或有效命中量冲突时，不据此推算写入或收取长时写入加价。

有效读取量的来源字段记入 `pricing_snapshot.cache_read_field`。未上报的缓存量记为 `null`，日志显示 `—`。明确上报的 `0` 保留为 `0`。
旧记录中无法区分来源的写入 `0` 显示为未知，不再从首次缓存命中推算写入，也不据此补扣历史费用。

OpenAI `cache_write_tokens_details.ttl_30m_tokens/ttl_12h_tokens` 在 Chat、Responses、
Anthropic 兼容入口与流式响应间保留。30 分钟按配置的缓存写价，12 小时按该价的 2 倍；
长上下文和分组定价先选出实际生效的基础写价，再计算时长档，最后乘分组倍率。
这对应官方 1.25× / 2.5× 普通输入价的比例，但不会覆盖本站已有的自定义单价。
无分档、分档不完整或超过写入合计时，只按实际写入合计和基础写价结算；不根据请求 TTL 猜计量。
只有完整分档且未提供合计时，才从两个上游计数相加取得写入合计。
`cache_usage_version=3` 快照冻结分档有效性、各档 token、未分档余额与两档实际单价，日志可复算；历史账不重计。
个人和管理端 CSV 在原有列后追加缓存读写单价、30 分钟和 12 小时的写入量与单价、未分档写入量及分档有效性。历史快照未记录的字段留空。

部分模型的单价随请求总量跳档：**总 token 超过阈值，本次请求的全部 token 都换用贵的那套单价**（不是分段累进，不像个税）。

判定量：

```
total_ctx = input_tokens + cache_write_tokens + cache_read_tokens   # 不含 output
```

判定用**严格大于** —— 恰好等于阈值仍走便宜档。

五个字段，绝大多数模型留空：

| 字段 | 含义 |
|---|---|
| `long_threshold` | 阈值（token）。0 或留空 = 不启用阶梯 |
| `long_input_price` | 超阈值后的输入单价 |
| `long_output_price` | 超阈值后的输出单价 |
| `long_cache_read_price` | 超阈值后的缓存读单价 |
| `long_cache_write_price` | 超阈值后的缓存写单价 |

**逐项回落**：配了阈值但某项长档单价留空时，该项单独回落到普通单价，**绝不算成 0**。所以只想给输入输出配阶梯、缓存维持原价，是被支持的。

`pricing_snapshot` 里会记 `tier`（`official` / `long`）、`total_ctx` 与本次实际生效的各项单价 —— 用户在「调用日志」详情里能看到「长上下文档」标记，出争议时可精确复算。

## 一键导入内置阶梯价

管理控制台「模型管理 → 定价规则」里的「导入种子价目」可将 `data/pricing_seed.json` 中的规则合并到自定义价格。导入前请核对要覆盖的同名规则。

也可以用 API：

```bash
curl -X POST http://127.0.0.1:8080/api/admin/pricing/import \
  -H "Authorization: Bearer $JWT" \
  -d "$(cat data/pricing_seed.json)"
```

## 手动配一条

管理控制台的「新增 / 修改定价」表单，或：

```bash
curl -X POST http://127.0.0.1:8080/api/admin/pricing \
  -H "Authorization: Bearer $JWT" -H 'Content-Type: application/json' \
  -d '{
    "model_pattern": "kg-gpt-5.6-sol",
    "group_id": null,
    "billing_mode": "token",
    "input_price": 5, "output_price": 30,
    "cache_read_price": 0.5, "cache_write_price": 6.25,
    "long_threshold": 272000,
    "long_input_price": 10, "long_output_price": 45,
    "long_cache_read_price": 1, "long_cache_write_price": 12.5
  }'
```

按 `(model_pattern, group_id)` upsert，重复提交是修改而非新增。

## 导出与备份

```bash
curl http://127.0.0.1:8080/api/admin/pricing -H "Authorization: Bearer $JWT"
```

返回的 `pricing` 数组可直接喂回 `/api/admin/pricing/import` —— 往返格式一致，五个阶梯字段不丢。管理页也有「导出 JSON」按钮。

## LiteLLM 价目表

官方模型（`gpt-*`、`claude-*`、`gemini-*` 等）的价不用手配，价目表兜底。

```bash
BITAPI_PRICING_URL=https://raw.githubusercontent.com/BerriAI/litellm/main/model_prices_and_context_window.json
BITAPI_PRICING_PATH=./data/litellm_pricing.json   # 落盘位置
BITAPI_PRICING_REFRESH=86400                      # 刷新间隔（秒），0=不自动刷
```

启动时优先读取本地文件，没有则尝试拉取。无法获取远端价目表时仍可使用自定义规则和内置价目。仍然缺价的型号无法调用。导入导出只包含数据库中的自定义定价。合并导入时，按分组和去掉首尾空白的模型匹配规则保留未提供的原字段，需要清空可选字段时明确传入 `null`。试算的用量与分档边界使用整数，不接受数字字符串。

超出 JavaScript 安全范围的分组编号，模型、定价及变更记录接口保留数值，同时返回 `id_str` 或 `group_id_str`。提交相应分组时使用原始十进制文本，全局规则使用 `null`。历史分页的 `before` 应传上页末条记录的精确编号。

想完全离线：把 `BITAPI_PRICING_URL` 设为空，全部手配。

## 三种计费策略（分组级）

定价决定"一次请求值多少钱"，策略决定"这钱怎么收"。在分组上设 `billing_policy`：

| 策略 | 预检 | 结算 |
|---|---|---|
| `balance` | 欠费、余额耗尽或可用资金无法覆盖预估费用时返回 402 | 按冻结报价结算，借记 `credit_ledger` 并更新余额投影 |
| `quota` | 日/周/月用量超限 → 429 | 只记日志，不扣钱 |
| `free` | 只查并发上限 | 只记日志，不扣钱 |

### 预占与实耗

分组按周期限制 Token 时，同一用户的已用量、未释放的普通请求预占和本次预估合计不能超过上限。分组在结算时记用量，跨日、周、月的未结请求也占用当前窗口。订阅占用单独核算。按请求次数限额时，一次调用占一次，`n` 只影响回答份数和输出预估。按次定价的文本调用成功后，如果上游未报告用量，按 Token 限额的分组会按估算量记录消耗，按次金额不变。旧版 `functions`、`function_call` 和调用历史也参与估算。

只有角色、结束标记或用量帧的空回答不收费。协议转换后检查实际可交付的文本、推理或工具内容。直通接口仍识别原生音频等有效结果。流式客户端断开时，只有已有有效内容写入响应通道且输出计量大于零，才适用原有的部分输出计费规则。

可计费的文本调用分别核对输入和输出。上游只报告一项时，保留已知项和有效的缓存分项，只估算缺失项。只有总数时不能区分输入和输出单价，两项分别估算。只要使用估算，来源即为 `estimate`。客户端断开后优先采用限定时间内收到的实测用量，包括最终修正为零的输出。没有输出计数时，估算不计入发送失败、被过滤或断开后才读取的片段。工具内容在增量和完整结果中重复出现时只计算一次。

部分渠道把推理量单列。输入和输出都有实测时，用 `total_tokens` 减去含缓存的完整输入和已报输出。只有差额为正，且明细有 `reasoning_tokens` 时，才按二者较小值补入输出。快照 `separate_reasoning_tokens` 记录补入的数量。已含推理或缺少总量时不追加。原生直通保留上游格式。

网关在 [SQLite 连接池](../src/db.rs) 上执行短写事务。[钱包](../src/wallet.rs) 将预占、用量保存和最终结算分开提交，上游等待不占用写事务。日志、余额、密钥额度和返利共享结算事务，任一步失败将回滚本次结算。

同一付款用户重复提交已有预占或调用记录的请求号时，通过身份、模型和渠道资格检查后返回 HTTP 409。重复提交不再消耗并发槽或每分钟请求次数。若没有可用渠道，仍返回 HTTP 503。重试已记录的失败调用时请使用新请求号。

网关和在线体验在调用上游之前生成请求号，冻结模型、分组、费率、长上下文价格与倍率。按次计费时，按申报份数预占。多份 Chat 回答按中间件处理后交付给客户端的有效序号去重，图片和视频按含非空 `url` 或 `b64_json` 的结果项计数，结算不超过申报份数。

对话和上下文压缩请求先合并渠道参数。预占时计入输入、工具定义和输出。单份输出取合并后 `max_tokens`、`max_completion_tokens`、`max_output_tokens` 中的最大正整数。未填或为零时，Anthropic Messages 原生渠道按协议适配器实际补入的 4096 计算，其余无上限的请求默认按 8192 Token 估算。多份 Chat 回答的输出乘以 `n`，输入只计算一次。向量、图片、音视频接口不套用对话默认值。

管理员可在「系统设置 → 网关服务」调整每份默认预估量（1 至 128000 的整数）。配置只影响后续预占，不会写入上游请求。首笔调用也要能覆盖预估费用。使用支持输出上限的协议时，可按余额、密钥或套餐余量显式填写较低的上限。若已授权超额扣费且套餐不足以覆盖预估费用，整次调用按余额费率结算。实耗仍可能高于预估。

GPT 原生 HTTP Responses 会发送实际合并后的上限。原生 WebSocket 和 compact 不能执行该上限，按传入上限与站点预估量的较大者预占。钱包以 `unbounded_native` 标明该原生请求没有可执行的上限，`ignored_output_limit` 记录未下发的上限参数。普通 GPT 请求没有指定上限且渠道未补上限时也适用以下保护。

- 对原生无上限的按 Token 计价请求，在途期间不允许其他调用同时使用同一个余额钱包、限额密钥或套餐额度。反过来，已有请求使用该额度时，未封顶请求也须等它结算。分组按 Token 设周期上限时，同一用户通过不同路由分组发起、计入同一窗口的请求也受保护。冲突返回 HTTP 429，不派发。独立付款账户之间不互相阻塞。
- 钱包的 `unbounded_active` 为真时，现金与赠款暂不可用于其他付款，原预占额与账面余额分别保留。收到实测后按原报价结算。若落账失败进入待补结算，按预占额和已计量金额中的较大值占用相应额度。此规则也适用于团队成员额度和套餐窗口。现金不足以覆盖在途费用时，钱包显示 `reservation_shortfall`，暂停使用赠款，防止补结算所需资金被重复分配。
- 单次实耗超过预估时，按受理时的报价全额计费。已获准的调用各自只结算一次。实扣超出可用现金时记欠费，后续按余额调用会收到 HTTP 402，错误码为 `INSUFFICIENT_BALANCE`，付款人可从 `detail.debt` 查看当前欠费。普通团队成员收到联系负责人的提示，响应不含负责人钱包的余额和欠费金额。充值先补欠费，可用资金足以覆盖下一笔预估后恢复。密钥、团队成员和套餐仍按各自的累计用量与限额判断。

当前欠费为手工冻结、售后冻结及剩余赠款的合计超出账面余额的部分。在途预占只减少可用资金。欠费时钱包的可用现金和可用赠款均为零。新结算的余额扣款在计价快照及钱包明细中记录本笔 `debt_increase`，已结算的 `debt` 表示当时的欠费总额，`summary.debt` 表示现在仍欠的金额。补款后历史记录不变，旧单不补算新增额。

钱包「调用结算」按请求号查询时，`output_estimate` 是预占使用的输出总量。使用站点估值的记录会返回每份的 `default_output_tokens`，此时 `output_limit` 为空。旧记录缺少输出预估时保持原样。

预占额保留在钱包内，账本在实际结算时记账。可用现金等于账面余额扣除剩余批次赠款、冻结和在途现金，最低显示为零。适用赠款按到期时间从早到晚优先抵扣。

例如，按次单价 2 USD，倍率 1，申请三份，先预占 6 USD。实际上游只交付两份时，扣 4 USD，释放 2 USD。若 Token 实耗超过预估，超出部分继续按冻结单价结算。实耗超过未冻结的非赠款余额时显示欠费，补足后才能继续按余额调用。以上三种策略都校验密钥剩余额度，密钥按折算费用计用量，预占时同时计入同一密钥的其他在途请求。

未产生用量的占用在请求结束时释放。已有失败免单规则继续适用。收到用量后先保存原始结算所需的计量字段，随后在一个写事务中完成用户与请求号查重、日志、赠款分配、余额流水、密钥用量及结算状态。首次保存计量失败时，间隔 50 毫秒用相同内容重试一次。两次都未写入时仍为 `held`，重启会释放此类预占，不能据此推定费用。已保存计量但入账失败时留下 `pending`，按原记录恢复。人工补结算先完成时，原调用复用已提交的实扣结果。迟到用量通过同一用户和请求号匹配原价，重复投递返回同一用量编号。用量来源、缓存读写量与成本按原有快照口径保存，缺失项不回填。

### 切号缓存补贴

管理员进入「模型管理 → 定价规则 → 切号缓存补贴」，设置全站单次上限和每日预算，单位为 USD，最多 8 位小数。两项默认均为 0，任一项为 0 即暂停。预算按北京时间结算日归属，每天零点重新计算可用额。当天调低预算、暂停或重新启用都保留已用金额。预算不足时只补剩余额度。

只对按 Token 扣余额的对话生效。同一用户、密钥、分组、模型和会话内，系统切换账号后的首次成功回答可以使用上轮缓存记录一次，包括临时切号。网关用进程内带密钥的摘要核对相同接口、工具、系统指令、渠道参数覆盖和完整的上轮输入前缀。切换会话、编辑前文、同账号自然失效、任一轮缺少实测读取量、按次或套餐内计费都不补贴。会话绑定失效或重启后，需要重新积累实测记录。

可补贴 Token 取本次普通输入与缓存读取量降幅的较小值，最低为 0。按本次冻结的上下文档位，用普通输入价减缓存读取价，乘可补贴 Token 和有效倍率，再除以一百万。例如上轮读 8,000、本轮读 2,000，本轮普通输入足够，单价分别为每百万 3 和 1 美元、倍率为 0.5，输入差价为 0.006 美元。

在同一面板设置「最低保留利润率」（默认 15%）和「最大毛利补贴比例」（默认 30%）。前者以补贴后的实付现金为分母，后者以补贴前毛利为基数。两项支持 0 至 100，最多 2 位小数。保留利润率为 100% 或最大毛利补贴比例为 0% 时暂停补贴。

按以下规则逐笔核算，所有金额都以 USD 计。

- 补贴前现金费用 `R` 为分组等倍率折算后的费用减去本次使用的赠款。成本 `C` 为原价乘实际接单账号的计费倍率，加上按补贴前费用预留的消费返利。返利仍按最终扣费发放。支付手续费和固定开支没有逐笔分摊。
- 成本未知、账号倍率无效或为零、毛利 `R − C` 不为正时不补贴。旧账号默认的 1 倍只用于统计。实际成本确为 1 倍时，在「号池管理 → 账号池 / Key 池 → 编辑 → 账号计费倍率」明确填入 1 并保存。
- 补贴取输入差价、单次上限、当日剩余预算、`(R − C) × 最大毛利补贴比例` 和 `R − C ÷ (1 − 最低保留利润率)` 中的最小值。结果为正时向下截到 8 位小数。单次上限和两项比例均取请求准入与结算时更严格的限制。

以上例的差价为 0.006 美元。若 `R = 0.0161`、`C = 0.01288`，按默认比例最多可动用 0.000966 美元毛利。为保留 15% 利润率，额度充足时实际补贴 0.00094705 美元，实付 0.01515295 美元。

预占仍按未补贴报价校验。结算时在同一事务内更新预算、用量、密钥额度和钱包扣款，失败可按原请求重试。原价、上游成本与实测缓存用量保持不变。调用记录和 CSV 中的 `before_subsidy_cost` 是按倍率折算后的补贴前费用，`cache_switch_tokens` 是算差价的 Token 数，`cache_switch_subsidy` 是实际抵扣金额，`actual_cost` 为抵扣后费用。可在钱包「调用结算」按请求号核对。

管理员通过 `GET /api/admin/pricing/cache-switch-subsidy` 读取 `revision`、`per_request_usd`、`daily_budget_usd`、`min_margin_percent`、`max_profit_share_percent`、`enabled`、`spent_usd`、`remaining_usd` 和下次重置时间戳 `reset_at`。向相同路径发送 `PUT`，提交当前 `revision` 与两项额度。两项比例用百分数表示，默认值分别为 `15` 和 `30`，省略时保留现值。设置版本过期时返回 409，重新读取后再编辑。

### 从调用提出计费争议

在「调用日志」详情或钱包的调用结算选择「提出计费争议」。每个账号的同一请求号只能发起一件，记录原用量、计量来源、单价、倍率与可核实的扣费依据。原日志、密钥消耗、原扣费及历史费用统计保持不变。经复核后，按余额结算的请求最多按本次非赠款扣费追加一笔 `usage_correction`，不把赠款转换为可退本金。套餐内请求通过 `usage_adjustments` 回补原调用所在的有效额度窗口，调用历史分列原值与更正额。缺少唯一原记录或结算凭据时不能自动更正。

### 独立订阅与原分组

`GET /api/subscriptions` 返回可售版本、本人各期权益、额度和最近 50 笔调用。`PUT /api/keys/{key_id}/subscription` 传 `subscription_id` 绑定本人生效中的订阅，传 `null` 解除。对话体验可传 `api_key_id` 使用该密钥的绑定，或单独传 `subscription_id`。多媒体体验也可指定订阅。不选套餐的会话和未绑定密钥继续按原分组计费。分组和密钥的模型限制、IP、并发限制以及密钥本身的累计额度仍生效。

- 月、季、年分别对应 1、3、12 个自然月。套餐按发布时冻结的通用模型费率、倍率 1 折算 USD 额度。在途调用同时占用最近 5 小时、开通日起每 7 天和每个开通月三项额度。计量按请求开始时间归窗。短月取当月末日，后续月份仍按最初开通日计算。
- 同一订阅的三项额度须同时覆盖预估费。实际用量按原报价结算，超过估算也保留真实用量。额度不足时默认拒绝。另行授权后，整次调用按请求时的分组费率和倍率走余额预占，优先使用适用赠款。套餐调用和独立授权的超额调用不挤占旧时长卡的日、周、月额度。
- `PUT /api/subscriptions/{id}/preferences` 提交 `period_id`、`auto_renew`、`overage`。两项授权独立且默认关闭。开启续费须用 `authorized_price` 确认原版本整期价格。到期按原版本从可用现金扣一次，失败原因留在原期记录，不换渠道。关闭续费保留本期权益。订阅失效后绑定密钥停止调用，需重新选择或解除绑定。
- 同系列只允许升至更高等级或同等级切换周期。按新套餐全价支付并从开通时重新起算，剩余时长和额度不折抵。密钥绑定保留，扣费授权重置。旧期保留约定、替换时间和已结算数据。

## 常见问题

**改了价，为什么没立即生效？**
管理后台保存定价后，新调用按最新规则报价。已经预占的请求沿用冻结的价格与倍率，已结算的账单保持原值。

**通配符怎么优先？**
精确名 > 最长前缀 > `*`。所以 `kg-gpt-*` 会盖过 `kg-*`，`kg-*` 会盖过 `*`。

**逆向渠道拿不到真实 token，定价还有意义吗？**
有。核心用 tiktoken 本地估算 input/output，估算值参与计价。`usage_logs.token_source` 标 `estimate` 与 `upstream` 区分，用户能看出哪些是估算。

**怎么让某个模型只对 VIP 组便宜？**
配一条 `group_id` 指向 VIP 组的定价，它会盖过全局那条。
