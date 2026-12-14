"""保留旧代码的导入路径。邀请返利由平台统一加载。"""
from functools import partial

from core.referrals import CONSUMPTION as CONFIG, on_usage as _on_usage

on_usage = partial(_on_usage, legacy=True)
