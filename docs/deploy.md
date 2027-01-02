# 部署 bit-api

> **已有站点请先阅读[升级与恢复](#升级与恢复)。** 首次升级会吊销全部旧用户 API 密钥。

Rust 进程通过 Axum 提供控制台、管理后台与 API。主库支持 PostgreSQL 16 及以上版本，也保留 SQLite。账号调度、限流和后台任务仍由单个服务进程负责。下表列出默认 SQLite 配置。

| 运行方式 | 默认访问地址 | 数据库 | 初始管理员 |
| --- | --- | --- | --- |
| [Compose](../docker-compose.yml) | `http://127.0.0.1:8080` | 宿主机 `./data/bitapi.db` | 自动创建 |
| [systemd](../deploy/bit-api.service) 样板 | `http://127.0.0.1:8080` | `/opt/bit-api/data/bitapi.db` | 默认网页向导，环境文件可指定自动创建 |
| 二进制 | `http://127.0.0.1:8181` | `data/bitapi-rust.db` | 默认网页向导 |

## 流式停服与离线计量

将[充值、兑换与订单管理](operations.md#充值兑换与订单管理)和操作日志接口与 `portal.html`、`portal-app.js`、`static/ui/shared.js`、`static/portal-pages.js`、`static/portal-console.css` 同步发布。账本和历史订单继续使用原记录。保留支付渠道配置的通知与返回地址，浏览器回跳进入订单管理。旧 `#/wallet` 进入充值，充值关闭时进入全部订单。带订单号的旧订单链接保留查询条件，带请求号的结算链接进入调用日志。旧 `#/billing` 和 `#/subscriptions?tab=billing` 进入订阅套餐。

批量测试的模型预览和执行接口须与号池页面、`static/portal-console.css`、`static/portal-shared.js` 同步更新。升级后可打开测试预览核对模型与可测账号数，取消即可避免实际消耗。

同步发布 `portal.html`、`static/portal-admin.js`、`static/portal-pages.js`、`static/portal-pool.js` 和 `static/ui/logs.js`。先摘流再停服。收到正常停服信号后，进程等待网关收完在途请求，包括客户端已断开但仍在等待用量的流。Compose 和 systemd 样板预留 13 分钟，按默认渠道超时 660 秒留出结算余量。较长渠道或多次故障转移须按最长处理时间再调高 `stop_grace_period` 或 `TimeoutStopSec`。升级时核对已有反代的 `proxy_read_timeout`，样板为 720 秒。

SQLite 和 PostgreSQL 部署都只运行一个服务进程，独占两份计量文件。常规文件默认是 `<BITAPI_DB>.meter.sqlite3`，应急文件默认是 `<BITAPI_DB>.meter-rescue.sqlite3`。可分别用 `BITAPI_METER_DIR`、`BITAPI_METER_RESCUE_DIR` 指向预先挂载的可写绝对目录。两个路径独立取默认值，改目录后文件名仍沿用 `BITAPI_DB` 的文件名和对应后缀。

**同盘默认值不能抵御整盘故障。** 生产环境将主库、常规计量库、应急计量库放到独立持久卷，核对卷归属、挂载和可用空间。容器需要挂载可写目录，systemd 在 `ReadWritePaths` 中明确允许。计量含请求标识、用户编号、客户端地址和冻结费用，不存提示词、回答正文或密钥。仅允许服务账号访问文件及其 WAL、SHM。SQLite 主库与计量库启用 FULL 同步写，PostgreSQL 业务连接启用同步提交。

PostgreSQL 建连、握手与初始化合计等待 5 秒，普通业务单次数据库操作或读取下一行最多等待 35 秒。超时后丢弃会话，写入结果不明时按原凭据核对。在线索引沿用单条 30 分钟预算，离线导入和旧报表回填保留各自的超时设置。

转发需计量的请求前，业务端先在主库新建预占的事务中，按实际结算路径试写 `held → pending`。成功后只回退试写，保留真实预占。试写失败则回滚本次预占，依次检查常规计量卷、应急计量卷和已启用的远程计量仓。每处都在同一事务内插入并清理试写记录，提交后不留探针。任一处成功即可重新申请预占，主库仍须能建立真实预占。全部失败则在转发前返回 HTTP 503 和 `meter_unavailable`。准备耗时较长或重试上游时会再次检查。检查通过后，实际写入前仍可能发生故障。

常规计量写入失败会暂停新调用，并尝试将已经发生的计量写入应急文件和主库。后台每 5 秒检查积压，正常停服在排空请求后再执行一次恢复。若主库、本地计量卷和已启用的远程计量仓均未保存最终凭据，强制退出可能丢失实耗。先恢复存储并核对积压，再停服。

原生 Responses 沿用这两个计量文件，启动时自动建立 `meter_progress` 表，无需额外开关。升级前排空在途请求，确保两个计量卷都可写并跨重启保留。若出现 `Responses meter checkpoint unavailable`，核查计量卷空间、写锁和主库写入延迟。重启后先查「计量缺失」队列（`/portal#/ops?tab=funds&queue=missing`）。仅有分段记录时须核对最终凭据，未保存的最新用量可能丢失。

启动合并两份计量，按预占和凭据去重。文件错配或同笔用量冲突时停止自动交接，保留记录并核对原卷。已标记计量的中断请求若找不到凭据，保留原预占，在「计量缺失」队列核对。只有不含计量标识的旧版在途记录沿用原释放规则。

可选的 `BITAPI_STORED_CHAT_CHANNELS` 使用逗号分隔的精确渠道名，留空关闭。仅为自有、可信、能按元数据精确查询存储记录的 HTTPS Chat 渠道启用。确认服务密钥具有查询权限、客户允许存储，并接受强退后按上游完成记录结算。上游完成无法证明下游已收齐响应。该配置不改变 `store`，不能给旧请求补建关联。详见[渠道接口](adapters.md#已存储的-chat-查回)。

启动时先合并本地凭据，后台每分钟选取至多 12 笔到期记录，逐笔发起只读查询，单次限 8 秒和 4 MiB。未成功时分别间隔至少 1、5、30、120 分钟再查，总计最多 5 次自动尝试。重启沿用已保存的重试进度。仍有缺失时从[运营资金页](operations.md)核对。

迁移、回退和备份前先摘流并核对待结记录。主库备份不含两份计量文件，停服后应连同隐私库、两份计量文件及其 WAL 一起保全，在隔离环境验证恢复。不得替换空卷、删除计量文件或在仍有积压时降级。

### 可选远程计量仓

远程计量仓保存业务端加密的最终计量凭据和已确认缺失的随机标识，不保存提示词、回答正文或原生 Responses 分段进度。密文中的结算快照可能包含 IP、用户代理、账号和请求标识，请按计费数据管理访问与备份。保留原有的两个本地计量卷。两卷均拒写或本地写入超过 25 毫秒时，业务端尝试写入远端。本地持久化先成功即可继续入账。此功能独立于上游 Chat 存储授权。

1. 在受保护的终端用 Python 生成两份独立的随机值。第一行生成两端共享的 `BITAPI_METER_REMOTE_TOKEN`（32 至 256 个 ASCII 字母、数字或 `._~-`）。第二行生成仅业务端持有的 `BITAPI_METER_REMOTE_KEY`（Fernet 密钥，32 字节，URL 安全的 Base64 编码，保留末尾 `=`）。

   ```sh
   python -c "import secrets; print(secrets.token_urlsafe(32))"
   python -c "import base64, secrets; print(base64.urlsafe_b64encode(secrets.token_bytes(32)).decode('ascii'))"
   ```

2. 在独立主机的独立磁盘准备服务账号可写的目录。为计量仓单独设置 `BITAPI_METER_REMOTE_TOKEN` 和 `BITAPI_METER_STORE_DB`。后者必须是专用 SQLite 文件的绝对路径，例如 `/mnt/bit-api-store/meters.sqlite3`，不可复用业务库。首次建仓时单独执行一次 `bit-api --init-meter-store`。日常只运行同一发行版的 `bit-api --meter-store`，每仓一个进程。缺少原库或库未初始化时启动会失败，请恢复挂载，切勿在启动脚本里自动建仓。计量仓启用 WAL，`BITAPI_METER_STORE_BIND` 默认 `127.0.0.1:8421`，只允许回环地址。不要向计量仓提供业务端密钥或整份环境文件。
3. 在计量仓主机通过 HTTPS 反代仅开放 `/v1/meters/` 前缀，只允许业务主机访问。不要对外开放原生监听端口。保留路径、查询参数、`Authorization`、`If-Match` 和响应 `ETag`、`X-Bitapi-Meter`，允许 GET、PUT、POST、DELETE。允许最大 2 MiB 的请求体，禁用缓存和请求体缓冲。禁止记录授权头和请求体。
   先升级计量仓，再升级网关。代理须保留完整查询串。试写与正式上传共用鉴权和对象路径，试写请求为 `PUT /v1/meters/{journal}/{nonce}?probe=1`，使用随机编号和 4096 个零字节。仓库提交后返回 204 和唯一的 `X-Bitapi-Meter: writable`。旧仓拒绝带查询串的试写。检查通过仍需保证代理接受完整凭据的大小。空请求体的鉴权 `POST /v1/meters/{journal}/{nonce}` 用于确认指定凭据缺失，成功返回 204 和 `X-Bitapi-Meter: absent`，并阻止该编号的迟到写入。请勿将缺失确认用于探测可写性。
4. 为业务进程设置 `BITAPI_METER_REMOTE_URL` 和第一步的两项凭据。URL 仅填写 HTTPS 根地址，例如 `https://meters.example.com`，不带用户信息、路径、查询或片段。仅回环 IP 允许 HTTP。三项均为空时默认关闭，缺项或格式错误会导致启动失败。

启动后及每 5 秒，业务端在后台调度核验，按原预占和凭据去重，主库可靠接收后才删除对应远端记录。远端暂时不可用不会阻塞登录。若所有存储同时拒写，进程存活期间会重试上传尚在内存的最终凭据。此时不要强停进程，先恢复至少一处存储，再核对积压。按[资金核对](operations.md#资金核对)检查核验状态。保全计量仓数据库及 WAL，单独备份业务端密钥。尚有积压时保留原仓、令牌和密钥，切勿自行替换。误接空仓可能使原记录被判为缺失，丢失原密钥会使已有密文无法解读。

## 使用 PostgreSQL

专用集群按[数据库存储配置](../deploy/postgres/README.md)核对检查点、临时文件和可选的文件日志轮转。为网关配置[集群 WAL 保护](operations.md#存储容量与清理)，从管理员「服务器资源」核对有读数。共享集群先确认其他应用的峰值和复制需求。

指定 `BITAPI_DB_DRIVER=postgres` 和 `BITAPI_POSTGRES_URL`。连接配置应由运行环境注入，使用明确的库名和回环 IP 或 Unix 套接字，例如 `host=/run/postgresql dbname=bitapi user=bitapi`。驱动仅直连本机。远程集群需经本机已认证的加密代理。容器内的 `127.0.0.1` 指向容器本身，可挂载 PostgreSQL 套接字。应用账号需有专用库的建 schema 权限。驱动配置冲突或连接失败时启动会终止。

空站点初次启动会创建 `bitapi` 和 `bitapi_privacy` 两个架构。`BITAPI_DB` 继续作为密钥、插件和其他本地文件的路径基准，保留持久化卷。既有站点保留原路径和密钥，设置 `BITAPI_REQUIRE_EXISTING_DB=1`，防止误连空库。未配置 PostgreSQL 时仍沿用 SQLite。

### 在线准备查询索引

升级已有 PostgreSQL 站点时，先用新版本二进制和原站点的 PostgreSQL 环境执行 `bit-api --prepare-postgres-indexes`。原服务继续处理请求。命令不监听端口，不启动其他业务任务，不初始化空库。等它成功退出后再切换单实例，避免建索引与启动时的触发器更新争锁。

命令使用单独的连接，逐条执行 [CREATE INDEX CONCURRENTLY](https://www.postgresql.org/docs/16/sql-createindex.html#SQL-CREATEINDEX-CONCURRENTLY)，跳过可用索引，对同表同名的无效非唯一查询索引执行 `REINDEX INDEX CONCURRENTLY` 并复查。在线建索引允许业务继续写入，但仍会消耗 CPU 和磁盘带宽。单次只建一个索引，关闭该连接的并行维护工作进程。在支持的平台上，建索引时每 5 秒[检查客户端断连](https://www.postgresql.org/docs/16/runtime-config-connection.html#GUC-CLIENT-CONNECTION-CHECK-INTERVAL)，以便进程退出后尽早停止扫描。

并发任务冲突、缺少汇总表或建索引失败时返回非零，保留已完成的索引。核对报错、磁盘空间和长事务后重试。反复中断重建时还要检查 PostgreSQL 可能留下的 [`_ccnew`、`_ccold` 对象](https://www.postgresql.org/docs/16/sql-reindex.html)，程序不自动删除这些对象。

未预建时，HTTP 服务启动不等待这批索引。后台用相同流程检查一次，失败写入日志，可另行执行上述命令。索引补齐前部分查询会变慢。若旧库连 `usage_daily` 和 `usage_totals` 都未建立，仍须安排首次汇总回填的维护窗口。先在隔离库演练耗时并预留索引、汇总表和 WAL 空间。

首次升级流水汇总也需要维护窗口。启动事务从 `credit_ledger` 回填 `ledger_daily` 和 `ledger_global`，并创建 `ledger_revisions` 及相应触发器。PostgreSQL 在此期间阻止流水并发写入。上述在线索引命令不预建这些表。离线导入核验原表后重新生成汇总。切换前在隔离库核对用户和全站的流水笔数、净额、正向金额与钱包、看板结果，并验证重启可正常读取已有汇总。

首次生成 `quota_daily` 须安排维护窗口。即使已有 `usage_daily`，启动事务也要扫描一次 `usage_logs`，期间 PostgreSQL 阻止该表写入。在线预建索引不会执行这步。预留汇总表、临时文件和数据库日志空间，先在隔离库验证回填耗时、日周月用量及再次启动。离线导入从原始调用重建汇总，不重算已结算费用。

### 从 SQLite 离线导入

1. 先隔离演练。正式切换需要停写并确认源库、目标库和可恢复的副本。使用同一版本和发行版的二进制及一致性快照，确保目标库没有 `bitapi` schema。不要提前启动空站点。
2. 在注入上述 PostgreSQL 配置的环境执行 `bit-api --import-sqlite /absolute/path/bitapi.db`。该命令只读源文件，不启动 HTTP、上游或支付任务。按原值复制业务表，逐列回读比对，恢复主键序列并从原始日志重建报表。表集合或字段不兼容、约束冲突或回读不一致会中止事务。预留建索引、WAL 和回读时间。
3. 停服后执行 `bit-api --import-privacy-sqlite /absolute/path/bitapi.db.privacy.sqlite3`。该命令要求主库已就绪和版本 3 的隐私快照，逐字段确认后提交，拒绝覆盖已有的 `bitapi_privacy`。主库已在 PostgreSQL、隐私库仍为 SQLite 的站点只需这一步。旧文件存在或要求使用既有站点时，缺少隐私架构会中止启动。
4. 使用原密钥、当前隐私库和已导入的主库启动单实例。开放流量前核对管理员登录、密钥、订单、余额、未结预占和调用统计。尚无新写入时可停进程、撤去 PostgreSQL 配置并恢复原 SQLite 实例。产生新写入后，先核对增量流水和订单，再决定恢复方案。两个主库之间没有双写。

## 首次初始化

初始化管理员无需邮件服务。普通用户的邮箱注册验证、找回密码与邮件通知需要 SMTP。配置项见 [.env.example](../.env.example)。

- 自动模式使用 `AUTO_SETUP=true`，默认邮箱为 `admin@example.com`。`ADMIN_PASSWORD` 可指定 8 至 128 位密码。留空时在首次启动日志查找 `admin password`。妥善保管日志并及时改密。
- 网页向导使用 `AUTO_SETUP=false`。访问 `/setup` 并输入本次启动打印的 `setup code`。只在初始化前有效。已完成初始化的库不会重建管理员或重置密码。
- 服务从进程环境读取变量。三个初始化参数也支持优先级更高的 `BITAPI_` 前缀。设置 `BITAPI_SITE_URL` 为实际站点根地址，并与后台设置保持一致。默认启用 Cookie 的 Secure 标志，HTTP 回环地址 `localhost`、`127.0.0.1` 和 `[::1]` 除外。仅在隔离的非回环 HTTP 测试环境按需设置 `BITAPI_INSECURE_COOKIES=true`，公网请使用 HTTPS。
- 更新后，无有效 `sid` 的旧会话需重新登录。MCP 管理脚本需使用 `BITAPI_ADMIN_KEY`。升级前在 `/portal#/ops?tab=funds&view=pending` 核对待补记录，维护任务会自动重试符合条件的历史计量，详见[运维说明](operations.md)。请同步更新 `portal.html` 和 `static/portal-pages.js`。
- 新库未提供的 `BITAPI_JWT_SECRET`、`BITAPI_API_KEY` 和 `BITAPI_ADMIN_KEY` 会自动生成并写入同级 `<数据库文件名>.secrets.json`。已在环境里指定的密钥需另外保存。恢复已有库时必须使用原密钥。

## Docker Compose

使用支持可选 `env_file` 的 Compose。在仓库根目录操作。Linux 新装时先确保 UID 10001 可以写入挂载目录。已有数据的实例先看[升级与恢复](#升级与恢复)。

```bash
# 首次安装，可选。已有配置时跳过复制。
cp -n .env.example .env
sudo chown 10001:10001 ./data
docker compose config --quiet
docker compose up -d --build --wait
docker compose logs bit-api | grep 'admin password'
```

在 `/portal#/login` 登录。容器内监听 `0.0.0.0:8080`，宿主机映射到回环地址。保留 `./data:/data`、只读根文件系统和可写临时目录。使用自定义数据库时将 `BITAPI_DB` 指向卷内的绝对路径。在容器里使用 MCP 文件池时也要将 `BITAPI_MCP_KEY_GLOB` 指向卷内路径。

[Dockerfile](../Dockerfile) 通过 `Cargo.lock` 构建发行版。镜像仅带二进制、前端资源、插件运行器、Node.js 24 和 Bun。构建上下文排除业务库、插件数据、密钥和本地环境文件。健康检查访问 `GET /health`。

## 直接运行

使用稳定版 Rust 及本机 C/C++ 编译工具。在仓库根目录运行以下命令。

```bash
cargo build --release --locked
./target/release/bit-api
```

Windows PowerShell 运行 `.\target\release\bit-api.exe`。手动运行时将变量导出至进程环境，程序不会自行读取 `.env`。用 `BITAPI_DB` 指定数据库，用 `BITAPI_HOST` 和 `BITAPI_PORT` 修改监听地址。更改地址后同步修改 `BITAPI_SITE_URL`。

原生 GPT 请求默认使用客户端版本 `0.177.4`，可通过 `BITAPI_GPT_CLIENT_VERSION` 统一调整版本头和 User-Agent。上游会话标识由网关生成，账号的自定义请求头不能覆盖 `session_id`。无需新建渠道或迁移数据库。

## systemd

样板使用 systemd 245 及以上的日志命名空间。先安装专用日志配置，确认主机提供 `systemd-journald@.socket`。升级时已有服务需要在下次获准的重启后切换，更新已在运行的命名空间配置也需要重新加载对应日志进程。旧日志仍由原策略管理。

在目标平台构建发行版，将程序放到 `/opt/bit-api/target/release/bit-api`。服务使用系统用户和组 `bitapi`。准备 `/opt/bit-api/data` 并让该用户可写，应用代码和静态资源只需可读。可选的 `/opt/bit-api/.env` 由 systemd 加载，限制文件权限。样板仅允许写入数据目录和独立临时目录。

```bash
sudo install -d -m 0750 -o bitapi -g bitapi /opt/bit-api/data
sudo install -m 0644 deploy/journald@bit-api.conf /etc/systemd/journald@bit-api.conf
sudo install -m 0644 deploy/bit-api.service /etc/systemd/system/bit-api.service
sudo systemctl daemon-reload
sudo systemctl enable --now bit-api.service
sudo journalctl --namespace=+bit-api -u bit-api.service -n 50
```

## 控制台模块与静态资源

将[记账与利润](operations.md#记账与利润)、[功能开关](operations.md#发布与可见范围)的后端与 `portal.html`、`portal-app.js`、完整静态资源一同发布。升级后重新加载设置页再保存，旧页面缺少新增开关会收到 409。核对系统设置的分段菜单、确认框和控制台入口。

升级模型广场和渠道状态时同步发布程序、`portal.html`、`portal-app.js` 与完整 `static` 目录。服务启动时为 `model_status` 补齐可空列 `input_tokens` 和 `cache_read_tokens`，历史样本缺失的读数保持 `NULL`，不补零。广场线路、渠道状态分类与独立探测间隔沿用现有设置存储，无需建表。未配置时按分组名展示线路，渠道状态按供应商自动归类，沿用原检测间隔。PostgreSQL 保存分类时使用共享业务锁和独立的分类事务锁，取锁后校验版本，其他用户的用量结算可并行。登录后核对 `/portal#/plaza` 的公开分组、线路价格和 `/portal#/status` 的历史样本。不要用生产「立即检测」做发布自检。

分模型缓存探测需同步发布服务、`portal-admin.js` 和 `portal-console.css`。沿用现有设置表保存 `plaza_monitor` 配置及 `plaza_monitor_cache_runs` 调度时间，无需迁移历史数据。升级后默认不附加探测。保存设置并重载页面，核对独立间隔、提示词及监测范围。

个人资料升级会给已有 `personal_sessions` 和 `user_preferences` 补充登录方式、活跃时间与余额提醒字段，保留旧会话及登录提醒偏好。个人余额提醒默认关闭。站点的余额提醒开关默认开启，投递前核对 SMTP 与「余额不足提醒」模板。用临时账号和模拟邮箱验证收件地址，勿向真实用户试发。

管理后台沿用现有入口和会话。将同一版本的服务、页面和完整静态目录一起发布，确保 `static/studio/console.css`、`static/theme-init.js` 和所有按需加载脚本都可用。更新后从「调用与用量 → 调用记录 → 模型调用分析」查一项已有模型并回查明细，确认服务返回 `by_model`，再用受限岗位核对查找功能和导航范围。无需另起管理站点或导入其他平台的数据。

服务器资源监控随网关启动，无需新增端口、数据库表或特权挂载。将锁定依赖编译的服务与 `portal.html`、`portal-app.js` 和整个 `static/` 一起更新，包含按需加载的 `static/portal-resources.js` 和 `static/ui/resources.css`。确保 `BITAPI_DB` 所在目录可写且持久保存，升级时保留同目录下的[资源历史文件](operations.md#存储容量与清理)。以管理员身份打开「服务器资源」，切换 5M、1H、24H，核对两轮采样时间及当前工作目录所在卷的可用空间。首次启用持久化后开始积累历史。后续重启时，切到 24H 核对重启前保存的读数。

工作台和调用记录共用 `static/ui/logs.js` 校验最近调用。代理绑定和仪表盘跳转依赖新服务提供的精确编号。更新后检查相邻大编号能否分别跳转到对应记录，并确认在线体验重开对话后可看到最终账单。

IP 管理和操作审计需同步更新服务、`static/portal-admin.js` 与 `static/portal-console.css`，沿用现有表结构。仅在管理员主动发起检测时，出口检查访问 `www.cloudflare.com/cdn-cgi/trace`，质量检测和直连检查还访问 `api.openai.com`、`api.anthropic.com`、`generativelanguage.googleapis.com`、`api.x.ai`。各项使用 HTTPS，单项最多等待 5 秒，不跟随跳转，不发送模型密钥或用户请求内容。直连检查使用网关出口，代理检查使用对应代理。

更新[失败调用日志](operations.md#失败调用)时同步发布服务、日志脚本和样式以及 `static/ui/turn-bill.js`。沿用现有用量表，无需迁移或回填历史记录。反代应保留错误响应的 `X-Request-Id`。在隔离环境中暂停唯一模拟上游，核对 503 记录可查且不占用分组次数。

二进制默认从工作目录读取 `home.html`、`portal.html`、`portal-app.js`、`mcp.html` 和整个 `static/`。自定义资源根目录用 `BITAPI_ASSETS`。前端无需打包，必须和服务一起更新。`node --test tests/assets.cjs` 检查资源引用、Git 跟踪状态和按需加载的模块关系。

日志查询和密钥试调需同时更新服务二进制、`portal.html`、`portal-app.js`、`static/portal-shared.js`、`static/ui/shared.js`、`static/ui/logs.js`、`static/portal-pages.js` 和 `static/portal-admin.js`。旧服务不提供超大 ID 的精确文本。用模拟记录检查个人和管理页面，重查期间及失败后应无法打开旧详情或导出，重试成功后核对 CSV 筛选范围。另一标签页切换账号后，回到原页应重新查询，旧请求不得覆盖结果或触发下载。

共享 Key 的模型选择和试调需要同时更新服务、控制台脚本和样式，沿用已有插件开关和奖励配置。用模拟上游核对所选型号，避免使用生产 Key 试调。

仪表盘的「最近调用」依赖服务提供的 `latest_call_detail`。更新后用模拟调用核对个人和管理入口。该字段无需更改库表。

首页由 [站点脚本](../static/landing.js) 读取公开设置和模型目录，[首页交互](../static/ui/home.js) 将首屏选择与接入示例联动。更新后从 `/` 点选模型图标，核对代码、试调与密钥链接中的型号。关闭公开目录或没有匹配的对话模型时，图标仅作演示。

升级前检查渠道名称是否适合公开。将服务和控制台资源一起发布，核对广场的渠道搜索、多选和重置。在「模型管理」选择分组后，「编辑」应打开当前模型的资料、绑定与授权，「定价」应带入同一型号的分组或全局规则。旧渠道、定价链接分别进入号池和模型管理。更新时同步发布 `portal.html`、`portal-app.js`、`static/portal-shared.js`、`static/portal-admin.js`、`static/portal-pool.js` 和 `static/portal-console.css`。用临时库创建无 Key 渠道，核对列表和卡片中的导入、编辑、开关和同名提示。模型改名、批量删除、授权例外和定价绑定使用现有 `catalog_changes` 表，无需单独迁移。服务需与 `portal.html`、`portal-app.js`、`portal-shared.js`、`portal-pages.js`、`portal-admin.js`、`portal-pool.js` 和 `portal-console.css` 一起发布。新版本立即按明确绑定的账号提供模型，未绑定账号的组将没有可用模型。发布前核对各组的账号范围。无需改写历史白名单或账单，专属倍率使用现有 `settings` 表。回退时须确保目标版本支持相同的账号范围、定价绑定和个人倍率。用 `node --test --test-name-pattern="channel models|model CRUD|model batch deletion|model availability|account groups|linked pricing|official pricing updates" tests/server_e2e.cjs` 在临时库验证改名、批量删除、映射恢复、可见性、持续绑定和历史用量。

「筛选 Key」复用现有号池查询和预览接口，无需迁移。更新控制台资源后，在渠道列表和卡片中各筛选一次，核对结果标签与渠道下拉框一致。

号池登录账号删除与定价批量删除依赖新版服务和预览接口。侧栏样式还需同步发布 `static/ui/console.css` 和 `static/studio/console.css`。更新后检查折叠导航及移动端抽屉。用临时库运行 `node --test --test-name-pattern="pricing batch preview" tests/server_e2e.cjs` 验证批量删除范围和变更记录。

官方价使用现有 `catalog_changes` 与 `model_pricing.price_rules`，无单独迁移。将含初始价目表的服务和 `portal.html`、`static/portal-shared.js`、`static/portal-admin.js`、`static/portal-pages.js`、`static/portal-console.css` 同步上线。用旧版临时库升级，确认未绑定的型号价格不变，绑定的型号在改价后取新价。旧版无法管理官方价绑定。

发布 [Kimi 双档缓存写入价](pricing.md#kimi-k32-flash-缓存写入) 时一并更新 `static/ui/turn-bill.js`。原先跟随本站首版 `kimi-k3.2-flash` 内置官方价的绑定在新请求中采用两档价格。手填单价、已预占请求和历史账单保留原价。无需回填数据库。

[官方定价同步](pricing.md#官方定价)使用现有 `settings` 保存周期和最近结果。单实例启动后每分钟检查是否到期，重启沿用上次时间。默认读取 `raw.githubusercontent.com` 的 LiteLLM 厂商直供价，`xingdu.site/api/v1/model-plaza` 仅作型号核对。可用 `BITAPI_OFFICIAL_LITELLM_URL` 和 `BITAPI_OFFICIAL_XINGDU_URL` 分别指定相同格式的 HTTPS 源，关闭厂商源会停止同步，关闭星渡只停止覆盖对照。图片 Token 规则随服务、价目表与门户脚本一起发布，旧服务不能按图文拆分计费。若 `BITAPI_PRICING_URL` 显式为空，两者默认也关闭。离线使用内置报价和已保存的变更。在临时库运行 `node --test --test-name-pattern="official pricing" tests/server_e2e.cjs`，使用回环模拟源检查并发、异常响应、保留手动编辑、更新绑定及重启。

启动时按需补充 `groups.key_access`、`groups.key_user_ids` 和 `api_keys.route_group_id`。升级无需迁移模型数据。旧 Key 超出渠道清单或上游 ID 不匹配的映射不再参与调度。渠道分组保存在现有 `settings` 表，无需迁移，升级时不改写已有账号。首次保存旧渠道前请核对所选分组。保存将覆盖该渠道普通 Key 的分组和模型选择，分组留空会撤销这些 Key 的分组绑定。用隔离副本确认旧密钥、GPT 新账号待检、模型映射和专属组授权撤销，并核对管理仪表盘各页的渠道消耗合计一致。控制台按 `channel_type` 区分普通渠道和原生 GPT，编辑账号和渠道时依赖服务端的 `model_version` 和 `key_version`，模型资料与改名使用 `details_version` 和 `rename_locked`。渠道可用数及号池全选分别依赖 `pool.available` 和 `ids_only`。管理仪表盘通过 `view=stock` 读取渠道库存，手填模型重试依赖错误码 `provider_models_invalid`。导入 Key 时管理页通过 `expected_import_version` 核对渠道配置。同步更新私有程序与静态资源，在测试实例中确认旧窗口追加 Key 返回 409，新窗口可以正常导入。定时测试的并发保存校验依赖服务端识别 `expected_plan`，升级后用两个窗口确认旧表单保存返回 409。号池整页和分页请求分别使用 `view=dashboard` 和 `view=page`，升级后检查翻页时列表与汇总一致。同步更新 `portal.html`、`static/portal-shared.js`、`static/portal-admin.js` 和 `static/portal-pool.js`，渠道、模型绑定和删除确认采用新的版本摘要，包含跟随渠道的 Key。升级前打开的表单保存或确认时可能返回 409。更新后刷新控制台并重新打开旧编辑窗口。

[Anthropic Messages 和 Gemini](adapters.md#内置对话渠道) 由网关直接转发，服务、号池页面与静态脚本须一起更新。首次升级时，原 Anthropic 插件已启用的渠道保留各自开关，插件未安装、停用、卸载或删除时相关渠道转为下线。已有渠道、账号、映射和历史用量保留。升级后在「号池管理」逐条核对，确认后按渠道上线。后续重启沿用渠道开关。

## 喜鹊插件运行环境

在宿主为 `<BITAPI_DB>.magpie` 配置[插件目录硬配额](../deploy/plugins/README.md)。容器使用宿主绑定目录。应用每两秒核对可写插件的用量，停止超额进程，保留持久资料。安装和运行暂存目录无需恢复。

第三方插件需要 Node.js 24，安装依赖需要 Bun。将 `core/magpie_*.mjs` 放在资源根目录的 `core/` 下，确保服务用户的 `PATH` 包含运行时所在的绝对路径。执行 `node --version`、`bun --version` 检查。基础网关和控制台可以独立运行。

插件数据在 `<数据库文件名>.magpie/`。插件进程与网关共用操作系统用户，可能访问本地文件和网络。仅安装可信来源。具体见[插件说明](plugins.md)。

## nginx

在支持 systemd 日志命名空间的主机上可单独限制本站反代日志。先启用专属接收套接字，再安装日志片段并检查配置。原有日志采集器需按命名空间读取。未安装片段的主机继续沿用原有 Nginx 日志配置。

```bash
sudo install -m 0644 deploy/journald@bit-api.conf /etc/systemd/journald@bit-api-proxy.conf
sudo systemctl add-wants sockets.target systemd-journald@bit-api-proxy.socket
sudo systemctl start systemd-journald@bit-api-proxy.socket
sudo test -S /run/systemd/journal.bit-api-proxy/dev-log &&
  sudo install -D -m 0644 deploy/bit-api-journal.conf /etc/nginx/bit-api.d/bit-api-journal.conf
sudo nginx -t
```

在获准的配置切换后发起站点请求，用 `sudo journalctl --namespace=bit-api-proxy -t bitapi_access -t bitapi_error` 检查收集结果。Nginx 主进程及其他站点的日志仍走宿主配置。

[反代样板](../deploy/nginx.conf.example) 放在 `http` 上下文内，替换域名、证书与端口。保留 WebSocket 升级头、长超时和 `proxy_buffering off`。检查 `/pay/notify/` 路径可由支付平台访问。普通请求体上限默认 12 MiB，个人工单创建和操作接口默认 14 MiB，以容纳五张图片的 Base64 数据。显式设置 `BITAPI_MAX_REQUEST_BYTES` 时两者均用该值。音频转录和图片编辑的 multipart 表单默认 26 MiB，使用 `BITAPI_MAX_AUDIO_BYTES` 调整。反代也需允许对应大小。

服务默认使用直连 IP。仅当源站只能被可信反代访问、反代覆盖来源请求头时启用 `BITAPI_TRUST_PROXY_HEADERS=true`。服务取 `X-Forwarded-For` 最后一跳，未提供时读取 `X-Real-IP`。

## 上线前核对

先核对现有数据库、备份和文件目录用量与[存储预算](operations.md#存储容量与清理)。更新锁定服务、控制台页面和静态资源。SQLite 首次启动补建三个非唯一清理索引，需要预留索引空间，PostgreSQL 沿用在线预建步骤。数据库上限统计业务和隐私数据。若 PostgreSQL 数据卷在网关可见，设置 `BITAPI_POSTGRES_VOLUME` 为该卷上已存在、可读的绝对目录。远程数据库没有对应挂载时留空，须在数据库主机另行监测空间。

Compose 使用 `json-file`，每个容器单档 10 MiB，最多 3 档，新配置随容器重建生效。systemd 模板设置每 30 秒 1,000 条的服务日志限流，实际突发量由 journald 按可用空间调整。网关与可选的反代日志命名空间各自按 256 MiB、保留 1 GiB 空间、单档 16 MiB、最长 14 天轮转，临时日志各限 32 MiB。journald 回收归档，活动文件及轮转间隔可能产生短时超量。发布包、开发构建目录和人工归档不由运行中的服务清理。

会话选号与缓存计费升级需同时发布网关、控制台页面及对应静态资源。无需迁移或重算旧账。在隔离环境构建后运行 `node --test --test-name-pattern="upstream cache affinity" tests/server_e2e.cjs`，用模拟上游核对连续调用、切换账号和计费。上线后可在「调用记录 → 缓存命中率」按发布时间筛选新请求。

调度仍使用单进程，无需新增服务或变更表结构。会话绑定只在当前实例内保存，最多 16,384 条，闲置 1 小时失效，满时淘汰最久未续期的记录。每个账号最多排队 3 个请求，实例总计最多 128 个，单次等待上限 3 秒。重启会清空绑定、队列和注入账号的冷却。库存账号的 429 冷却保存在原有上游限流字段中，重启后仍生效。

使用喜鹊插件时，同步更新 `core/magpie_worker.mjs`。插件进程只转交限流相关响应头，未提供有效时间时网关使用默认冷却时长。

发布[切号缓存补贴](pricing.md#切号缓存补贴)时同步更新服务与控制台资源。已有额度和当日已用金额保持不变，新站默认暂停。未配置利润保护的站点自动采用最低保留利润率 15%、最大毛利补贴比例 30%。升级前的待结算请求缺少成本确认信息，恢复时不发补贴。请核实号池中接单账号的计费倍率，原先默认的 1 倍需显式保存后才参与补贴。无需建表或回填历史账单。

1. 检查 `/health` 和 `/api/setup/status`，登录后确认管理员、用户组、充值与邮件开关。禁止在对外实例启用 `mock` 支付。
2. 确认模型的发布范围、分组计费策略、默认渠道和端点。使用隔离的模拟上游检查流式输出、请求号和账本。
3. 核对插件运行环境、密钥文件权限和备份目录。匿名入口与访问控制见[运维手册](operations.md)。

## 升级与恢复

升级前备份并验证主库。SQLite 和 PostgreSQL 启动时自动创建手工账表 `book_entries`、平台费率表 `book_rates` 及用户加额关联表 `book_credits`。后者按 `credit_ledger.id` 关联本次升级后从用户管理发放的额度。保留既有手工销售和订单，不把旧调账补录为充值或赠送，不改写历史余额。

导入旧版 SQLite 主库时，允许三张表均缺失或仅缺 `book_credits`。其他缺表组合会拒绝导入。用隔离副本核对历史账目和余额，确认用户管理与记账明细的流水编号一致。

登录条款管理页从管理员接口读取版本及可选模板。升级时同步更新服务程序和 `static/portal-admin.js`。无需迁移数据库，升级不会自动发布协议。

**升级前请通知所有用户，安排维护窗口并完成备份。** 首次升级会将 `api_keys` 中所有旧密钥（含团队和停用密钥）一次性设为 `revoked`，清除原密钥明文，保留记录、用量及账务。后续重启不会吊销新建密钥。切换发生在实例配置校验完成、服务开始接收请求之前。旧数据通过 `--import-sqlite` 导入 PostgreSQL 时，切换在目标库导入事务中完成。切换提交后，即使监听端口或健康检查失败，也不会自动恢复旧密钥。

原 `assigned` 组转为 `exclusive`，不自动授权用户。原公开组和专属组保留原可见范围。旧时长分组停止上架销售，独立订阅照常生效。

升级后，管理员先在「分组管理」核对模型和计费，启用公开组或向指定用户授权专属组。用户须自行重建密钥并更新客户端。个人密钥必须选择一个分组，团队密钥请先核对团队付款人的分组权限。

- [提示词审计](operations.md#留存清理和审批)需同步更新服务和控制台。升级后，已开启的审计及旧版加密队列中的有效任务都使用本地规则。旧节点配置原样保留，不再启用或回显。
- 原有分类动作、分组和审计模式不变。「破甲与越狱」沿用原「越狱」（`jailbreak`）设置，启用同步阻止的分组请核对扩展后的匹配范围。旧策略缺少的「网络安全风险」（`cyber_abuse`）默认设为标记。更早的九类策略还会将新增的「敏感凭据」（`credential`）设为标记。
- 历史审计事件按原到期时间清理，详情不返回原文。新增异步任务的待审文本只放在进程内存中，停服前可先摘流，等队列及在途审计完成。按可用内存核对 `BITAPI_GUARD_QUEUE_MAX_BYTES`，默认 256 MiB。

- 已有 PostgreSQL 库按[在线准备查询索引](#在线准备查询索引)处理[报表索引](../src/report_indexes.sql)、用量来源索引和 GPT 影子账号索引。SQLite、新库初始化和离线导入仍在事务中创建全部索引。汇总表、唯一性约束和触发器保持事务一致，保留原始日志、订单、余额和已结算金额。

- 新库由 [schema.sql](../src/schema.sql) 创建。已有库通过必要的表和列检查后，若缺少 `channels.param_override`，首次启动自动增加此可空文本列。原有渠道默认无参数覆盖。其它不兼容的旧表结构仍需单独迁移。启动后会处理在途预占、到期、续订、查单和监测任务。不要把未验证的实例直接指向业务库。
- 使用 SQLite 时，升级前通过一致性备份保存主库。另行保存密钥文件、环境配置、同级 `.privacy.sqlite3`、`.magpie/` 和外部媒体数据。自动备份只覆盖主库。WAL 模式下只复制运行中的主文件可能丢失提交。
- 在隔离环境恢复副本，阻断外部支付、通知和上游调用。比较用户、密钥、订单、余额流水、用量记录与未结预占，核对管理员登录和订阅。旧版进程内脚本需要改成受支持的插件。网页专用生图和部分上游协议选项仍有差异。
- 恢复时停止目标实例，成套还原已验证的数据、密钥、程序与静态资源。使用原库对应的密钥启动，复查 `/health`、登录和账单，再恢复流量。
