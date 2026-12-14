"""通知按业务事实去重，仅记录收件指纹与投递结果。验证邮件不得重放。"""

import hashlib
import secrets
import time

from core import mailer, site_release, site_settings
from core.wallet import Conflict

LABELS = {
    "verify": "邮箱验证",
    "reset": "密码重置",
    "test": "测试邮件",
    "login": "登录提醒",
    "ticket": "售后通知",
    "alert": "服务告警",
    "export": "资料导出",
}


TEMPLATES = {
    "verify": ("[{site}] 邮箱验证码 {code}", "你的 {site} 验证码为 {code}，{minutes} 分钟内有效。请勿转发。"),
    "reset": ("[{site}] 重置密码", "请在 {minutes} 分钟内打开链接设置新密码，链接仅可用一次。\n{link}"),
    "test": ("[{site}] SMTP 测试邮件", "这是一封来自 {site} 的测试邮件。"),
    "ticket": ("你的工单有新回复", "请登录控制台查看处理结果。\n{link}"),
    "alert": ("模型服务状态变化", "模型服务状态有变化，请进入团队协作核对。\n{link}"),
    "login": ("账号登录提醒", "账号刚刚登录。如非本人操作，请及时退出该设备并修改密码。\n{link}"),
    "export": ("个人资料包已生成", "资料包已就绪，请在有效期内登录下载。\n{link}"),
}
REMINDERS = {k: True for k in ("alert", "ticket", "login", "export")}


def settings(c):
    saved = site_release.setting(c, "notification_settings", {})
    return {"revision": saved.get("revision", 0), "recipients": saved.get("recipients", []),
            "reminders": REMINDERS | saved.get("reminders", {}),
            "subjects": {k: v[0] for k, v in TEMPLATES.items()} | saved.get("subjects", {}),
            "bodies": {k: v[1] for k, v in TEMPLATES.items()} | saved.get("bodies", {})}


def validate(data):
    import re
    if (set(data["subjects"]) != set(TEMPLATES) or set(data["bodies"]) != set(TEMPLATES)
            or set(data["reminders"]) != set(REMINDERS)):
        raise ValueError("请重新载入通知模板")
    for kind, (subject, body) in TEMPLATES.items():
        title, text = data["subjects"][kind], data["bodies"][kind]
        if (not title.strip() or len(title) > 100 or "\n" in title or "\r" in title
                or not text.strip() or len(text) > 4000):
            raise ValueError("请填写单行主题和正文，最多分别为 100 和 4000 字")
        keys = set(re.findall(r"{\w+}", body + subject)) | {"{site}"}
        if any(ch in re.sub(r"{\w+}", "", title + text) for ch in "{}") or not set(
                re.findall(r"{\w+}", title + text)) <= keys:
            raise ValueError(LABELS[kind] + "包含未知变量")
        if "{link}" in title:
            raise ValueError("请将链接放在正文中")
        if kind in ("reset", "verify") and any(k not in text for k in keys - {"{site}"}):
            raise ValueError(LABELS[kind] + "正文必须保留有效期和验证码或链接")


def render(cfg, kind, target=1, *, code="123456", minutes=10, link=None):
    from html import escape
    site = site_settings.site_name()
    title, body = cfg["subjects"][kind], cfg["bodies"][kind]
    if (title, body) == TEMPLATES[kind]:
        if kind == "verify":
            return mailer.verify_email_mail(site, code, minutes)
        if kind == "reset":
            return mailer.reset_password_mail(site, link or "https://example.org/reset", minutes)
        if kind == "test":
            return mailer.test_mail(site)
    path = {"ticket": "support?id=" + str(target), "alert": "ops?tab=incidents",
            "login": "security", "export": "profile?files=1", "reset": "reset"}.get(kind, "")
    values = dict(site=site, link=link or site_settings.site_url().rstrip("/") + "/portal#/" + path,
                  code=code, minutes=minutes)
    subject, text = title.format_map(values), body.format_map(values)
    html = mailer._mail_html(site, LABELS[kind], subject,
                             '<div style="white-space:pre-wrap;overflow-wrap:anywhere">' + escape(text) + "</div>", "")
    return subject, text, html


def fingerprint(address):
    return hashlib.sha256(address.lower().encode()).hexdigest()


def deliver(db, kind, address, *message, ref=None, target=None, retry=None):
    key = fingerprint(address)
    ref = ref or secrets.token_hex(14)
    with db._conn() as c:
        c.execute("BEGIN IMMEDIATE")
        cfg = settings(c)
        if not cfg["reminders"].get(kind, True):
            if retry:
                raise Conflict("该类提醒已停用")
            return
        if retry:
            if not c.execute(
                """UPDATE delivery_log SET state='sending',attempts=attempts+1,updated_at=?
                WHERE id=? AND kind=? AND ref=? AND recipient=? AND state='failed'""",
                (int(time.time()), retry, kind, ref, key),
            ).rowcount:
                raise Conflict("投递已处理或收件范围已变")
            ident = retry
        else:
            row = c.execute(
                """INSERT INTO delivery_log(kind,recipient,ref,target_id,state,attempts,updated_at)
                   VALUES(?,?,?,?,'sending',1,?) ON CONFLICT DO NOTHING""",
                (kind, key, ref, target, int(time.time())),
            )
            if not row.rowcount:
                return
            ident = row.lastrowid
        if not message:
            message = render(cfg, kind, target)
    try:
        mailer.send(address, *message)
    except mailer.MailError:
        with db._conn() as c:
            c.execute(
                "UPDATE delivery_log SET state='failed',updated_at=? WHERE id=?", (int(time.time()), ident)
            )
        raise
    with db._conn() as c:
        c.execute("UPDATE delivery_log SET state='sent',updated_at=? WHERE id=?", (int(time.time()), ident))


def alert(db, event_id):
    recipients = settings(db._conn())["recipients"]
    if not recipients:
        return
    for address in recipients:
        try:
            deliver(db, "alert", address, ref="incident:" + str(event_id), target=event_id)
        except mailer.MailError:
            continue


def retry(db, ident):
    with db._conn() as c:
        row = c.execute("SELECT * FROM delivery_log WHERE id=? AND state='failed'", (ident,)).fetchone()
        if not row or row["kind"] not in ("alert", "ticket"):
            raise Conflict("仅支持重试明确失败的告警或工单通知")
        if row["kind"] == "alert":
            recipients = settings(c)["recipients"]
        else:
            target = c.execute(
                """SELECT u.email,n.address_hash FROM case_notices n JOIN service_cases s ON s.id=n.case_id
                JOIN users u ON s.user_id=u.id WHERE n.case_id=? AND u.email_verified_at>0 AND u.status='active'""",
                (row["target_id"],),
            ).fetchone()
            recipients = (
                [target[0]] if target and hashlib.sha256(target[0].encode()).hexdigest() == target[1] else []
            )
        recipient = next((a for a in recipients if fingerprint(a) == row["recipient"]), None)
        if not recipient:
            raise Conflict("原收件人已变更或授权已撤销")
    deliver(db, row["kind"], recipient, ref=row["ref"], target=row["target_id"], retry=ident)
