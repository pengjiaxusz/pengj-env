//! 本机账户凭据文件读写与 Windows 用户态进程启动辅助。
//!
//! 将 `run_as` 账户密码以纯文本 UTF-8 存放在 `<state_dir>/credentials/<account>.txt`，
//! 便于本机管理员直接查看或修改，同时供系统服务在无人登录桌面时拉起目标用户进程。

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use crate::platform::resolve_system_paths;
use crate::{CoreError, current_platform};

/// 凭据文件扩展名（纯文本 UTF-8，可直接查看与编辑）。
const CREDENTIAL_EXT: &str = "txt";

/// 返回指定状态目录下的凭据子目录路径。
pub fn credentials_dir(state_dir: &Path) -> PathBuf {
    state_dir.join("credentials")
}

/// 校验并规范化账户名为安全的文件名主干（小写，将 `DOMAIN\user` 转为 `domain__user`）。
pub fn normalize_account_key(account: &str) -> Result<String, CoreError> {
    let trimmed = account.trim();
    if trimmed.is_empty() {
        return Err(CoreError::Process(String::from(
            "account name must not be empty",
        )));
    }
    if trimmed.contains('/') || trimmed.contains("..") || trimmed.contains('\0') {
        return Err(CoreError::Process(format!(
            "invalid account name: `{trimmed}`"
        )));
    }

    let (domain, user) = parse_windows_account(trimmed)?;
    let normalized = if domain == "." {
        user.to_ascii_lowercase()
    } else {
        format!(
            "{}__{}",
            domain.to_ascii_lowercase(),
            user.to_ascii_lowercase()
        )
    };

    if normalized.is_empty()
        || !normalized
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
    {
        return Err(CoreError::Process(format!(
            "account name contains unsupported characters: `{trimmed}`"
        )));
    }

    Ok(normalized)
}

/// 解析 Windows 账户标识为 `(domain, username)`；无域前缀时域返回 `"."`。
pub fn parse_windows_account(account: &str) -> Result<(String, String), CoreError> {
    let trimmed = account.trim();
    if trimmed.is_empty() {
        return Err(CoreError::Process(String::from(
            "account name must not be empty",
        )));
    }
    if let Some((domain, user)) = trimmed.split_once('\\') {
        let domain = domain.trim();
        let user = user.trim();
        if domain.is_empty() || user.is_empty() || user.contains('\\') {
            return Err(CoreError::Process(format!(
                "invalid domain\\user account format: `{trimmed}`"
            )));
        }
        Ok((domain.to_string(), user.to_string()))
    } else {
        Ok((String::from("."), trimmed.to_string()))
    }
}

/// 解析指定账户对应的凭据文件路径（`<state_dir>/credentials/<account>.txt`）。
pub fn credential_file_path(state_dir: &Path, account: &str) -> Result<PathBuf, CoreError> {
    let key = normalize_account_key(account)?;
    Ok(credentials_dir(state_dir).join(format!("{key}.{CREDENTIAL_EXT}")))
}

/// 将账户密码以纯文本原子写入 `<state_dir>/credentials/<account>.txt`。
pub fn store_credential(
    state_dir: &Path,
    account: &str,
    password: &str,
) -> Result<PathBuf, CoreError> {
    let path = credential_file_path(state_dir, account)?;
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension("txt.tmp");
    fs::write(&tmp, password.as_bytes())?;
    fs::rename(&tmp, &path)?;
    Ok(path)
}

/// 从指定状态目录（未命中时回退系统默认状态目录）读取账户纯文本密码。
pub fn load_credential(state_dir: Option<&Path>, account: &str) -> Result<String, CoreError> {
    let mut candidates = Vec::new();
    if let Some(dir) = state_dir {
        candidates.push(credential_file_path(dir, account)?);
    }
    let sys_state = resolve_system_paths(current_platform()).state_dir;
    let sys_path = credential_file_path(&sys_state, account)?;
    if !candidates.contains(&sys_path) {
        candidates.push(sys_path);
    }

    for path in &candidates {
        if path.is_file() {
            let raw = fs::read_to_string(path)?;
            let password = raw.trim_end_matches(['\r', '\n']).to_string();
            if !password.is_empty() {
                return Ok(password);
            }
        }
    }

    Err(CoreError::Process(format!(
        "stored credential not found for account `{account}`; run `pengj-env cred set {account}` or configure `run_as_password`"
    )))
}

