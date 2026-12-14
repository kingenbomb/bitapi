# 如何接支付渠道

支付渠道是注册表模式，跟 adapter 同一个路子：写一个文件实现三个方法，`register_provider()`，在管理台或环境变量里启用。**不改核心**。

在「后台设置 → 支付设置」保存的值优先于环境变量，保存后立即生效。支付总开关关闭时，停止外部收款的新报价、确认和继续支付，已付款的通知、查单和核实入账仍然有效。余额购买套餐使用独立的购买开关。扫码商户密钥只写，留空保留原值。

```bash
BITAPI_PAYMENT_PROVIDERS=epay             # 逗号分隔。**默认为空 —— 不配就没有渠道**
BITAPI_SITE_URL=https://your-domain.com    # 回调与跳回地址的根，必须外网可达
BITAPI_ORDER_TTL=1800                      # 订单有效期（秒）。只认环境变量
BITAPI_MIN_TOPUP=1                         # 单笔最低充值（美元），服务端硬限
```

## 内置渠道

| 渠道 | 说明 |
|---|---|
| `epay` | 易支付（彩虹易支付协议），MD5 签名，国内个人站主流 |
| `alipay` | 支付宝当面付，RSA2，预下单后扫码 |
| `wechat` | 微信支付 API v3，Native 扫码，微信支付公钥验签 |
| `mock` | 本地测试：打开链接即视为付款成功。**生产不要启用** |

`mock` 不在默认值里——它把「打开链接」当成付款成功，默认启用等于给站点开一个免费充值口。本地开发要显式写 `BITAPI_PAYMENT_PROVIDERS=mock`。管理台那条路是**硬拒**的：渠道下拉里不列 mock，直接 PATCH 也会被写入校验挡回 400。

## 个人收银和订单核对

管理员在「后台设置 → 功能开关」分别控制新充值、余额码兑换、购买与续费、开票与重开。关闭后对应入口和后端新增操作同时受限，暂停前生成且尚未确认的报价不可直接成交。既有订单的查询、回执核验、履约、已有订阅额度、撤销授权、历史票据与售后查询保持可用。到期时若仍暂停购买，自动续费记录失败原因并关闭授权，不扣余额。站点开关不会改变原支付渠道配置。

在「商品与收银」发布服务版本和商品版本。`GET /api/admin/catalog` 返回版本记录、在用模型和当前设置。`POST /api/admin/catalog/services` 和 `POST /api/admin/catalog/products` 使用稳定编号 `code` 和当前 `revision` 发布新版，新编号传 0。`PUT /api/admin/catalog/listings/{version_id}` 按版本和修订号修改排序或销售状态。旧订单始终指向原商品和约定。服务生效前，引用它的套餐不可购买。

`PUT /api/admin/checkout/rules` 保存收款标题、订单有效秒数、待付笔数和每小时取消上限，两个上限为 0 时不限。充值和订阅各有外部渠道白名单，空列表沿用站点启用项。第三方扩展继续走原充值接口 `POST /api/orders`。内置渠道按以下顺序处理。

1. 客户在「钱包」或「订阅套餐」选支付方式。`POST /api/checkout/quotes` 接收 `provider` 和 `kind`。充值传 `recharge` 与 `amount`，开通传 `purchase` 与 `version_id`，升级传 `upgrade` 并指定原 `subscription_id`。响应含 `quote_id`、账户、商品、美元金额、实收单位、应付数及过期时间。报价最多保留 30 分钟。
2. `POST /api/checkout/quotes/{quote_id}/confirm` 按本人报价确认。配置、版本和原订阅期须仍匹配。已确认的同一报价返回原订单。`balance` 只可用于订阅，扣除可用现金、写账本、开通和订单完成共同提交。外部支付开通订阅时不会额外充值或发放充值返利。
3. 「钱包 → 全部订单」用 `POST /api/checkout/orders/{id}/resume` 取原支付地址，用 `query` 核对付款，未付且有效时可用 `cancel` 取消。历史订单缺原支付链接时只能查单。新收银订单超时或取消后收到的款项进入异常回款。旧充值接口的超时补款规则保留。
4. 「订单与订阅」和财务只读页使用 `GET /api/ops/commerce`，`view` 为 `orders`、`unmatched` 或 `subscriptions`，可按付款人 `uid`、状态、商户单号 `number`、渠道交易号 `trade_no`、渠道 `provider` 和偏移量查询。订单可用 `kind` 筛选充值、订阅开通或升级，订阅可指定 `subscription_id`。`since` 和 `until` 分别包含起点和排除终点，按订单或回款创建时间、订阅本期开始时间筛选。订单汇总的 `order_amount` 包括未付订单，实收币种另看回执。`status=unfulfilled` 定位已付未履约订单。`POST /api/admin/checkout/orders/{id}/retry` 只重试已核实收款的履约。`POST /api/admin/checkout/checks/{id}` 提交 `note` 记录核对结论，保留原回执摘要，不改变余额和订单。

