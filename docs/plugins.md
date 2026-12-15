# 如何写插件

平台内置邀请返利。事件插件可在注册、充值、调用等事件发生后扩展自定义活动和通知。

## 后台插件商城

管理员打开 `/portal#/admin?tab=plugins`。`GET /api/admin/plugins` 返回反代插件 `providers`、模型指纹检测 `pages`、已安装的扩展 `extensions`、共享 Key `shared`、部署插件 `deployed` 和奖励候选 `reward_channels`。插件目录按需联网读取。部署事件插件只展示加载情况。

管理员点「确认安装」后，弹窗显示当前步骤、已收字节、平均速度和用时。下载源提供总大小时还会显示百分比和预计剩余时间。刷新页面后可在商城继续查看自己的安装进度。国内下载镜像开关保存在当前浏览器，仅对插件主包生效。镜像未同步或内容不匹配时自动使用官方源。

## 目录与扩展

打开「安装插件 → 全部目录」，按类型或安装状态筛选。npm 搜索公开包，GitHub 搜索标记了 `magpie-plugin` 的仓库。点击「加载更多结果」可继续读取。搜索不会自动安装插件。管理员可在「管理来源」添加最多 4 个可信的 GitHub Raw 目录，格式与[内置目录](https://github.com/magpie-community/plugins/blob/main/registry.json)相同。同名包优先采用内置声明。npm 无法提供社区包时，按包名和版本从社区发布仓库核对发布信息。

### 从 GitHub 安装

粘贴公开仓库链接、`作者/仓库` 或 `github:作者/仓库`。也可以使用单层分支链接和提交链接。选择「下载并安装」核对仓库、提交、包名和依赖，再选择「仅安装」或「安装并连接」。完整链接跳过关键词搜索，仓库根目录需要有效的 `package.json` 和可直接加载的插件入口。不会运行仓库的构建或安装脚本。

安装后在「已安装」查看来源、提交和状态。GitHub 与 npm 使用独立标识。同一仓库更新前先停用。旧版标为「待适配」的 GitHub 插件可在详情点「重新识别登录方式」，重新运行已安装入口，不会重复下载。缺少有效登录方法或使用专用传输协议的供应商仍不能启用。已有可用版本遇到不兼容更新时继续保留原版本。

### 运行与管理

确认安装后扩展默认停用。去「已安装」启用并打开扩展。仅安装可信插件，检查入口时就可能运行第三方代码。卸载前先停用，卸载仅移除注册信息。

- 页面在沙箱中加载包内 HTML、脚本和样式，支持主题、选项和经声明的 `usage:summary` 用量汇总。依赖专用后台或其他权限的页面需要适配。
- 中间件可试运行钩子。管理员另行勾选接入并保存后，带 `onRequest` 的中间件才会收到 `/v1/chat/completions` 的请求内容。改写后的模型再次验权，按实际模型计费。响应依逆序执行 `onResponse` 或流式 `onEvent`。停用时断开网关。
- 智能体通过 `agent` 和可选的 `connect` 生成客户端配置。密钥位置使用 `${BITAPI_API_KEY}` 占位，管理员自行应用配置。
- 工具支持从 OpenCode 风格的 `tool` 或 `tools` 对象选择工具，传入 JSON 参数执行 `execute`。运行结果显示在管理页，工具可访问网络。

## 模型指纹检测

在「安装插件」粘贴 [npm 详情页](https://www.npmjs.com/package/magpie-fingerprint-lab) 或输入 `magpie-fingerprint-lab@0.1.4`。点击「查看并安装」，核对版本和权限后点「确认安装」。默认停用。点击「启用插件 → 打开页面」，在「检测」中手动添加供应商和模型。首次比对前从「参考库」检查更新，准备参考数据。检测会从服务器向所选上游发起请求，可能产生上游费用。

仅适配上述版本，校验包内容后使用随包提供的检测 SDK。安装不导入站点密钥，默认关闭供应商同步和自动更新。管理员共用此插件的配置与记录。关闭页面后定时任务继续运行，停用插件会停止服务。卸载保留包目录、密钥、配置与检测记录。

## 对话供应商插件

1. 在「插件商城 → 安装插件」搜索名称、包名，或粘贴 npm 包详情页链接。默认列出供应商、页面、中间件、智能体和工具。粘贴 npm 链接、输入 magpie 包名或指定版本时会自动查询 npm 公开元数据。其他完整包名可点击「查询 npm」。查询结果标明插件类型和安装限制，不授予安装权限。支持声明 API Key、OAuth 或免登录方式的兼容对话供应商。也可以输入 `包名@精确版本`，例如 `magpie-provider-litellm@0.1.5`。默认接受[社区目录](https://github.com/magpie-community/plugins/blob/main/registry.json)中声明供应商的包、`@magpie-community/` 作用域和站点通过 `BITAPI_MAGPIE_PACKAGES` 补充的包名。默认从 npm 官方源取包，可在安装弹窗选择国内下载镜像。目录收录不保证包已发布或能通过检查。
2. 核对包名、版本和直接依赖。**仅安装信任的发布者和依赖。** 确认后才会下载、解包并执行第三方代码做兼容检查。服务端自动按 npm 声明的完整性值核对主包，仍需自行判断发布者是否可信。依赖按声明的版本范围解析，重装时可能变化。插件能联网，运行时会读到该请求的上游 Key 和内容。Node 权限限制和独立进程不能隔离恶意代码。
3. 单个新供应商可选「安装并连接」，自动启用并进入账号连接。选「仅安装」或安装多个供应商后，在具体供应商详情点「连接账号」。按提示填写 API Key、登录或完成设备码确认。自动登录期间保持详情打开。使用本机回调的插件在远端部署时，按提示把登录后的完整地址粘贴到当前授权窗口。授权链接及回调地址仅供本人使用。每次授权有效期最多 5 分钟，关闭详情会取消等待。
4. 连接成功后同步可用模型，每次新增账号创建一个独立的下线渠道。没有返回模型时可补充模型名。在商城选择模型并点「立即试用」，可能消耗上游额度，不扣本站用户余额。正式对外提供服务前，请核对分组、定价和路由，在渠道管理手动上线。单账号且未自定义模型映射的下线渠道可点「重新授权」更新凭据与模型。普通 API Key 渠道也可手动创建、导入密钥。
5. 更新前停用同一包的全部供应商，再从详情「检查版本」核对。版本变动、校验不符、加载失败或新版本无法匹配已有渠道时，原版本继续保留。升级或重装后要重新启用。卸载只解除该供应商的安装状态，保留已绑定渠道、密钥、账单及本地包目录。同一个包和供应商 ID 重新安装并启用后可复用既有渠道。

兼容[喜鹊插件规范](https://usemagpie.ai/docs/zh/plugins)中采用 OpenCode 风格的 JS/TS 供应商子集。识别 `config`、`auth.methods` 的文本、密码和选择参数、`authorize`、自动或授权码回调、`provider.models`、`auth.loader` 的自定义 `fetch` 和 `chat.headers`。有到期时间且提供 `auth.refresh` 的账号会在接近过期的请求前续期。支持 Chat Completions 和声明 `@ai-sdk/anthropic` 的 Messages 供应商。远端接收本机回调要求插件在登录地址中提供 state 与 S256 PKCE，且回调可接受授权码。只支持桌面导入、专用协议或依赖 Bun 专属接口的插件仍需适配。

| 管理员接口 | 用途 |
| --- | --- |
| `GET /api/admin/plugins/magpie` | 供应商目录 `entries`、扩展目录 `extensions`、自定义来源 `sources` 及运行环境。服务端缓存 15 分钟，`?refresh=true` 主动更新。 |
| `GET /api/admin/plugins/magpie/search` | 传 `source=npm` 或 `source=github`、关键词或 GitHub 仓库链接 `q` 和页号 `page`（1–10），返回 `items`、`more` 和 `error`。 |
| `POST /api/admin/plugins/magpie/sources` | 用 `urls` 数组更新自定义目录。 |
| `POST /api/admin/plugins/magpie/extension` | 传 `package`、`integrity` 和 `action`。支持 `enable`、`disable`、`options`、`run`、`uninstall`，用 `data` 传入配置或参数，保存配置时 `gateway` 控制中间件接入。 |
| `GET /api/admin/plugins/magpie/lookup` | 传 `package` 和可选精确 `version`，仅查询发布元数据。单版本接口临时不可达时，会从同一 npm 源的版本列表核对目标版本。不会下载或执行安装包。 |
| `POST /api/admin/plugins/magpie/preview` | 传 `package` 和可选 `version`，GitHub 搜索结果如有 `revision` 一并回传。只读取版本和清单信息，不执行插件。 |
| `POST /api/admin/plugins/magpie/install` | 回传核对过的 `package`、`version`、`integrity`、`previous` 和 `trusted: true`。GitHub 安装须回传 `revision`，`integrity` 绑定仓库、提交和清单。npm 可传 `mirror: true` 优先使用国内镜像。供应商安装成功返回 `providers`，模型指纹检测另返回 `page`，四类扩展返回 `extension`。 |
| `POST /api/admin/plugins/magpie/recheck` | 传 `package` 和 `integrity`，重新识别已安装的待适配 GitHub 插件，成功后保持停用。 |
| `POST /api/admin/plugins/magpie/connect` | 对已启用的供应商提交 `provider`、`integrity`、`method` 以及所需的 `key` 或 `inputs`，可用 `channel` 指定重新授权的下线渠道。结果 `mode` 为 connected、auto、redirect、code 或 models。 |
| `GET /api/admin/plugins/magpie/connect` | 自动登录用 `X-Magpie-Login` 传本次 `session`，仅返回 `ready`。 |
| `POST /api/admin/plugins/magpie/connect/finish` | 同一管理员会话提交 `session`，按提示附上 `code`（授权码或完整回调地址）、`models` 或 `cancel: true`。成功返回渠道与模型，不返回账号凭据。 |
| `GET /api/admin/plugins/magpie/progress` | 返回当前管理员的 `progress`，空闲时为 `null`。`GET /api/admin/plugins` 的 `installation` 提供相同数据。`received` 与 `total` 以字节计，未知总大小时 `total` 为 `null`。 |
| `POST /api/admin/plugins/magpie/fingerprint/state` | 传当前 `integrity` 和 `action`，支持 `enable`、`disable`、`uninstall`。卸载前须停用。 |
| `GET /api/admin/plugins/magpie/fingerprint/ui` | 仅在启用时返回隔离页面所需模块与样式。 |
| `/api/admin/plugins/magpie/fingerprint/api/{path}` | 管理员会话代理插件的 JSON 请求和实时事件流，目标固定为本机插件服务。 |
| `POST /api/admin/plugins/providers/{id}` | 按返回的供应商 ID 执行 `enable`、`disable`、`uninstall`。模型查询走同一路径下的 `/models`，新建渠道时 `type` 填该 ID。 |

运行时和备份见[部署说明](deploy.md#喜鹊插件运行环境)。本地回归运行 `python -m pytest tests/test_magpie.py tests/test_magpie_accounts.py tests/test_magpie_extensions.py tests/test_magpie_github.py tests/test_provider_plugins.py -q`。测试使用临时数据库、内存 npm 包、真实 Node 进程和本地模拟上游，覆盖断点续传、镜像回退、下载进度、设备码登录、回调校验、会话隔离、并发续期、连接回滚、供应商转发以及页面插件版本校验、启停、会话隔离、实时事件与卸载。

## Anthropic Messages 反代

1. 在商城安装并启用插件，选择「新建反代渠道」。每个渠道独立管理地址、Key、模型和路由。默认上游为 `https://api.anthropic.com/v1`，也可指定有权使用的兼容服务。请确认地址归属，外部地址必须使用 HTTPS，只有本机回环允许 HTTP。地址不能包含凭据、查询参数或片段。
2. 手动填写对外模型，或输入上游 Key 并点击「拉取模型」，多选后加入清单。该操作访问上游 `/models`，不保存 Key。对外名和上游名不同时，在模型映射中填写 `对外名=上游名`。同一个上游可建立多个渠道。
3. 新渠道默认下线。确认导入刚才的 Key 或通过号池批量导入。先用普通或流式测试确认上游可用，测试可能消耗上游额度，平台不记用户消费。为模型配价、核对分组和路由，再在「渠道与资源」中上线。改地址需单独新建渠道，防止已有账号凭据被转发给另一个站点。
4. 用户沿用本站 API Key 和 `/v1/chat/completions` 或 `/v1/messages`。插件将网关的对话请求转换为 [Messages 请求](https://platform.claude.com/docs/en/api/messages/create)，支持文本、图片输入、函数工具与工具结果、流式返回。未指定输出上限时插件请求上限为 4096。仅在收到完整的 [message_stop](https://platform.claude.com/docs/en/build-with-claude/streaming) 后发送结束帧。用量按平台规则结算，缓存读写单列，上游缺失用量时由平台估算。

插件详情可查看关联渠道、号池、调用记录和进程状态。请求计数包含模型发现、测试及巡检，服务重启后归零。停用或卸载会立即停止向该插件分配新请求，已进入进程的请求继续执行。保留渠道、Key、手动下线状态和历史用量。重新安装后要显式启用，之前上线的渠道会恢复调度。

| 管理员接口 | 约定 |
| --- | --- |
| `POST /api/admin/plugins/providers/anthropic-messages` | `action` 为 `install`、`enable`、`disable`、`uninstall` 或 `upgrade`。安装及升级后默认停用。升级仅用于安装版本与当前随服务发布的版本不一致时。 |
| `POST /api/admin/plugins/providers/anthropic-messages/models` | 提交 `base_url` 和一把 `api_key`，返回 `models` 数组。仅供已启用的插件使用。 |
| `POST /api/admin/channels` | `type` 为 `anthropic-messages`，传入 `name`、`base_url`、`models` 和可选的 `model_map`、`timeout`、`key_concurrency`、`notes`。插件固定使用 `/messages` 和 Key 池鉴权，禁止自定义请求头。 |
| `POST /api/admin/channels/{name}/test` | 提交 `model`，可选 `stream: true` 测试插件的完整流式返回。导入、定价和上下线沿用[渠道管理](adapters.md)。 |

### 开发边界

`core/provider_plugins.py` 是可信插件清单和网关适配层，负责状态和调用契约。新增上游时在清单中登记版本、默认地址、路径和随代码发布的脚本。脚本按 `plugins/anthropic_messages.py` 的 `handle(client, request)` 接口处理模型发现和对话。工作进程通过标准输入输出按请求编号交换消息，脚本不能向标准输出打印日志。不要向插件传递站点密钥、其他账号或数据库连接。

网关保留用户鉴权、号池调度、限流、计费和审计。内置 Messages 使用 Python 子进程，喜鹊由 `core/magpie.py` 注册并通过 `core/magpie_worker.mjs` 运行。每个供应商按需启动一个进程，单进程同时处理上限为 128 个请求。内置插件直连上游，不沿用系统代理，不跟随重定向，不在账号间转发上游 Cookie。子进程使用与主服务相同的操作系统身份。

## 共享 Key

奖励候选只包含已上线、支持对话且可接收 Key 的站点渠道，排除用户自建端点和反代插件渠道。贡献列表只读，读取失败可单独重试。

`POST /api/admin/plugins/shared-key` 接受以下 `action`。所有操作都要求管理员身份，浏览器沿用门户的会话防护。

| 操作 | 规则 |
| --- | --- |
| `install` | 安装后保持停用，沿用已有奖励配置。 |
| `configure` | 提交完整的 `policy`，包含 `enabled`、`amount`、`channels` 和 `max_per_user`。启用状态单独切换，金额按美元计算。 |
| `enable` | 同时传入已确认的当前 `policy`，规则变化时先刷新。启用后用户从「开发与集成 → 共享 Key」进入 `/portal#/share`。 |
| `disable` | 停止接收新 Key，保留原有号池、贡献和奖励。 |
| `uninstall` | 停止接收并标记为未安装，保留历史和配置。显式卸载后旧设置接口不能重新启用插件。 |

站点渠道按规则奖励首位提交成功的用户。同一把 Key 全站只奖励一次，用户自建端点不参与奖励。`GET /api/me` 返回 `share_enabled`，提交时服务端在验活前及入库事务中校验开关。`GET /api/admin/share/contributions` 可查看脱敏记录。

## 部署事件插件

将模块名加入环境变量后重启服务。

```bash
BITAPI_PLUGINS=alert_webhook,my_promo
```

留空时不启用插件，后台已开启的邀请奖励和充值返利规则仍生效。

## 后台奖励与返利

`/invite?ref=返佣码` 将邀请来源带到注册页。邮箱注册可同时提交 `invite_code` 作为一次性注册资格和 `referral_code` 作为邀请人归属。登录已有账号不改归属。

管理员进入「管理后台 → 邀请返利」。`GET /api/admin/checkout/referrals` 支持 `view=rules|tasks|rebates`、邀请人 `owner` 和 `offset`，每页 20 条，返回筛选总数、当前规则和站点默认值。个人入口 `/portal#/invite` 的入账明细通过 `GET /api/ledger?reason=affiliate` 按本人分页。累计入账和返利冲正分开记录。

通过 `POST /api/admin/checkout/referrals` 发布规则。`owner` 为邀请人编号，0 表示默认，个人规则优先。`trigger` 可选 `registration` 或 `first_call`。站点开启固定奖励后，新注册任务保存当时规则和金额，在注册或首次成功结算调用的事务内发放。沿用原邀请流水格式和人数上限。

充值完成时，`rate` 留空沿用站点默认充值规则，0 表示关闭该笔比例返利，正数按百分比生成待转入记录。自定义充值插件应在 `order.get("managed_rebate")` 为真时跳过发放。订阅开通不触发充值返佣，套餐内消费也不触发按量消费返佣。`GET /api/referrals` 展示个人任务与返利，`POST /api/referrals/{id}/transfer` 将指定返利一次性转入余额。退款和拒付败诉按原充值单累计扣回对应比例的受管返利。未转入时减少可转金额，已转入时追加 `rebate_reversal` 流水。整单冲正只扣尚未扣回的部分。自定义插件单独发放的奖励不在受管返利内。售后余额事件在账务提交后发布。

## 自定义活动扩展示例

```python
# plugins/my_affiliate.py
from core.credit import credit
from core.hooks import on

@on("order.paid")                      # 被邀请人充值成功时
def rebate(order, user, inviter, **_):
    if not inviter:
        return
    credit(inviter["id"], order["amount"] * 0.2,
           reason="affiliate", idem_key=f"aff:{order['id']}")
```

完事。**不需要考虑重复回调、并发、事务** —— `credit()` 靠 `idem_key` 唯一索引保证同一个键只生效一次，支付回调重放 100 次也只发一次返佣。

三条必须遵守：

1. **`idem_key` 必须唯一且可复现**。用事件里的稳定 id（`order['id']`、`code['id']`、`log_id`），不要用时间戳或随机数 —— 否则重放会重复发放。
2. **处理器签名要带 `**_`**。核心以后可能往事件里加字段，带上 `**_` 你的插件不会因此崩。
3. **别在插件里抛异常当控制流**。异常会被捕获并记日志，但主流程不会因此中断 —— 也就是说异常等于"这次没发放"，不会回滚别的东西。

## 事件清单

| 事件 | 何时触发 | 载荷 |
|---|---|---|
| `user.registered` | 注册成功（邀请关系已绑定） | `user`, `inviter` |
| `order.paid` | 支付回调验签通过、余额已到账 | `order`, `user`, `inviter` |
| `code.redeemed` | 兑换码占用成功并已入账 | `code`, `user`, `inviter` |
| `usage.recorded` | 一次请求结算完成 | `log_id`, `user`, `group`, `model`, `channel`, `cost`, `actual_cost`, `input_tokens`, `output_tokens`, `snapshot`, `request_id`, `end_reason` |
| `balance.changed` | 任何 ledger 写入后 | `user_id`, `delta`, `reason`, `balance_after`, `ledger` |

`inviter` 可能为 `None`（用户没有邀请人），务必判空。

注意 `order.paid` 触发时余额**已经**到账了 —— 插件是在既成事实之后做加法，不是审批环节。

### 运维事实

core 只发事实、不判该不该通知，也不做去重 —— 号池打空那一刻每个请求都会 emit 一次 `pool.empty`。要通知站长，订阅它们的插件自己决定频率与渠道（内置的 `alert_webhook` 就是这么做的）。

| 事件 | 何时触发 | 载荷 |
|---|---|---|
| `incident.changed` | 巡检首次发现异常或状态变化，在巡检事实和事件提交后发出 | `db`、`event_id` |
| `pool.empty` | 某渠道取不到可用账号（没有 active 的，或换了 20 把都不行） | `channel`, `reason`（`no_active` / `all_tries_failed`） |
| `upstream.failed` | 一次请求换遍账号后仍失败（非流 502/429、流式一个字没出、图片生成失败） | `channel`, `model`, `error`, `kind`（`error` / `ratelimit`） |
| `order.stuck` | 对账时发现已付订单停在 `paid` / `recharging` 超过 10 分钟且补到账失败 | `order`, `age` |
| `backup.failed` | 定时库备份抛异常 | `error` |
| `mail.failed` | SMTP 发信失败（找回密码 / 验证码 / 测试邮件） | `to`, `error` |
| `auth.throttled` | 登录 / 注册 / 找回触发限速回了 429 | `scope`, `key`（IP 或邮箱）, `retry_after` |

## 平台邀请返利的部署默认值

三类默认规则均由 `core/referrals.py` 加载。`BITAPI_REFERRAL_REWARDS` 以英文逗号分隔，留空时仅执行后台已配置的规则和原有兼容配置。旧 `BITAPI_PLUGINS` 中的 `affiliate_fixed`、`affiliate_percent`、`affiliate_revshare` 分别对应 `registration`、`recharge`、`consumption`，与新配置取并集。同一事件只挂接一次。旧导入路径仅供兼容，商城和已启插件列表不再计入这三项。若旧部署自行修改过源码中的奖励值，上版本前先与下面的默认值核对。

下列数值为代码中的默认值。配置开关会影响后续真实余额，请先在隔离环境核对。

### `recharge` 充值返利

被邀请人充值或兑码时，按比例给邀请人真实余额。

```python
RECHARGE = {
    "rate": 0.20,          # 返佣比例
    "min_amount": 0.0,     # 低于此金额不返
    "max_per_event": 0.0,  # 单笔上限，0=不限
    "on_redeem": True,     # 兑换码入账是否也返（防止绕过支付逃返佣）
    "first_only": False,   # 只返首充
}
```

### `registration` 固定奖励

每成功邀请一人，给邀请人固定额度（不看对方是否花钱）。可选给被邀请人一笔见面礼。

「管理后台 → 邀请返利」直接管理三项全站开关及用户专属设置。固定奖励可选注册或首次成功调用，人数上限按历次已发奖人数计算。邀请关系绑定时冻结任务，后续修改不重算。首次设置前沿用已启用的部署默认值，保存固定奖励后只奖励邀请人，原默认奖励及见面礼不再叠加。

管理员使用 `GET /api/admin/checkout/referrals/users` 查询所有用户，支持 `q`、`owner`、`custom_only` 和 `offset`。按 `revision` 向 `PUT /api/admin/checkout/referrals/users/{owner}` 提交专属码、固定奖励、奖励人数、触发时机、充值百分比和消费百分比。未指定项继承全站，金额或比例填 0 可停用该项。全站关闭优先。专属码会替换 `GET /api/invite` 返回的分享码，原码仍能归因，不能替代一次性注册资格。全站固定奖励和充值规则用 `PUT /api/admin/checkout/referrals/defaults` 保存。

```python
REGISTRATION = {
    "inviter_bonus": 1.0,             # 邀请人每邀一人得（美元）
    "invitee_bonus": 0.0,             # 被邀请人见面礼，0=不送
    "require_verified_email": False,  # 仅在邮箱已验证时发放
    "max_invitees": 0,                # 每人最多计几次，0=不限
}
```

这种形态容易被小号刷，建议配合 `require_verified_email` 或人工审核。

### `consumption` 消费分成

在「管理后台 → 邀请返利 → 消费分成」设置全站开关和百分比。首次保存前沿用部署默认值，后台保存后优先采用数据库中的设置，重启后仍生效。全站开启时，已设专属消费比例的邀请人使用其专属比例。关闭时可保留或修改比例，历史记录保持原值。

`GET /api/admin/checkout/referrals` 的 `consumption` 返回 `enabled`、`percent`、`revision`、`actor` 和 `updated_at`。管理员向 `PUT /api/admin/checkout/referrals/consumption` 提交开关、百分比和读取的版本号。例如 `{"enabled":true,"percent":7.5,"revision":0}` 表示首次保存后按 7.5% 分成。百分比可填 0 到 100，最多四位小数，开启时必须大于 0。版本冲突返回 409，重新读取并核对后再提交。个人接口 `GET /api/referrals` 仍用小数倍率表示生效比例，关闭时 `consumption` 为 `null`。

以结算时读取的设置为准。被邀请人的正额消费按原有口径计算，套餐内用量及低于单笔入账下限的分成不发放。提交成功后，邀请人入账按调用编号去重。管理员可在操作审计查看开关和比例变化，在返利流水详情查看入账时采用的比例。以下为部署默认值。

```python
CONSUMPTION = {
    "rate": 0.05,
    "min_payout": 0.000001,   # 低于此不记账，避免大量 0 值流水
}
```

注意分成是**额外支出**，不是从对方消费里扣 —— 相当于你为拉新支付的持续成本。

## 事件插件示例 `alert_webhook`

订阅上面那组运维事实，按 `(事件, 键)` 去重（默认同一渠道的同一种告警 10 分钟一条），后台线程投递、5 秒超时，不阻塞请求路径。地址按域名识别形状：

| 地址 | 发出去的 JSON |
|---|---|
| `https://api.telegram.org/bot<token>/sendMessage?chat_id=<id>` | `{chat_id, text}` |
| `https://api.day.app/<key>` | `{title, body, group}`（Bark） |
| 其它 | `{title, text, content, event, payload, site}` —— `text` 与 `content` 都给，Slack 与 Discord 各认一个 |

```python
CONFIG = {
    "url": os.environ.get("BITAPI_ALERT_WEBHOOK_URL", ""),
    "cooldown": 600,            # 同一 (事件,键) 的最短间隔(秒)
    "timeout": 5,
    "expensive_request": 0.0,   # 单次实扣超过此美元数就报;0 = 不报
    "auth_throttle": True,      # 是否报登录限速(撞库信号)
}
```

启用：`BITAPI_PLUGINS=alert_webhook` 并设 `BITAPI_ALERT_WEBHOOK_URL`。模型事件投递状态记入事件时间线，失败后运维人员可手动重试。其他告警投递失败只记日志。

## 更多花样

**注册送体验额度**

```python
@on("user.registered")
def welcome(user, **_):
    credit(user["id"], 0.5, reason="promo", idem_key=f"welcome:{user['id']}")
```

**首充双倍**

```python
@on("order.paid")
def double_first(order, user, **_):
    from core.portal_state import USER_DB
    prior = [e for e in USER_DB.list_ledger(user["id"], limit=500)
             if e["reason"] == "recharge"
             and e["idem_key"] != f"recharge:{order['out_trade_no']}"]
    if prior:
        return                       # 不是首充
    credit(user["id"], order["amount"], reason="promo",
           idem_key=f"first:{order['id']}")
```

**先进返佣池、需手动提现**

核心不实现"返佣池"这个概念 —— 但你可以用两条 ledger 自己表达：

```python
@on("order.paid")
def to_pool(order, user, inviter, **_):
    if inviter:
        # 记一笔 0 金额的"待提现"凭证，金额存 meta
        credit(inviter["id"], 0, reason="affiliate_pending",
               idem_key=f"pending:{order['id']}",
               meta={"pending_amount": order["amount"] * 0.2})
```

然后加一个提现接口，把 `affiliate_pending` 的 `meta.pending_amount` 汇总后 `credit(..., reason="affiliate_withdraw")`。核心不需要知道这套逻辑的存在。

**用量异常告警**

```python
@on("usage.recorded")
def alert(user, actual_cost, model, **_):
    if actual_cost > 5:
        print(f"[alert] {user['email']} 单次消费 ${actual_cost:.2f} on {model}")
```

**接自己的对账系统**

```python
@on("balance.changed")
def sync_to_erp(user_id, delta, reason, balance_after, **_):
    requests.post("https://erp.internal/ledger",
                  json={"user": user_id, "delta": delta, "reason": reason},
                  timeout=3)
```

外部调用建议设短超时 —— 插件跑在请求路径上，慢了会拖累响应。真要做重的事，插件里只入队，另起进程消费。

## credit() 参数

```python
credit(user_id, amount, reason, idem_key, meta=None) -> (ledger_row, created)
```

- `amount`：正数入账，负数扣费
- `reason`：任意字符串。约定值 `recharge` / `redeem` / `affiliate` / `admin` / `usage`，自定义的也会正常显示在流水里
- `idem_key`：幂等键，唯一索引。**必填**
- `created`：`False` 表示这个键已记账过，本次是空操作

## 调试

插件加载情况在启动日志里：

```
[bit-api] 插件已加载: alert_webhook
```

加载失败也会打出来（不会导致启动失败）：

```
[plugins] 加载 my_broken 失败: No module named 'foo'
```

处理器抛异常时会打完整 traceback，但主流程继续：

```
[hooks] handler rebate failed on order.paid:
Traceback ...
```

单测里想隔离插件，用 `core.hooks.clear()` 清空注册表，再手动 `hooks.on(...)` 注册要测的那个。参考 `tests/test_orders.py` 的 `PluginTest`。
