<h1 align="center">bit-api</h1>

<p align="center"><strong>自托管 AI 网关与团队控制台</strong><br>
在一个地址接入多家模型服务，为每个应用分配密钥，按请求追踪用量与费用。</p>

<p align="center">
  <a href="https://github.com/kingenbomb/bitapi/actions/workflows/assurance.yml"><img src="https://github.com/kingenbomb/bitapi/actions/workflows/assurance.yml/badge.svg?branch=master" alt="master 持续集成"></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-MIT-2563eb" alt="MIT License"></a>
</p>

<p align="center">
  <a href="#快速开始">快速开始</a> ·
  <a href="#接入第一个模型">接入模型</a> ·
  <a href="#发送第一条请求">调用示例</a> ·
  <a href="#接口速查">接口速查</a> ·
  <a href="#按请求核对费用">排查与对账</a> ·
  <a href="#生产部署">生产部署</a> ·
  <a href="#参与开发">参与开发</a>
</p>

![Chat Completions、Responses 和 Messages 请求经 bit-api 路由到具备相应能力的上游渠道](docs/images/gateway.svg)

应用只需记住一个模型名，例如 `chat-fast`。管理员可以把它映射到不同渠道的实际型号，按分组开放访问，再按优先级和权重分配流量。更换上游账号或调整分流比例时，客户端沿用原来的配置。