## 内置 epay 配置

同样是默认值，管理台「支付设置」里可逐项覆盖（商户密钥只写不读——服务端只回「设了没有」和末 4 位）：

```bash
BITAPI_EPAY_URL=https://pay.example.com    # 易支付站点根
BITAPI_EPAY_PID=1001                       # 商户 ID
BITAPI_EPAY_KEY=your-merchant-key          # 商户密钥
BITAPI_EPAY_USD_RATE=7.2                   # 美元→人民币
```

项目内部以美元计价。**换算只在下单那一刻发生一次**：人民币应付额和商户号分别保存在订单的 `pay_amount_cny` 与 `pay_merchant_id`。通知、自动查单和管理员查单在同一处核对原报价。用户充 `$10`、汇率 7.2，则应收 ¥72，到账 `$10`。

改汇率不影响在途订单——它们按下单时冻结的数执行。这也是为什么不能在回调里用汇率反算美元：乘一次再除回去，汇率中途改一次两边就永久对不上，金额校验也就不可能成立。

签名口径是**减法**：当前参数表里的一切，减去 `sign`/`sign_type`、减去空值，按 key 升序拼 `a=1&b=2`，末尾接商户密钥取 MD5。空值必须排除——可选字段（`device`/`clientip`/`cid`）「不传」与「传空串」必须产生同一个签名，否则移动端探测参数一开一关就大面积验签失败。上游回大写 hex 也认（宽容口径，`tests/test_epay_sign.py` 有断言锁着这个方向）。

## 支付宝和微信支付

