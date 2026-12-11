use crate::sql::sql_string;
use regex::Regex;
use std::sync::LazyLock;

pub const IP_PATTERN: &str = concat!(
    "(?i)(^|[^0-9a-z_.:])(?:",
    "(?:[0-9a-f]{0,4}:){2,6}[0-9]{1,3}(?:[.][0-9]{1,3}){3}",
    "|(?:[0-9a-f]{1,4}:){7}[0-9a-f]{1,4}",
    "|[0-9a-f]{1,4}(?::[0-9a-f]{1,4}){0,6}::(?:[0-9a-f]{1,4}(?::[0-9a-f]{1,4}){0,6})?",
    "|::[0-9a-f]{1,4}(?::[0-9a-f]{1,4}){0,6}",
    ")|(^|[^0-9a-z_.])[0-9]{1,3}(?:[.][0-9]{1,3}){3}",
);

pub const IP_REPLACEMENT: &str = "${1}${2}<ip>";

pub const ACCOUNT_PATTERN: &str = concat!(
    "(?i)((?:(?:account|acct|user|customer|member)[_-]?id|account|uid)",
    "[\"']?[ ]*[:=][ ]*[\"']?)[0-9a-z_.@+-]+",
);

pub const ACCOUNT_REPLACEMENT: &str = "${1}<account>";

static IP: LazyLock<Regex> = LazyLock::new(|| Regex::new(IP_PATTERN).expect("IP pattern compiles"));
static ACCOUNT: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(ACCOUNT_PATTERN).expect("account pattern compiles"));

pub fn mask_ips(text: &str) -> String {
    IP.replace_all(text, IP_REPLACEMENT).into_owned()
}

pub fn mask_accounts(text: &str) -> String {
    ACCOUNT.replace_all(text, ACCOUNT_REPLACEMENT).into_owned()
}

pub fn mask(text: &str) -> String {
    mask_accounts(&mask_ips(text))
}

pub fn mask_sql(column: &str) -> String {
    let lit = |s: &str| {
        sql_string("masking pattern", s).expect("masking constants are valid SQL strings")
    };
    format!(
        "regexp_replace(regexp_replace({column}, {}, {}, 'g'), {}, {}, 'g')",
        lit(IP_PATTERN),
        lit(IP_REPLACEMENT),
        lit(ACCOUNT_PATTERN),
        lit(ACCOUNT_REPLACEMENT),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn masks_ipv4_addresses() {
        assert_eq!(mask_ips("login from 203.0.113.7 ok"), "login from <ip> ok");
        assert_eq!(mask_ips("10.0.0.1"), "<ip>");
        assert_eq!(mask_ips("peer=192.168.1.20:5432,"), "peer=<ip>:5432,");
        assert_eq!(mask_ips("addr:10.1.2.3 x"), "addr:<ip> x");
        assert_eq!(mask_ips("[1.2.3.4] (5.6.7.8)"), "[<ip>] (<ip>)");
        assert_eq!(mask_ips("a 1.1.1.1,8.8.8.8 b"), "a <ip>,<ip> b");
    }

    #[test]
    fn masks_ipv6_addresses() {
        assert_eq!(mask_ips("from 2001:db8::8a2e:370:7334 ok"), "from <ip> ok");
        assert_eq!(
            mask_ips("from 2001:0db8:0000:0000:0000:ff00:0042:8329"),
            "from <ip>"
        );
        assert_eq!(mask_ips("lo ::1 up"), "lo <ip> up");
        assert_eq!(mask_ips("[fe80::1ff:fe23:4567:890a]:443"), "[<ip>]:443");
        assert_eq!(mask_ips("mapped ::ffff:192.0.2.128 x"), "mapped <ip> x");
        assert_eq!(mask_ips("FE80::ABCD"), "<ip>");
    }

    #[test]
    fn leaves_lookalikes_alone() {
        for text in [
            "at 12:30:45 done",
            "2026-12-10T12:30:45.123Z",
            "celliary_agent::probe failed",
            "mac aa:bb:cc:dd:ee:ff",
            "Error :: details",
            "release v1.2.3.4",
            "id 123e4567-e89b-12d3-a456-426614174000",
        ] {
            assert_eq!(mask_ips(text), text);
        }
    }

    #[test]
    fn masks_account_ids() {
        assert_eq!(
            mask_accounts("account_id=8812 paid"),
            "account_id=<account> paid"
        );
        assert_eq!(mask_accounts("accountId: a-91"), "accountId: <account>");
        assert_eq!(
            mask_accounts("{\"user_id\": \"u_77\", \"x\": 1}"),
            "{\"user_id\": \"<account>\", \"x\": 1}"
        );
        assert_eq!(
            mask_accounts("USER-ID='bob@example.com'"),
            "USER-ID='<account>'"
        );
        assert_eq!(
            mask_accounts("account=42 uid=1000"),
            "account=<account> uid=<account>"
        );
        assert_eq!(mask_accounts("accounting finished"), "accounting finished");
    }

    #[test]
    fn masks_both() {
        assert_eq!(
            mask("user_id=42 logged in from 198.51.100.4 and 2001:db8::1"),
            "user_id=<account> logged in from <ip> and <ip>"
        );
    }

    #[test]
    fn sql_expression_embeds_the_same_patterns() {
        let sql = mask_sql("message");
        assert!(sql.starts_with("regexp_replace(regexp_replace(message, '(?i)(^|[^0-9a-z_.:])"));
        assert!(sql.contains("'${1}${2}<ip>', 'g')"));
        assert!(sql.contains("[\"'']?[ ]*[:=][ ]*[\"'']?)[0-9a-z_.@+-]+'"));
        assert!(sql.ends_with("'${1}<account>', 'g')"));
        assert!(!sql.contains('\\'));
    }
}