**已经有站点账号？** 直接从[创建用户密钥并发送请求](#发送第一条请求)开始。自建站点需要一个可用的上游账号或 API Key。

## 你可以用它做什么

| 场景 | 工作方式 |
| --- | --- |
| **为应用选路** | 网关先核对密钥权限、模型能力和渠道状态，再选择账号。上游尚未输出时可按失败类型切换，流式回答开始后不会拼接另一份回答。 |
| **让团队共用模型** | 按项目签发密钥，限制可用模型、额度、有效期和来源 IP。团队负责人可分配成员额度和订阅席位。 |
| **比较价格与质量** | 在模型广场切换公开分组，比较分时价、长上下文阶梯价和缓存单价。在渠道状态查看延迟、可用率和探测缓存命中率。 |
| **核对每笔支出** | 用响应头中的请求 ID 找到调用记录，查看当时报价、用量来源和结算结果。管理员还可追踪上游切换、订单收款与采购成本。 |

## 快速开始

> [!WARNING]
> **升级已有站点前请先备份。** 旧库首次迁移到分组密钥时，会一次性吊销全部旧用户密钥，包括团队和停用密钥。旧时长分组停止上架销售。请安排维护窗口，通知用户重建密钥并更新客户端。已完成迁移的库不会重复吊销。详见[升级与恢复](docs/deploy.md#升级与恢复)。

### Docker Compose

以下命令适用于首次安装的 Linux 主机。镜像包含网关、控制台和插件运行环境，默认使用 SQLite。创建管理员无需邮件服务。

```bash
git clone https://github.com/kingenbomb/bitapi.git
cd bitapi
sudo chown 10001:10001 ./data
docker compose up -d --build --wait
curl -fsS http://127.0.0.1:8080/health
docker compose logs bit-api | grep 'admin password'
```

打开[本机控制台](http://127.0.0.1:8080/portal#/login)，使用 `admin@example.com` 和首次启动日志中的随机密码登录，随后修改密码。Compose 仅监听主机回环地址，数据保存在 `./data`。

<details>
<summary>自定义管理员或改用网页初始化</summary>

首次启动前可将 [`.env.example`](.env.example) 复制为 `.env`，设置 `ADMIN_EMAIL` 和 8 至 128 位的 `ADMIN_PASSWORD`。仅在自动创建管理员且没有指定密码时，日志才会打印随机密码。请限制日志访问。

设置 `AUTO_SETUP=false` 后，使用本次启动日志中的 `setup code` 打开[网页向导](http://127.0.0.1:8080/setup)。重启服务或修改初始化参数都不会重置已有账号。详见[首次初始化](docs/deploy.md#首次初始化)。

</details>

<details>
<summary>从源码启动（Rust stable，默认端口 8181）</summary>

安装 Rust stable 和本机 C/C++ 工具链，克隆仓库后在项目根目录运行以下命令。

```bash
cargo run --release --locked --bin bit-api
```

打开[初始化向导](http://127.0.0.1:8181/setup)，输入终端打印的 `setup code`，创建管理员后进入[控制台](http://127.0.0.1:8181/portal)。默认数据库是 `data/bitapi-rust.db`。

Axum 直接提供 Vue 和 Naive UI 页面，前端无需单独构建。程序读取进程环境变量，启动时不会自动加载 `.env`。运行商城插件时另需 [Node.js 24 和 Bun](docs/deploy.md#喜鹊插件运行环境)。

</details>

## 接入第一个模型

下面以兼容 OpenAI 的对话渠道为例。假设供应商提供的型号是 `vendor/fast-v2`，希望应用通过 `chat-fast` 调用它。**上游 Key 只填在管理后台，应用使用站点签发的用户密钥。**

| 步骤 | 管理后台入口 | 要完成的配置 |
| --- | --- | --- |
| 1. 选分组 | 模型部署 → 分组管理 | 选择一个启用的分组。新库默认组公开且免费。若准备收费，先确认计费策略和倍率。 |
| 2. 接渠道 | 模型部署 → 号池管理 → 接入上游渠道 | 填写供应商的公网 HTTPS 地址和 API Key。从拉取的列表选择真实型号，或手动输入。 |
| 3. 设映射 | 同一接入表单 | 在「对外模型」填 `chat-fast`，选定价格来源，勾选第 1 步的用户分组，点击「保存接入」。分组留空时用户无法使用。 |
| 4. 核对上架 | 模型与商品 → 模型与价格 | 切到目标分组，确认模型已上架且定价有效。回到号池管理，确认渠道已上线、Key 已开启调度。 |

免费组也需要有效定价。免费策略下会记录用量和计量费用，用户钱包不会因此扣款。渠道测试和定时探测会向上游发请求，可能产生费用。

<details>
<summary>同一个模型接入多家供应商，或在广场展示多档价格</summary>

- **切换供应商**　把另一家供应商的实际型号也映射到 `chat-fast`，开放给同一分组。优先级高的渠道先选，同档按权重分流。见[优先级与故障转移](docs/adapters.md#优先级与故障转移)。
- **增加上游 Key**　在已有渠道点「导入 Key」。新 Key 继承渠道的分组和模型，可再缩小范围。重新保存渠道配置会覆盖该渠道普通 Key 的独立分组和模型选择。
- **展示不同价格**　在「分组管理 → 编辑分组 → 基本信息」给多个公开组填写相同的「广场线路」。留空时使用分组名。用户可在同一线路下比较价格，实际请求仍使用密钥绑定的分组。
- **安装供应商插件**　从[插件商城](docs/plugins.md)连接供应商。安装检查期间就可能执行第三方代码，请先审查来源、版本和依赖。

</details>

## 发送第一条请求

在「工作空间 → API 密钥 → 创建密钥」选择刚才的公开组或已获授权的专属组。下例使用 Bash 和 Compose 的本机端口。源码启动请改为 `8181`，连接已有站点请填写实际根地址。

**先查询这把密钥能用的模型。** 在提示符后粘贴用户密钥，输入时不会回显。

```bash
BITAPI_BASE_URL='http://127.0.0.1:8080'
read -r -s -p '用户密钥: ' BITAPI_KEY
echo
curl --fail-with-body "$BITAPI_BASE_URL/v1/models" \
  -H "Authorization: Bearer $BITAPI_KEY"
```

**再发起流式对话。** 在同一个终端运行。若没有使用上面的映射，请把 `chat-fast` 换成上一步 `data[].id` 中支持对话的模型 ID。

```bash
curl --fail-with-body --include --no-buffer "$BITAPI_BASE_URL/v1/chat/completions" \
  -H "Authorization: Bearer $BITAPI_KEY" \
  -H 'Content-Type: application/json' \
  -d '{
    "model": "chat-fast",
    "stream": true,
    "messages": [{"role": "user", "content": "Reply with the word hello."}]
  }'
```

成功时，响应头里有 `X-Request-Id`，随后能看到 `data:` 事件和逐步返回的回答。保留请求 ID，便可[核对这一笔费用](#按请求核对费用)。测试结束后运行 `unset BITAPI_KEY` 清除当前终端变量。

<details>
<summary>把已有客户端接到 bit-api</summary>

| 客户端 | Base URL 示例 | 请求头 |
| --- | --- | --- |
| OpenAI 兼容 | `http://127.0.0.1:8080/v1` | `Authorization: Bearer <用户密钥>` |
| Anthropic 兼容 | `http://127.0.0.1:8080` | `x-api-key: <用户密钥>` 和 `anthropic-version: 2023-06-01` |

把客户端的模型名设为上述对外 ID。若客户端自动附加 `/v1`，只填写站点根地址，避免路径中出现两次 `/v1`。

</details>

## 接口速查

模型列表使用 `GET`。其余路径可用 `POST`，具体能力取决于模型和上游协议。

| 用途 | 路径 | 注意事项 |
| --- | --- | --- |
| 可用模型 | `/v1/models` | 返回当前密钥可用的对外 ID。 |
| 对话 | `/v1/chat/completions` | 支持 SSE，图片输入与工具调用需上游支持。 |
| Responses | `/v1/responses`、`/v1/responses/compact` | 前者也支持 WebSocket。原生工具只路由到能保留其语义的渠道。 |
| Anthropic Messages | `/v1/messages`、`/v1/messages/count_tokens` | 支持消息、图片和工具块。Token 计数为本地估算。 |
| 向量 | `/v1/embeddings` | 选择支持向量的模型。 |
| 图片与视频 | `/v1/images/generations`、`/v1/images/edits`、`/v1/videos/generations` | 图片编辑使用 multipart 上传参考图和可选蒙版。 |
| 语音 | `/v1/audio/speech`、`/v1/audio/transcriptions` | 转录使用 multipart 上传音频。 |

## 按请求核对费用

1. **查请求。** 在「工作空间 → 调用日志 → 密钥与请求 ID」粘贴完整的 `X-Request-Id`。默认查询今天，跨天时先调整时间范围。
2. **查路径。** 管理员在「调用与用量 → 调用记录 → 调用日志」查询同一编号。若不同用户使用了相同编号，再按用户筛选。展开详情可核对实际渠道和切换记录。
3. **查扣款。** 在个人调用详情中核对当时报价、用量来源、结束原因和「余额流水」。免费组、配额或订阅可能已覆盖费用。管理员可点「查看调用结算」核对预占、释放和实扣。

<details>
<summary>查询与导出参数</summary>

个人使用 `GET /api/usage?request_id=REQ`，管理员使用 `GET /api/admin/usage?request_id=REQ`，后者可追加 `user_id`。两者均需要相应的控制台身份。将 `REQ` 换成请求 ID。

`/api/usage/export.csv` 和 `/api/admin/usage/export.csv` 沿用对应查询的筛选条件，不带分页参数，单次最多 10,000 条。`end_reason=failed` 筛选未正常结束的请求，`end_reason=rejected` 只查预占前被拒绝的请求。详见[失败调用](docs/operations.md#失败调用)。

</details>

### 常见问题

- **广场有模型，密钥查不到？** 广场按公开分组展示。用同一把密钥查询模型列表，逐项检查[分组授权](docs/operations.md#分组管理与密钥)、密钥范围、模型定价和上游调度状态。
- **HTTP 200，为什么日志显示失败？** 流开始后仍可能收到错误事件或提前断开。检查流中的错误和最终状态，再按请求 ID 核对[调用记录](docs/operations.md#失败调用)。
- **渠道状态的缓存命中率为什么和我的调用不同？** 卡片只统计该渠道、该模型近 90 分钟有有效读数的成功探测，用累计缓存读取 Token 除以累计总输入 Token。个人请求和网关响应缓存均不计入。[查看统计口径](docs/operations.md#模型广场监测)。

## 生产部署

- **网络**　设置 `BITAPI_SITE_URL`，启用 HTTPS，反向代理关闭 SSE 缓冲并保留请求 ID。默认渠道超时为 660 秒，长请求需一并核对反代超时和停服等待时间。参考 [nginx](deploy/nginx.conf.example) 和 [systemd](deploy/bit-api.service)。
- **进程与存储**　默认 SQLite，也可使用 [PostgreSQL 16+](docs/deploy.md#使用-postgresql)。两种配置均运行单个服务进程，调度和限流依赖进程内状态。切换到 PostgreSQL 后仍需保留本地持久卷。
- **备份与恢复**　摘流并核对待结记录，停服后保全主库、隐私库、两份计量库及 WAL、密钥、配置和插件。在隔离环境[验证恢复](docs/deploy.md#升级与恢复)后再升级。
- **访问边界**　`/health` 和 `GET /api/setup/status` 公开。`POST /api/setup` 仅在待初始化时接受本次启动的安装码。内部 `BITAPI_API_KEY` 可跳过用户计费和限流，切勿分发给客户端。

[部署指南](docs/deploy.md) · [运维手册](docs/operations.md) · [渠道与协议](docs/adapters.md) · [模型定价](docs/pricing.md) · [支付与订阅](docs/payments.md) · [插件开发](docs/plugins.md)

## 参与开发

服务入口在 [src/lib.rs](src/lib.rs)，请求路由与转发在 [src/gateway.rs](src/gateway.rs)，控制台使用[共享组件](static/ui/shared.js)和[主题变量](static/ui/theme.css)。下游发行版可通过 [Edition](src/edition.rs) 注册登录、支付和渠道扩展。

使用 Rust stable、Node.js 24 和 Bun 1.3.10。在仓库根目录运行与 [CI](.github/workflows/assurance.yml) 对应的检查。测试使用临时数据库和模拟上游。

```bash
cargo fmt --all -- --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
cargo build --locked
node --test tests/*.cjs
```

[提交问题](https://github.com/kingenbomb/bitapi/issues)请附上复现步骤、运行方式、预期行为和实际结果。分享日志前请移除密钥、Cookie、授权回调和个人信息。

[MIT License](LICENSE)
