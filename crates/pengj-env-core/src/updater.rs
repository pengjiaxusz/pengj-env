//! 跨平台版本检查、SHA-256 完整性校验与双二进制原子自更新引擎（ADR-0007，工单 #22）。
//!
//! 本模块不引入任何重型异步 HTTP/TLS 依赖，内置零依赖 FIPS 180-4 SHA-256 实现、
//! 语义化版本比较、`SHA256SUMS.txt` 解析以及双二进制（`pengj-env` 与 `pengj-env-gui`）
//! 原子替换逻辑；网络传输与压缩包解压通过 trait 接缝隔离，可在无网 CI 环境中
//! 100% 确定性测试。

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde::{Deserialize, Serialize};
use thiserror::Error;

/// 默认公开 GitHub 仓库路径。
pub const DEFAULT_GITHUB_REPO: &str = "pengjiaxusz/pengj-env";

/// 校验清单文件名（随每次 Release 上传）。
pub const CHECKSUM_MANIFEST_NAME: &str = "SHA256SUMS.txt";

/// 自更新引擎统一错误类型。
#[derive(Debug, Error)]
pub enum UpdateError {
    #[error("invalid semantic version `{0}`")]
    InvalidVersion(String),
    #[error("unsupported platform or architecture for prebuilt release: {0}")]
    UnsupportedTarget(String),
    #[error("release transport failed: {0}")]
    Transport(String),
    #[error("checksum manifest missing entry for `{0}`")]
    MissingChecksum(String),
    #[error("SHA-256 mismatch for `{asset}`: expected {expected}, actual {actual}")]
    ChecksumMismatch {
        asset: String,
        expected: String,
        actual: String,
    },
    #[error("archive extraction failed: {0}")]
    Extract(String),
    #[error("extracted archive missing required binary `{0}`")]
    MissingBinary(String),
    #[error("filesystem error during self update: {0}")]
    Io(#[from] std::io::Error),
}

/// 语义化版本号（支持可选前导 `v` 与预发布后缀）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SemVer {
    pub major: u64,
    pub minor: u64,
    pub patch: u64,
    pub pre: Option<String>,
}

impl SemVer {
    /// 解析 `v0.2.0`、`0.2.0` 或 `0.2.0-rc.1` 格式的语义化版本号。
    pub fn parse(raw: &str) -> Result<Self, UpdateError> {
        let trimmed = raw.trim().strip_prefix('v').unwrap_or(raw.trim());
        let (core, pre) = match trimmed.split_once('-') {
            Some((c, p)) if !p.is_empty() => (c, Some(p.to_string())),
            Some(_) => return Err(UpdateError::InvalidVersion(raw.to_string())),
            None => (trimmed, None),
        };
        let parts: Vec<&str> = core.split('.').collect();
        if parts.len() != 3 {
            return Err(UpdateError::InvalidVersion(raw.to_string()));
        }
        let major = parts[0]
            .parse::<u64>()
            .map_err(|_| UpdateError::InvalidVersion(raw.to_string()))?;
        let minor = parts[1]
            .parse::<u64>()
            .map_err(|_| UpdateError::InvalidVersion(raw.to_string()))?;
        let patch = parts[2]
            .parse::<u64>()
            .map_err(|_| UpdateError::InvalidVersion(raw.to_string()))?;
        Ok(Self {
            major,
            minor,
            patch,
            pre,
        })
    }

    /// 格式化为不带前导 `v` 的标准版本串。
    pub fn to_version_string(&self) -> String {
        match &self.pre {
            Some(pre) => format!("{}.{}.{}-{pre}", self.major, self.minor, self.patch),
            None => format!("{}.{}.{}", self.major, self.minor, self.patch),
        }
    }

    /// 格式化为带前导 `v` 的 Git Tag。
    pub fn to_tag(&self) -> String {
        format!("v{}", self.to_version_string())
    }
}

impl Ord for SemVer {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        (self.major, self.minor, self.patch)
            .cmp(&(other.major, other.minor, other.patch))
            .then_with(|| match (&self.pre, &other.pre) {
                (None, None) => std::cmp::Ordering::Equal,
                // 同主次修订号下，正式版高于预发布版
                (None, Some(_)) => std::cmp::Ordering::Greater,
                (Some(_), None) => std::cmp::Ordering::Less,
                (Some(a), Some(b)) => a.cmp(b),
            })
    }
}

