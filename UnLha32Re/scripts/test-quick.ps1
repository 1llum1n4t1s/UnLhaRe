[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$TestProgram,
    [Parameter(Mandatory)][string]$RunnerPath,
    [Parameter(Mandatory)][string]$Oracle,
    [Parameter(Mandatory)][string]$Candidate,
    [Parameter(Mandatory)][string]$Workspace
)

# test.ps1 -Profile Quick から呼ぶ、開発中の短時間の関連回帰。
# 目的: 書庫解析・展開先・圧縮置換・ヘッダー書き込みといった変更の多い経路を、
# 各試験の既存引数で代表軸に絞って 10 分前後（並行負荷がなければ）で原版と比較する。
# 制約: 個々の試験の判定条件は変えず、軸（名前系列・方式・プロファイル・命令など）だけを減らす。
# 絞った軸と、ここに含めない試験（進捗・ダイアログ・中断の網羅、コードページ全組合せ、
# memory-methods / command-methods / attributes / open-state / archive-tails / rewrite 系など）は
# 未実行として扱い、修正群をまとめた時点で Full を完走する。
$ErrorActionPreference = 'Stop'
$timings = [Collections.Generic.List[object]]::new()
$total = [Diagnostics.Stopwatch]::StartNew()

# 各試験の所要時間を記録し、どこに時間がかかったかを最後に一覧できるようにする。
function Invoke-QuickStep([string]$Name, [scriptblock]$Body) {
    $watch = [Diagnostics.Stopwatch]::StartNew()
    & $Body
    $timings.Add([pscustomobject]@{ Name = $Name; Seconds = [math]::Round($watch.Elapsed.TotalSeconds, 1) })
}

function Join-Workspace([string]$Name) { Join-Path $Workspace $Name }

$common = @{ TestProgram = $TestProgram; Oracle = $Oracle; Candidate = $Candidate }

# 圧縮の読み取り失敗・一時書庫・置換・入力パスの区切り判定。
Invoke-QuickStep 'compression-system-error' {
    & (Join-Path $PSScriptRoot 'test-compression-system-error.ps1') @common `
        -Workspace (Join-Workspace 'compression-system-error') -ArchiveStates replace,append -Methods jm0
}
Invoke-QuickStep 'compression-error-recovery' {
    & (Join-Path $PSScriptRoot 'test-compression-error-recovery.ps1') @common `
        -Workspace (Join-Workspace 'compression-error-recovery')
}
Invoke-QuickStep 'wide-compression-selection' {
    & (Join-Path $PSScriptRoot 'test-wide-compression-selection.ps1') @common `
        -Workspace (Join-Workspace 'wide-compression-selection') -HeaderLevels 2
}
Invoke-QuickStep 'compression-temp-paths' {
    & (Join-Path $PSScriptRoot 'test-compression-temp-paths.ps1') @common `
        -Workspace (Join-Workspace 'compression-temp-paths')
}
Invoke-QuickStep 'wide-wildcard-switches' {
    & (Join-Path $PSScriptRoot 'test-wide-wildcard-switches.ps1') @common `
        -Workspace (Join-Workspace 'wide-wildcard-switches')
}
Invoke-QuickStep 'compression-commit-failure' {
    & (Join-Path $PSScriptRoot 'test-compression-commit-failure.ps1') -TestProgram $TestProgram `
        -Candidate $Candidate -Workspace (Join-Workspace 'compression-commit-failure')
}