/// 删除指定账户的已存凭据文件；若原本存在返回 `Ok(true)`。
pub fn remove_credential(state_dir: &Path, account: &str) -> Result<bool, CoreError> {
    let path = credential_file_path(state_dir, account)?;
    if !path.exists() {
        return Ok(false);
    }
    fs::remove_file(&path)?;
    Ok(true)
}

/// 列出指定状态目录下已存放的账户键名列表（按字典序排列）。
pub fn list_credentials(state_dir: &Path) -> Result<Vec<String>, CoreError> {
    let dir = credentials_dir(state_dir);
    if !dir.is_dir() {
        return Ok(Vec::new());
    }
    let mut accounts = Vec::new();
    for entry in fs::read_dir(&dir)? {
        let entry = entry?;
        let path = entry.path();
        if path.is_file()
            && path.extension().and_then(|ext| ext.to_str()) == Some(CREDENTIAL_EXT)
            && let Some(stem) = path.file_stem().and_then(|s| s.to_str())
        {
            accounts.push(stem.to_string());
        }
    }
    accounts.sort();
    Ok(accounts)
}

/// 将字符串编码为以 NUL 结尾的 UTF-16 宽字符数组（供 Win32 API 使用）。
pub fn to_wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// 按 Windows `CommandLineToArgvW` 规则拼接可执行文件路径与参数为单条命令行字符串。
pub fn build_windows_command_line(command: &str, args: &[String]) -> String {
    let mut out = quote_windows_arg(command);
    for arg in args {
        out.push(' ');
        out.push_str(&quote_windows_arg(arg));
    }
    out
}

fn quote_windows_arg(arg: &str) -> String {
    let needs_quotes = arg.is_empty()
        || arg
            .chars()
            .any(|c| matches!(c, ' ' | '\t' | '\n' | '\r' | '"'));
    if !needs_quotes {
        return arg.to_string();
    }
    let mut out = String::with_capacity(arg.len() + 2);
    out.push('"');
    let mut backslashes = 0usize;
    for ch in arg.chars() {
        if ch == '\\' {
            backslashes += 1;
        } else if ch == '"' {
            for _ in 0..(backslashes * 2 + 1) {
                out.push('\\');
            }
            out.push('"');
            backslashes = 0;
        } else {
            for _ in 0..backslashes {
                out.push('\\');
            }
            backslashes = 0;
            out.push(ch);
        }
    }
    for _ in 0..(backslashes * 2) {
        out.push('\\');
    }
    out.push('"');
    out
}