impl PartialOrd for SemVer {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

/// 规范化用户输入的版本或 Tag（统一带前导 `v`）。
pub fn normalize_tag(raw: &str) -> Result<(String, SemVer), UpdateError> {
    let ver = SemVer::parse(raw)?;
    Ok((ver.to_tag(), ver))
}

/// 目标平台的预编译压缩包坐标。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReleaseTarget {
    pub os: &'static str,
    pub arch: &'static str,
    pub archive_ext: &'static str,
    pub binary_ext: &'static str,
}

impl ReleaseTarget {
    /// 返回与 `.github/workflows/release.yml` 完全一致的压缩包资产名。
    pub fn asset_name(&self) -> String {
        format!("pengj-env-{}-{}.{}", self.os, self.arch, self.archive_ext)
    }

    /// 返回该平台下需要成对替换的双二进制文件名（核心 + 桌面客户端）。
    pub fn binary_names(&self) -> [String; 2] {
        [
            format!("pengj-env{}", self.binary_ext),
            format!("pengj-env-gui{}", self.binary_ext),
        ]
    }
}

/// 探测当前编译目标对应的 GitHub Release 预编译资产坐标。
pub fn current_release_target() -> Result<ReleaseTarget, UpdateError> {
    let os = match std::env::consts::OS {
        "windows" => "windows",
        "linux" => "linux",
        other => return Err(UpdateError::UnsupportedTarget(other.to_string())),
    };
    let arch = match std::env::consts::ARCH {
        "x86_64" => "x86_64",
        "aarch64" => "arm64",
        other => {
            return Err(UpdateError::UnsupportedTarget(format!("{os}-{other}")));
        }
    };
    let (archive_ext, binary_ext) = if os == "windows" {
        ("zip", ".exe")
    } else {
        ("tar.gz", "")
    };
    Ok(ReleaseTarget {
        os,
        arch,
        archive_ext,
        binary_ext,
    })
}

/// 纯 Rust 零依赖 FIPS 180-4 SHA-256 计算，返回 64 位小写十六进制摘要。
pub fn sha256_hex(data: &[u8]) -> String {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];

    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];

    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut padded = Vec::with_capacity((data.len() + 9).div_ceil(64) * 64);
    padded.extend_from_slice(data);
    padded.push(0x80);
    while (padded.len() % 64) != 56 {
        padded.push(0);
    }
    padded.extend_from_slice(&bit_len.to_be_bytes());

    for chunk in padded.as_chunks::<64>().0 {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                chunk[i * 4],
                chunk[i * 4 + 1],
                chunk[i * 4 + 2],
                chunk[i * 4 + 3],
            ]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }

        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);

            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }

        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
        h[5] = h[5].wrapping_add(f);
        h[6] = h[6].wrapping_add(g);
        h[7] = h[7].wrapping_add(hh);
    }

    let mut out = String::with_capacity(64);
    for word in h {
        use std::fmt::Write;
        let _ = write!(&mut out, "{word:08x}");
    }
    out
}

/// 解析标准 `SHA256SUMS.txt` 清单（兼容 `sha256sum` 的双空格与 `*filename` 格式）。
pub fn parse_sha256sums(content: &str) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    for line in content.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let mut parts = trimmed.splitn(2, char::is_whitespace);
        let Some(hash) = parts.next() else {
            continue;
        };
        let Some(rest) = parts.next() else {
            continue;
        };
        let filename = rest.trim().trim_start_matches('*');
        if hash.len() == 64 && hash.chars().all(|c| c.is_ascii_hexdigit()) && !filename.is_empty() {
            map.insert(filename.to_string(), hash.to_ascii_lowercase());
        }
    }
    map
}

/// 校验字节内容的 SHA-256 是否与预期十六进制摘要完全一致。
pub fn verify_sha256(asset: &str, bytes: &[u8], expected_hex: &str) -> Result<String, UpdateError> {
    let actual = sha256_hex(bytes);
    let expected = expected_hex.trim().to_ascii_lowercase();
    if actual != expected {
        return Err(UpdateError::ChecksumMismatch {
            asset: asset.to_string(),
            expected,
            actual,
        });
    }
    Ok(actual)
}

/// 从 GitHub `/releases/latest` 重定向 URL（如 `.../releases/tag/v0.2.0`）提取 Tag。
pub fn extract_tag_from_redirect_url(url: &str) -> Option<String> {
    let trimmed = url.trim().trim_end_matches('/');
    let (_, tag) = trimmed.rsplit_once("/tag/")?;
    if tag.is_empty() {
        None
    } else {
        Some(tag.to_string())
    }
}

