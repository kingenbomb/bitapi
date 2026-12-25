# 渠道与模型接入

兼容渠道走 [渠道配置](../src/channels.rs) 和 [转发调度](../src/gateway.rs)。管理员从 `/portal#/admin?tab=pool` 点击「接入上游渠道」，模型发现仅访问公网 HTTPS 地址。团队与个人密钥的权限在预占前校验。账号绑定的代理停用后该账号不参与调度。模型监测、手动测试和号池定时检测会发起请求，可能产生上游费用，不扣用户余额。

管理员可在插件商城配置内置的 [共享 Key](../src/sharing.rs)，选择允许的渠道、单次奖励和每人奖励次数上限。服务先测试密钥，再在同一个事务中核对渠道状态、重复提交和奖励次数，写入账号与相应流水。外部供应商请使用[插件商城](plugins.md#对话供应商插件)接入。

原生 GPT 从号池进入 OAuth 授权，回调会话绑定发起管理员，有效期 30 分钟，限用一次。也可核对个人访问令牌后确认导入。授权数据加密保存在账号记录中。Spark 关联主账号，不复制凭据。账号支持模型同步、白名单、映射及图片工具测试。启用自动重置后可能消耗上游重置券，执行前会重新检查额度、账号状态和券编号。回执不明的操作须先到上游核对。

号池自动同步当前可见账号的资料与用量。成功后缓存 5 分钟，部分失败时保留已同步字段，1 分钟后可重试。套餐显示覆盖只影响界面。关闭上游训练需要主账号授权，收到上游成功响应后才更新隐私状态。

客户端可对 `/v1/responses` 和 `/backend-api/codex/responses` 使用 HTTP 或 WebSocket。原生工具仅路由到能保留其语义的渠道。开启工具命名空间展开后，服务会还原返回事件中的工具名，遇到同名冲突会拒绝请求。续接绑定调用身份，WebSocket 与 HTTP 共用计费。

原生 GPT 按用户、密钥和分组隔离会话。客户端可传 `prompt_cache_key`，或依次使用 `session_id`、`x-session-id`、`x-codex-session-id` 请求头。网关取首个非空值，结合授权范围和上游账号生成会话标识，未指定时按授权范围生成。相同会话优先复用同渠道、同优先级内的账号，`previous_response_id` 续聊优先使用原账号。上游是否命中提示缓存以实际用量为准。

OpenAI 兼容和 Anthropic Messages 对话在同一渠道、同一优先级内优先复用账号。网关按用户、密钥、分组和对外模型区分请求，再取 `prompt_cache_key` 或请求头 `session_id`、`x-session-id`、`x-codex-session-id` 中首个非空值区分会话。未传时按上述授权范围与模型选号。渠道权重、并发、限速、分组、可用状态和额度仍然生效。普通 Chat 上游在输出前明确返回 HTTP 503 时也可换号，网络超时或输出中断不重放。复用账号不能保证上游命中缓存。

原生 GPT 的 WebSocket 默认关闭。在号池中编辑账号，选择「跨轮重连」可逐轮建立上游连接，选择「保持上游连接」只在同一客户端连接内复用。切换会话、账号、凭据、代理或覆盖请求头时重新连接。网页专用生图和部分自定义传输选项不受支持。生图请使用支持该能力的兼容渠道。运行 `cargo test --locked --test rust_gateway native_authorization_single_use_and_streaming` 可用本地模拟服务检查会话隔离、连接复用和扣费。

## 账号管理

在管理后台进入「号池管理」，分别查看授权账号和 Key。按渠道、分组与状态筛选后再选择操作对象。批量操作请先预览目标，状态变化导致预览失效时重新选择。导出结果可能含凭据，仅保存在受控位置。渠道或账号使用代理时先在「代理池」建立记录，停用前核查绑定关系。

从账号池删除站点自管的登录账号时，先调用 `POST /api/admin/pool/preview`，再将目标编号和对应的 `versions` 传给 `POST /api/admin/pool/bulk`，操作为 `delete`。按账号检查预览，未预览、已变化或用户贡献的共享账号不会删除。核对每条执行结果。已删除账号的检测计划一并清除，历史用量保留。

账号与模型的实际可用性取决于上架状态、账号凭据、模型白名单、分组、并发和额度。账号资料与维护逻辑见 [账号池](../src/pool.rs) 和 [检测任务](../src/gateway/diagnostics.rs)。

在「号池管理 → Key 池」的渠道行点「导入 Key」，粘贴一把或多把 Key，可按行或逗号分隔。新 Key 跟随渠道的全部模型，默认不绑定用户分组。需要对用户开放时，在「用户分组」绑定账号，或在 Key 行点「模型」设置分组和可用模型。重复导入保留原设置和用量。

「编辑渠道」中的模型清单决定普通 Key 可选的对外 ID 和对应上游 ID。保存渠道会覆盖该渠道所有普通 Key 的单独选择，包括暂停和待检的 Key。分组、调度状态和其他渠道保持不变。单独切换渠道开关、调整优先级或权重不会覆盖选择。用户贡献的共享 Key 仍限于已验活的映射。

- `POST /api/admin/channels/{name}/keys` 只接受 `key` 或 `keys`，可传字符串或字符串数组。返回 `imported`、`skipped` 和新增的 `account_ids`。附带分组、映射、定价或待检设置会返回 400。
- 文件导入预览不访问上游。GPT 支持 Codex `auth.json`、带账号身份的会话 JSON 和逐行 JWT。确认导入 `POST /api/admin/pool/import` 时传 `setup_models:true` 让新增账号保持待检，普通 Key 返回 `account_ids`，GPT 返回每项的 `account_id`。通过 `POST /api/admin/pool/accounts/{id}/models/detect` 传 `{"preview":true}` 可在不覆盖清单的情况下读取 `upstream_models`。
- `PATCH /api/admin/pool/accounts/{id}` 可同时设置 `group_ids` 和模型映射，待检账号传 `status:"active"` 启用。自建渠道普通 API Key 的 `model_routes` 只能是渠道映射的子集（对外 ID 映射至上游 ID），传 `null` 恢复跟随渠道。GPT 主账号用 `gpt_settings.model_whitelist` 和 `model_mapping`。
- `POST /api/admin/models/options` 传 `group_id`、`models`，查看所选组的授权、发布状态和有效定价。返回 `version`、各项的 `price` 和绑定来源 `pricing_model`。已绑定的型号还返回 `own_price`。对外模型可以选择已有定价的型号或手填 ID，定价可以单独选择或新建。
- 映射编辑器打开时从 `/api/admin/models/options` 的 `deleted` 读取已删除的型号和修订号。手填或选择这些 ID 后，保存时提交 `restore_models`，以本次映射的对外 ID 为键、删除修订号为值。仅在映射保存成功后重新收录。版本过期或映射不符时不会恢复。导入 Key 不会恢复已删除型号。既有定价和历史记录保留，主动下架的模型仍保持下架。
- 创建或修改渠道、号池账号时，可传 `pricing_links` 数组。每项含本次映射的 `model`、`pricing_model`、预览的 `group_id` 和 `version`。来源填已有定价的型号或通配规则，填 `null` 恢复自身定价，未提交的绑定保持原样。同一个对外 ID 在各渠道共用绑定，按实际分组持续跟价。无效来源、循环绑定或版本冲突会使整次映射保存失败。
- 「用户分组」用 `key_access` 选择按用户或套餐分配（`assigned`）、公开（`public`）或专属（`exclusive`）。管理端从 `GET /api/admin/groups/{id}/bindings` 读账号和用户，保存分组时用 `account_ids`、`key_user_ids` 设置关联。专属组必须明确绑定账号和授权用户。
- 所有分组只使用明确绑定的上游账号。未绑定账号的组没有模型，未分组账号不向用户组提供模型。账号的模型映射变更后自动生效。旧的 `groups.supported_models` 保留用于兼容，不参与访问判断。模型的分组开关、密钥自身限制、上架状态及有效定价仍须满足。从分组中移除最后一个绑定会暂停该账号。
- 「用户分组」可按渠道批量选择，也可以逐个搜索账号。`GET /api/admin/groups/accounts` 返回渠道及账号数，传 `channel` 读取该渠道当前的全部账号摘要。保存 `account_ids` 时带上原始 `expected_account_ids`，按渠道选择不会自动绑定今后新增的账号。账号编辑器可用 `expected_group_ids` 校验原绑定。
- 「用户分组」或「用户管理」可按用户设置专属倍率。创建或修改分组时，`user_rates` 用十进制用户编号作键，非负倍率作值。修改时提交完整映射和原值 `expected_user_rates`，省略 `user_rates` 保持不变，移除对应编号后恢复分组倍率。倍率不授予权限，专属组另通过 `key_user_ids` 授权。账号绑定、授权与倍率在同一次分组保存中生效，版本冲突返回 409。
- `GET /api/keys` 的 `route_groups` 给出个人密钥可选分组，创建或编辑密钥时传 `route_group_id`，置空恢复跟随用户。停用或撤销授权后已绑定密钥会停止访问。按密钥查看可用模型和价格用 `GET /api/models?api_key_id=…`。团队密钥仍跟随团队。

## 渠道批量测试与测活

- 在「号池管理」点上游渠道行的「测试」，可以筛选、勾选或测试全部可测模型。勾选与筛选同时使用时只测交集。下线渠道可单独测试，测试后仍保持下线。
- 「一键测活」按当前渠道列表的筛选范围执行，默认取每个上线渠道的首个可测对话模型。切换「全部模型」后按渠道和模型去重，同一模型在不同渠道分别测。包括共享渠道，跳过停用插件、暂停模型和非对话模型。不会更改模型广场的监测设置或可用率。
- 在「号池管理」中，管理员可单测、批量测试或为对话账号设置定时计划。支持已启用的对话插件和用户贡献的共享 Key。测试只使用指定账号，发送 `hi`，消耗上游额度，按账号记录结果，不扣本站用户余额。共享渠道仅使用原配置的公网 HTTPS 端点和该 Key 已验证的模型。定时计划跳过下线渠道，模型广场自动监测不使用贡献的 Key。
- 管理端逐项调用 `POST /api/admin/channels/{name}/test`，传入 `model`、`stream`、`endpoint` 和 `online_only`。测活时 `online_only=true`，服务端再次检查上线状态。`auto` 使用渠道配置，自建 OpenAI 兼容渠道还支持 `chat` 和 `responses`。流式测试读取上游事件并校验结束标记，管理接口返回单项 JSON 结果。
- 最多同时测三个渠道，同渠道串行。停止后只等待已发出的请求。单项超时 30 秒，失败可单独重试或批量重试。上游返回 401、403 或 402 时保留原有账号冷却、耗尽处理。结果只在当前页面保留。

- 脚本可调用管理员接口 `POST /api/admin/channels/health-check-all`。每个上线渠道测首个未暂停的对话模型，并发上限 4，单项超时 15 秒。返回 `passed`、`failed`、`skipped` 和 `results`，结果不含账号标识。对话探测限制响应体为 256 KiB，回复脱敏后最多返回 200 个字符。

## 参数覆盖与熔断

- 在「管理 → 编辑渠道 → 高级设置」填写 `param_override`，例如 `{"temperature":0.2,"max_tokens":2048}`。传空对象可清除，更新时省略该字段则保留原配置。禁止覆盖 `model`、`stream`、`n`、`num_images`。输出上限只收紧，余额预占按合并后的参数计算，已完成调用按实耗结算。
- 对话路径以 `/responses` 结尾的 OpenAI 兼容渠道可接收 Chat 和 Responses 请求。普通 Chat 上游明确要求流式时，网关对非流式请求重试一次，按回答序号和工具序号分别合并，收到完整结束标记后再返回。
- 渠道熔断默认开启。连续 5 次上游故障后暂停分发 60 秒，冷却后只放行一次试探调用。成功恢复，失败则冷却时间加倍，最长 1 小时。上游 4xx 和客户端断开不计入失败。手动测试可以检查熔断渠道，测试结果不会重置熔断。
- 管理员可在「号池管理 → 筛选与测活」切换总开关（`PATCH /api/admin/channels/circuit`，提交 `{"enabled":false}` 或 `{"enabled":true}`）。在渠道的「更多 → 重置熔断」立即恢复调度（`POST /api/admin/channels/{name}/circuit/reset`）。渠道上下线状态独立保留。

## 从型号管理渠道

「模型管理」按 API 调用名合并渠道自动收录和手工新增的型号。打开「编辑」可修改资料，在「渠道与 Key」设置默认上游 ID、逐渠道暂停、查看账号状态和调整单把 Key，在「分组开关」暂停或恢复指定组中的该型号。专属分组仍需绑定账号和用户。行内「定价」可编辑本组价格，命中自身全局价时打开全局规则。「资料」下可分别设置全局价与分组价，保存和删除定价均须预览后确认。

以下接口需要管理员会话。

- `GET /api/admin/models?group_id=…` 按指定分组检查上架、授权、渠道和价格，默认使用默认组。分组已授权但无可用账号时显示无可用路由，`account_issue=pending` 表示账号均已停用或待检，`scope` 提示检查账号分组与映射。价格独立显示。状态不保证即时库存或请求成功。`GET /api/admin/models/bindings?model=…` 返回渠道、Key 数量、分组、精确定价条数、替代引用、模型修订号 `revision` 和绑定版本 `version`。新增时省略查询参数。
- `POST /api/admin/models` 新建，重复 ID 返回 409。`PUT /api/admin/models` 提交完整资料并带 `original_model`，只修改展示名不影响 API。新建请求使用修订号 0，自动收录且未配置策略的型号修订号为 0。修改 ID 会同步普通渠道与独立 Key 映射、分组授权、精确自定义价格、定价绑定及替代引用，保留上游实际 ID。插件和共享来源的固定 ID 不可改名。客户端和用户密钥白名单需自行更新，通配价格与内置价格按新 ID 匹配。
- 同一次保存可提交 `route_changes`，每项含 `channel` 和 `upstream`，后者为 `null` 时从渠道解绑该模型。显式修改渠道映射会重置该渠道普通 Key 的模型选择。用 `disabled_channels` 暂停该渠道上的全部对应映射。`group_changes` 每项含 `id` 和布尔值 `allowed`，可在指定组中暂停或恢复单个型号。开启型号仍须绑定相应账号。
- `PATCH /api/admin/models/key` 提交 `account_id`、`model`、`allowed`、`expected_model_routes` 和 `version`。仅能切换渠道已绑定的模型，若传 `upstream` 须与渠道映射一致。移除最后一项保留空映射。在「模型与分组」选择「跟随渠道」即可恢复全部模型。
- `DELETE /api/admin/models` 提交非空且不重复的 `models` 数组，`version` 取列表返回的 `delete_version`。单条和批量按钮均立即执行，作用于所有分组。任一型号或版本失效时整批不执行。兼容单条请求 `model`、`revision` 和绑定 `version`，可省略 `confirm`。删除移除普通渠道和独立 Key 上的对应映射、旧分组中的精确条目与替代引用，并阻止固定来源自动重新收录。保留账号、密钥、定价、账单和变更记录。再次新增同一 ID 可复用原价格。仅需临时停用时选择下架。
- 改名和调整绑定时提交最新的 `revision` 与 `version`。版本冲突返回 409，请重新读取再核对。`GET /api/admin/catalog/history?kind=model&target=…` 查询变更，`kind=price` 查询价格变更。用 `before` 传上页末条记录 ID 继续查询。
- `PATCH /api/admin/channels/{name}/switch` 接收 `{"disabled":true}` 或 `{"disabled":false}`。全渠道下线保留账号、定价与单型号开关。`GET /api/admin/channels` 的 `last_route` 列出失去最后一条已启用路由的型号，`paused_models` 包含已下架或逐渠道暂停的型号。
- 下架后可指定已绑定的上架型号作为替代建议。携带原型号打开在线体验时，用户须自行选择可用的新型号。旧 ID 不会自动指向新型号。前台仍按分组和密钥限制筛选，管理接口需要管理员会话。
- GPT 空号池下，控制台保留预置型号供配置。客户端 `/v1/models` 的 GPT 清单只返回账号发现的型号。服务状态页的固定健康探针独立于可售清单，遵守上架和分组限制。

## 数据渠道（管理台建的 OpenAI 兼容上游）

渠道名按上游域名生成。只填域名时自动补全 HTTPS，粘贴完整的对话或模型列表地址时会移除接口后缀。填写 Key 后自动拉取，支持搜索、全选和手动输入。「模型映射」选择对外 ID，「分组与调度」配置账号限制。

- 管理员调用 `POST /api/admin/channels/discover`，传入 `base_url` 和可选的 `api_key`、`headers`。服务端只向公网 HTTPS 上游读取 `/models`，不跟随跳转。新建时用 `try_v1=true` 可让纯域名先试 `/v1/models`，遇到 404 或 405 再试 `/models`。响应为 `base_url` 和去重后的 `models`。获取列表不会导入凭据或发起推理。
- 编辑时可以只传 `channel`，使用已保存的地址、请求头和号池中可直连的 Key。共享 Key、代理账号和反代插件不走这条路径。另填临时 Key 只用于本次获取。上游没有列表接口时可直接输入模型 ID。
- `POST /api/admin/channels` 可携带单个 `api_key` 和 `account` 设置，普通兼容渠道与首个账号在同一事务中创建。留空时只创建渠道。没有 Key 的渠道仍显示在「号池管理 → Key 池」，可直接「导入 Key」或「编辑渠道」。渠道行不计入凭据统计与批量选择。同名创建返回 409。兼容渠道的地址、接口类型、协议和请求头相同时，可明确选择「导入到已有渠道」，只追加 Key，沿用已有渠道的模型。反代插件继续单独确认导入，默认下线。

配置和发现入口见 [channels.rs](../src/channels.rs)。`model_map` 的键为对外模型名，值为上游实际型号。密钥存入账号池，新增、编辑和发现模型是不同操作。若临时密钥只用于发现，保存渠道时还需提供可调用的账号。

## 同步媒体渠道

在「号池管理 → 接入上游渠道 → 接口类型」选择类型。基础地址包括版本前缀，接口路径由类型决定。先配置模型、映射和凭据，再给型号配置价格并核实分组权限。共享 Key 渠道保留原有对话协议。

| 类型 | 追加到基础地址的路径 | 接收结果 |
| --- | --- | --- |
| `image` | `/images/generations`、`/images/edits` | JSON 中的 `data` 数组，每项提供 `url` 或 `b64_json`。支持上游返回真实 usage。 |
| `video` | `/videos/generations` | 同样的同步 JSON 形状。仅返回任务 ID 的异步上游需要独立适配。 |
| `speech` | `/audio/speech` | 非空 `audio/*` 响应。请求中的 `input` 是合成文本，`voice` 指定音色。 |

视频的 `video_specs` 接收形如 `["1280x720@5","1920x1080@10"]` 的组合，每个组合在该渠道全部视频模型上生效。体验页选择组合后分别传入 `size` 和整数 `seconds`。留空沿用上游默认。视频、语音配置 `per_request` 或显式 `free`。图片未提供 token 用量时建议按份计价，按成功返回的图片或视频数量结算，语音每次一份。

`POST /v1/images/edits` 使用 `multipart/form-data`，提交 `model`、`prompt`、1 至 4 张 `image` 或 `image[]`，可带一张 `mask`。支持 PNG、JPEG、WebP 和 GIF，每张最多 10 MiB。渠道需支持 `/images/edits`。游乐场通过 JSON 的 `images` 数组传 Base64 图片或 `{filename, data}`，非空时使用编辑接口。

登录后 `GET /api/media/models` 获取允许使用的型号和价格。`POST /api/playground/media` 接收 `kind`、`model`、`prompt`，以及可选的 `n`、`size`、`video_spec` 或 `voice`。与正式接口共用分组准入、并发、报价及用量结算。返回的 `request_id` 可在「调用日志 → 密钥与请求 ID」检索。浏览器只保留当前页的结果，离开前请保存文件。同步渠道提交后超时不会自动换号重发，请先核对上游任务及调用记录。媒体专用渠道跳过自动生成巡检。

## 优先级与故障转移

- 在「号池管理」的上游渠道行调整优先级和权重。`PATCH /api/admin/channels/{name}/routing` 修改 `priority` 和 `weight`。优先级高的渠道先选，同档按权重分流，权重为零的渠道在同档最后使用。
- [调度](../src/gateway.rs)先按请求能力、发布规则和账号范围选择候选。上游未输出时可按失败类型换候选。流已开始后不能把另一份回答拼接进去。禁止为切换渠道丢弃原生工具语义。
- 客户端调用使用用户 API 密钥。运行前检查模型、分组、[定价](pricing.md)和 Key 限制。免费分组也要确认可访问范围。按请求号从调用记录核对模型、最终渠道、用量来源、缓存读写与费用。

## 本地检查

`cargo test --locked --test rust_gateway` 使用模拟上游验证渠道、模型权限、参数覆盖与结算、并发预占、熔断恢复、批量测活、流式协议、音频和插件调用。`node --test tests/server_e2e.cjs` 验证管理端配置渠道、用户创建密钥并实际调用的完整路径。同时覆盖图片编辑的文件转发、无效输入和重复请求结算。
