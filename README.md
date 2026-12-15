<p align="center">
  <img src="static/bit-api-icon-180.png" width="72" height="72" alt="bit-api">
</p>

<h1 align="center">bit-api</h1>

<p align="center"><strong>一个入口，连接多种模型。</strong><br>可自托管的轻量 LLM API 网关与运营控制台。</p>

<p align="center">Python · FastAPI · SQLite · 单进程部署 · MIT</p>

<p align="center">
  <a href="#快速开始">快速开始</a> ·
  <a href="#api-接入">API 接入</a> ·
  <a href="#架构与请求流程">架构与请求流程</a> ·
  <a href="#生产部署">生产部署</a> ·
  <a href="#文档导航">文档导航</a>
</p>

## 项目概览

bit-api 将多个上游模型服务统一为兼容 OpenAI 与 Anthropic 常用调用方式的 API，并提供用户、密钥、渠道、定价、用量和支付管理。你可以用它搭建团队内部的模型入口，也可以部署带用户自助控制台的 API 服务。

项目采用 **FastAPI + SQLite**，无需 Redis 或 PostgreSQL；前端资源随仓库自托管，无需 Node.js 或前端构建即可运行。渠道适配、支付接入和活动策略分别通过 Adapter、Payment Provider 与事件插件扩展。

**使用边界：**该项目是请求网关，不运行模型推理，也不附带上游账号、API Key 或免费额度。当前部署形态为单实例、单 worker；实际容量取决于上游延迟、请求类型、并发连接与运行环境，本仓库不提供未经压测的并发保证。

## 核心能力

| 能力 | 说明 |
| --- | --- |
| 多渠道接入 | 在管理台配置 OpenAI 兼容上游、模型映射、请求头与 Key 池；特殊上游可通过 Python Adapter 接入。 |
| 路由与调度 | 同一模型可关联多个渠道，支持优先级、同级权重、账号轮换、限流后的切换及渠道上下线。 |
| 协议转换 | 提供 Chat Completions、Responses、Anthropic Messages 与 Embeddings 接口；兼容范围见下方说明。 |
| 用户与密钥 | 邮箱注册、邀请码、API 密钥配额与模型限制、TOTP、找回密码、可选注册短信验证。 |
| 模型与体验 | 管理模型资料、上下架、推荐顺序与渠道绑定。模型广场可筛选、对比费用，再用选中的型号试调或复制接入代码。 |
| 定价与账务 | 按分组选择余额、配额或免费策略。支持通配、分组价、长上下文阶梯、改价预览、变更记录、用量记录和余额流水。 |
| 运营工具 | 每日签到与可配置赠额区间、站内公告、时长卡、版本化订阅、兑换码、收银核对、邀请返利及日志导出。 |
| 账号池 | 号池面板按渠道、状态、分组与调度筛选；支持批量编辑、导入导出、并发与优先级、单号与定时测试、到期暂停。 |
| 用量排行 | 按请求数、输入、输出或总 Token 排序。登录榜可查看自己的名次，官网匿名榜默认关闭。 |
| 邀请返利 | 平台内置固定奖励、充值返利和消费分成。固定奖励可按有效注册或首次成功调用发放。 |
| 日常维护 | 模型状态探测、SQLite 在线备份、SMTP 邮件、Webhook 告警、用户及全站运营看板。 |

模型广场展示的是配置允许的模型与价格，不是上游可用性承诺；实际调用还取决于账号状态、密钥权限、余额、额度和上游服务。

## 快速开始

推荐使用 **Python 3.12**，与仓库的 Docker 基础镜像保持一致。需要 Git 和可访问上游服务的网络。下面先在本机启动，完成管理员初始化后再配置公网访问。

### 1. 获取代码

```bash
git clone https://github.com/kingenbomb/bitapi.git
cd bitapi
```

### 2. 安装并启动

**Linux / macOS**

```bash
python3.12 -m venv .venv
.venv/bin/python -m pip install -r requirements.txt
BITAPI_HOST=127.0.0.1 .venv/bin/python main.py
```

**Windows PowerShell**

```powershell
py -3.12 -m venv .venv
.\.venv\Scripts\python.exe -m pip install -r requirements.txt
$env:BITAPI_HOST = "127.0.0.1"
.\.venv\Scripts\python.exe main.py
```