/// 版本检查返回结果（供人类文本与 `--json` 输出共用）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateCheckResult {
    pub current: String,
    pub latest: String,
    pub update_available: bool,
    pub release_url: String,
}

/// 远端 Release 查询与下载抽象接缝。
pub trait ReleaseTransport {
    fn fetch_latest_tag(&self, repo: &str) -> Result<String, UpdateError>;
    fn download_bytes(&self, url: &str) -> Result<Vec<u8>, UpdateError>;
}

/// 压缩包解压抽象接缝。
pub trait ArchiveExtractor {
    fn extract(&self, archive_path: &Path, dest_dir: &Path) -> Result<(), UpdateError>;
}

/// 基于系统自带工具（`curl` / PowerShell）的零重依赖 Release 传输实现。
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemReleaseTransport;

impl ReleaseTransport for SystemReleaseTransport {
    fn fetch_latest_tag(&self, repo: &str) -> Result<String, UpdateError> {
        let latest_url = format!("https://github.com/{repo}/releases/latest");
        // 优先使用 curl 解析 HTTP 重定向目标 URL，完全绕开未认证 GitHub API 速率限制
        let curl_bin = if cfg!(windows) { "curl.exe" } else { "curl" };
        if let Ok(out) = Command::new(curl_bin)
            .args([
                "-fsSLI",
                "--connect-timeout",
                "15",
                "--max-time",
                "30",
                "-o",
                if cfg!(windows) { "NUL" } else { "/dev/null" },
                "-w",
                "%{url_effective}",
                &latest_url,
            ])
            .output()
            && out.status.success()
        {
            let final_url = String::from_utf8_lossy(&out.stdout);
            if let Some(tag) = extract_tag_from_redirect_url(&final_url) {
                return Ok(tag);
            }
        }

        // 回退至 GitHub REST API（兼容部分不跟随重定向的代理环境）
        let api_url = format!("https://api.github.com/repos/{repo}/releases/latest");
        let bytes = self.download_bytes(&api_url)?;
        let val: serde_json::Value = serde_json::from_slice(&bytes)
            .map_err(|e| UpdateError::Transport(format!("invalid release API JSON: {e}")))?;
        val.get("tag_name")
            .and_then(|v| v.as_str())
            .map(ToString::to_string)
            .ok_or_else(|| UpdateError::Transport(String::from("release JSON missing tag_name")))
    }

    fn download_bytes(&self, url: &str) -> Result<Vec<u8>, UpdateError> {
        let curl_bin = if cfg!(windows) { "curl.exe" } else { "curl" };
        let output = Command::new(curl_bin)
            .args([
                "-fsSL",
                "--connect-timeout",
                "15",
                "--max-time",
                "120",
                "-H",
                "User-Agent: pengj-env-updater",
                url,
            ])
            .output()
            .map_err(|e| UpdateError::Transport(format!("failed to invoke `{curl_bin}`: {e}")))?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(UpdateError::Transport(format!(
                "`{curl_bin}` exited with {}: {}",
                output.status,
                stderr.trim()
            )));
        }
        Ok(output.stdout)
    }
}

/// 基于系统自带 `tar`（Linux）或 PowerShell `Expand-Archive`（Windows）的解压器。
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemArchiveExtractor;

impl ArchiveExtractor for SystemArchiveExtractor {
    fn extract(&self, archive_path: &Path, dest_dir: &Path) -> Result<(), UpdateError> {
        fs::create_dir_all(dest_dir)?;
        let status = if cfg!(windows) {
            let archive = archive_path.display().to_string().replace('\'', "''");
            let dest = dest_dir.display().to_string().replace('\'', "''");
            let script =
                format!("Expand-Archive -LiteralPath '{archive}' -DestinationPath '{dest}' -Force");
            Command::new("powershell")
                .args(["-NoProfile", "-NonInteractive", "-Command", &script])
                .status()
        } else {
            Command::new("tar")
                .args(["-xzf"])
                .arg(archive_path)
                .arg("-C")
                .arg(dest_dir)
                .status()
        }
        .map_err(|e| UpdateError::Extract(format!("failed to invoke extractor: {e}")))?;

        if !status.success() {
            return Err(UpdateError::Extract(format!(
                "extractor exited with status {status}"
            )));
        }
        Ok(())
    }
}

