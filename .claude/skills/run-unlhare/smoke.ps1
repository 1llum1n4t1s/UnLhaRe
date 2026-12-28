#Requires -Version 7
# 64bit版 CLI をビルドし、%TEMP% の使い捨てフォルダーで作成 → 検査 → 一覧 → 展開 → 照合する (LHA と LHC)。
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

$project = (Resolve-Path (Join-Path $PSScriptRoot '..\..\..\UnLhaRe')).Path
$previousTarget = $env:CARGO_TARGET_DIR
$work = Join-Path ([IO.Path]::GetTempPath()) "run-unlhare-$([guid]::NewGuid().ToString('N'))"
Push-Location $project
try {
    $env:CARGO_TARGET_DIR = Join-Path $project 'build\cargo'
    cargo build --locked --release --bin unlhare-cli
    $cli = Join-Path $env:CARGO_TARGET_DIR 'release\unlhare-cli.exe'

    $source = Join-Path $work 'source'
    New-Item -ItemType Directory -Path (Join-Path $source 'sub') | Out-Null
    Set-Content (Join-Path $source 'text.txt') ('abcdefgh' * 2000)
    Set-Content (Join-Path $source 'sub\日本語.txt') '非 ASCII 名'

    function Get-Snapshot([string]$Root) {
        Get-ChildItem $Root -Recurse -File |
            ForEach-Object { '{0} {1}' -f [IO.Path]::GetRelativePath($Root, $_.FullName), (Get-FileHash $_.FullName).Hash } |
            Sort-Object
    }
    $expected = Get-Snapshot $source

    foreach ($kind in @(
            @{ Ext = 'lzh'; Prefix = '' },
            @{ Ext = 'lhc'; Prefix = 'lhc-' })) {
        $archive = Join-Path $work "out.$($kind.Ext)"
        $output = Join-Path $work "extract-$($kind.Ext)"
        New-Item -ItemType Directory -Path $output | Out-Null
        & $cli "$($kind.Prefix)create" $archive --source $source
        & $cli "$($kind.Prefix)test" $archive
        & $cli "$($kind.Prefix)list" $archive
        & $cli "$($kind.Prefix)extract" $archive --output $output
        $actual = Get-Snapshot $output
        if (Compare-Object $expected $actual) { throw "NG $($kind.Ext): 展開結果が一致しない`n$($actual -join "`n")" }
        "OK  $($kind.Ext): $((Get-Item $archive).Length) バイト、$($actual.Count) 件が一致"
    }
    'PASS'
}
finally {
    Pop-Location
    $env:CARGO_TARGET_DIR = $previousTarget
    if (Test-Path -LiteralPath $work) { Remove-Item -LiteralPath $work -Recurse -Force }
}
