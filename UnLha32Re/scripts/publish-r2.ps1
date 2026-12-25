#requires -Version 7.2
<#
.SYNOPSIS
署名済みの UnLha32Re 配布物（package-release.ps1 の出力）を Cloudflare R2（unlhare-updates / https://unlhare.kagayoi.com）へ配信する。

.DESCRIPTION
release.ps1 が作った署名済み ZIP とチェックサムを、UnLhaRe と同じバケットの unlha32re/<版>/ へ置く。
GitHub Release とタグは使わない。配布元は R2 だけで、README の導線も R2 の URL を指す。

置き場（バケット直下）:
  unlha32re/<ver>/UnLha32Re-win-x86.zip         版付き・不変（immutable）
  unlha32re/<ver>/UnLha32Re-win-x86.zip.sha256  版付き・不変（`<hash>  UnLha32Re-win-x86.zip`）

最新版を示す固定名のフィードは置かない（UnLha32Re は DLL を手で配置する配布物で、更新確認の取り込み側が無いため）。
そのため CDN の purge も要らない。README の URL は版を直接指すので、公開のたびに版を更新する。

DistDirectory（既定は artifacts\releases\<Version>）の中身は、上の2ファイルだけに厳密一致させる。
配信前に、実物が公開できる状態かを何も書く前に検査する:
  - ZIP のハッシュとチェックサムの完全一致（正規形）。
  - ZIP の先頭フォルダーが UnLha32Re-<Version>/ で、DLL・LICENSE・第三者告知・対応ソース・README がそろっている。
  - ZIP 内の DLL の Authenticode 署名が有効で、互換バージョンが 3.00.0.5。
  - ルートの VERSION が -Version と一致する。

配信の順序と安全策:
  1. 上の検査と、bucket の権限確認を、何も書く前に行う。
  2. ZIP -> チェックサムの順で置く。チェックサムだけが先に公開されない。同じキーが既にあって内容が同一なら
     成功（unchanged、再実行を許す）。内容が違えば上書きせず失敗する
     （署名のタイムスタンプが変わる再ビルドで、同じ版の別内容を上げない）。
  3. 公開 URL（Cloudflare 経由）から取り直して照合する。

失敗は例外（throw）で知らせる。呼び出し側で $LASTEXITCODE を確認しないこと。

認証: 環境変数 CLOUDFLARE_API_TOKEN（R2 書込み権限）。値はコマンドの引数に渡さず、画面にも出さない。
転送実装は UnLhaRe と同じ R2Distribution.Common.ps1 / R2Transfer.Core.cs を、UnLhaRe\scripts から読み込む
（複数リポジトリに同じ内容があるため、ここへコピーを増やさない。UnLhaRe\AGENTS.md 参照）。
#>
[CmdletBinding()]
param(
    # 配信する版（例 1.0.1）。ルートの VERSION と一致していること。
    [Parameter(Mandatory)][string]$Version,
    # package-release.ps1 の出力フォルダー。既定は artifacts\releases\<Version>。
    [string]$DistDirectory = '',
    [string]$Bucket = 'unlhare-updates',
    [string]$BaseUrl = 'https://unlhare.kagayoi.com',
    # Cloudflare アカウント ID（秘密ではない。UnLhaRe・Sigilune・Edictora と同じアカウント）。
    [string]$AccountId = '10901bfadbf1005164774a7350082985',
    # 入力検査だけを行い、ネットワークへは一切接続しない（ローカル検証用）。
    [switch]$ValidateOnly
)

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest

$projectRoot = [IO.Path]::GetFullPath((Join-Path $PSScriptRoot '..'))
$repositoryRoot = [IO.Path]::GetFullPath((Join-Path $projectRoot '..'))

if ($Version -cnotmatch '^\d+\.\d+\.\d+$') { throw "版は 1.2.3 の形式で指定してください: $Version" }
$BaseUrl = $BaseUrl.TrimEnd('/')
if ($BaseUrl -notmatch '^https://') { throw "BaseUrl は https にしてください: $BaseUrl" }