# ヘッダー解析・CRC・短いヘッダー・level 3。後続の試験は header-crc-commands の fixture を使うため、
# 名前系列は ascii に揃える。
$headerCrcCommandsRoot = Join-Workspace 'header-crc-commands'
Invoke-QuickStep 'header-crc-search' {
    & (Join-Path $PSScriptRoot 'test-header-crc-search.ps1') @common -Workspace (Join-Workspace 'header-crc-search')
}
Invoke-QuickStep 'header-crc-commands' {
    & (Join-Path $PSScriptRoot 'test-header-crc-commands.ps1') @common -Workspace $headerCrcCommandsRoot `
        -Families ascii -NameModes 1 -ConfigurationNames plain,w64
}
Invoke-QuickStep 'command-short-headers' {
    & (Join-Path $PSScriptRoot 'test-command-short-headers.ps1') @common -Workspace (Join-Workspace 'command-short-headers')
}
$extractionBodyRoot = Join-Workspace 'level3-body-errors'
Invoke-QuickStep 'level3-body-errors' {
    & (Join-Path $PSScriptRoot 'test-level3-body-errors.ps1') @common -Level2Fixtures $headerCrcCommandsRoot `
        -Workspace $extractionBodyRoot -Families ascii -Commands l,t
}
Invoke-QuickStep 'extraction-header-modes' {
    & (Join-Path $PSScriptRoot 'test-extraction-header-errors.ps1') @common -Level2Fixtures $headerCrcCommandsRoot `
        -Groups crc -Families ascii -Methods 0 -NameModes 0,2 -ProfileNames w64,a32,reject `
        -FixtureNames ascii-jm0-h2-good,ascii-jm0-h3-middle,ascii-jm0-h3-all,ascii-jm0-h3-no-end `
        -Workspace (Join-Workspace 'extraction-header-modes')
}

# 旧形式の復号（静的 Huffman 等）。lx1 の境界 152 書庫が大半の時間を占めるため、
# 基本の 36 書庫（legacy 群）・検査モード 0・W API に絞る。境界群は Full で確認する。
Invoke-QuickStep 'legacy-methods' {
    & (Join-Path $PSScriptRoot 'test-legacy-methods.ps1') @common -Workspace (Join-Workspace 'legacy-methods') `
        -Groups legacy -CommandApis W -CheckModes 0
}

# 展開先ディレクトリの状態と閉じ込め。
Invoke-QuickStep 'extraction-directory-state' {
    & (Join-Path $PSScriptRoot 'test-extraction-directory-state.ps1') @common -RunnerPath $RunnerPath `
        -BodyDirectory $extractionBodyRoot -Workspace (Join-Workspace 'extraction-directory-state') `
        -Variants good,crc-first -Policies silent,keep-stop -Profiles w64
}

# 書庫内パス・安全性例外・メモリ不足境界。selection.lzh は Full と同じく原版で作る。
$memorySelectionRoot = Join-Workspace 'memory-selection'
& $TestProgram --create-memory-selection-fixture $Oracle $memorySelectionRoot
if ($LASTEXITCODE -ne 0) { throw 'メモリ展開 fixture の作成に失敗しました。' }
$memorySelectionArchive = Join-Path $memorySelectionRoot 'selection.lzh'
Invoke-QuickStep 'archive-paths' {
    & (Join-Path $PSScriptRoot 'test-archive-paths.ps1') @common -Workspace (Join-Workspace 'archive-paths') `
        -Archive $memorySelectionArchive
}
Invoke-QuickStep 'untrusted-input-safety' {
    & (Join-Path $PSScriptRoot 'test-untrusted-input-safety.ps1') -TestProgram $TestProgram -Candidate $Candidate `
        -Workspace (Join-Workspace 'untrusted-input-safety')
}
# 破損した Huffman 符号表の拒否と回復（候補単独、約20秒）。復号器の境界を触る変更の回帰に使う。
Invoke-QuickStep 'huffman-safety' {
    & (Join-Path $PSScriptRoot 'test-huffman-safety.ps1') -TestProgram $TestProgram -Candidate $Candidate `
        -Workspace (Join-Workspace 'huffman-safety')
}
$oracleCheckRoot = Join-Workspace 'check-archive-oracle'
& $TestProgram --check-archive-probe $Oracle $oracleCheckRoot | Out-Null
if ($LASTEXITCODE -ne 0) { throw '書庫検査 fixture の作成に失敗しました。' }
Invoke-QuickStep 'memory-failure' {
    & (Join-Path $PSScriptRoot 'test-memory-failure.ps1') @common -Runner $RunnerPath `
        -ValidArchive (Join-Path $oracleCheckRoot 'valid.lzh') `
        -Archives @('valid', 'truncated' | ForEach-Object { Join-Path $oracleCheckRoot ($_ + '.lzh') }) `
        -Workspace (Join-Workspace 'memory-failure-cases')
}

foreach ($timing in $timings) { Write-Host ("Quick timing: {0} {1}s" -f $timing.Name, $timing.Seconds) }
Write-Host ("Quick profile: {0} related regressions passed in {1:n0}s (representative axes only; not a full-matrix result)" -f `
    $timings.Count, $total.Elapsed.TotalSeconds)
