# 部署

## 首次初始化

新库创建管理员无需 SMTP、邮箱验证码或邀请码。已有用户或已完成初始化的库不会再次创建管理员。升级时保留原有数据库、密钥和环境配置。

| 启动方式 | 管理员登录方式 |
| --- | --- |
| Docker 或设置 `AUTO_SETUP=true` | 使用 `ADMIN_EMAIL`（默认 `admin@example.com`）登录。若未设置 `ADMIN_PASSWORD`，在首次启动日志中搜索 `admin password`。预设密码为 8 至 128 位，日志不展示预设值。 |
| 直接运行或设置 `AUTO_SETUP=false` | 打开 `/setup`，填入当前启动日志中的 `setup code`、邮箱和密码。留空密码时，页面只显示一次生成的密码。完成后安装码失效。 |

实例首次运行会补齐未设置的 `BITAPI_JWT_SECRET`、`BITAPI_API_KEY` 和 `BITAPI_ADMIN_KEY`。生成值写入数据库同级的 `<数据库文件名>.secrets.json`，Linux 文件权限为 `0600`。环境变量优先。请妥善保存该文件，防止日志、`.env` 和密钥文件外泄。首次登录后请修改随机密码。线上站点使用 HTTPS，并将 [`.env.example`](../.env.example) 中的 `BITAPI_SITE_URL` 改为实际站点地址。

## 网关并发与存储

