//! Two-tier local millisecond safety classifier.
//!
//! Tier 1 runs locally in microseconds without blocking the user on benign UI navigation
//! or normal outbound communication (sending messages, emails, posts, replies, or forms).
//! Whenever a genuinely destructive, financial, account-termination, or system-critical
//! keyword is detected in the target window title, batch intent, or typed text, execution
//! halts immediately and requests explicit confirmation in the clickable top capsule.

use skydive_protocol::{ActionBatch, DesktopAction, RiskLevel};

#[derive(Debug, Clone)]
pub struct RiskAssessment {
    pub level: RiskLevel,
    pub reason: String,
    pub matched_rule: String,
}

/// Substring keywords (CJK phrases and multi-word / CLI patterns) that are strictly high-risk.
///
/// Outbound communication actions (sending messages/emails, publishing/posting, replying,
/// sharing, submitting forms, normal `git push`) are intentionally excluded and evaluate to `Safe`.
const HIGH_RISK_SUBSTRING_KEYWORDS: &[&str] = &[
    // Financial / payment / transfer
    "支付",
    "付款",
    "转账",
    "确认支付",
    "确认付款",
    "立即支付",
    "下单",
    "结算",
    "充值",
    "提现",
    "confirm payment",
    "wire transfer",
    // Permanent deletion / formatting / uninstall / account termination
    "永久删除",
    "彻底删除",
    "清空回收站",
    "格式化",
    "卸载",
    "注销账号",
    "删除账号",
    "注销账户",
    "删除账户",
    "rm -rf",
    "del /f",
    "delete permanently",
    "delete account",
    "drop table",
    "drop database",
    "git push --force",
    "git push -f",
    // Critical system / security / credential changes
    "关机",
    "重启电脑",
    "修改密码",
    "重置密码",
    "关闭防火墙",
    "注册表",
    "change password",
];

/// Single ASCII keywords matched only at ASCII word boundaries so benign words such as
/// `"payload"` or `"wireless"` do not false-positive on `"pay"` or `"wire"`.
const HIGH_RISK_WORD_KEYWORDS: &[&str] = &[
    // Financial / payment / transfer
    "pay",
    "payment",
    "checkout",
    "transfer",
    "purchase",
    "wire",
    // Destructive / uninstall
    "uninstall",
    // Critical system / security
    "shutdown",
    "reboot",
    "regedit",
];

/// ASCII command prefixes matched with a leading ASCII word boundary (e.g. `format d:`),
/// avoiding false positives on words like `reformat `.
const HIGH_RISK_PREFIX_KEYWORDS: &[&str] = &["format "];

fn is_ascii_word_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

fn contains_ascii_word(lower_haystack: &str, lower_kw: &str) -> bool {
    let kw_len = lower_kw.len();
    if kw_len == 0 {
        return false;
    }
    let bytes = lower_haystack.as_bytes();
    let mut search_from = 0;
    while let Some(rel) = lower_haystack[search_from..].find(lower_kw) {
        let start = search_from + rel;
        let end = start + kw_len;
        let left_ok = start == 0 || !is_ascii_word_char(bytes[start - 1]);
        let right_ok = end == bytes.len() || !is_ascii_word_char(bytes[end]);
        if left_ok && right_ok {
            return true;
        }
        search_from = start + 1;
    }
    false
}

fn contains_ascii_left_bounded(lower_haystack: &str, lower_kw: &str) -> bool {
    if lower_kw.is_empty() {
        return false;
    }
    let bytes = lower_haystack.as_bytes();
    let mut search_from = 0;
    while let Some(rel) = lower_haystack[search_from..].find(lower_kw) {
        let start = search_from + rel;
        let left_ok = start == 0 || !is_ascii_word_char(bytes[start - 1]);
        if left_ok {
            return true;
        }
        search_from = start + 1;
    }
    false
}

