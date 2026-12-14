"""公开注册按后台白名单校验邮箱域名，QQ 和 Gmail 仅允许主地址。"""
import re


def primary_email(value, domains=("qq.com", "gmail.com")):
    email = str(value).strip().lower()
    local, _, domain = email.rpartition("@")
    if not local or not domain or (domains and domain not in domains):
        raise ValueError("此邮箱不在注册白名单内，请核对邮箱域名")
    if domain not in ("qq.com", "gmail.com"):
        return email
    if re.fullmatch(r"[1-9][0-9]*@qq\.com", email):
        return email
    if re.fullmatch(r"[a-z0-9]+@gmail\.com", email):
        return email
    raise ValueError("仅支持数字 QQ 邮箱和 Gmail 主邮箱；Gmail 请去掉点号，不支持 + 别名")