$versionFile = Join-Path $repositoryRoot 'VERSION'
$repositoryVersion = [IO.File]::ReadAllText($versionFile).Trim()
if ($repositoryVersion -cne $Version) { throw "ルートの VERSION ($repositoryVersion) が配信する版 ($Version) と一致しません。" }

if (-not $DistDirectory) { $DistDirectory = Join-Path $projectRoot "artifacts\releases\$Version" }
$dist = Get-Item -LiteralPath $DistDirectory -ErrorAction Stop
if (-not $dist.PSIsContainer) { throw "DistDirectory がフォルダーではありません: $DistDirectory" }

$zipName = 'UnLha32Re-win-x86.zip'
$sumName = "$zipName.sha256"
$prefix = "UnLha32Re-$Version"

# --- 入力検査 ------------------------------------------------------------------------------------
$present = @(Get-ChildItem -LiteralPath $dist.FullName -Force)
if ($present | Where-Object { $_.PSIsContainer }) { throw 'DistDirectory にサブフォルダーがあります。' }
$presentNames = @($present | ForEach-Object Name)
foreach ($name in @($zipName, $sumName)) {
    if ($presentNames -cnotcontains $name) { throw "必要なファイルがありません: $name" }
}
$unexpected = @($presentNames | Where-Object { @($zipName, $sumName) -cnotcontains $_ })
if ($unexpected.Count -gt 0) { throw "DistDirectory に想定外のファイルがあります: $($unexpected -join ', ')" }

$zipPath = Join-Path $dist.FullName $zipName
$sumPath = Join-Path $dist.FullName $sumName
$zipHash = (Get-FileHash -LiteralPath $zipPath -Algorithm SHA256).Hash.ToLowerInvariant()
$sumText = [IO.File]::ReadAllText($sumPath, [Text.UTF8Encoding]::new($false, $true))
if ($sumText -cne "$zipHash  $zipName`r`n") { throw "$sumName が ZIP の実ハッシュと正規形で一致しません。" }

Add-Type -AssemblyName System.IO.Compression.FileSystem
$extractRoot = Join-Path ([IO.Path]::GetTempPath()) ('unlha32re-publish-' + [guid]::NewGuid().ToString('N'))
[IO.Directory]::CreateDirectory($extractRoot) | Out-Null
try {
    $archive = [IO.Compression.ZipFile]::OpenRead($zipPath)
    try {
        $entries = @($archive.Entries | ForEach-Object FullName)
        foreach ($entry in $entries) {
            if (-not $entry.StartsWith("$prefix/", [StringComparison]::Ordinal)) { throw "ZIP に先頭フォルダー $prefix/ の外のエントリがあります: $entry" }
        }
        foreach ($required in @('bin/UNLHA32RE.DLL', 'LICENSE', 'THIRD_PARTY_NOTICES.md', 'README.md', 'COMPATIBILITY.md', 'README.txt', 'SHA256SUMS.txt')) {
            if ($entries -cnotcontains "$prefix/$required") { throw "ZIP に必要なエントリがありません: $prefix/$required" }
        }
        if (-not ($entries | Where-Object { $_.StartsWith("$prefix/source/", [StringComparison]::Ordinal) })) { throw 'ZIP に対応ソース (source/) がありません。' }
        # 公開先は不変なので、ZIP 同梱の README.md が今回の版の配布 URL を指していることを公開前に確かめる。
        $readmeEntry = $archive.GetEntry("$prefix/README.md")
        $readmeReader = [IO.StreamReader]::new($readmeEntry.Open(), [Text.UTF8Encoding]::new($false, $true))
        try { $readmeText = $readmeReader.ReadToEnd() } finally { $readmeReader.Dispose() }
        if (-not $readmeText.Contains("unlha32re/$Version/UnLha32Re-win-x86.zip")) {
            throw "ZIP 同梱の README.md が unlha32re/$Version/ の配布 URL を指していません。VERSION を上げるコミットで README も更新してから release.ps1 を実行してください。"
        }
        $archiveComment = $archive.Comment
        $dllEntry = $archive.GetEntry("$prefix/bin/UNLHA32RE.DLL")
        $dllPath = Join-Path $extractRoot 'UNLHA32RE.DLL'
        [IO.Compression.ZipFileExtensions]::ExtractToFile($dllEntry, $dllPath)
    } finally {
        $archive.Dispose()
    }
    $signature = Get-AuthenticodeSignature -LiteralPath $dllPath
    if ($signature.Status -ne [Management.Automation.SignatureStatus]::Valid) { throw "ZIP 内の DLL の署名が有効ではありません: $($signature.Status)" }
    $dllVersion = (Get-Item -LiteralPath $dllPath).VersionInfo.FileVersion
    if ($dllVersion -cne '3.00.0.5') { throw "ZIP 内の DLL の互換バージョンが不正です: $dllVersion" }
} finally {
    Remove-Item -LiteralPath $extractRoot -Recurse -Force -ErrorAction SilentlyContinue
}
Write-Host "package ok: UnLha32Re $Version"
Write-Host "  $zipHash  $zipName"
Write-Host "  source commit: $archiveComment"

