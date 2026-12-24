# 插件商城与扩展

## 运行环境

在 `/portal#/admin?tab=plugins` 选择目录包、输入 npm 或 GitHub 链接，也可用「上传插件」选择 ZIP、TGZ 或 TAR.GZ。压缩包上限 12 MiB。检查清单、版本和权限后确认安装。待确认的文件保留 10 分钟，每个管理员最多暂存 4 个。第三方代码会在服务器运行，只选择可信来源。

已安装插件可查看版本记录。在线来源每 6 小时检查一次，自动更新默认关闭。新权限、来源变化或预发布版本需要人工处理。本地包通过重新上传升级，不自动联网找同名包。页面、中间件、智能体和工具通过 Node.js 运行器加载。单独的模型指纹检测页面使用固定适配版本。旧版进程内事件脚本不能直接使用。

使用内置 Webhook 告警时，设置 `BITAPI_PLUGINS=alert_webhook` 和 `BITAPI_ALERT_WEBHOOK_URL`。支持 Telegram、Bark 和通用 JSON。号池无可用账号、上游失败、登录限速、订单超过 10 分钟未到账、备份和邮件失败会触发通知。同一事件和对象 10 分钟内最多通知一次。可用 `BITAPI_ALERT_EXPENSIVE_REQUEST` 设置单次余额扣费告警阈值，单位为美元，默认关闭。通知异步投递，不发送提示词、收件地址或上游密钥。

## 后台插件商城

管理员打开 `/portal#/admin?tab=plugins`。`GET /api/admin/plugins` 返回反代插件 `providers`、模型指纹检测 `pages`、已安装的扩展 `extensions`、共享 Key `shared`、部署插件 `deployed` 和奖励候选 `reward_channels`。插件目录按需联网读取。

### 停用和永久删除

- 停用会停止新调用，之后可启用。「删除」要求输入完整标识，确认后从本站移除并永久禁止同一标识恢复或再次安装。重启、升级或同包更新不会重新启用。已绑定渠道的供应商须先处理关联渠道。原有「卸载」只解除安装，仍允许重装。
- 删除共享 Key 插件会清除奖励规则，已入池的 Key、历史贡献和账单保留。部署插件按站点持久化停用或删除状态，保留编译程序、部署配置和磁盘上的插件文件。迁移站点须保留 `settings` 中的 `plugin_lifecycle`。
- 管理员调用 `POST /api/admin/plugins/deployed` 传 `id`、`action`（`enable`、`disable` 或 `delete`）。共享 Key、供应商、扩展和页面沿用各自状态接口。永久删除均传 `action=delete` 和 `confirm`，后者须匹配插件 ID，扩展和页面填包名。第三方插件还要传当前 `integrity`。删除后列表不再包含该项，已删的 `shared` 返回 `null`。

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
| `POST /api/admin/plugins/magpie/extension` | 传 `package`、`integrity` 和 `action`。支持 `enable`、`disable`、`options`、`run`、`uninstall`、`delete`，用 `data` 传入配置或参数，保存配置时 `gateway` 控制中间件接入。 |
| `GET /api/admin/plugins/magpie/lookup` | 传 `package` 和可选精确 `version`，仅查询发布元数据。单版本接口临时不可达时，会从同一 npm 源的版本列表核对目标版本。不会下载或执行安装包。 |
| `POST /api/admin/plugins/magpie/preview` | 传 `package` 和可选 `version`，GitHub 搜索结果如有 `revision` 一并回传。只读取版本和清单信息，不执行插件。 |
| `POST /api/admin/plugins/magpie/install` | 回传核对过的 `package`、`version`、`integrity`、`previous` 和 `trusted: true`。GitHub 安装须回传 `revision`，`integrity` 绑定仓库、提交和清单。npm 可传 `mirror: true` 优先使用国内镜像。供应商安装成功返回 `providers`，模型指纹检测另返回 `page`，四类扩展返回 `extension`。 |
| `POST /api/admin/plugins/magpie/recheck` | 传 `package` 和 `integrity`，重新识别已安装的待适配 GitHub 插件，成功后保持停用。 |
| `POST /api/admin/plugins/magpie/connect` | 对已启用的供应商提交 `provider`、`integrity`、`method` 以及所需的 `key` 或 `inputs`，可用 `channel` 指定重新授权的下线渠道。结果 `mode` 为 connected、auto、redirect、code 或 models。 |
| `GET /api/admin/plugins/magpie/connect` | 自动登录用 `X-Magpie-Login` 传本次 `session`，仅返回 `ready`。 |
| `POST /api/admin/plugins/magpie/connect/finish` | 同一管理员会话提交 `session`，按提示附上 `code`（授权码或完整回调地址）、`models` 或 `cancel: true`。成功返回渠道与模型，不返回账号凭据。 |
| `GET /api/admin/plugins/magpie/progress` | 返回当前管理员的 `progress`，空闲时为 `null`。`GET /api/admin/plugins` 的 `installation` 提供相同数据。`received` 与 `total` 以字节计，未知总大小时 `total` 为 `null`。 |
| `POST /api/admin/plugins/magpie/fingerprint/state` | 传当前 `integrity` 和 `action`，支持 `enable`、`disable`、`uninstall`、`delete`。卸载前须停用。 |
| `GET /api/admin/plugins/magpie/fingerprint/ui` | 仅在启用时返回隔离页面所需模块与样式。 |
| `/api/admin/plugins/magpie/fingerprint/api/{path}` | 管理员会话代理插件的 JSON 请求和实时事件流，目标固定为本机插件服务。 |
| `POST /api/admin/plugins/providers/{id}` | 按返回的供应商 ID 执行 `enable`、`disable`、`uninstall`。模型查询走同一路径下的 `/models`，新建渠道时 `type` 填该 ID。 |

