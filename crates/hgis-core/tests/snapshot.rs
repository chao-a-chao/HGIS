//! 快照测试（insta）：错误文案与默认配置。
//!
//! 更新快照：`INSTA_UPDATE=always cargo test -p hgis-core --test snapshot`。

use hgis_core::{Config, ErrorCategory, HgisError};

#[test]
fn error_messages_snapshot() {
    let errors = [
        HgisError::InvalidInput("字段名不能为空".to_string()),
        HgisError::Unsupported("暂不支持 Shapefile 写入".to_string()),
        HgisError::Cancelled,
        HgisError::BudgetExceeded {
            requested: 4096,
            used: 1024,
            limit: 2048,
        },
        HgisError::Internal("unexpected state".to_string()),
    ];

    let rendered: Vec<String> = errors
        .iter()
        .map(|err| format!("{} | {}", err.category().code(), err))
        .collect();
    insta::assert_debug_snapshot!("error_messages", rendered);
}

#[test]
fn error_category_codes_snapshot() {
    let codes: Vec<(String, &str)> = [
        ErrorCategory::Io,
        ErrorCategory::Input,
        ErrorCategory::Unsupported,
        ErrorCategory::Cancelled,
        ErrorCategory::Budget,
        ErrorCategory::Internal,
    ]
    .into_iter()
    .map(|category| (format!("{category:?}"), category.code()))
    .collect();
    insta::assert_debug_snapshot!("error_category_codes", codes);
}

#[test]
fn default_config_snapshot() {
    let config = Config::default();
    insta::assert_debug_snapshot!("default_config", config);
}