/// 解析 Windows 双 NUL 结尾的 UTF-16 环境变量块，合并任务级覆盖项并重新编码。
pub fn merge_env_block_utf16(base_block: &[u16], overrides: &BTreeMap<String, String>) -> Vec<u16> {
    // 以小写键名去重（遵循 Windows 环境变量大小写不敏感语义），保留原始大小写键名
    let mut merged: BTreeMap<String, (String, String)> = BTreeMap::new();

    let mut start = 0usize;
    while start < base_block.len() {
        let Some(rel_end) = base_block[start..].iter().position(|&c| c == 0) else {
            break;
        };
        if rel_end == 0 {
            break;
        }
        let entry = String::from_utf16_lossy(&base_block[start..start + rel_end]);
        // 忽略前导 `=C:=...` 驱动器隐藏项外的正常键值拆分
        let split_pos = entry
            .char_indices()
            .skip(usize::from(entry.starts_with('=')))
            .find(|&(_, ch)| ch == '=')
            .map(|(idx, _)| idx);
        if let Some(pos) = split_pos {
            let key = entry[..pos].to_string();
            let val = entry[pos + 1..].to_string();
            merged.insert(key.to_ascii_lowercase(), (key, val));
        }
        start += rel_end + 1;
    }

    for (key, val) in overrides {
        merged.insert(key.to_ascii_lowercase(), (key.clone(), val.clone()));
    }

    let mut out = Vec::new();
    for (key, val) in merged.into_values() {
        let line = format!("{key}={val}");
        out.extend(line.encode_utf16());
        out.push(0);
    }
    if out.is_empty() {
        out.push(0);
    }
    out.push(0);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn normalizes_and_parses_windows_accounts() {
        assert_eq!(normalize_account_key("Development").unwrap(), "development");
        assert_eq!(
            normalize_account_key("MYPC\\Development").unwrap(),
            "mypc__development"
        );
        assert_eq!(
            parse_windows_account("Development").unwrap(),
            (String::from("."), String::from("Development"))
        );
        assert_eq!(
            parse_windows_account("CORP\\dev").unwrap(),
            (String::from("CORP"), String::from("dev"))
        );
        assert!(normalize_account_key("").is_err());
        assert!(normalize_account_key("../admin").is_err());
        assert!(parse_windows_account("A\\B\\C").is_err());
    }

    #[test]
    fn stores_lists_loads_and_removes_plaintext_credentials() {
        let tmp = TempDir::new().expect("create temp dir");

        let saved = store_credential(tmp.path(), "Development", "s3cr3t!").expect("store");
        assert!(saved.is_file());
        assert_eq!(fs::read_to_string(&saved).expect("read"), "s3cr3t!");

        let list = list_credentials(tmp.path()).expect("list credentials");
        assert_eq!(list, vec![String::from("development")]);

        let loaded = load_credential(Some(tmp.path()), "development").expect("load credential");
        assert_eq!(loaded, "s3cr3t!");

        assert!(remove_credential(tmp.path(), "Development").expect("remove credential"));
        assert!(!remove_credential(tmp.path(), "Development").expect("remove again"));
        assert!(list_credentials(tmp.path()).expect("list empty").is_empty());
    }

    #[test]
    fn builds_windows_command_line_with_quoting() {
        let cmd = build_windows_command_line(
            "C:\\Program Files\\PowerShell\\7\\pwsh.exe",
            &[
                String::from("-NoProfile"),
                String::from("-File"),
                String::from("C:\\ProgramData\\pengj-env\\scripts\\start cdp.ps1"),
                String::from("--arg=\"quoted\""),
            ],
        );
        assert_eq!(
            cmd,
            "\"C:\\Program Files\\PowerShell\\7\\pwsh.exe\" -NoProfile -File \"C:\\ProgramData\\pengj-env\\scripts\\start cdp.ps1\" \"--arg=\\\"quoted\\\"\""
        );
    }

    #[test]
    fn merges_utf16_environment_block_case_insensitively() {
        let mut base = Vec::new();
        for entry in ["PATH=C:\\Windows", "USERNAME=Development", "TEMP=C:\\Temp"] {
            base.extend(entry.encode_utf16());
            base.push(0);
        }
        base.push(0);

        let mut overrides = BTreeMap::new();
        overrides.insert(String::from("username"), String::from("DevOverride"));
        overrides.insert(String::from("CDP_PORT"), String::from("8081"));

        let merged = merge_env_block_utf16(&base, &overrides);
        assert!(merged.ends_with(&[0, 0]));

        let decoded: Vec<String> = merged[..merged.len() - 1]
            .split(|&c| c == 0)
            .filter(|s| !s.is_empty())
            .map(String::from_utf16_lossy)
            .collect();
        assert!(decoded.contains(&String::from("CDP_PORT=8081")));
        assert!(decoded.contains(&String::from("username=DevOverride")));
        assert!(!decoded.iter().any(|s| s == "USERNAME=Development"));
        assert!(decoded.contains(&String::from("PATH=C:\\Windows")));
    }
}