打开 [本地控制台](http://127.0.0.1:8080/portal)。浏览公开页面和模型广场不需要配置支付；**邮箱注册（包括首个管理员）需要先配置 SMTP**，示例见下方。

> 本地示例明确绑定回环地址，仅用于开发体验。`python main.py` **不会自动读取 `.env`**；直接运行时请通过当前进程的环境变量配置。Docker Compose 和 systemd 分别通过 `env_file`、`EnvironmentFile` 加载配置文件。

### 3. 完成首次配置

首次注册前，将 [`.env.example`](.env.example) 中的 SMTP 示例替换为自己的发信服务配置。以下为虚构的 Bash 示例；PowerShell 用 `$env:变量名 = "值"` 设置相同变量，然后重新启动服务。

```bash
export BITAPI_SMTP_HOST='smtp.example.com'
export BITAPI_SMTP_PORT='587'
export BITAPI_SMTP_SECURITY='starttls'
export BITAPI_SMTP_USER='no-reply@example.com'
export BITAPI_SMTP_PASS='<YOUR_SMTP_AUTH_CODE>'
export BITAPI_SMTP_FROM='no-reply@example.com'
```

Docker Compose 或 systemd 部署可在 `.env` 填写；直接运行 `main.py` 时必须设置进程环境变量，不能只编辑 `.env`。未配置 SMTP 时，发送注册验证码返回 `503`，不会建立未验证账号。

1. **注册管理员。** 打开 `/portal#/register`，发送并填写邮件中的 6 位验证码；第一个验证成功的用户免邀请码并成为管理员。注册邮件验证码默认 15 分钟有效、60 秒后可重发、最多允许 5 次错误。请在向公网开放前完成这一步。
2. **接入上游。** 从控制台侧栏进入「管理后台 → 渠道与资源」，添加 OpenAI 兼容渠道，填写上游地址、模型清单和必要映射，导入自己的 API Key，再执行渠道测试。渠道凭据格式见 [渠道开发文档](docs/adapters.md)。
3. **确认分组与价格。** 检查默认分组允许哪些模型、采用哪种计费策略，并配置模型价格。首次初始化的默认分组采用 **免费策略**；仅填写价格并不会自动开启余额扣费。
4. **创建用户密钥。** 在「API 密钥」创建调用密钥，按需设置有效期、额度和模型范围。面向应用分发用户密钥，不分发内部主密钥或管理密钥。
5. **发起一次请求。** 从「模型广场」复制准确模型名，按下一节调用，再到「使用记录」核对结果与用量。

后续邮箱注册默认需要一次性邀请码，管理员可以调整注册策略。个人返佣码用于记录邀请关系，不能代替强制邀请制下的注册邀请码。

管理员从「后台设置」进入通用设置、功能开关、注册登录设置、默认配置、签到奖励、支付设置、邮件与通知等分区。验证码与人机验证按场景启用，短信可作为邮箱注册的附加验证，默认关闭。详见[验证设置与模拟测试](docs/operations.md#人机验证与注册短信)。

管理员在「邀请返利」设置固定奖励、充值返利和消费分成。用户专属规则逐项覆盖全站默认值，全站关闭该项时暂停新奖励。设置专属码后，用户复制的邀请链接默认使用专属码，原有推广码仍有效。已绑定的固定奖励任务和历史入账保留原约定。

### 常用入口

| 路径 | 用途 | 访问说明 |
| --- | --- | --- |
| `/` | 公开落地页、端点与接入示例 | 按站点设置展示介绍、联系方式、公告和用量榜。关闭官网后转入登录流程。 |
| `/portal#/plaza` | 模型广场 | 按供应商、类型、计费方式和服务状态筛选，在卡片、表格或监测视图中查看单价与每日可用率。价格默认公开。访客使用默认分组，登录后使用有效分组。 |
| `/portal#/media` | 生图游乐场 | 按分组搜索可用模型，选比例、分辨率、数量和输出格式。也可切换视频或语音。提交会产生正式调用。 |
| `/portal#/orgs` | 团队 | 邀请成员、创建团队密钥、分配额度、为成员购买席位和核对用量。 |
| `/portal#/playground` | 在线体验 | 选择模型、计费方式和生成参数，多轮对话后可按请求核对用量。 |
| `/portal#/admin?tab=governance` | 通用设置 | 维护站点资料。提示词审计由独立二级菜单进入。 |
| `/portal#/admin?tab=announcements` | 站点公告 | 发布给官网、全部登录用户或指定分组，支持定时、置顶、优先级和详情链接。 |
| `/portal#/security` | 会话与安全 | 管理本人的设备会话、登录提醒、操作记录与协议记录。 |
| `/portal#/admin?tab=settings` | 后台设置 | 查看配置状态，按关键词定位设置，核对变更并按分区保存。 |
| `/portal#/admin?tab=users` | 用户管理 | 筛选用户、自选显示列，编辑账户，查看用量和流水，设置返利或申请赠额、扣款。 |
| `/portal#/admin?tab=stats` | 管理仪表盘 | 查看全站调用、余额实扣、活跃用户、渠道和待处理事项。 |
| `/portal#/admin?tab=monitor` | 模型监测 | 选择检测模型、间隔、提示词和广场展示范围。 |
| `/portal#/admin?tab=settings&section=endpoints` | API 端点 | 配置多个客户端接入地址，首项为默认端点。 |
| `/portal#/ops?tab=proxies` | 代理池 | 批量维护代理，查看绑定账号及连通性。 |
| `/portal#/admin?tab=logs` | 调用记录 | 按用户、密钥、总耗时或首字延迟定位请求并导出。 |
| `/portal#/admin?tab=plugins` | 插件商城 | [安装供应商、页面、中间件、智能体和工具](docs/plugins.md#目录与扩展)，管理 Anthropic Messages 反代、共享 Key、关联渠道和部署插件。 |
| `/portal#/ops` | 团队协作 | 按岗位直接进入首个授权工具，处理工单、客户与财务事务。 |
| `/portal#/wallet` | 个人钱包 | 查看美元可用额、预占、赠款、冻结与欠费，按请求号查调用结算，按订单号查实付。 |
| `/portal#/subscriptions` | 订阅套餐 | 选购套餐，逐把绑定密钥，查看三项额度、开通历史及扣费授权。 |
| `/portal#/admin?tab=catalog` | 商品与收银 | 先发布服务权益，再选择模型、费率适用范围、额度与周期。可设置收款渠道和订单有效期。 |
| `/portal#/admin?tab=trade` | 订单与订阅 | 核对回款、查找已付款未履约订单、查看客户订阅。 |
| `/portal#/admin?tab=referrals` | 邀请返利 | 维护全站与用户专属返利、推广码，核对任务和结转。 |
| `/portal#/admin?tab=codes` | 兑换码管理 | 区分手工发放和订单内部码，核对使用人、时间、面额与流水。 |
| `/portal#/admin?tab=ledger` | 余额流水 | 按账户、方向、来源或编号查变动，追溯订单、请求与兑换。 |
| `/portal#/ops?tab=audit` | 操作审计 | 管理员按操作人、接口、时间、结果查操作和变更。 |
| `/portal#/support` | 工单与售后 | 从调用、流水或充值单提问，核对实付本金，提交退款工单、计费争议和个人开票申请。 |
| `/portal#/ops?tab=desk` | 平台工单与售后 | 按权限查待办和关联记录，分派工单，办理退款、开票、对账差异、支付投诉和拒付。 |
| `/portal#/ops?tab=funds` | 钱包与结算 | 资金经办按用户或请求查账并提交申请。管理员复核申请和恢复待结算用量。 |
| `/portal#/ops?tab=staff` | 团队成员 | 管理员向普通账号授予岗位或撤权，详见[操作说明](docs/operations.md)。 |
| `/portal#/admin?tab=models` | 模型管理 | 查看分组可用性、编辑展示资料、发布或暂停模型路由。 |
| `/portal#/admin?tab=channels` | 渠道与资源 | 绑定型号、维护上游、导入凭据、测试与调整路由。 |
| `/portal#/admin?tab=pricing` | 模型定价 | 预览改价和删除的影响，查看变更记录，导入或导出自定义规则。 |
| `/portal` | 用户控制台与管理控制台 | 页面公开，用户及管理数据按身份鉴权。 |
| `/portal#/leaderboard` | 用量排行 | 登录后默认查看近 30 天前十名，可切换范围和排序。所有启用账号参与，无调用账号位于末尾。 |
| `/portal#/invite` | 邀请返利 | 需要登录；不公开被邀请人的邮箱和名单。 |
| `/portal#/admin?tab=pool` | 上游账号池面板 | 页面外壳公开，管理操作需要授权。 |
| `/v1/*` | 模型调用接口 | 使用用户 API Key 或内部网关主密钥。 |
| `/health` | 服务健康检查 | 无需鉴权；不执行上游模型探测。 |

## API 接入

应用使用自己部署的地址；不要把其他站点的域名或上游凭据写入客户端配置。

| 配置项 | 示例 |
| --- | --- |
| OpenAI 兼容 Base URL | `http://127.0.0.1:8080/v1` |
| Anthropic 兼容服务根地址 | `http://127.0.0.1:8080`（最终请求路径为 `/v1/messages`） |
| API Key | 在本站「API 密钥」中创建的用户密钥 |
| Model | 「模型广场」中可调用模型的完整名称 |

> 内部主密钥 `BITAPI_API_KEY` 会跳过用户计费与限流，不生成用户使用记录。它与“免费分组的用户密钥”不同，不应作为普通用户的接入凭据。

### 第一次调用

1. 打开本站 `/#hookup` 选择对话模型，或在 `/portal#/plaza` 点击「试调」。登录后会回到所选型号。当前分组不能调用该型号时，需要重新选择。
2. 在 `/portal#/playground` 可直接用当前账号试调，也可以选择密钥或订阅套餐。选密钥后，分组和密钥的模型限制同时生效，服务端还会检查 IP、到期时间和额度。团队密钥按团队规则计费，个人密钥按绑定的订阅或原分组计费。编辑问题或重新生成会先回填输入框，再次发送时才产生新请求。
3. 接入应用时，到 `/portal#/keys` 建密钥。密钥页复制的是服务根地址，OpenAI 兼容客户端要追加 `/v1`。首页提供带 `/v1` 的地址和当前型号的示例，示例从环境变量 `BITAPI_KEY` 读取用户密钥。
4. 发送后点「核对用量和费用」，或把 HTTP 响应头 `X-Request-Id` 的值粘贴到 `/portal#/usage`。生成中途停止后，网关仍会尝试读完上游，若暂时查不到可稍后刷新。余额变动查 `/portal#/wallet`，原分组与时长卡查 `/portal#/billing`。指定密钥可在 `/portal#/subscriptions` 绑定套餐，在线体验也可直接选一份订阅。未绑定的密钥保持原计费。

以下为 Bash 示例。把占位值替换为自己的**用户密钥**与模型名；真实密钥不要提交到仓库。

```bash
export BITAPI_BASE_URL='http://127.0.0.1:8080'
export BITAPI_USER_KEY='<YOUR_USER_API_KEY>'

# 查看当前密钥可访问的模型
curl --fail-with-body "$BITAPI_BASE_URL/v1/models" \
  -H "Authorization: Bearer $BITAPI_USER_KEY"

# 流式对话；将 <MODEL_ID> 替换为模型清单中的 id
curl --fail-with-body --include --no-buffer "$BITAPI_BASE_URL/v1/chat/completions" \
  -H "Authorization: Bearer $BITAPI_USER_KEY" \
  -H 'Content-Type: application/json' \
  -d '{
    "model": "<MODEL_ID>",
    "stream": true,
    "messages": [{"role": "user", "content": "你好，请简单介绍自己。"}]
  }'
```

### 按请求核对费用

登录后在 `/portal#/dashboard` 查看个人用量。顶部可以在概览、模型广场、订阅套餐、在线体验、生图游乐场和用量排行之间切换。团队、密钥和钱包在侧栏，手机从左上角展开。桌面可用 Ctrl / ⌘ + K 搜索页面。

- 「调用趋势」用 `GET /api/overview` 返回的北京时间自然日数据切换近 7 天与 14 天。可点击曲线或用左右方向键逐日查看。今日 Token 包含可计算的缓存，模型分布中的 Token 只统计输入和输出。
- 「最近调用」用 `GET /api/usage?range=day&limit=5` 显示今天最近五笔。点击有请求号的记录可定位对应账单，旧记录缺少请求号时打开使用记录列表。计量费用和钱包累计支出分别取自调用记录和资金流水。

- 会话接口 `GET /api/me` 返回 `project`。`POST /api/playground/chat` 可传 `project_id` 和数字 `api_key_id`，仅允许本人的默认项目和密钥。省略密钥继续按会话试调。接口不需要提交明文密钥。
- `GET /api/usage?request_id=REQ` 精确查询本人记录，管理端使用 `GET /api/admin/usage?request_id=REQ`，可再传 `user_id`。列表、合计 `totals` 和各自的 `/export.csv` 使用相同筛选。按请求号查询默认不限时间，显式 `since` 和 `until` 仍然生效。个人页 `summary` 保留原来的时间窗口。
- 通过 `pricing_snapshot.project_id`、`api_key_id`、`token_source`、`pricing_snapshot.end_reason` 及 `actual_cost` 核对归属和计量。`ledger_id` 和 `ledger_amount` 来自本人的实际消费流水，扣款金额为负。免费或配额策略的计量费用不会扣减余额。没有项目记录的历史调用保留原样。
- 同一用户的同一非空请求号只结算一次。网关为每次新 HTTP 推理独立生成请求号，重新发送 HTTP 请求会产生新的调用。不要把客户端提供的请求号当作重发保障。

### 协议兼容范围

“兼容”指当前实现支持的字段与事件，不表示完整复刻上游厂商的全部 API。

| 接口 | 主要用途 | 重要边界 |
| --- | --- | --- |
| `GET /v1/models` | 查询模型列表 | 目录受分组、密钥权限与渠道配置影响。 |
| `POST /v1/chat/completions` | 对话、SSE 流式、工具调用 | 具体参数、图片输入与工具能力取决于 Adapter 和上游模型。 |
| `POST /v1/responses` | Responses 风格客户端接入 | 无状态转换为 Chat；支持 function 工具，不保存 Response，不支持 `previous_response_id` 串联历史。 |
| `POST /v1/messages` | Anthropic Messages 风格调用 | 支持文本、图片与工具块的转换；不是所有原生能力的等价实现。 |
| `POST /v1/messages/count_tokens` | 请求 token 估算 | 使用本地估算，不是 Anthropic 官方计数服务。 |
| `POST /v1/embeddings` | 文本向量化 | 需要配置具备向量能力的 OpenAI 兼容上游及模型。 |
| `POST /v1/images/generations` | 图片生成 | 支持图片渠道、已有兼容模型和 GPT 图片路径。 |
| `POST /v1/videos/generations` | 视频生成 | 同步视频渠道需直接返回媒体结果。 |
| `POST /v1/audio/speech` | 语音合成 | 同步语音渠道返回音频流。 |

GPT 账号池（`gpt`）支持 OAuth / accessToken 账号导入与续期。通用 OpenAI 兼容渠道和[同步媒体渠道](docs/adapters.md)可从管理台创建。需自行提供有相应能力的上游和凭据，价格和分组策略仍由本站配置。

## 架构与请求流程

### 系统连接关系

![bit-api 系统连接图：客户端通过网关连接适配器与上游，控制台管理配置，SQLite 保存数据，事件插件扩展策略。](docs/images/system-map.svg)

图 1 · `VIEW-README-001`：单机部署中的模块与外部连接，省略支付、邮件等可选集成。方框代表逻辑职责，不代表独立微服务。依据：[网关入口](server.py)、[控制台 API](routers/portal.py)、[渠道注册](core/channels.py)、[事件总线](core/hooks.py)。[打开可编辑 SVG](docs/images/system-map.svg)。

### 一次请求如何完成

![bit-api 请求时序图：用户密钥鉴权与预检、渠道和账号调度、上游响应、用量归一、请求结算与使用记录。](docs/images/request-flow.svg)

图 2 · `VIEW-README-002`：使用**用户 API Key**的对话主路径，省略内部主密钥旁路及各协议转换细节。依据：[请求与流式处理](server.py)、[号池](core/pool.py)、[计量](core/metering.py)、[计费](core/billing.py)、[余额流水](core/credit.py)。[打开可编辑 SVG](docs/images/request-flow.svg)。

### 控制台与报表维护入口

| 修改目标 | 负责位置 | 约定 |
| --- | --- | --- |
| 页面、菜单和登录回跳 | [portal-app.js](portal-app.js) 的 `NAV`、[portal-shared.js](static/portal-shared.js) 的管理菜单和团队菜单 | 个人页在同一条定义中声明分组、入口和可回传参数。搜索按当前身份列出功能，接口仍须独立鉴权。 |
| 加载、刷新与重试 | [portal.html](portal.html) 的 `portal-modules` 和 [portal-shared.js](static/portal-shared.js) 的 `useFetch` | 登录页只加载外壳。脚本依赖写在模板中。可连续筛选的页面让 `loader` 返回数据，在 `apply` 更新视图，防止旧响应覆盖新选择。 |
| 明细、导出与汇总 | [usage_reports.py](core/usage_reports.py) 和 [user_db.py](core/user_db.py) | 复用筛选条件。列表按同一读快照取统计及当页明细，导出只取限额内的记录。 |
| 运营概览 | [operations_report.py](core/operations_report.py) | 由当前请求传入数据连接所属的用户库和统计时点。调用归调用日志，收付归订单和流水，多个时间窗分别去重。 |
| 公开页面与资源 | [web_assets.py](routers/web_assets.py) | 压缩缓存限于公开文本资源，页面每次回源校验。会话接口、私有媒体与流式回答走各自的处理路径。 |

### 关键设计边界

| 设计 | 行为与取舍 |
| --- | --- |
| 流式切换 | 仅在尚未产生上游输出时尝试切换账号或渠道；开始输出后不把另一条上游响应拼接进原流。 |
| 用量归一 | 优先使用上游 usage；未提供时进行本地估算，并记录来源。估算值不保证与供应商账单完全一致。 |
| 准入预占 | 按次锁定份数费用，Token 模型按输入估算与已声明的输出上限预占。按原报价结算并释放差额，余额不足覆盖实耗时记录欠费。详见[计费策略](docs/pricing.md)。 |
| 断连处理 | 客户端断连后尝试排空上游以收集用量；异常结束与估算情况写入使用记录，不承诺任何故障下都能取得完整 usage。 |
| 价格快照 | 使用记录保存当次解析的价格、档位与倍率，便于检查历史计费口径。 |
| 调用结算 | 在 SQLite 同一写事务内按用户及请求号查重，记录用量、通过 `credit()` 扣余额并更新密钥额度。事务提交后再通知订阅者。 |
| 幂等流水 | `credit()` 用稳定 `idem_key` 避免同一笔余额变动重复入账，并在同一事务写流水与更新余额；不等于整个请求跨表、跨插件全局原子。 |
| 策略扩展 | 插件订阅注册、充值、兑码、用量等事件；异常会被捕获，但处理器同步执行，耗时任务仍会影响响应时间。 |

平台负责鉴权、路由、计量、账务和邀请返利。Adapter 处理上游差异，事件插件可扩展通知与自定义活动。扩展时应通过 `credit()` 修改余额，而不是直接修改 `users.balance`。插件事件不是持久消息队列，也不提供自动重试承诺。示例与事件载荷见 [插件文档](docs/plugins.md)。

注册邮件验证码在 `registration_codes` 保存加盐哈希，可选的短信验证在 `registration_sms` 保存手机号和验证码的带密钥摘要。验证、占用邀请码、创建用户与邀请任务在同一 SQLite 写事务提交。固定奖励按规则随注册或首次成功调用结算；提交后再通知余额事件和注册插件。个人推广码仅记录邀请关系，邀请制注册仍要求一次性注册邀请码。

### 改 `routers/` 时的三条硬规矩

**1. `/api` 的 router 只在 `portal_shared.py` 建一次。** 子模块一律 `from routers.portal_shared import router` 往同一个实例上注册。谁自己新建 `APIRouter`，谁的 `prefix="/api"` 和 `route_class=SessionRoute`（CSRF / Origin 校验）就都没了 —— 而且**不报错**，只是那条路由不再带会话鉴权。

**2. 别在新模块里缓存 `USER_DB` / `BILLING`。** 换库有两条路径：`portal_state.rebind(db)` 和测试里直接 `mod.USER_DB = db`。模块级缓存一份自己的引用，第二条路径就会漏掉，表现是「写进去了但读不到」。用 `portal_shared._db()` 现取。

**3. 按行号搬代码时，装饰器算在块内。** `@router.post(...)` 在 `def` 的上一行，只按 `def` 切会把装饰器留在原地，函数搬走了却不再注册成路由。

## 配置说明

完整样板见 [`.env.example`](.env.example)，配置读取规则见 [`config.py`](config.py)。新部署使用 `BITAPI_*` 前缀；部分站点设置、支付、邮件与渠道选项支持管理台存库覆盖环境默认值，不能假定修改环境变量就会覆盖已有配置。

| 配置 | 用途 | 建议 |
| --- | --- | --- |
| `BITAPI_JWT_SECRET` | 用户会话签名 | 生产使用独立的高强度随机值。 |
| `BITAPI_API_KEY` | 内部网关主密钥 | 仅供受控内部接入，不作为用户密钥分发。 |
| `BITAPI_ADMIN_KEY` | 上游号池管理密钥 | 仅管理员保存，不下发到业务客户端。 |
| `BITAPI_HOST` / `BITAPI_PORT` | 监听地址与端口 | 裸机反代用 `127.0.0.1`；容器内用 `0.0.0.0`。 |
| `BITAPI_SITE_URL` | 对外站点根地址 | 生产填写实际 HTTPS 域名，供回调与邮件链接使用。 |
| `BITAPI_DB` | SQLite 文件路径 | 指向持久、可写的位置；不要丢在临时容器层。 |
| `BITAPI_REQUIRE_INVITE` | 邮箱注册是否强制邀请码 | 默认开启；可在管理台调整。 |
| `BITAPI_DEFAULT_GROUP` | 新用户默认分组名称 | 同时检查该组的模型范围与计费策略。 |
| `BITAPI_GPT_MODELS` | GPT 渠道的模型清单 | 号池无账号时决定广场展示什么；有账号时以上游目录为准。 |
| `BITAPI_CHECKIN_MIN` / `BITAPI_CHECKIN_MAX` | 每日签到赠额区间，美元 | 默认 `0.01`–`0.10`，管理台「后台设置 → 签到奖励」可覆盖。 |
| `BITAPI_TRUST_PROXY_HEADERS` | 是否信任代理传入的客户端地址 | 仅在受信任反代后使用；直接暴露应用时设为 `0`。 |
| `BITAPI_PAYMENT_PROVIDERS` | 支付渠道 | 默认空；生产不要启用 `mock`。 |
| `BITAPI_REFERRAL_REWARDS` | 平台邀请奖励的部署默认值 | 留空关闭部署默认规则。沿用旧环境变量的站点请核对[邀请返利](docs/plugins.md#后台奖励与返利)。 |
| `BITAPI_PLUGINS` | 部署时启用的事件插件 | 逗号分隔，留空不加载事件插件。共享 Key 和反代插件由后台插件商城单独管理。 |
| `BITAPI_MAGPIE_MARKETS` | 额外的可信 HTTPS 插件目录 | 逗号分隔，默认留空。 |
| `BITAPI_MAGPIE_PACKAGES` | 额外允许安装的插件 npm 包名 | 逗号分隔，默认留空。仅配置受信任的代码。 |
| `BITAPI_BACKUP_INTERVAL` / `BITAPI_BACKUP_KEEP` | 备份间隔秒数与保留份数 | 默认每天一次、保留 7 份，可在「系统与备份」中覆盖。另做异机备份。 |
| `BITAPI_MODEL_STATUS_INTERVAL` | 模型状态探测周期，秒 | 默认 `3600`，最短 `300`。在后台「模型监测」关闭或单独配置。 |

三类密钥请分别生成，不要复用。例如运行下列命令三次，再将结果写入配置；**不要直接沿用样板中的占位文字**。

```bash
python -c "import secrets; print(secrets.token_urlsafe(32))"
```

启动预检会拒绝“非回环监听 + 代码默认密钥”的组合，但它不是密钥强度校验器，也不会替你识别所有弱密码或样板占位值。

<details>
<summary>可选服务包括邮件、支付与告警</summary>

内置登录注册使用邮箱账号。第三方社区身份接入由扩展自行实现。
- **邮件：**SMTP 用于注册验证码、密码找回与邮箱验证。首个管理员注册前先按 [`.env.example`](.env.example) 配置进程环境变量；之后可在后台「邮件与通知」修改、编辑模板并测试发信。未配置时相关发信功能不可用。
- **支付：**配置支付宝、微信支付或易支付的商户信息与站点回调地址，打开支付开关和对应渠道；`mock` 会将打开支付链接视为付款成功，只允许用于隔离测试环境。详见 [支付接入](docs/payments.md)。
- **告警：**启用 `BITAPI_PLUGINS=alert_webhook` 并设置 `BITAPI_ALERT_WEBHOOK_URL`，可对接 Telegram、Bark 或普通 Webhook。详见 [运维手册](docs/operations.md)。

</details>

## 生产部署

### Docker Compose

在已克隆的项目目录执行：

```bash
cp .env.example .env
# 编辑 .env：替换三个密钥，设置实际站点地址，确认支付和插件策略。
# 容器内保留 BITAPI_HOST=0.0.0.0；应用端口默认只映射到宿主回环地址。
docker compose up -d --build
docker compose logs -f bit-api
```

部署文件：[Dockerfile](Dockerfile) · [docker-compose.yml](docker-compose.yml) · [systemd 样板](deploy/bit-api.service) · [nginx 样板](deploy/nginx.conf.example)。

- **持久化：**Compose 将 `./data` 挂载到 `/data`，包含数据库、默认备份目录与缓存价目表。Linux 宿主机须让容器 UID `10001` 能写入该目录；权限不足时先修正目录权限，不要用全目录 `777` 规避。
- **公网入口：**宿主端口为 `127.0.0.1:8080`，通过 nginx 等反代提供 HTTPS；SSE 需关闭代理缓冲并配置合适的读取超时。
- **进程模型：**保持单实例、单 worker，不使用 `--workers N` 或多副本扩容现有部署。限流、并发上限与告警去重都是进程内状态。
- **升级与恢复：**升级前确认备份可恢复，使用 `git pull --ff-only` 后执行 `docker compose up -d --build`。启动会执行数据库迁移，不能把代码回退等同于数据库回退。

裸机部署与故障处理见 [部署指南](docs/deploy.md) 和 [运维手册](docs/operations.md)。systemd 部署使用的 `.env` 也应设置 `BITAPI_HOST=127.0.0.1`，不要直接沿用 Docker 样板的监听地址。

### 上线前检查

- [ ] 已初始化管理员，并替换三个默认密钥及样板占位值。
- [ ] 已启用 HTTPS，确认反代可信范围，不允许绕过反代直连应用端口。
- [ ] 已检查默认分组、模型范围、价格与计费策略，并完成一次真实上游调用。
- [ ] 反代保留 `X-Request-Id`，首页与控制台静态资源同后端一起更新。首次启动会为历史快照创建请求号索引，日志量大的站点需预留建索引时间与磁盘空间。
- [ ] 未启用模拟支付；需要支付或邮件时已完成各自联调。
- [ ] 已生成并验证数据库备份，同时单独备份 `.env`、自定义插件和反代配置。
- [ ] 已保护数据库、导出文件与备份的访问权限；它们可能包含用户数据和上游凭据。
- [ ] 已确认公开信息的范围：模型目录与默认分组价格、健康状态、页面外壳无需登录。

`/health` 返回成功只说明服务健康接口可响应，不代替渠道测试或真实请求验收。

## 开发与测试

CI 见 [`.github/workflows/assurance.yml`](.github/workflows/assurance.yml)。提交前请自行运行受影响的测试；涉及页面交互时还需浏览器回放。

```bash
python -m pip install -r requirements-dev.txt

# 单元与集成测试，不自动包含 e2e
python -m pytest tests/ -q

# 独立端到端测试：启动真实服务，使用 127.0.0.1:8123
python -m pytest tests/e2e -q

# 死代码检查
python scripts/check_dead_code.py

# 网关临时库并发对照。两种响应模式各预热一轮再采样。
python -m scripts.benchmark_gateway --concurrency 32 --requests 128 --rounds 3
python -m scripts.benchmark_gateway --concurrency 64 --requests 256 --rounds 3 --account-limit 1
```

压测脚本仅通过进程内 ASGI 调用 `/v1/chat/completions`。它使用临时 SQLite、模拟余额和 16 个模拟渠道，其中 4 个渠道各有 128 个可用账号。模拟上游等待 10 毫秒，流式返回 32 个内容事件。每轮输出吞吐和 P50、P95、P99 全响应耗时，检查请求号、实际账号、用量、余额流水、密钥额度与名额释放。此处不包含真实网络、TLS、上游排队或公网反向代理。并发回归见 [tests/test_gateway_hot_path.py](tests/test_gateway_hot_path.py)。

首页、个人试调、请求查账、模型发布和调价可分别执行以下定向检查。

```bash
python -m pytest tests/test_portal.py::PortalAssetCacheTest tests/test_portal.py::PortalPlazaTest::test_guest_sees_default_group_view -q
python -m pytest tests/test_governance.py tests/test_generation_chat.py -q
python -m pytest tests/test_organizations.py tests/test_cases.py tests/test_commerce.py tests/test_invite_rewards.py tests/test_wallet.py tests/test_credit.py tests/test_orders.py tests/test_epay_sign.py tests/test_baipiao_payment.py tests/test_portal_policy.py -q
python -m pytest tests/test_gateway_charge.py tests/test_stream_billing.py tests/test_routing.py tests/test_admin_ops.py tests/test_admin_maas.py -q
python -m pytest tests/test_channels.py tests/test_pricing.py tests/test_model_status.py tests/test_share_keys.py tests/test_admin_nav_routing.py -q
python -m pytest tests/test_provider_plugins.py -q  # 临时库和回环模拟上游，验证独立插件进程、流式转发、结算及停用
python -m pytest tests/test_magpie.py tests/test_magpie_extensions.py -q  # 需要 Node.js 24，离线模拟 npm 源，测试供应商安装、升级、流式计量及模型指纹检测页面的启停和访问控制
python -m pytest tests/test_console_settings.py -q  # 临时库和模拟服务，检查后台配置、用户注册、权限、功能开关和备份
python -m pytest tests/test_audit_security.py tests/test_registration.py tests/test_community_auth.py tests/test_virtual_tools.py -q
node --check portal-app.js
node --check static/landing.js
node --check static/portal-admin.js
node --check static/portal-shared.js
node --check static/portal-pages.js
```

回放控制台时使用临时库、新账号和有模拟调用的账号。用浏览器网络面板确认登录时未请求业务模块，首次进入管理后台和号池时才加载对应脚本。模拟一次脚本加载失败后在原页重试。管理员通过 `Ctrl+K` 输入 `#用户编号` 核对五个入口和无记录用户，普通账号看不到这些快捷入口。分别检查空状态、主题切换、手机导航及各角色可见入口。从「API 密钥」创建临时密钥，进入试调并核对本次请求号，再从「概览」打开同一条使用记录。

基础网关和前端无需 Node.js。喜鹊供应商插件和完整测试套件需要 Node.js 24，安装有运行依赖的插件还需 Bun。依赖文件固定了直接依赖版本，但不是完整的传递依赖锁文件；升级依赖时请单独验证并提交。

[用户团队](docs/operations.md#用户团队)与[团队扣费和席位](docs/payments.md#团队扣费和席位)用临时库、两个测试账号和模拟余额验证。核对邀请单次使用、零额度拒绝、并发预占、席位归属和解散后旧密钥失效。个人密钥及原有订阅保持独立。

后台记录的回归入口为 `tests/test_audit_security.py`、`tests/test_commerce.py`、`tests/test_cases.py` 和 `tests/test_admin_nav_routing.py`。用临时数据库和模拟支付核对过期订单、未使用与已过期的码、筛选汇总及翻页、订单和兑换的流水链接、审计字段脱敏。邀请返利应能在商城没有奖励项的情况下查询和配置。核对个人规则优先级、历史冲正、消费分成开关与改价前后的实际入账。

验证站点运营时仅用临时数据库、隔离媒体目录、模拟 SMTP 和模拟支付。浏览器按“发布开关 → 访客核对官网与直达链接 → 用户申请和下载 → 预览并确认清理 → 再查进度”复测。用不同账号复核下载隔离，恢复模拟业务备份后再查已撤销的媒体链接。详情见 [站点运营与个人数据](docs/operations.md#站点运营与个人数据)。

提交 Issue 或变更时，请提供复现步骤、预期行为、实际结果与相关测试；删除日志中的 API Key、Cookie、JWT 和个人信息，不上传真实 `.env` 或数据库。新增渠道、支付或插件请先阅读对应扩展文档。

## 文档导航

| 文档 | 内容 |
| --- | --- |
| [渠道与 Adapter](docs/adapters.md) | 数据配置渠道、自定义上游、凭据与能力声明。 |
| [定价](docs/pricing.md) | 价格解析、分组价、长上下文阶梯与种子数据。 |
| [插件](docs/plugins.md) | 事件载荷、返佣与活动策略、幂等入账。 |
| [支付](docs/payments.md) | 收银报价、订单履约、订阅开通、可退本金及模拟退款与测试票据边界。 |
| [部署](docs/deploy.md) | Docker、systemd、反代与恢复操作。 |
| [运维](docs/operations.md) | 备份、SMTP、告警、限速与运营指标。 |
| [事故账](docs/incidents/) | 出过什么问题、哪个门禁守着它。 |

### 目录结构

```text
bitapi/
├── adapters/          # 上游适配器：GPT 账号池、通用 OpenAI 兼容渠道
├── core/              # 路由调度、计量计费、账务、安全与存储
├── routers/           # 用户与管理 REST API、公开页面及静态资源
├── payments/          # 支付 Provider
├── plugins/           # 返佣、活动、告警等事件插件
├── static/            # 自托管前端资源与模型图标
├── data/              # 定价种子；Docker 持久化挂载目录
├── deploy/            # systemd 与 nginx 配置样板
├── docs/              # 专题文档与 README 图表
├── tests/             # 单元、集成与独立 e2e 测试
├── home.html          # 公开落地页
├── portal.html        # 控制台外壳与按需加载的脚本清单
├── portal-app.js      # 会话、路由、菜单与快捷搜索
├── server.py          # FastAPI 应用与网关入口
├── config.py          # 环境配置
└── main.py            # 安全预检与单 worker 启动入口
```

## 许可证与使用责任

本项目基于 [MIT License](LICENSE) 发布。相关品牌与商标归其各自所有者。

使用者需自行取得上游服务及凭据的合法使用权限，并遵守相应服务条款、数据处理和访问限制。开源许可不授予任何第三方模型、账号、商标或服务的使用权。
