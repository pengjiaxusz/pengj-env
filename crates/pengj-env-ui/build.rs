//! `pengj-env-ui` 构建脚本：编译期校验 7 语种界面词典并生成 `OUT_DIR/i18n_generated.rs`，
//! 同时在 Windows 目标下为 `pengj-env-gui.exe` 嵌入应用图标资源。

use unbound_i18n_codegen::{CatalogConfig, DEFAULT_BUILTIN_LOCALES};

fn main() {
    CatalogConfig::new("PengjEnvStrings", "locales")
        .out_file("i18n_generated.rs")
        .base_locale("en-US")
        .required_locales(DEFAULT_BUILTIN_LOCALES)
        .generate();

    // 图标资产变更时触发重构建，确保可执行文件资源保持同步。
    println!("cargo:rerun-if-changed=assets/pengj-env.ico");

    #[cfg(target_os = "windows")]
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let mut res = winresource::WindowsResource::new();
        res.set_icon("assets/pengj-env.ico");
        if let Err(err) = res.compile() {
            panic!("failed to embed Windows icon resource: {err}");
        }
    }
}
