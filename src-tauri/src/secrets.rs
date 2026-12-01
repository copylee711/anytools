//! 在线引擎的密钥保存在系统凭据管理器，与命令行 `anytools auth` 共用同一套条目，实现见
//! `anytools_engines::credentials`。

pub use anytools_engines::credentials::{get, set};

#[cfg(test)]
mod tests {
    /// 读写真实的系统凭据管理器，默认不运行。
    #[test]
    #[ignore]
    fn roundtrip() {
        super::set("anytools_selftest", "api_key", "abcd1234").unwrap();
        assert_eq!(
            super::get("anytools_selftest", "api_key").as_deref(),
            Some("abcd1234")
        );
        assert_eq!(
            anytools_engines::credentials::status("anytools_selftest", &["api_key"])["api_key"]
                .as_deref(),
            Some("1234")
        );
        super::set("anytools_selftest", "api_key", "").unwrap();
        assert_eq!(super::get("anytools_selftest", "api_key"), None);
    }
}