运行时和备份见[部署说明](deploy.md#喜鹊插件运行环境)。`cargo test --locked marketplace` 使用本地生成的插件包验证安装、升级、账号连接、页面、智能体、中间件和工具的运行。

## Anthropic Messages 反代

1. 在商城安装并启用插件，选择「新建反代渠道」。每个渠道独立管理地址、Key、模型和路由。默认上游为 `https://api.anthropic.com/v1`，也可指定有权使用的兼容服务。请确认地址归属，外部地址必须使用 HTTPS，只有本机回环允许 HTTP。地址不能包含凭据、查询参数或片段。
2. 手动填写对外模型，或输入上游 Key 并点击「拉取模型」，多选后加入清单。该操作访问上游 `/models`，不保存 Key。对外名和上游名不同时，在模型映射中填写 `对外名=上游名`。同一个上游可建立多个渠道。
3. 新渠道默认下线。确认导入刚才的 Key 或通过号池批量导入。先用普通或流式测试确认上游可用，测试可能消耗上游额度，平台不记用户消费。为模型配价、核对分组和路由，再在「号池管理」中打开对应渠道行的开关。改地址需单独新建渠道，防止已有账号凭据被转发给另一个站点。
4. 用户沿用本站 API Key 和 `/v1/chat/completions` 或 `/v1/messages`。插件将网关的对话请求转换为 [Messages 请求](https://platform.claude.com/docs/en/api/messages/create)，支持文本、图片输入、函数工具与工具结果、流式返回。未指定输出上限时插件请求上限为 4096。仅在收到完整的 [message_stop](https://platform.claude.com/docs/en/build-with-claude/streaming) 后发送结束帧。用量按平台规则结算，缓存读写单列，上游缺失用量时由平台估算。

插件详情可查看关联渠道、号池、调用记录和进程状态。请求计数包含模型发现、测试及巡检，服务重启后归零。停用或卸载会立即停止向该插件分配新请求，已进入进程的请求继续执行。保留渠道、Key、手动下线状态和历史用量。重新安装后要显式启用，之前上线的渠道会恢复调度。

| 管理员接口 | 约定 |
| --- | --- |
| `POST /api/admin/plugins/providers/anthropic-messages` | `action` 为 `install`、`enable`、`disable`、`uninstall`、`delete` 或 `upgrade`。安装及升级后默认停用。升级仅用于安装版本与当前随服务发布的版本不一致时。 |
| `POST /api/admin/plugins/providers/anthropic-messages/models` | 提交 `base_url` 和一把 `api_key`，返回 `models` 数组。仅供已启用的插件使用。 |
| `POST /api/admin/channels` | `type` 为 `anthropic-messages`，传入 `name`、`base_url`、`models` 和可选的 `model_map`、`timeout`、`key_concurrency`、`notes`。插件固定使用 `/messages` 和 Key 池鉴权，禁止自定义请求头。 |
| `POST /api/admin/channels/{name}/test` | 提交 `model`，可选 `stream: true` 测试插件的完整流式返回。导入、定价和上下线沿用[渠道管理](adapters.md)。 |

### 开发边界

[插件管理](../src/market.rs)处理来源、安装记录和状态，[插件进程](../src/market/runtime.rs)负责启动、超时和消息交互。网关负责鉴权、调度、限流和账务。内置 Messages 转发由 Rust 处理。第三方插件通过 `core/magpie_*.mjs` 与 Node.js 进程交互，使用标准输入输出传递协议消息。请勿在协议输出中插入日志。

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

通过「开发与集成 → 共享 Key」按每把 Key 选择允许共享的对话模型，再指定一个模型点「测试模型」。拉取列表只读模型接口，单独测试发送一次真实对话，均不入池、不发奖励。正式提交会再次逐个验活所选模型，最多 16 个，每次对话都可能消耗上游额度。每把 Key 全部通过后才入池，只可路由到所选模型。批量提交逐把处理，失败的保留在表单内。

- `GET /api/share/keys` 返回可选渠道、站点渠道的对话型号 `channel_models`、单把上限 `max_models` 和本人贡献。新记录用 `shared_models` 展示共享范围，旧记录仅显示原验活型号。
- `POST /api/share/keys/models` 提交 `channel`、`key`，自建渠道另带公网 HTTPS `endpoint`。站点渠道将上游返回的型号映射为本站已启用的名称。没有列表接口时可从站点渠道清单选择，或为自建渠道手填上游型号。
- `POST /api/share/keys/test` 在相同请求体中指定 `model`，成功返回 `probe_model` 与耗时 `duration_ms`。测试只使用这次提交的 Key。
- `POST /api/share/keys` 增加 `models` 数组。指定的 `model` 必须在数组中，优先验活。省略数组仍兼容单型号提交。共享奖励按 Key 计，不随模型数增加。

## 后台奖励与返利

`/invite?ref=返佣码` 将邀请来源带到注册页。邮箱注册可同时提交 `invite_code` 作为一次性注册资格和 `referral_code` 作为邀请人归属。登录已有账号不改归属。

管理员进入「管理后台 → 邀请返利」。`GET /api/admin/checkout/referrals` 支持 `view=rules|tasks|rebates`、邀请人 `owner` 和 `offset`，每页 20 条，返回筛选总数、当前规则和站点默认值。个人入口 `/portal#/invite` 的入账明细通过 `GET /api/ledger?reason=affiliate` 按本人分页。累计入账和返利冲正分开记录。

通过 `POST /api/admin/checkout/referrals` 发布规则。`owner` 为邀请人编号，0 表示默认，个人规则优先。`trigger` 可选 `registration` 或 `first_call`。站点开启固定奖励后，新注册任务保存当时规则和金额，在注册或首次成功结算调用的事务内发放。沿用原邀请流水格式和人数上限。

## 平台邀请返利的部署默认值

[邀请返利](../src/referrals.rs)是内置功能。`BITAPI_REFERRAL_REWARDS` 接受用英文逗号分隔的选项，默认留空。旧的 `BITAPI_PLUGINS` 名称仍可作为开关，不会执行同名脚本。已有后台规则优先，全站关闭时专属比例不生效。

| 选项 | 旧名称 | 未设后台规则时的行为 |
| --- | --- | --- |
| `registration` | `affiliate_fixed` | 邀请人每次有效注册获得 1 USD |
| `recharge` | `affiliate_percent` | 充值和正额余额码按 20% 返利 |
| `consumption` | `affiliate_revshare` | 调用实扣额按 5% 分成 |

充值比例为零时不发放，正数时按百分比建立可转入的返利批次。已建立批次的订单不会再自动发一笔旧版返利。余额码仅在显式启用旧兑换返利时参与，负值码不参与。固定奖励以绑定时的规则为准，消费分成采用结算时的规则。
