use super::SmtpError;

#[derive(Debug)]
pub(super) struct MailFailure {
    pub kind: &'static str,
    pub detail: String,
}

impl MailFailure {
    pub fn new(kind: &'static str, detail: &str) -> Self {
        Self {
            kind,
            detail: detail.into(),
        }
    }
    pub fn pauses_batch(&self) -> bool {
        matches!(self.kind, "auth" | "throttle" | "connection")
    }
}

// Match enhanced replies and recipient-specific text, never store the raw reply
// (a provider can echo an address or include a credential in its diagnostic).
pub(super) fn classify(err: &SmtpError) -> MailFailure {
    let Some(code) = err.status() else {
        if err.is_client() {
            return MailFailure::new("rejected", "邮件格式或编码不受发件服务器支持。");
        }
        return MailFailure::new(
            "uncertain",
            "SMTP 连接中断，接收结果待核实。请先核对发件记录。",
        );
    };
    classify_reply(u16::from(code), &err.to_string())
}

fn classify_reply(code: u16, reply: &str) -> MailFailure {
    let reply = reply.to_ascii_lowercase();
    let has = |patterns: &[&str]| patterns.iter().any(|needle| reply.contains(needle));
    let enhanced_unknown = reply
        .split(|c: char| !c.is_ascii_digit() && c != '.')
        .any(|token| token.trim_end_matches('.') == "5.1.1");
    // lettre returns the reply without the command that produced it. Generic
    // "user unknown" can also come from MAIL FROM, even with a 5.1.1 reply.
    let identifies_recipient =
        has(&[
            "recipient",
            "rcpt to",
            "destination mailbox",
            "account that you tried to reach",
            "收件地址",
            "收件人",
        ]) && !has(&["sender address", "mail from", "发件地址", "发件人地址"]);
    let (kind, detail) = if has(&[
        "rate limit",
        "frequency limit",
        "too many messages",
        "too many connections",
        "sending limit",
        "daily limit",
        "session limit",
        "mi:dmc",
        "频率限制",
        "发送频率",
        "发送过于频繁",
    ]) {
        ("throttle", "服务商限制了发信频率，请稍后继续。")
    } else if matches!(code, 530 | 534 | 535 | 538) {
        ("auth", "发件授权被拒绝，请检查 SMTP 服务、登录名和授权码。")
    } else if code >= 500
        && identifies_recipient
        && (enhanced_unknown
            || has(&[
                "user unknown",
                "unknown user",
                "no such user",
                "non-existent account",
                "mailbox not found",
                "recipient address does not exist",
                "account that you tried to reach does not exist",
                "收件人不存在",
                "收件地址不存在",
            ]))
    {
        ("recipient_invalid", "收件地址不存在，请核对编辑邮箱。")
    } else if code >= 500
        && has(&[
            "blocked by the recipient",
            "blacklisted by the recipient",
            "recipient has blocked",
            "收件人已拒收",
        ])
    {
        (
            "recipient_blocked",
            "收件方明确拒收此发件人的邮件，请核对后再投。",
        )
    } else if (400..500).contains(&code) {
        ("temporary", "服务器暂时拒收，请稍后重试。")
    } else if matches!(code, 552) && has(&["size", "too large"]) {
        ("rejected", "邮件超过服务商允许的大小，请缩小附件后重投。")
    } else {
        (
            "rejected",
            "服务器拒收了这封邮件，请检查发信政策、邮件内容和收件地址。",
        )
    };
    MailFailure {
        kind,
        detail: format!("SMTP {code} · {detail}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn uses_specific_feedback_without_blacklisting_generic_rejections() {
        for (code, reply, expected) in [
            (
                550,
                "5.1.1 recipient address rejected: user unknown",
                "recipient_invalid",
            ),
            (
                550,
                "5.1.1 sender address rejected: User unknown",
                "rejected",
            ),
            (550, "User unknown", "rejected"),
            (550, "5.1.1 user unknown", "rejected"),
            (
                550,
                "5.1.1 The email account that you tried to reach does not exist",
                "recipient_invalid",
            ),
            (550, "5.7.1 blocked by the recipient", "recipient_blocked"),
            (550, "5.7.1 rejected by local policy", "rejected"),
            (550, "5.1.10 unknown policy", "rejected"),
            (535, "incorrect password", "auth"),
            (451, "4.7.1 connection frequency limited", "throttle"),
            (451, "4.3.0 temporarily unavailable", "temporary"),
        ] {
            assert_eq!(classify_reply(code, reply).kind, expected);
        }
    }
}
