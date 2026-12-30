<h1 align="center">bit-api</h1>
<p align="center"><strong>一个 API，连接多种模型</strong></p>
<p align="center">自托管 AI 网关与团队控制台 · Rust / Axum · Vue · SQLite / PostgreSQL</p>
<p align="center">
  <a href="#启动服务">启动服务</a> ·
  <a href="#接入上游">接入上游</a> ·
  <a href="#发送第一条请求">发送第一条请求</a> ·
  <a href="#接口与能力">接口与能力</a> ·
  <a href="#部署与运维">部署与运维</a>
</p>

[![bit-api 首页，选择模型后可直接查看接入示例](docs/images/home.png)](docs/images/home.png)

bit-api 把多家模型服务接到同一个地址。应用使用 OpenAI 或 Anthropic 兼容接口，团队成员各用自己的密钥。管理员可以在后台更换上游、分配额度、调整价格，客户端沿用原来的模型名和地址。

**已经有账号？** 在控制台创建一把用户密钥，直接看[调用示例](#发送第一条请求)。自己搭建时，请先准备至少一个有权使用的上游账号或 API Key。

| 模型广场 | 个人工作台 | 管理仪表盘 |
| :---: | :---: | :---: |
| [![按厂商和能力选择模型](docs/images/plaza.png)](docs/images/plaza.png) | [![查看个人余额、用量和趋势](docs/images/dashboard.png)](docs/images/dashboard.png) | [![查看请求、活跃用户和渠道资源](docs/images/admin.png)](docs/images/admin.png) |
| 对比价格与可用性，在线试调 | 管理密钥、套餐和团队额度 | 跟踪上游状态，按请求核对费用 |

## 启动服务

> **旧站首次升级会吊销全部用户 API 密钥，包括团队和停用密钥。** 请先阅读[升级与恢复](docs/deploy.md#升级与恢复)，提前通知用户并安排维护窗口。

首次创建管理员无需 SMTP。以下两种方式任选一种，默认使用 SQLite。已有数据库会保留原有账号和密码。

```bash
git clone https://github.com/kingenbomb/bitapi.git
cd bitapi
```

### 用 Docker Compose 部署

在 Linux 新安装时，先让容器用户能写入数据目录。镜像包含网关、控制台和插件运行环境。

```bash
sudo chown 10001:10001 ./data
docker compose up -d --build --wait
docker compose logs bit-api | grep 'admin password'
```

打开[本机控制台](http://127.0.0.1:8080/portal#/login)，用 `admin@example.com` 和日志中的随机密码登录，首次登录后改密。PowerShell 可用 `docker compose logs bit-api | Select-String 'admin password'` 查询。

<details>
<summary>自定义管理员，或找不到初始密码</summary>

首次启动前可将 [`.env.example`](.env.example) 复制为 `.env`，设置 `ADMIN_EMAIL` 和 8 至 128 位的 `ADMIN_PASSWORD`。设为 `AUTO_SETUP=false` 可改用[网页向导](docs/images/setup.png)。

只有自动建号且未指定密码时，服务才会在创建账号时打印一次随机密码。请限制日志访问。重启容器或修改 `ADMIN_PASSWORD` 都不会重置已有账号。

</details>

### 用 Rust 从源码运行

安装稳定版 Rust 和本机 C/C++ 编译器，在仓库根目录运行以下命令。

```bash
cargo run --release --locked
```

打开[初始化向导](http://127.0.0.1:8181/setup)，输入终端显示的 `setup code`，创建管理员后进入[控制台](http://127.0.0.1:8181/portal)。默认数据库为 `data/bitapi-rust.db`。

Rust 直接提供 Vue 和 Naive UI 页面，前端无需单独构建。程序读取进程环境变量，启动时不会自行加载 `.env`。如需运行商城插件，另装 [Node.js 24 和 Bun](docs/deploy.md#喜鹊插件运行环境)。

## 接入上游

以一个兼容 OpenAI 的对话服务为例。

1. 在管理后台「号池管理 → 接入上游渠道」填写上游地址和 API Key。从自动拉取的上游型号里勾选要开放的模型，也可以手动输入。在「对外模型」选择或手填调用名，在「定价」选择价格来源。保存接入时自动添加对外模型。
2. 设置分组和调度限制后点「保存接入」。在已有渠道行点「导入 Key」只需粘贴密钥。新 Key 继承渠道分组和模型。点 Key 行的「模型」可缩小两者的范围。保存「编辑渠道」会覆盖该渠道普通 Key 的分组和模型选择。渠道测试会向上游发请求，可能产生费用。
3. 在「模型管理」切换到目标用户分组，确认模型已上架、渠道已绑定、分组有访问权。在「定价规则」核对价格后，在「号池管理」的对应行打开渠道开关。即使还没有 Key，也能在该行点「导入 Key」或「编辑渠道」。
4. 在「模型广场」按渠道筛选，或搜索 `渠道/模型`。点击「试调」后，在个人「调用日志」找到刚才的请求。接入客户端时复制原始模型 ID，网关自动选路。

> 新库默认分组公开且免费。给模型设定单价后，免费组仍然不会扣钱包余额。准备收费时，请先检查「分组管理」的计费策略。

<details>
<summary>通过插件接入供应商</summary>

在「插件商城」中搜索目录，或输入 npm 包名、插件详情页链接或公开 GitHub 仓库地址。安装检查期间就可能执行第三方代码，请先核对来源、提交和依赖。

选择「安装并连接」，按供应商要求填写密钥、完成 OAuth 或设备码授权。同步模型并试用后，核对分组和价格，再手动上线新渠道。遇到「待适配」时请查看[插件兼容范围](docs/plugins.md)。

</details>

## 发送第一条请求

在「API 密钥」选择一个启用的公开组或已获授权的专属组，创建**个人密钥**。首页点击模型图标，再点「查看示例」即可复制对应请求。切换图标本身不会调用上游。

| 客户端 | 地址示例 | 鉴权 |
| --- | --- | --- |
| OpenAI 兼容客户端 | `http://127.0.0.1:8080/v1` | `Authorization: Bearer <用户密钥>` |
| Anthropic 兼容客户端 | `http://127.0.0.1:8080` | `x-api-key: <用户密钥>` |

以下 Bash 命令使用 Compose 的本机端口。源码运行请将端口改为 `8181`，已有站点请填写实际根地址。先查看这把密钥可以使用的模型。

```bash
export BITAPI_BASE_URL='http://127.0.0.1:8080'
read -r -s -p '用户密钥: ' BITAPI_KEY
echo
export BITAPI_KEY
curl --fail-with-body "$BITAPI_BASE_URL/v1/models" \
  -H "Authorization: Bearer $BITAPI_KEY"
```

将 `<MODEL_ID>` 替换为返回列表中支持对话的 `id`，发送一次流式请求。

```bash
curl --fail-with-body --no-buffer --include "$BITAPI_BASE_URL/v1/chat/completions" \
  -H "Authorization: Bearer $BITAPI_KEY" \
  -H 'Content-Type: application/json' \
  -d '{
    "model": "<MODEL_ID>",
    "stream": true,
    "messages": [{"role": "user", "content": "请用一句话介绍自己。"}]
  }'
```

在响应头中找到 `X-Request-Id`，粘贴到个人「调用日志」或后台「调用记录」。同一条记录可以查到实际渠道、首字延迟、用量来源和结算结果。

个人页默认查今日，查找更早的请求可切换时间范围。请求 ID 精确匹配唯一记录时，可点「查看这笔费用」或「查看失败原因」。选择「未正常结束」可查看[预占前被拒绝和上游失败的请求](docs/operations.md#失败调用)。筛选条件待提交、正在查询或查询失败时，两页都会关闭旧详情并暂停导出。后台关键词 `all` 按原文搜索。CSV 使用点击导出时已查询成功的条件，不带分页参数，单次最多 10,000 条。

日志查询或个人密钥列表等待超过 20 秒后可重试。另一标签页切换账号后，回到日志页会按当前会话重新加载，旧响应不再更新列表或触发下载。

## 接口与能力

具体能力取决于模型和渠道。除模型列表使用 `GET` 外，下表其余接口均使用 `POST`。

| 用途 | 路径 | 接入提示 |
| --- | --- | --- |
| 查询模型 | `/v1/models` | 结果受分组、密钥、定价和渠道状态影响 |
| 对话 | `/v1/chat/completions` | 支持流式输出，图片输入和工具调用依赖上游能力 |
| Responses | `/v1/responses` | GPT 渠道可走原生路径，其他兼容渠道使用无状态转换 |
| Anthropic 消息 | `/v1/messages`、`/v1/messages/count_tokens` | 支持消息、图片和工具块，计数接口提供本地估算 |
| 向量 | `/v1/embeddings` | 需要支持向量的上游 |
| 图片与视频 | `/v1/images/generations`、`/v1/images/edits`、`/v1/videos/generations` | 编辑图片时用 multipart 表单提交参考图和可选蒙版 |
| 语音 | `/v1/audio/speech`、`/v1/audio/transcriptions` | 转录使用 multipart 表单 |

流式请求开始输出后，网关不会切换上游重放回答。客户端需要处理流中的错误事件，仅凭 HTTP 200 或 `[DONE]` 无法确认成功。

## 团队与费用

- **控制访问**　按用户分组开放模型，再为每把密钥设置模型范围、额度、有效期和来源 IP。广场可见但密钥查不到模型时，先用同一把密钥检查 `/v1/models`。
- **分配额度**　在「团队」邀请成员。新成员钱包额度默认为零，负责人可以分配额度或购买订阅席位。团队密钥优先使用有效席位。
- **核对账单**　网关优先记录上游用量，缺失时标明估算来源。预占金额会按本次报价结算，免费策略、配额和订阅都会影响实际支出。核对扣款请以「余额流水」为准。

更多说明见[渠道与路由](docs/adapters.md)、[模型定价](docs/pricing.md)和[支付与订阅](docs/payments.md)。

## 部署与运维

| 项目 | 上线前确认 |
| --- | --- |
| 进程与网络 | 每份数据库运行一个服务进程。设置 `BITAPI_SITE_URL`，对外启用 HTTPS，反代关闭 SSE 缓冲并保留请求号。仅在源站只能由受信任反代访问时信任代理头。 |
| 数据与恢复 | Compose 将 `./data` 挂载到 `/data`。备份数据库、同级 `.secrets.json`、`.privacy.sqlite3`、`.magpie/`、配置和自定义插件，升级前在隔离副本上验证恢复。 |
| PostgreSQL | 支持 PostgreSQL 16 及以上版本。设置 `BITAPI_DB_DRIVER=postgres` 和 `BITAPI_POSTGRES_URL`，保留本地持久卷。已有 SQLite 站点按[离线导入指南](docs/deploy.md#从-sqlite-离线导入)迁移。 |
| 注册与支付 | 普通用户邮箱注册需要 SMTP 验证码，默认还需邀请码。上线前检查发信、注册、分组与价格，禁用模拟支付。 |
| 访问边界 | `/health` 和 `GET /api/setup/status` 公开。`POST /api/setup` 仅在待初始化时接受本次启动的安装码。内部 `BITAPI_API_KEY` 跳过用户计费和限流，请只向应用发放用户密钥。 |

[部署指南](docs/deploy.md) · [运维手册](docs/operations.md) · [Compose](docker-compose.yml) · [systemd](deploy/bit-api.service) · [nginx](deploy/nginx.conf.example)

## 开发与测试

网关入口在 [src/lib.rs](src/lib.rs)，模型转发见 [gateway.rs](src/gateway.rs)。控制台复用 [Vue 组件](static/ui/shared.js)和[主题变量](static/ui/theme.css)。下游站点可通过 [Edition](src/edition.rs) 注册登录、支付和渠道扩展，再调用 `bit_api::serve`。

使用稳定版 Rust、Node.js 24 和 Bun 执行与 [CI](.github/workflows/assurance.yml) 相同的检查。测试使用临时数据库和模拟服务。

```bash
cargo fmt --all -- --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
cargo build --locked
node --test tests/*.cjs
```

[检查清单](gates.txt) · [集成测试](tests/rust_gateway.rs) · [广场筛选验证](tests/support/plaza.cjs) · [端到端验证](tests/server_e2e.cjs) · [历史事件](docs/incidents/) · [MIT 许可证](LICENSE)

提交问题时，请附上复现步骤和已脱敏的请求号，移除密钥、Cookie、授权回调和个人信息。