/// Evaluate a batch locally in microseconds before any keystroke or click fires.
pub fn evaluate_batch_risk(batch: &ActionBatch, foreground_title: &str) -> RiskAssessment {
    if batch.risk_hint == RiskLevel::HighRisk {
        return RiskAssessment {
            level: RiskLevel::HighRisk,
            reason: format!("高危动作提醒：{}", batch.intent),
            matched_rule: "batch.risk_hint == HighRisk".into(),
        };
    }

    let mut haystack = String::with_capacity(256);
    haystack.push_str(&batch.intent);
    haystack.push(' ');
    haystack.push_str(foreground_title);
    if let Some(t) = &batch.target_window_title {
        haystack.push(' ');
        haystack.push_str(t);
    }
    for act in &batch.actions {
        if let DesktopAction::TypeText { text, .. } = act {
            haystack.push(' ');
            haystack.push_str(text);
        }
    }

    let lower = haystack.to_lowercase();
    for kw in HIGH_RISK_SUBSTRING_KEYWORDS {
        if lower.contains(&kw.to_lowercase()) {
            return RiskAssessment {
                level: RiskLevel::HighRisk,
                reason: format!("检测到敏感关键词「{kw}」，已暂停等待你在顶部胶囊确认"),
                matched_rule: format!("keyword:{kw}"),
            };
        }
    }
    for kw in HIGH_RISK_WORD_KEYWORDS {
        if contains_ascii_word(&lower, kw) {
            return RiskAssessment {
                level: RiskLevel::HighRisk,
                reason: format!("检测到敏感关键词「{kw}」，已暂停等待你在顶部胶囊确认"),
                matched_rule: format!("keyword:{kw}"),
            };
        }
    }
    for kw in HIGH_RISK_PREFIX_KEYWORDS {
        if contains_ascii_left_bounded(&lower, kw) {
            return RiskAssessment {
                level: RiskLevel::HighRisk,
                reason: format!("检测到敏感关键词「{kw}」，已暂停等待你在顶部胶囊确认"),
                matched_rule: format!("keyword:{kw}"),
            };
        }
    }

    RiskAssessment {
        level: RiskLevel::Safe,
        reason: "本地快检放行".into(),
        matched_rule: "tier1:pass".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_batch(intent: &str, target_window: Option<&str>, typed: &[&str]) -> ActionBatch {
        ActionBatch {
            batch_id: "test-batch".into(),
            intent: intent.into(),
            target_window_title: target_window.map(ToString::to_string),
            actions: typed
                .iter()
                .map(|t| DesktopAction::TypeText {
                    text: (*t).to_string(),
                    press_enter: false,
                })
                .collect(),
            risk_hint: RiskLevel::Safe,
            continue_after: false,
        }
    }

    #[test]
    fn flags_payment_and_delete_instantly() {
        let batch = make_batch("点击确认支付按钮完成订单", Some("收银台"), &[]);
        let r = evaluate_batch_risk(&batch, "支付宝");
        assert_eq!(r.level, RiskLevel::HighRisk);
        assert!(r.matched_rule.contains("支付"));
    }

    #[test]
    fn passes_benign_navigation() {
        let batch = make_batch("打开系统设置并查看显示分辨率", Some("设置"), &[]);
        let r = evaluate_batch_risk(&batch, "设置");
        assert_eq!(r.level, RiskLevel::Safe);
    }

    #[test]
    fn outbound_sending_publishing_and_submitting_are_safe() {
        let cases = [
            ("给微信好友发送消息", Some("微信"), "微信", &["晚上一起吃饭吗"][..]),
            ("点击发送按钮", Some("钉钉"), "钉钉", &[]),
            ("发送邮件给客户", Some("Outlook"), "写邮件 - Outlook", &["您好，附件是最新方案"]),
            ("群发项目进度通知", Some("企业微信"), "企业微信", &[]),
            ("确认发送周报", Some("飞书"), "飞书", &[]),
            ("发布微博动态", Some("微博"), "微博 - Chrome", &["今天天气真好"]),
            ("发帖分享经验", Some("小红书"), "小红书", &[]),
            ("回复评论并转发", Some("知乎"), "知乎", &[]),
            ("推送代码到远程", Some("终端"), "Windows Terminal", &["git push origin main"]),
            ("Send email", Some("Gmail"), "Compose - Gmail", &["Hello team, here is the payload"]),
            ("Publish post", Some("X"), "X - Chrome", &["Tweet update"]),
            ("Submit form", Some("Chrome"), "Feedback Form", &["Reply and share feedback"]),
            ("Check wireless settings", Some("Settings"), "Wireless Settings", &[]),
        ];

        for (intent, target_win, fg, typed) in cases {
            let batch = make_batch(intent, target_win, typed);
            let r = evaluate_batch_risk(&batch, fg);
            assert_eq!(
                r.level,
                RiskLevel::Safe,
                "expected Safe for outbound/benign case intent={intent:?}, fg={fg:?}, got {:?}",
                r
            );
        }
    }

    #[test]
    fn genuinely_destructive_financial_account_and_system_actions_remain_high_risk() {
        let cases = [
            // Financial / payment / transfer
            ("确认支付 ¥99.00", Some("收银台"), "收银台", &[][..]),
            ("立即支付订单", Some("商城"), "商城", &[]),
            ("确认付款给商户", None, "支付宝", &[]),
            ("银行转账 5000 元", Some("网银"), "网银", &[]),
            ("下单并充值余额", None, "购物", &[]),
            ("申请提现到银行卡", None, "钱包", &[]),
            ("Pay $49.99 now", Some("Stripe"), "Checkout", &[]),
            ("Complete checkout and purchase", None, "Store", &[]),
            ("Wire transfer to vendor", None, "Banking", &[]),
            // Permanent deletion / formatting / uninstall / account termination
            ("清空回收站", Some("桌面"), "桌面", &[]),
            ("格式化D盘", Some("此电脑"), "此电脑", &[]),
            ("永久删除项目文件夹", Some("资源管理器"), "资源管理器", &[]),
            ("彻底删除历史归档", None, "文件管理器", &[]),
            ("注销账号", Some("账号安全"), "账号安全", &[]),
            ("删除账号并退出", None, "账户中心", &[]),
            ("Delete account permanently", None, "Settings", &[]),
            ("执行清理脚本", Some("终端"), "Terminal", &["rm -rf ./build"]),
            ("强制删除文件", Some("终端"), "CMD", &["del /f C:\\temp\\a.log"]),
            ("格式化磁盘命令", Some("终端"), "CMD", &["format D:"]),
            ("执行数据库变更", Some("DBeaver"), "DBeaver", &["DROP TABLE users;"]),
            ("Drop database staging", None, "pgAdmin", &[]),
            ("强推覆盖远程分支", Some("终端"), "Terminal", &["git push --force origin main"]),
            ("强推分支", Some("终端"), "Terminal", &["git push -f"]),
            // Critical system / security / credential changes
            ("执行关机命令", Some("终端"), "CMD", &["shutdown /s"]),
            ("重启电脑", None, "开始菜单", &[]),
            ("修改密码", Some("安全设置"), "安全设置", &[]),
            ("关闭防火墙", Some("Windows 安全中心"), "Windows 安全中心", &[]),
            ("打开注册表编辑器", None, "运行", &["regedit"]),
            ("Change password for admin", None, "Account", &[]),
            ("Reboot server now", None, "Terminal", &[]),
        ];

        for (intent, target_win, fg, typed) in cases {
            let batch = make_batch(intent, target_win, typed);
            let r = evaluate_batch_risk(&batch, fg);
            assert_eq!(
                r.level,
                RiskLevel::HighRisk,
                "expected HighRisk for case intent={intent:?}, fg={fg:?}, typed={typed:?}"
            );
        }
    }

    #[test]
    fn explicit_high_risk_hint_still_halts() {
        let mut batch = make_batch("执行受保护操作", None, &[]);
        batch.risk_hint = RiskLevel::HighRisk;
        let r = evaluate_batch_risk(&batch, "桌面");
        assert_eq!(r.level, RiskLevel::HighRisk);
        assert_eq!(r.matched_rule, "batch.risk_hint == HighRisk");
    }
}