/// 检查 GitHub Release 是否存在更新版本。
pub fn check_for_update<T: ReleaseTransport>(
    transport: &T,
    repo: &str,
    current_version: &str,
) -> Result<UpdateCheckResult, UpdateError> {
    let current = SemVer::parse(current_version)?;
    let latest_tag_raw = transport.fetch_latest_tag(repo)?;
    let (latest_tag, latest) = normalize_tag(&latest_tag_raw)?;
    Ok(UpdateCheckResult {
        current: current.to_version_string(),
        latest: latest.to_version_string(),
        update_available: latest > current,
        release_url: format!("https://github.com/{repo}/releases/tag/{latest_tag}"),
    })
}

/// `pengj-env self update` 执行参数。
#[derive(Debug, Clone)]
pub struct SelfUpdateOptions {
    pub repo: String,
    pub current_version: String,
    pub target_version: Option<String>,
    pub force: bool,
    pub dry_run: bool,
    pub install_dir: PathBuf,
}

/// `pengj-env self update` 执行报告。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SelfUpdateReport {
    pub current_version: String,
    pub target_tag: String,
    pub target_version: String,
    pub asset_name: String,
    pub sha256: Option<String>,
    pub install_dir: PathBuf,
    pub replaced_files: Vec<String>,
    pub skipped_up_to_date: bool,
    pub dry_run: bool,
}

/// 执行带强制 SHA-256 校验与双二进制原子替换的自更新流程。
pub fn execute_self_update<T: ReleaseTransport, E: ArchiveExtractor>(
    transport: &T,
    extractor: &E,
    target: ReleaseTarget,
    opts: &SelfUpdateOptions,
) -> Result<SelfUpdateReport, UpdateError> {
    let current = SemVer::parse(&opts.current_version)?;
    let raw_tag = match &opts.target_version {
        Some(v) => v.clone(),
        None => transport.fetch_latest_tag(&opts.repo)?,
    };
    let (target_tag, target_ver) = normalize_tag(&raw_tag)?;
    let asset_name = target.asset_name();

    if !opts.force && target_ver <= current {
        return Ok(SelfUpdateReport {
            current_version: current.to_version_string(),
            target_tag,
            target_version: target_ver.to_version_string(),
            asset_name,
            sha256: None,
            install_dir: opts.install_dir.clone(),
            replaced_files: Vec::new(),
            skipped_up_to_date: true,
            dry_run: opts.dry_run,
        });
    }

    let binary_names = target.binary_names();
    if opts.dry_run {
        return Ok(SelfUpdateReport {
            current_version: current.to_version_string(),
            target_tag,
            target_version: target_ver.to_version_string(),
            asset_name,
            sha256: None,
            install_dir: opts.install_dir.clone(),
            replaced_files: binary_names.to_vec(),
            skipped_up_to_date: false,
            dry_run: true,
        });
    }

    let base_url = format!(
        "https://github.com/{}/releases/download/{target_tag}",
        opts.repo
    );
    let sums_url = format!("{base_url}/{CHECKSUM_MANIFEST_NAME}");
    let sums_bytes = transport.download_bytes(&sums_url)?;
    let sums_text = String::from_utf8_lossy(&sums_bytes);
    let sums = parse_sha256sums(&sums_text);
    let expected_hash = sums
        .get(&asset_name)
        .ok_or_else(|| UpdateError::MissingChecksum(asset_name.clone()))?;

    let archive_url = format!("{base_url}/{asset_name}");
    let archive_bytes = transport.download_bytes(&archive_url)?;
    let verified_hash = verify_sha256(&asset_name, &archive_bytes, expected_hash)?;

    fs::create_dir_all(&opts.install_dir)?;
    let staging_dir = opts
        .install_dir
        .join(format!(".pengj-env-update-{}", std::process::id()));
    if staging_dir.exists() {
        let _ = fs::remove_dir_all(&staging_dir);
    }
    fs::create_dir_all(&staging_dir)?;

    let result = (|| -> Result<Vec<String>, UpdateError> {
        let archive_path = staging_dir.join(&asset_name);
        fs::write(&archive_path, &archive_bytes)?;

        let extract_dir = staging_dir.join("extracted");
        extractor.extract(&archive_path, &extract_dir)?;

        // 先预校验双二进制均存在，避免仅替换一个后才发现缺失导致半升级
        let mut pairs = Vec::with_capacity(binary_names.len());
        for bin_name in &binary_names {
            let staged_bin = find_extracted_binary(&extract_dir, bin_name)
                .ok_or_else(|| UpdateError::MissingBinary(bin_name.clone()))?;
            let dest_bin = opts.install_dir.join(bin_name);
            pairs.push((bin_name.clone(), staged_bin, dest_bin));
        }
        let mut replaced = Vec::with_capacity(pairs.len());
        for (bin_name, staged_bin, dest_bin) in pairs {
            swap_binary_atomically(&staged_bin, &dest_bin)?;
            replaced.push(bin_name);
        }
        Ok(replaced)
    })();

    let _ = fs::remove_dir_all(&staging_dir);
    let replaced_files = result?;

    Ok(SelfUpdateReport {
        current_version: current.to_version_string(),
        target_tag,
        target_version: target_ver.to_version_string(),
        asset_name,
        sha256: Some(verified_hash),
        install_dir: opts.install_dir.clone(),
        replaced_files,
        skipped_up_to_date: false,
        dry_run: false,
    })
}

