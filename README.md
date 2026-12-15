<p align="center">
  <img src="static/bit-api-icon-180.png" width="76" height="76" alt="bit-api">
</p>
<h1 align="center">bit-api</h1>
<p align="center"><strong>可自托管的 AI 模型网关与管理控制台</strong></p>
<p align="center">Python 3.12 · FastAPI · SQLite · Vue · MIT</p>
<p align="center">
  <a href="#快速开始">快速开始</a> ·
  <a href="#接入第一个模型">接入模型</a> ·
  <a href="#api-接入">API 接入</a> ·
  <a href="#插件商城">插件商城</a> ·
  <a href="#生产部署">生产部署</a> ·
  <a href="#文档导航">文档</a>
</p>

bit-api 把多个上游模型服务接到一个 API 地址。管理员维护渠道、账号、价格和访问权限，用户在模型广场选型，用自己的密钥调用模型，再按请求号核对费用。切换同一模型背后的供应商时，客户端可以继续使用原来的地址和模型名。

**已有站点账号？** 直接前往站点的「API 密钥」创建密钥，按 [API 接入](#api-接入) 配置客户端。自行部署需要准备 SMTP 发信服务和有权使用的上游凭据。仓库不附带模型权重、账号或调用额度。

| 使用场景 | 在 bit-api 中可以做什么 |
| --- | --- |
| 选择模型 | 在模型广场按供应商、能力、价格和状态筛选，比较费用，再到在线体验或生图游乐场试用。 |
| 接入应用 | 使用 OpenAI 或 Anthropic 兼容接口，按密钥限制模型、额度、有效期和来源 IP。 |
| 分配团队用量 | 邀请成员，签发团队密钥，分配额度或为成员购买订阅席位。 |
| 运营服务 | 配置多渠道路由和账号池，发布分组价与套餐，管理充值、兑换、邀请返利和售后。 |
| 排查异常 | 从管理仪表盘进入调用记录，按请求号查看实际渠道、首字延迟、用量来源和结算结果。 |

## 快速开始

推荐使用 Docker Compose。镜像包含 Python、Node.js 24 和 Bun，前端静态资源随服务发布。单机运行只需 SQLite。

### 1. 准备配置

```bash
git clone https://github.com/kingenbomb/bitapi.git
cd bitapi
cp .env.example .env
```

编辑 `.env`，先填好以下配置。首次注册需要接收邮件验证码。

| 配置 | 填写方式 |
| --- | --- |
| `BITAPI_JWT_SECRET` | 生成独立随机值，长期保存。会话签名和部分已保存凭据依赖它。 |
| `BITAPI_API_KEY`、`BITAPI_ADMIN_KEY` | 分别生成网关内部主密钥和号池管理密钥。两者都只供管理员保管。 |
| `BITAPI_SITE_URL` | 本机使用 `http://127.0.0.1:8080`，上线后改为实际 HTTPS 站点根地址。 |
| `BITAPI_SMTP_HOST`、`BITAPI_SMTP_PORT`、`BITAPI_SMTP_SECURITY` | 按发信服务商填写。常用组合为 `465` 与 `ssl`，或 `587` 与 `starttls`。 |
| `BITAPI_SMTP_USER`、`BITAPI_SMTP_PASS`、`BITAPI_SMTP_FROM` | 填写发信账号、SMTP 授权码和发件地址。 |

以下命令用容器生成三个独立随机值，每行用于一项密钥配置。请勿把实际密钥提交到 Git。

```bash
docker run --rm python:3.12-slim python -c "import secrets; print(*(secrets.token_urlsafe(32) for _ in range(3)), sep='\n')"
```

### 2. 启动服务

保留容器内的 `BITAPI_HOST=0.0.0.0`。Compose 默认只把端口映射到宿主机的 `127.0.0.1:8080`。Linux 上请确认容器用户 UID `10001` 对挂载目录 `./data` 有写权限。

```bash
docker compose up -d --build --wait
docker compose logs --tail=50 bit-api
curl -fsS http://127.0.0.1:8080/health
```

看到 `{"status":"ok"}` 表示网关已响应。健康检查不会调用上游模型。

<details>
<summary>使用 Python 3.12 直接运行（Linux、macOS 或 Windows）</summary>

`python main.py` 仅读取进程环境变量。请先在当前终端设置上表中的配置，单独编辑 `.env` 不会生效。例如，Bash 用 `export BITAPI_SMTP_PORT=465`，PowerShell 用 `$env:BITAPI_SMTP_PORT = '465'`。本机开发显式绑定回环地址。

**Linux / macOS**

```bash
python3.12 -m venv .venv
.venv/bin/python -X utf8 -m pip install -r requirements.txt
BITAPI_HOST=127.0.0.1 .venv/bin/python main.py
```

**Windows PowerShell**

```powershell
py -3.12 -m venv .venv
.\.venv\Scripts\python.exe -X utf8 -m pip install -r requirements.txt
$env:BITAPI_HOST = '127.0.0.1'
.\.venv\Scripts\python.exe main.py
```

基础网关和控制台无需前端构建。使用商城中的第三方 JS/TS 插件时，请按[插件运行环境](docs/deploy.md#喜鹊插件运行环境)准备 Node.js 24 和 Bun。

</details>

### 3. 注册管理员

打开[本机注册页](http://127.0.0.1:8080/portal#/register)，用邮箱验证码完成注册。**空库中首个成功注册的账号自动成为管理员，免填邀请码。请在对公网开放前完成此步。**

后续注册默认需要一次性注册邀请码。管理员可在「注册登录设置」调整策略，或在「注册邀请码」发码。个人推广码用于绑定返利关系，不能代替注册资格。

## 接入第一个模型

以一个 OpenAI 兼容的对话上游为例。

1. **创建渠道。** 在「管理后台 → 渠道与资源」填写上游 Base URL 和模型清单。若要对外使用不同的名称，设置模型映射。
2. **导入上游凭据。** 将供应商提供的 Key 导入对应号池，选择模型进行渠道测试。测试可能消耗上游额度。
3. **检查访问与定价。** 在「模型管理」选择用户分组，确认模型已上架、绑定渠道、分组允许访问且有适用价格。在「模型定价」预览费用，确认后上线渠道。
4. **用用户身份验证。** 进入「模型广场」选择模型，点击「试调」。收到回复后，到「使用记录」查看本次调用，再为应用创建用户密钥。

> 新库默认分组采用免费策略。即使模型已配置单价，免费组的调用也不会扣用户钱包。收费前请检查「用户分组」中的计费策略，并在「余额流水」核对实际扣款。

## API 接入

在「API 密钥」复制站点端点并创建用户密钥。OpenAI 兼容客户端的 Base URL 通常以 `/v1` 结尾，Anthropic 客户端填写站点根地址。若端点已含 `/v1`，请避免重复拼接。

以下 Bash 示例用 `BITAPI_BASE_URL` 保存**站点根地址**。先列出当前密钥可访问的模型，再选择一个支持对话的 `id`。

```bash
export BITAPI_BASE_URL='http://127.0.0.1:8080'
read -rs -p 'API Key: ' BITAPI_USER_KEY
echo
curl --fail-with-body "$BITAPI_BASE_URL/v1/models" \
  -H "Authorization: Bearer $BITAPI_USER_KEY"
```

把 `<MODEL_ID>` 换成上一步返回的模型 ID。`--include` 会显示响应头中的 `X-Request-Id`。

```bash
curl --fail-with-body --include --no-buffer "$BITAPI_BASE_URL/v1/chat/completions" \
  -H "Authorization: Bearer $BITAPI_USER_KEY" \
  -H 'Content-Type: application/json' \
  -d '{
    "model": "<MODEL_ID>",
    "stream": true,
    "messages": [{"role": "user", "content": "请用一句话介绍自己。"}]
  }'
```

| 接口 | 能力与限制 |
| --- | --- |
| `GET /v1/models` | 按分组、密钥权限、模型发布状态和定价返回可见模型。 |
| `POST /v1/chat/completions` | 对话、流式输出和工具调用。图片输入与工具能力取决于具体渠道。 |
| `POST /v1/responses` | GPT 渠道可走原生路径，其他兼容渠道采用无状态转换。 |
| `POST /v1/messages`、`POST /v1/messages/count_tokens` | Anthropic 消息、图片、工具块及本地 Token 估算。 |
| `POST /v1/embeddings` | 文本向量化，需要支持向量的上游。 |
| `POST /v1/images/generations`、`POST /v1/videos/generations` | 图片与视频生成，模型和规格由渠道提供。 |
| `POST /v1/audio/speech`、`POST /v1/audio/transcriptions` | 语音合成与音频转录。转录使用 multipart 表单。 |

流式请求开始输出后，网关不会切换上游重放回答。客户端需读取流中的错误事件，不能仅凭 HTTP 200 或 `[DONE]` 判断成功。

### 按请求核对费用

将 `X-Request-Id` 粘贴到个人「使用记录」或后台「调用记录」。先查实际渠道、结束原因和用量来源，再看价格快照与对应的余额流水。

- **用量来源**　优先采用上游返回的数据。缺失时网关会标明估算来源。缓存读写和普通输入、输出可分别定价。
- **预占与结算**　按次调用先锁定份数费用，Token 调用按输入和声明的输出上限估算。完成后按本次报价结算差额，余额不足时记录欠费。
- **实际扣款**　以流水为准。免费、配额和订阅下的计量费用可能与钱包支出不同。未绑定订阅的个人密钥沿用原计费方式。
- **重复请求**　同一用户的同一非空请求号只结算一次。客户端重新发送 HTTP 请求会生成新的请求号。

个人查询使用 `GET /api/usage?request_id=REQ`，管理员使用 `GET /api/admin/usage?request_id=REQ`，可追加 `user_id`。相应的 `/export.csv` 使用相同筛选条件。这些接口使用控制台身份，与模型调用密钥分开。

## 插件商城

进入「管理后台 → 插件商城 → 安装插件」。支持从目录搜索、输入 npm 包名或详情页链接，也可以粘贴公开 GitHub 仓库地址。兼容喜鹊规范中的供应商、页面、中间件、智能体和工具插件，具体支持范围见[兼容说明](docs/plugins.md#目录与扩展)。

1. 粘贴 `https://github.com/作者/仓库` 或 `作者/仓库`，核对来源、提交、版本和依赖。GitHub 仓库根目录需要 `package.json` 和可直接加载的入口。
2. 单个新供应商可选「安装并连接」，按提示填写 API Key、完成 OAuth 登录或设备码确认。选择「仅安装」后可从「已安装」继续。
3. 确认同步的模型，在商城「立即试用」。新建渠道默认下线，核对分组、定价和路由后再手动上线。

**只安装可信代码。** 安装检查阶段就可能执行第三方代码。依赖专用桌面登录或传输协议的插件可能显示「待适配」。旧版安装记录可在详情中尝试「重新识别登录方式」。

## 控制台常用入口

| 要做的事 | 入口 | 操作要点 |
| --- | --- | --- |
| 管理团队 | `/portal#/orgs` | 新成员钱包额度默认为零。负责人可分配额度或购买成员席位。团队密钥优先使用有效席位，无席位时按成员额度使用负责人钱包。 |
| 购买与绑定套餐 | `/portal#/subscriptions` | 为指定密钥绑定套餐，在线体验也可直接选用。 |
| 设置邀请返利 | `/portal#/admin?tab=referrals` | 固定奖励、充值返利和消费分成可按邀请人设置。全站关闭优先。专属推广码用于新链接，默认码仍可用。 |
| 监测模型状态 | `/portal#/admin?tab=monitor` | 配置监测开关、间隔和提示词，在模型广场查看可用率和每日状态。 |
| 控制价格可见性 | `/portal#/admin?tab=settings&section=features` | 广场价格默认公开，可隐藏价格或仅向登录用户展示。 |
| 管理站点 | `/portal#/admin?tab=settings` | 设置 API 端点、注册、短信、人机验证、签到、支付、邮件模板和备份。 |
| 处理售后 | `/portal#/support` | 从请求、订单或流水发起工单。平台人员按岗位权限处理。 |

## 生产部署

- **进程与反代**　保持单实例、单 worker。限流、调度和缓存使用进程内状态。公网使用 HTTPS，反代关闭 SSE 缓冲并保留 `X-Request-Id`。只有受信任反代能访问源站时，才开启 `BITAPI_TRUST_PROXY_HEADERS`。
- **存储与恢复**　Compose 将 `./data` 挂载到 `/data`。升级前同时备份 SQLite、同级 `<数据库文件名>.magpie/`、密钥配置及自定义插件。启动可能迁移数据库，请先验证备份可恢复。
- **访问范围**　`/health` 公开。官网、模型目录和价格按站点开关展示。内部 `BITAPI_API_KEY` 跳过用户计费和限流，请只给应用发放用户密钥。
- **站点配置**　部分后台设置会覆盖环境默认值。上线前核对注册、默认分组、发信和支付开关，生产环境禁用 `mock` 支付。

[Docker Compose](docker-compose.yml) · [systemd 服务](deploy/bit-api.service) · [nginx 示例](deploy/nginx.conf.example) · [完整部署指南](docs/deploy.md)

## 常见问题

| 现象 | 排查顺序 |
| --- | --- |
| 首次注册收不到验证码 | 发码返回 `503` 时检查邮件开关、SMTP 主机和发件地址。返回 `502` 时检查端口、加密方式和授权码。 |
| 广场看得到模型，密钥却查不到 | 用同一把密钥请求 `/v1/models`。核对用户分组、密钥限制、价格和渠道状态。GPT 号池还需有账号实际发现该模型。 |
| 插件已安装，应用仍无法调用 | 查看供应商是否启用、账号是否完成授权、模型是否已同步，以及新渠道是否仍处于下线状态。 |
| 接口有响应，个人记录里却查不到 | 确认应用使用的是用户密钥。若刚中断流式生成，等待网关完成用量收集后按请求号刷新。 |

## 开发与测试

在独立的 Python 3.12 虚拟环境中安装开发依赖。完整测试需要 Node.js 24。使用临时数据库和模拟上游、支付服务。

```bash
python -X utf8 -m pip install -r requirements-dev.txt
python -m pytest tests/ -q
python scripts/check_dead_code.py
python -m pytest tests/e2e -q
```

端到端测试单独使用 `127.0.0.1:8123`。需要评估网关开销时，可运行 `python -m scripts.benchmark_gateway --concurrency 32 --requests 128 --rounds 3`。脚本使用模拟渠道，结果仅反映该测试环境。

<details>
<summary>架构图与代码入口</summary>

![网关、控制台、上游与 SQLite 的连接关系](docs/images/system-map.svg)

![从用户密钥鉴权到用量记录和余额结算](docs/images/request-flow.svg)

- [网关入口](server.py) 负责协议处理和流式响应。[路由调度](core/routing.py) 与[号池](core/pool.py) 负责选择渠道和账号。
- [计量](core/metering.py) 与[计费](core/billing.py) 记录用量、价格快照和密钥额度。余额变更统一经过 [credit](core/credit.py)，事务提交后发布事件。
- 控制台路由共用 [portal_shared.py](routers/portal_shared.py) 中的 `router`，按请求读取当前数据库。页面入口见 [portal-app.js](portal-app.js)，管理菜单见 [portal-shared.js](static/portal-shared.js)。

</details>

## 文档导航

[渠道接入](docs/adapters.md) · [模型定价](docs/pricing.md) · [支付与订阅](docs/payments.md) · [插件开发](docs/plugins.md) · [部署](docs/deploy.md) · [运维](docs/operations.md) · [历史事件](docs/incidents/README.md)

项目使用 [MIT 许可证](LICENSE)。请使用已获授权的上游服务和凭据。提交问题时，请移除日志中的密钥、Cookie、授权回调和个人信息。
