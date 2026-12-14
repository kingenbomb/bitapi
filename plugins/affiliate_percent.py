"""保留旧代码的导入路径。邀请返利由平台统一加载。"""
from core.referrals import RECHARGE as CONFIG, _is_first_recharge, _payout, on_code_redeemed, on_order_paid