fn find_extracted_binary(extract_dir: &Path, bin_name: &str) -> Option<PathBuf> {
    let nested = extract_dir.join("pengj-env").join(bin_name);
    if nested.is_file() {
        return Some(nested);
    }
    let flat = extract_dir.join(bin_name);
    if flat.is_file() {
        return Some(flat);
    }
    None
}

/// 原子替换目标二进制：
/// - Unix：设置可执行权限后同文件系统原子 `rename` 覆盖；
/// - Windows：将运行中的旧文件重命名为 `.old`（Windows 允许对运行中 exe 重命名），再移入新文件。
pub fn swap_binary_atomically(staged: &Path, dest: &Path) -> Result<(), UpdateError> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(staged, fs::Permissions::from_mode(0o755))?;
        fs::rename(staged, dest)?;
    }

    #[cfg(windows)]
    {
        let backup = dest.with_extension("exe.old");
        if backup.exists() {
            let _ = fs::remove_file(&backup);
        }
        if dest.exists() {
            fs::rename(dest, &backup)?;
        }
        if let Err(err) = fs::rename(staged, dest) {
            if backup.exists() && !dest.exists() {
                let _ = fs::rename(&backup, dest);
            }
            return Err(UpdateError::Io(err));
        }
    }

    #[cfg(not(any(unix, windows)))]
    {
        fs::rename(staged, dest)?;
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use tempfile::TempDir;

    struct FakeTransport {
        latest_tag: String,
        files: HashMap<String, Vec<u8>>,
    }

    impl ReleaseTransport for FakeTransport {
        fn fetch_latest_tag(&self, _repo: &str) -> Result<String, UpdateError> {
            Ok(self.latest_tag.clone())
        }

        fn download_bytes(&self, url: &str) -> Result<Vec<u8>, UpdateError> {
            self.files
                .get(url)
                .cloned()
                .ok_or_else(|| UpdateError::Transport(format!("404: {url}")))
        }
    }

    struct FakeExtractor {
        entries: Vec<(String, Vec<u8>)>,
    }

    impl ArchiveExtractor for FakeExtractor {
        fn extract(&self, _archive_path: &Path, dest_dir: &Path) -> Result<(), UpdateError> {
            let root = dest_dir.join("pengj-env");
            fs::create_dir_all(&root)?;
            for (name, bytes) in &self.entries {
                fs::write(root.join(name), bytes)?;
            }
            Ok(())
        }
    }

    #[test]
    fn sha256_matches_nist_standard_vectors() {
        assert_eq!(
            sha256_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            sha256_hex(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"),
            "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
        );
    }

    #[test]
    fn semver_ordering_and_redirect_tag_extraction() {
        let v020_rc = SemVer::parse("v0.2.0-rc.1").expect("parse rc");
        let v020 = SemVer::parse("0.2.0").expect("parse stable");
        let v030 = SemVer::parse("v0.3.0").expect("parse next");
        assert!(v020_rc < v020);
        assert!(v020 < v030);
        assert_eq!(
            extract_tag_from_redirect_url(
                "https://github.com/pengjiaxusz/pengj-env/releases/tag/v0.2.0"
            ),
            Some(String::from("v0.2.0"))
        );
    }

    #[test]
    fn self_update_verifies_sha256_and_replaces_both_binaries_atomically() {
        let tmp = TempDir::new().expect("temp dir");
        let target = ReleaseTarget {
            os: "linux",
            arch: "x86_64",
            archive_ext: "tar.gz",
            binary_ext: "",
        };
        let asset_name = target.asset_name();
        let archive_bytes = b"fake-tar-gz-payload".to_vec();
        let archive_hash = sha256_hex(&archive_bytes);
        let sums = format!("{archive_hash}  {asset_name}\n");

        let base = "https://github.com/pengjiaxusz/pengj-env/releases/download/v0.3.0";
        let mut files = HashMap::new();
        files.insert(format!("{base}/SHA256SUMS.txt"), sums.into_bytes());
        files.insert(format!("{base}/{asset_name}"), archive_bytes);

        let transport = FakeTransport {
            latest_tag: String::from("v0.3.0"),
            files,
        };
        let extractor = FakeExtractor {
            entries: vec![
                (String::from("pengj-env"), b"new-cli-v0.3.0".to_vec()),
                (String::from("pengj-env-gui"), b"new-gui-v0.3.0".to_vec()),
            ],
        };

        // 预先写入旧版本双二进制
        fs::write(tmp.path().join("pengj-env"), b"old-cli-v0.2.0").expect("write old cli");
        fs::write(tmp.path().join("pengj-env-gui"), b"old-gui-v0.2.0").expect("write old gui");

        let report = execute_self_update(
            &transport,
            &extractor,
            target,
            &SelfUpdateOptions {
                repo: String::from(DEFAULT_GITHUB_REPO),
                current_version: String::from("0.2.0"),
                target_version: None,
                force: false,
                dry_run: false,
                install_dir: tmp.path().to_path_buf(),
            },
        )
        .expect("self update succeeds");

        assert!(!report.skipped_up_to_date);
        assert_eq!(report.target_tag, "v0.3.0");
        assert_eq!(report.sha256.as_deref(), Some(archive_hash.as_str()));
        assert_eq!(report.replaced_files, vec!["pengj-env", "pengj-env-gui"]);
        assert_eq!(
            fs::read(tmp.path().join("pengj-env")).expect("read cli"),
            b"new-cli-v0.3.0"
        );
        assert_eq!(
            fs::read(tmp.path().join("pengj-env-gui")).expect("read gui"),
            b"new-gui-v0.3.0"
        );
    }

    #[test]
    fn self_update_rejects_corrupted_archive_and_preserves_existing_binaries() {
        let tmp = TempDir::new().expect("temp dir");
        let target = ReleaseTarget {
            os: "linux",
            arch: "x86_64",
            archive_ext: "tar.gz",
            binary_ext: "",
        };
        let asset_name = target.asset_name();
        let sums = format!(
            "{}  {asset_name}\n",
            "0000000000000000000000000000000000000000000000000000000000000000"
        );

        let base = "https://github.com/pengjiaxusz/pengj-env/releases/download/v0.3.0";
        let mut files = HashMap::new();
        files.insert(format!("{base}/SHA256SUMS.txt"), sums.into_bytes());
        files.insert(format!("{base}/{asset_name}"), b"tampered-bytes".to_vec());

        let transport = FakeTransport {
            latest_tag: String::from("v0.3.0"),
            files,
        };
        let extractor = FakeExtractor { entries: vec![] };

        fs::write(tmp.path().join("pengj-env"), b"intact-old-cli").expect("write old cli");

        let err = execute_self_update(
            &transport,
            &extractor,
            target,
            &SelfUpdateOptions {
                repo: String::from(DEFAULT_GITHUB_REPO),
                current_version: String::from("0.2.0"),
                target_version: None,
                force: false,
                dry_run: false,
                install_dir: tmp.path().to_path_buf(),
            },
        )
        .expect_err("must reject bad checksum");

        assert!(matches!(err, UpdateError::ChecksumMismatch { .. }));
        assert_eq!(
            fs::read(tmp.path().join("pengj-env")).expect("read cli"),
            b"intact-old-cli"
        );
    }

    #[test]
    fn self_update_skips_when_up_to_date_unless_forced() {
        let tmp = TempDir::new().expect("temp dir");
        let target = ReleaseTarget {
            os: "linux",
            arch: "x86_64",
            archive_ext: "tar.gz",
            binary_ext: "",
        };
        let transport = FakeTransport {
            latest_tag: String::from("v0.2.0"),
            files: HashMap::new(),
        };
        let extractor = FakeExtractor { entries: vec![] };

        let report = execute_self_update(
            &transport,
            &extractor,
            target,
            &SelfUpdateOptions {
                repo: String::from(DEFAULT_GITHUB_REPO),
                current_version: String::from("0.2.0"),
                target_version: None,
                force: false,
                dry_run: false,
                install_dir: tmp.path().to_path_buf(),
            },
        )
        .expect("up to date succeeds without download");
        assert!(report.skipped_up_to_date);
        assert!(report.replaced_files.is_empty());
    }
}