if ($ValidateOnly) {
    Write-Host 'ValidateOnly: ネットワークへは接続していません。'
    return
}

if (-not $env:CLOUDFLARE_API_TOKEN) { throw 'CLOUDFLARE_API_TOKEN が設定されていません。' }
$common = Join-Path $repositoryRoot 'UnLhaRe\scripts\R2Distribution.Common.ps1'
if (-not (Test-Path -LiteralPath $common)) { throw "R2 の転送実装が見つかりません: $common" }
. $common

$api = 'https://api.cloudflare.com/client/v4'
$headers = @{ Authorization = "Bearer $($env:CLOUDFLARE_API_TOKEN)" }

# --- 書く前の権限確認（途中まで公開された状態を防ぐ） -----------------------------------------
$bucketResponse = Invoke-RestMethod -Uri "$api/accounts/$AccountId/r2/buckets/$([uri]::EscapeDataString($Bucket))" `
    -Headers $headers -TimeoutSec 30 -MaximumRedirection 0
if (-not $bucketResponse.success -or $bucketResponse.result.name -cne $Bucket) { throw "R2 の bucket '$Bucket' が見つかりません。" }

# --- 版付き（不変）ファイルを置く。ZIP を先、チェックサムを後 -------------------------------------
$uploads = @(
    @{ File = $zipPath; Key = "unlha32re/$Version/$zipName"; Type = 'application/zip' },
    @{ File = $sumPath; Key = "unlha32re/$Version/$sumName"; Type = 'text/plain; charset=utf-8' }
)
$immutableCache = 'public, max-age=31536000, immutable'
foreach ($item in $uploads) {
    $result = Publish-R2Object -AccountId $AccountId -Bucket $Bucket -FilePath $item.File -Key $item.Key `
        -ApiToken $env:CLOUDFLARE_API_TOKEN -ContentType $item.Type -CacheControl $immutableCache -Immutable
    Write-Host ("  {0}  {1}" -f $(if ($result.Changed) { 'uploaded ' } else { 'unchanged' }), $item.Key)
}

# --- 公開 URL から取り直して照合 -----------------------------------------------------------------
$work = Join-Path ([IO.Path]::GetTempPath()) ('unlha32re-verify-' + [guid]::NewGuid().ToString('N'))
[IO.Directory]::CreateDirectory($work) | Out-Null
try {
    foreach ($item in $uploads) {
        $publicFile = Join-Path $work ([IO.Path]::GetFileName($item.Key))
        Invoke-WebRequest -Uri "$BaseUrl/$($item.Key)" -OutFile $publicFile -MaximumRedirection 0 -TimeoutSec 600
        $expected = (Get-FileHash -LiteralPath $item.File -Algorithm SHA256).Hash
        if ((Get-FileHash -LiteralPath $publicFile -Algorithm SHA256).Hash -cne $expected) {
            throw "$BaseUrl/$($item.Key) が配信したファイルと一致しません。"
        }
    }
} finally {
    Remove-Item -LiteralPath $work -Recurse -Force -ErrorAction SilentlyContinue
}
Write-Host "public URL verified: $BaseUrl/unlha32re/$Version/"
Write-Host "published UnLha32Re $Version to $BaseUrl"
