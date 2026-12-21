# .pengj-templates/just/rust-ci.just — 本机声明式测试分区配方（rust-ci 层托管）
# 列出所有声明式测试分区及其包含的 crate
list-partitions:
    @pengj-templates-cli test-part list --dir .

# 执行单个声明式测试分区（例如 just test-part core）
[windows]
test-part NAME *ARGS:
    @$d = if (Get-Command pengj-templates-cli -ErrorAction SilentlyContinue) { pengj-templates-cli worktree target-dir --dir . 2>$null }; $env:CARGO_TARGET_DIR = if ($LASTEXITCODE -eq 0 -and $d) { $d } elseif ($env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR } else { 'target' }; pengj-templates-cli test-part run --dir . --partition {{NAME}} --profile default --bque -- {{ARGS}}
[unix]
test-part NAME *ARGS:
    @CARGO_TARGET_DIR="$(command -v pengj-templates-cli >/dev/null 2>&1 && pengj-templates-cli worktree target-dir --dir . 2>/dev/null || printf '%s' "${CARGO_TARGET_DIR:-target}")" pengj-templates-cli test-part run --dir . --partition {{NAME}} --profile default -- {{ARGS}}

# 按需测试：基于 Cargo 反向依赖图自动只跑受本地改动影响的分区（支持 --dry-run / --base <ref> / --with-doc）
[windows]
test-pr *ARGS:
    @pengj-templates-cli test-part affected --dir . --profile pr {{ARGS}}

test-affected *ARGS:
    @$d = if (Get-Command pengj-templates-cli -ErrorAction SilentlyContinue) { pengj-templates-cli worktree target-dir --dir . 2>$null }; $env:CARGO_TARGET_DIR = if ($LASTEXITCODE -eq 0 -and $d) { $d } elseif ($env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR } else { 'target' }; pengj-templates-cli test-part affected --dir . --profile pr --bque {{ARGS}}
[unix]
test-affected *ARGS:
    @CARGO_TARGET_DIR="$(command -v pengj-templates-cli >/dev/null 2>&1 && pengj-templates-cli worktree target-dir --dir . 2>/dev/null || printf '%s' "${CARGO_TARGET_DIR:-target}")" pengj-templates-cli test-part affected --dir . --profile pr {{ARGS}}