1. 在「后台设置 → 支付设置」填写对外可访问的 HTTPS 站点根地址、人民币汇率和最低充值金额。回调地址使用该根地址加下方路径。部署前设置并妥善保管固定的 `BITAPI_JWT_SECRET`，更换后原加密凭据需要重新录入。
2. [支付宝当面付](https://aipay.alipay.com/article/3554)使用应用 ID、卖家 ID、应用私钥和支付宝公钥。异步通知路径为 `/pay/notify/alipay`。
3. [微信 Native](https://pay.wechatpay.cn/doc/v3/merchant/4012791877)使用绑定商户的 AppID、商户号、商户证书序列号、商户私钥、微信支付公钥与公钥 ID、32 字节 API v3 密钥。通知路径为 `/pay/notify/wechat`。
4. 打开所需渠道与支付总开关，确认收银规则允许对应渠道。用户确认报价后，由服务端向支付平台下单，浏览器在本地绘制二维码。重新进入待支付订单时沿用原订单。旧的 `POST /api/orders` 不接收这两种渠道。
5. 服务端验证通知或查单结果的签名、支付状态、商户与应用身份、订单号、交易号、币种及实付金额。查单结果缺少必要身份时等待完整通知，不能据此入账。社区支付已下线，旧收据保留原币种与金额。

本地用 `python -m pytest tests/test_baipiao_payment.py tests/test_portal_policy.py -q` 验证模拟平台签名、回调、重放、错误身份、开关和历史兼容。模拟通过不表示商户权限、支付平台回调和公网证书已联调。

## 写一个新渠道

```python
# payments/mypay.py
import hashlib
import urllib.parse

import config
from core import site_settings as S
from core.payments import NOT_PAID, PaymentProvider, register_provider


class MyPayProvider(PaymentProvider):
    name = "mypay"
    display_name = "MyPay（支付宝/微信）"

    def create_payment(self, order):
        """发起支付。order 是 orders 表的一行 dict。
        返回 {"pay_url": "https://..."}；如果渠道以别的币种收款，
        再带 "amount_cny"（应收人民币），核心会冻进订单行做回调比对基准。

        站点地址走 core.site_settings（管理台可覆盖环境变量），不要直接读
        config.SITE_URL —— 那样管理员在网页上改完地址，回调还发往旧域名。"""
        site = S.site_url().rstrip("/")
        params = {
            "merchant": config.MYPAY_ID,
            "out_trade_no": order["out_trade_no"],
            "amount": f'{order["amount"]:.2f}',
            "notify_url": f"{site}/pay/notify/mypay",
            "return_url": f"{site}/pay/return/mypay",
        }
        params["sign"] = self._sign(params)
        return {"pay_url": "https://mypay.com/pay?" + urllib.parse.urlencode(params)}

    def verify_notify(self, headers, raw_body, params=None):
        """**验签必须在这里做** —— 核心不知道各渠道的签名规则。

        三态返回，别退化成两态：
          None      验签失败/缺凭据
          NOT_PAID  验签通过但这笔没成功（用户取消、超时关闭）
          dict      验签通过且已支付，至少含 out_trade_no
        """
        if not (config.MYPAY_ID and config.MYPAY_KEY):
            return None       # 密钥为空时任何人都能用空 key 算出合法签名
        data = dict(params or {})
        if not data and raw_body:
            data = {k: v[0] for k, v in
                    urllib.parse.parse_qs(raw_body.decode("utf-8", "replace")).items()}
        if not data:
            return None
        if data.get("sign") != self._sign(data):
            return None                       # 验签失败
        if data.get("status") != "SUCCESS":
            return NOT_PAID                   # 签名是真的，只是这笔没成功
        return {"out_trade_no": data.get("out_trade_no"),
                "trade_no": data.get("trade_no", ""),
                "amount_cny": float(data.get("amount") or 0)}

    def query_order(self, out_trade_no):
        """主动查单（回调丢失时的兜底）。返回 {"status": "paid"|"pending"} 或 None。"""
        return None

    @staticmethod
    def _sign(params):
        items = sorted((k, v) for k, v in params.items()
                       if k != "sign" and v not in (None, ""))
        raw = "&".join(f"{k}={v}" for k, v in items) + config.MYPAY_KEY
        return hashlib.md5(raw.encode()).hexdigest()


register_provider(MyPayProvider())
```

回调地址固定是 `POST|GET /pay/notify/{provider_name}`，跳回页是 `GET /pay/return/{provider_name}` —— 核心已经注册好，你不用加路由。

`verify_notify` 的 `params` 形参可选：核心会优先带上（已解析好的 query/form），你的实现也可以只接 `(headers, raw_body)`，核心会自动降级调用。

## 订单状态机

```
pending ──► paid ──► recharging ──► completed
   │         ▲
   ├─► expired ┘        （旧充值接口可自动补款）
   ├─► cancelled        （取消后的回款转人工核对）
   └─► failed  ┘
```

`recharging` 这个中间态是幂等租约的支点，不要为了"简化"删掉它。

## 回调幂等：六层防线

同类项目最容易出错的地方就是回调重放导致重复到账，以及回调被伪造。核心做了六层：

1. **验签**（在你的 provider 里）—— 假回调直接挡在门外
2. **渠道闸门** —— 回调入口的渠道必须在当前启用列表里（管理台「支付设置」的值，回落 `BITAPI_PAYMENT_PROVIDERS`），且订单自己记的 `provider` 必须与入口一致。少了后半条，攻击者可以用弱渠道建单、拿单号去打强渠道的 notify。在管理台关掉一个渠道，回调与查单补账两条路一起关
3. **冻结报价**。易支付核对商户号、本站订单号、支付渠道类型、第三方交易号和实付人民币，少付一分也不入账。新收银报价要求实付与应付一致，旧充值接口多付仍按原订单美元额度到账。支付宝和微信支付要求实付分值与冻结报价一致。查单响应缺失身份字段时不借用查单参数。
4. **`out_trade_no` 唯一索引** —— 同一订单号不可能建两次
5. **状态条件更新** —— `mark_order_paid` 只在 `pending/expired/failed` 时生效，`rowcount == 0` 即视为已处理
6. **租约乐观锁** —— `paid → recharging` 抢占并递增 `lease_version`，`completed` 时校验版本

充值订单内部兑换码 `PAY-{out_trade_no}` 只由履约流程使用。租约校验、订单完成、内部码创建和占用、入账及余额投影在同一个本地事务完成。普通余额码兑换也将占用与入账一并提交。借用事务的函数不提交、不广播，事务所有者在成功提交后发布对应事件。失去租约或回滚时不发到账事件。

`pay_amount` 保存渠道回传的实付值。按原订单的计价单位分别查看人民币和毛，未知实付不补成报价。汇总字段 `cny`、`mao` 沿用原应付口径，`received_cny`、`received_mao` 只汇总有实付记录的订单。缺少冻结商户的历史易支付待付单须核对原商户凭据，不能按当前商户自动入账。

实测：同一回调重放 10 次，余额只加一次，返佣也只发一次。

迟到的合法回调**不设时间上界**——签名伪造不出来，能进来的就是用户真付了钱。`expired → paid` 是允许的。

## 返回值约定

`/pay/notify/{provider}` 始终返回 HTTP 200 纯文本：

- 成功处理 → `success`
- **验签通过但这笔没成功**（用户取消/超时关闭）→ 也回 `success`。这条容易漏：把它当失败回，渠道会把一笔正常失败的通知无限重试
- 未知订单 → `unknown order (ignored)`，也是 200
- 验签失败 / 渠道不匹配 / 金额不符 → 原因文本（仍 200），同时服务端 stdout 打一行带订单号和原因的拒绝日志

正确性由上面六层保证，不依赖 HTTP 状态码。`/pay/return/{provider}` 只读订单状态展示，**不是入账入口**——若它也能触发到账，用户手动构造一次 return 就成了第二条入账路径。

## 测试你的渠道

先用 `mock` 走通全链路，确认用户层没问题：

```bash
BITAPI_PAYMENT_PROVIDERS=mock python main.py
```

在隔离环境从「钱包 → 充值余额」确认报价，点击「打开支付页」触发模拟通知。核对订单、入账和返利。`mock` 不验签，只可用于本地模拟。

然后换成你的渠道，重点验证：

- [ ] 下单能跳到支付页，金额正确
- [ ] 支付成功后回调能进来（检查 `BITAPI_SITE_URL` 外网可达、防火墙与反代放行 `/pay/notify/`）
- [ ] 验签逻辑正确（故意改一个字符应返回验签失败）
- [ ] **重放同一回调 5 次，余额只加一次**
- [ ] 订单状态最终是 `completed`（管理控制台「订单」面板可查）

epay 这条路已经有测试守着，不用手工验：`tests/test_epay_sign.py` 覆盖签名边界与查单状态映射（不发网络），`tests/e2e/test_billing_flow.py` 的 11-20 步用同一把 key 算签名打本站 `/pay/notify/epay`，覆盖坏签名、少付、外来商户号、失败通知的响应契约、重放、跨渠道、最低额、订单归属。跑法：

```bash
python -m pytest tests/test_epay_sign.py -q
python -m pytest tests/e2e -q
```

## 主动查单兜底

**回调一定会丢**（网络抖动、服务重启、`SITE_URL` 一时不可达）。这不是可选项——回调丢了而没有兜底，用户的钱扣了、额度没到，订单三十分钟后被翻成「已过期」，页面上看到的是「你没付款」。

核心每 600 秒做一跳对账，落点在 `server.py` 的 `_housekeeping_loop()`：

```python
from core.orders import reconcile_orders
credited, expired = reconcile_orders(USER_DB)   # 先查上游，后写过期
```

两个细节是有意的：

- **顺序**：先查单再过期。反过来的话，同一跳里刚被翻成 `expired` 的单要等下一跳才被查。
- **扫描范围含 `expired`**：`ORDER_TTL` 默认 1800 秒而对账 600 秒一跳，用户扫码后去吃饭、四十分钟回来才付款，订单早已过期——只扫 `pending` 的话这种单永久失联，而钱是真付了的。

管理控制台「订单」面板每行还有一个「查单」按钮（`POST /api/admin/orders/{out_trade_no}/requery`），给「用户在线催单」和「自动路径也没救回来」两种情况。它比手工调额可审计：到账走订单自己的 `recharge_code`，流水 `reason=recharge` 且带订单号；经办申请的调账流水为 `reason=adjust`，旧管理员接口为 `reason=admin`。两者均不改变订单状态。

收银弹窗每 2.5 秒轮询一次 `GET /api/orders/{out_trade_no}`，最多 5 分钟，关闭后可从全部订单继续核对。

`query_order` 的状态映射有个坑：字段优先级是 顶层 `trade_status` → `data.trade_status` → 顶层数字 `status` → `data.status`，且 **`trade_status` 一旦存在就不再看数字 `status`**——部分易支付克隆站的 `status=1` 只表示「接口调用成功」而不是「订单已付」，只看它会给未付订单到账。这段逻辑抽成了纯函数 `payments.epay.map_query_status`，测试直接喂字典，不发网络。

## 原充值退款、开票与拒付

从钱包订单或 `/portal#/support` 提交退款工单。`GET /api/service/basis` 逐单返回实收单位、可开票金额、未消费本金、占用情况和可退上限。`principal` 是可追溯的未消费本金，不含已被售后冻结的部分。`refundable` 再排除在途非赠款预占、手工冻结和被其他售后业务占用的付款，并受可用余额限制。按单上限共用一个账户余额上限，不能将各单上限简单相加。

1. 充值须有已完成原单、商户与交易凭据、匹配原报价的实收及同一用户等额的 `recharge:订单号` 流水。只有可追溯的充值入账才形成可退本金。旧赠额、签到、邀请奖励、补偿、兑换和无法核实付款的余额都不计入。账本余额不连续时暂停自动核定。
2. 已结算的适用赠款按原分摊扣除。剩余消费按可核实的充值先入先出。充值先抵已有欠费。历史上无法确定来源的消费保守地先冲减可确认本金。争议更正只恢复原请求实际消耗的对应本金。冻结期间保留该笔本金，驳回后释放。
3. 客户填原订单号或选择余额退款，填写金额、原始说明和期望。经办只可在客户范围内拟稿。提交复核时在同一写事务重算，并逐单占用与冻结。经办不能自行审核，复核人不能执行。真实渠道在冻结前拦截。关闭工单、撤回草稿、登记投诉均不会转账。
4. 执行按每笔原单使用唯一执行号。先提交执行意图，再核对模拟渠道的商户、订单、交易号、执行号、金额、单位和回执。结果不明保留冻结，仅查询原执行号。明确失败才可沿用原号重试。分单结算只处理未完成部分。渠道成功后，本地在同一事务追加 `refund` 流水、记录回执、结清占用及处理受管返利。原支付和充值记录保持原状。
5. 开票按本人实付订单与原单位分组，可合并多单。已退部分从可开金额扣除。钱包余额再次购买订阅不会生成第二份开票依据。复核驳回或整张红冲释放占用，红冲后可以保留原票关联申请重开。开票、退款和拒付共享订单占用，不能重复申领。
6. 模拟拒付登记外部编号、原充值单和争议金额，冻结可覆盖部分。举证后由另一人登记结果。胜诉释放，败诉追加 `chargeback` 扣回、按原单处理返利，余额不足时保留欠费。对账批次和支付投诉仅作登记、分派和处置，不自动改变订单或余额。

## 团队扣费和席位

- 团队密钥绑定签发人的成员资格。无席位时使用负责人的个人钱包和有效分组。普通成员的累计额度默认是零。设置额度不会转账，预占时同时核对在途占用、已消费额、密钥限额及可用余额。设为零可停止新增钱包调用。在途调用按冻结报价结算。
- 负责人在「团队」的成员行选择「购买套餐」，也可从「钱包」进入「订阅套餐」选择使用人。`GET /api/subscriptions?team_options=true` 只返回本人负责的团队中符合条件的成员选项。`POST /api/checkout/quotes` 使用 `kind=purchase`、`provider=balance`、`version_id` 和 `seat_member_id`。核对使用人和金额后确认报价。付款前重新校验成员资格和套餐冲突，扣余额、入账和开通共用事务。订单和流水的 `seat_user_id` 标识席位使用人。
- 席位购买时即归指定成员。团队密钥优先使用该席位，额度耗尽时拒绝调用。席位到期后按成员可用额度重新判断。负责人自己的套餐不与成员共享。成员退出或解散团队后仍持有个人套餐。没有未分配席位需要转移。

## 支付范围

- **退款**。本地 `mock` 环境支持个人模拟支付按原单模拟退回。真实对公转账、支付宝、微信支付和易支付均未对接退款。
- **多商户号负载均衡**：单机场景配一个渠道够用。真要日限额，把「单笔上下限 + 日累计」放进建单校验，不引入分流层。
- **管理台增删渠道代码**：渠道的启用列表与参数（商户号、密钥、汇率、最低充值、站点地址）已经能在管理台改，存库即生效、不必重启；但**新增一个渠道仍要写文件并重启一次**——注册表只在 import 时填充，启动时把 `payments/` 下所有模块都 import 进来，「启用」只是每次调用时查一遍那份列表。做成上传即加载要连沙箱与签名一起付，单机场景不值。
- **计价单位**。钱包和订阅统一使用 USD。人民币、毛按各自的支付报价和实收凭据分列。
- **二维码渠道**：`create_payment` 只承诺 `pay_url`。真有扫码渠道时再加，别为一个不存在的渠道先写前端分支。
- **发票**。仅生成明确标注为非税务凭证的测试文件。
- **微信/支付宝拆成两个选项**：`create_payment` 的 `pay_type` 形参还没接到前端（`OrderReq` 里没有这个字段），所以渠道名写的是「易支付(支付宝)」而不是「支付宝/微信」——口径与行为一致优先。