随服务发布 `core/routing.py`、`core/stream_forwarding.py` 和 `core/gateway_writes.py` 及配套网关、号池和计费模块。保持单实例、单 worker。首次启动在账号表补建调度索引 `idx_dispatch_order`，大号池要预留建索引的时间和磁盘空间。既有账单和用量不回填。写入排队只在当前进程内协调，保留 SQLite 原有 WAL 和持久化设置。反代保持流式输出，容量评估须覆盖实际磁盘、长连接和上游延迟。隔离压测入口见 [开发与测试](../README.md#开发与测试)。

## 一、Docker(推荐给第一次部署的人)

```bash
# Linux 的挂载目录需要让容器用户 UID 10001 可写。若目录已有权限可跳过。
sudo setfacl -m u:10001:rwx ./data
docker compose up -d --build --wait
docker compose logs bit-api | grep 'admin password'
```

- 容器里监听 `0.0.0.0:8080`,compose 只把它映射到宿主机 `127.0.0.1:8080`,对外由 nginx 做 TLS(见下)
- Compose 需要支持可选的 `env_file`，可先运行 `docker compose config --quiet` 检查。如需自定义，启动前将 `.env.example` 复制为 `.env` 并填写配置。
- `./data` 挂到容器 `/data`，包含数据库、生成的密钥文件、备份和价目表。数据库定时备份不含密钥文件。
- 镜像构建时把 tiktoken 的编码表拉好了,线上容器不出网也能精确估算 token
- 单 worker 是前提(限流、渠道开关、告警去重都是进程内状态),不要 scale

升级:`git pull && docker compose up -d --build`。库结构变更在启动时自动迁移(`UserDB._migrate`),不用手工跑脚本。

## 二、systemd(裸机)

```bash
useradd --system --home /opt/bit-api bitapi
git clone <repo> /opt/bit-api && cd /opt/bit-api
python3 -m venv .venv && .venv/bin/pip install -r requirements.txt
cp .env.example .env && $EDITOR .env   # 使用网页向导时设置 AUTO_SETUP=false
cp deploy/bit-api.service /etc/systemd/system/
chown -R bitapi:bitapi /opt/bit-api
systemctl enable --now bit-api
journalctl -u bit-api -f
```

单元文件 [`deploy/bit-api.service`](../deploy/bit-api.service) 里几处不是装饰:

- `LimitNOFILE=65536`:默认 1024 会被 fd 撞满把站点打死(每条流式请求两个 fd 起步)
- `Environment=BITAPI_HOST=127.0.0.1`:生产只监听回环,对外靠 nginx
- `ProtectSystem=strict` + `ReadWritePaths=/opt/bit-api`:进程只能写自己的目录

## 三、直接跑(开发)

```bash
pip install -r requirements.txt
BITAPI_HOST=127.0.0.1 python main.py
```

## nginx

样板在 [`deploy/nginx.conf.example`](../deploy/nginx.conf.example)。四处漏了会出具体的事故:`proxy_buffering off`(不然流式变成等完一次吐)、`proxy_read_timeout 600s`(生图与长思考几分钟,默认 60 秒会掐)、`X-Forwarded-For`(限速与密钥 IP 白名单读它,不传全站共享一个桶)、`client_max_body_size`(带图请求几 MB,默认 1m 会 413)。

`/pay/notify/` 必须能从公网打进来;`/admin/*` 号池端点现在认管理密钥也认管理员 JWT,管理台自己就能操作号池,不再需要 nginx 层注入密钥。

应用默认不读取代理头。使用反代时，限制源站只能由可信反代访问，设置
`BITAPI_TRUST_PROXY_HEADERS=1`，并沿用样板覆盖 `X-Forwarded-For` 的配置。
浏览器登录使用 HttpOnly cookie 与 CSRF token；升级后需重新登录。脚本客户端继续使用 Bearer。
请求体默认上限 12 MiB，音频转录为 26 MiB，可用 `BITAPI_MAX_REQUEST_BYTES` /
`BITAPI_MAX_AUDIO_BYTES` 调整；音频与分块上传也受应用层限制。

Compose 使用只读根文件系统、可写 `/data` 和 `/tmp`；产号结果随数据库目录存放。
镜像只携带 `data/pricing_seed.json`。此规则不能清除旧镜像层：若旧镜像已分发，
还需定位并清除旧镜像，作废其中的上游 key。

## 控制台模块与静态资源

将 `core/first_run.py`、`core/preflight.py`、`routers/portal_setup.py`、`routers/web_assets.py`、`core/usage_reports.py`、`core/operations_report.py` 与启动入口、会话防护、门户路由、用户库、`portal.html`、`portal-app.js` 及其脚本和样式一同发布。登录成功后才用到的脚本也须包含在发布包内。后台用户目录使用新版 `include_context` 响应，同一个站点应使用配套版本的前后端。

公开页面和合适大小的静态文本文件支持 gzip。反向代理需保留 `Vary: Accept-Encoding`、`Cache-Control: no-cache` 和 `ETag`，浏览器再次校验相同版本时应收到 304。检查普通请求、压缩请求、范围下载以及流式回答。维持现有单 worker 配置和流式传输设置。

控制台和管理仪表盘需同步发布 `core/price_rules.py`、`core/model_status.py`、`core/proxy_pool.py`、`routers/portal_keys.py`、相关路由及门户资源。启动初始化补充审计字段、`model_pricing.price_rules` 和 `pool_proxy_info`。端点和监测配置复用 `settings`。监测记录保留期扩展到 90 天，旧记录按实际留存展示，不重算历史金额。

使用临时库、模拟充值和模拟上游执行 `python -m pytest tests/test_admin_maas.py tests/test_model_status.py tests/test_admin_nav_routing.py -q`。验证两个仪表盘、端点选择复制、团队密钥隔离、套餐购买、价格可见性和多渠道可用率。浏览器分别以访客和登录用户检查广场、价格试算及监测视图，核对关闭展示后接口也不返回对应内容。

## 模型目录升级

后端和静态资源须来自同一个版本，包含 `core/model_catalog.py`、`portal.html`、`portal-app.js`、`static/portal-*.js`、`static/portal-console.css` 和 `static/landing.js`。控制台页面、入口脚本、主题样式及组件脚本一起更新，保留页面引用的资源版本参数。单 worker 启动时随用户库初始化创建 `catalog_changes` 表及索引，加载各型号最近一次发布配置。旧渠道的型号默认沿用原有上架状态，仍须通过分组授权和价格检查。此过程不修改旧用量、价格快照和已结算金额。

## 团队协作与媒体渠道升级

发布插件目录时同步 `routers/portal_magpie.py`、`core/magpie_packages.py`、`core/magpie_download.py`、`static/model-icons/` 和 `static/plugin-icons/`，保留图标许可文件。查询包信息需要服务端可以访问 `registry.npmjs.org`。管理端只加载站内图标。

插件商城与共享 Key 依赖同一版本的 `routers/portal.py`、`core/share.py`、`core/site_settings.py` 和门户资源。安装标记与奖励规则复用 `settings`，无需手动改表。历史站点已配置的共享 Key 奖励或已启用的环境默认值会自动识别为已安装。仅在商城安装插件不会开启新奖励。管理方式见[插件文档](plugins.md)。

内置反代插件随应用发布。保留单 worker，将 `core/provider_plugins.py`、`core/provider_host.py`、`core/provider_worker.py` 和 `plugins/anthropic_messages.py` 与渠道、后台路由、前端资源一起交付。服务账号需要有权启动同一 Python 解释器的子进程并连接所选上游。无需新增端口或配置 `BITAPI_PLUGINS`。已安装版本与部署版本不匹配时，关联渠道暂停调度，在商城升级并核对后再启用。

### 喜鹊插件运行环境

- 随应用交付 `routers/portal_magpie.py`、`core/magpie.py`、`core/magpie_packages.py`、`core/magpie_download.py`、`core/magpie_worker.mjs`、`core/magpie_accounts.py`、`core/magpie_login.mjs`、`core/magpie_pages.py`、`core/magpie_page.mjs`、`core/magpie_discovery.py`、`core/magpie_github.py`、`core/magpie_extensions.py`、`core/magpie_documents.py`、`core/magpie_extension.mjs` 和商城前端。Dockerfile 从 Node 24 和 Bun 1.3.10 镜像复制运行程序。裸机部署时在服务账号的 PATH 中提供 Node.js 24，安装带生产依赖的包还需要 Bun。基础网关和内置插件可独立运行。
- GitHub 关键词搜索需要出站访问 `api.github.com`。直接读取公开仓库和安装需要 `codeload.github.com` 和 `raw.githubusercontent.com`。服务端核对 GitHub 归档中的提交和清单，运行依赖由 Bun 在仓库外单独安装。管理员添加的目录保存在 `settings.magpie_sources`，可另用 `BITAPI_MAGPIE_MARKETS` 指定逗号分隔的可信 HTTPS JSON 目录。只有受信任的来源才应加入目录。扩展的版本、启用状态、选项和网关开关保存在 `settings.magpie_extensions`。中间件、智能体和工具按需启动 Node 子进程，通过标准输入输出通信。
- 目录和安装需要通过 HTTPS 访问 `raw.githubusercontent.com`、`registry.npmjs.org`。可选国内下载镜像使用 `registry.npmmirror.com` 和 `cdn.npmmirror.com`。主包按 512 KiB 分段，最多并发 4 个请求。不支持分段时顺序下载。服务端复用最近 2 分钟内核对的同一版本信息，最近一个通过完整性校验的主包可在 10 分钟内复用。Bun 在独立临时目录运行 `bun add --ignore-scripts --production`，安装本地已核验的压缩包，运行依赖从 npm 官方源下载。没有 Bun 时只支持无依赖包。主包限制 12 MiB、2048 个条目、40 MiB 文件总量。供应商进程通过标准输入输出通信。安装检查不允许写文件。OAuth 供应商在连接和调用时，仅能写入插件目录中自己的 profile 缓存。禁止创建子进程。第三方代码可以联网，部署时按可信来源配置出站访问。
- 商城连接的账号加密保存于号池，密钥从 `BITAPI_JWT_SECRET` 派生。务必配置独立、稳定的密钥并安全备份，轮换后需重新授权。缓存可能包含插件保存的账号数据。授权过程由单 worker 管理，重启会取消等待。无需新增公网端口，部分插件自行监听临时本机回调端口。反向代理须保留原始 Host 和 `X-Magpie-Login` 请求头，禁止记录授权头、回调或请求体。
- [模型指纹检测](plugins.md#模型指纹检测)启用后运行一个 Node.js 24 进程，只在 `127.0.0.1` 监听随机端口，由网关用进程独立的口令访问。无需开放端口。反向代理须允许 `/api/admin/plugins/magpie/fingerprint/api/events` 输出 SSE，关闭该路径的响应缓冲。管理页面使用沙箱 iframe、ES 模块和可传输流。服务器端保留 `settings.magpie_fingerprint_page` 的安装与启用状态，服务重启时自动恢复已启用的插件。
- 页面进程仅能写入 `<数据库文件名>.magpie/fingerprint-data/`。该目录含管理员保存的供应商密钥、检测记录与参考库，请限制文件和备份访问。检测及手动更新参考库需要允许对应的出站连接。检测 SDK 固定使用包内版本。
- `settings.magpie_packages` 记录包、版本、校验值和供应商，启停状态按供应商保存。插件文件在数据库同级的 `<数据库文件名>.magpie/`，例如 `/data/bitapi.db.magpie/`。服务账号需能写入此目录。每次安装使用独立目录，旧目录保留，需预留空间。将插件目录和对应的数据库一起备份、恢复，且禁止由静态服务器对外提供。仅恢复数据库后文件缺失的供应商会停止调度，可在商城重新核对并安装。详见[对话供应商插件](plugins.md#对话供应商插件)。

站点公开模型开关控制游客目录，公开检测开关控制游客看到的状态和公告。旧状态页链接指向模型广场。注册流程直接展示需确认的协议。

后端须包含 `routers/portal_ops.py`、`core/workforce.py`、`core/incidents.py`、`adapters/media.py` 和对应的网关、会话与插件变更。同步发布 `portal-app.js`、`portal.html` 及其引用的静态资源，保留单 worker。首次启动会创建员工授权、复核、会话、协议、开户初值、事件及公告相关表，并为 `channels` 增加可选的 `video_specs`。历史用量不回填尝试过程。

新岗位、注册协议与登录提醒不会自动开启。公开的 `/api/status` 只读默认目录与脱敏巡检结果，`/api/terms` 只读已发布协议及历史。上线前可用临时账号验证深链接拒绝、撤权、会话退出和事件恢复。手动巡检和媒体调用可能产生上游费用，测试环境使用模拟渠道。

## 站点运营与个人资料升级

`core/site_release.py`、`core/delivery.py`、`core/privacy.py`、`routers/portal_governance.py` 需要与网关、控制台、官网及引用的脚本样式一起发布。沿用单 worker。启动时业务库补建发布版本和邮件投递表，不重算历史账单。隐私库首次使用时在业务库旁建立，目录须能写入且不对外开放。预留资料包及 SQLite 事务文件空间。媒体访问必须经过应用，反代不得缓存 `/media/gen/` 或资料包。

业务库恢复时保留最新的 `.privacy.sqlite3` 文件，避免已撤销的内容重新获得访问资格。JWT 密钥轮换会使存量资料包无法解密，用户需重新申请。先在临时库验证旧链接拒绝访问及中断清理重试。详见 [站点运营与个人数据](operations.md#站点运营与个人数据)。

## 上线前核对

- [ ] 已完成管理员初始化并登录。实例密钥妥善保存，`BITAPI_SITE_URL` 使用公网 HTTPS 域名。
- [ ] 管理台「后台设置」核对功能开关、邀请码、注册赠额、默认分组、SMTP 和支付渠道。在「邮件与通知」核对模板和测试发信。启用支付前检查 HTTPS 回调地址、商户身份、渠道开关与收银白名单，使用稳定的 `BITAPI_JWT_SECRET` 保留密钥解密能力。提示词审计默认关闭，开启前确认外部节点的数据处理范围。
- [ ] 需要附加验证时按[人机验证与注册短信](operations.md#人机验证与注册短信)配置。首次启动会建立 `registration_sms` 表，默认关闭附加验证。验证域名、反代 Host、短信签名和模板，保管好用于解密的 `BITAPI_JWT_SECRET`。
- [ ] 后台页面和服务端使用同一版本。用管理员登录核对用户详情、慢请求筛选、插件商城和号池，确认 `GET /api/admin/plugins` 可访问且返回 `providers` 和 `reward_channels`。
- [ ] 在「渠道与资源」核对地址和凭据。获取模型需要服务端能直连上游公网 HTTPS 的 `/models`，也可手动输入模型。在「模型管理」切换分组，核对型号、路由和价格。免费型号显式配置 `free`，缺价会拒绝调用。
- [ ] 邀请返利随平台后端和门户资源一起发布。检查 `BITAPI_REFERRAL_REWARDS` 及旧 `BITAPI_PLUGINS` 的兼容设置，核对是否曾定制奖励数值。后台应能单独打开邀请返利，商城不列出奖励规则。同步更新 `core/billing.py`、`core/referrals.py`、门户路由与静态资源。消费分成保存在现有 `settings` 表中，首次保存后以后台设置为准，修改无需重启。核对管理员的订单、兑换、流水详情及操作审计入口。无需回填或重算历史。
- [ ] `BITAPI_PLUGINS` 含 `alert_webhook` 且 `BITAPI_ALERT_WEBHOOK_URL` 已设 —— 号池打空、订单卡住、备份失败、SMTP 坏了都靠它通知
- [ ] 在「后台设置 → 系统与备份」确认间隔、保留份数和首份备份，部署环境指定备份目录。

## 恢复

恢复时保留原环境变量和对应的 `<数据库文件名>.secrets.json` 文件。更换数据库路径时一并调整密钥文件路径。已完成初始化的数据库缺少必需密钥时会拒绝启动，修改 `ADMIN_PASSWORD` 不会重置已有密码。

停服务 → 把 `backups/bitapi-YYYYmmdd-HHMMSS.db` 复制成库文件的路径(先把现有的连同 `-wal` / `-shm` 挪走)→ 启动。备份是普通 SQLite 文件,`sqlite3 backups/xxx.db "select count(*) from users"` 就能验。详见 [operations.md](operations.md)。


## 钱包与结算升级

后端包含 `core/wallet.py`、`routers/portal_wallet.py` 和配套的计费、网关、授权、支付与订单逻辑。与本版 `portal.html`、`portal-app.js` 和引用的门户脚本、样式一同更新。首次启动创建 `wallet_holds`、`wallet_grants`、`wallet_allocations`、`wallet_changes` 和 `wallet_preferences`。保留现有美元账、旧订单、计费快照和密钥消耗。升级前核对旧易支付未完成订单，缺少冻结商户号的订单不能自动补款。

单 worker 启动时会释放上一进程没有计量的未结预占，保留已保存计量的待补结算。避免多个实例共用同一个 SQLite 文件。赠款在读钱包、准入、结算释放和周期维护时检查到期。新岗位「资金经办」须由管理员按实际职责分配。原财务岗保留已有访问范围。

交易功能还需同步 `core/checkout.py`、`core/subscriptions.py`、`core/referrals.py`、`routers/portal_commerce.py` 和配套门户资源、支付适配器与插件。数据库初始化会增加销售版本、报价、回执核对、订阅周期与用量、邀请任务及返利表。不会自动绑定存量密钥、替换旧时长卡或开启续费。公开的 `GET /invite?ref=...` 只跳转到本站注册页，反向代理须保留查询参数。支付回调依赖渠道验签，线上禁用 `mock`。

售后功能需要同时发布 `core/cases.py`、`core/desk.py`、`core/refundable.py`、`core/after_sales.py`、`routers/portal_cases.py`，以及对应的钱包、返利、订阅、员工权限、数据库初始化、路由、模拟支付和门户资源。初始化只新增案件、分类、提醒授权、消息、附件、审计、占用、处理决定、票据、更正、返利冲正及模拟回执等表和索引。附件保存在同一个 SQLite 文件中，每条消息至多一个 2 MB 文件，代理需容纳 Base64 编码后的请求体。现有账本和已结算用量保持原样。仅在隔离测试环境启用 `mock`。真实渠道不能执行售后退款，生成的测试票据不能报销。

用户团队需要同步发布 `core/teams.py`、`routers/portal_teams.py`、路由注册、数据库、计费、钱包、订阅、收银、媒体接口以及门户页面和静态资源。初始化增加 `teams`、`team_members`、`team_invitations`、`team_keys`、`team_seats` 和 `team_calls`。旧企业入口和项目密钥已停用，历史表仅供查账和处理在途记录，不迁移余额。新调用由个人账户结算，报表根据调用快照的 `team_id`、`member_id`、`holder_id` 和 `seat_id` 核对用量归属。

本地验收使用临时库与模拟支付。运行 `python -m pytest tests/test_organizations.py tests/test_cases.py tests/test_commerce.py tests/test_invite_rewards.py tests/test_wallet.py tests/test_orders.py tests/test_credit.py tests/test_epay_sign.py tests/test_baipiao_payment.py tests/test_portal_policy.py tests/test_community_auth.py -q`，再按 README 验证网关与流式请求。`python -m pytest tests/e2e -q` 使用独立回环端口 8123。浏览器用不同账号验证个人兑换、费用核对、经办申请、异人复核与恢复结算，确认改价或重复投递不产生第二笔扣款。再从管理端发布服务和商品，以普通用户确认购买、绑定一把密钥、选择套餐试调，核对三项额度、未绑定密钥原计费和取消续费后的本期权益。

售后验收从钱包的实付订单提交退款工单，经办认领、保存草稿、提交复核，换人审核，再用非复核人执行模拟退款。核对冻结、流水、回执与剩余本金。另验赠款和无凭据入账排除、在途预占、审核驳回、开票与退款并发、结果未知仅查原单、回执成功后本地回滚、重复提交及撤权后的附件访问。
