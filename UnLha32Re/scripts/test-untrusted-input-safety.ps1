[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$TestProgram,
    [Parameter(Mandatory)][string]$Candidate,
    [Parameter(Mandatory)][string]$Workspace
)

$ErrorActionPreference = 'Stop'
$TestProgram = (Resolve-Path -LiteralPath $TestProgram).Path
$Candidate = (Resolve-Path -LiteralPath $Candidate).Path
$runner = Join-Path (Split-Path $TestProgram) 'DesktopRunner.exe'
$Workspace = [IO.Path]::GetFullPath($Workspace)
if (Test-Path -LiteralPath $Workspace) { throw '新しい試験領域が必要です。' }
New-Item -ItemType Directory -Path $Workspace | Out-Null

function Get-LhaCrc([byte[]]$Bytes) {
    [uint32]$crc = 0
    foreach ($value in $Bytes) {
        $crc = $crc -bxor $value
        for ($bit = 0; $bit -lt 8; ++$bit) {
            $crc = if ($crc -band 1) { ($crc -shr 1) -bxor 0xa001 } else { $crc -shr 1 }
        }
    }
    return [uint16]$crc
}

function Write-Level0Fixture([string]$Path, [string]$Name, [byte[]]$Body) {
    [byte[]]$leaf = [Text.Encoding]::ASCII.GetBytes($Name)
    [byte[]]$header = @(0, 0) + [Text.Encoding]::ASCII.GetBytes('-lh0-') +
        [BitConverter]::GetBytes([uint32]$Body.Length) + [BitConverter]::GetBytes([uint32]$Body.Length) +
        [byte[]]@(0, 0, 0, 0, 32, 0, $leaf.Length) + $leaf +
        [BitConverter]::GetBytes((Get-LhaCrc $Body))
    $header[0] = $header.Length - 2
    $sum = 0
    foreach ($value in $header[2..($header.Length - 1)]) { $sum = ($sum + $value) -band 255 }
    $header[1] = $sum
    [IO.File]::WriteAllBytes($Path, [byte[]]($header + $Body + [byte[]]@(0)))
}

# OpenArchive は拡張ヘッダーの上限違反を DLL のエラーへ閉じ込め、ホストを終了させない。
$oversized = Join-Path $Workspace 'oversized-extension.lzh'
[byte[]]$bytes = New-Object byte[] 5027
[BitConverter]::GetBytes([uint16]5026).CopyTo($bytes, 0)
[Text.Encoding]::ASCII.GetBytes('-lh0-').CopyTo($bytes, 2)
$bytes[19] = 32
$bytes[20] = 2
[BitConverter]::GetBytes([uint16]5000).CopyTo($bytes, 24)
$bytes[26] = 1
[IO.File]::WriteAllBytes($oversized, $bytes)
$openRows = @(& $runner --timeout-seconds 20 $TestProgram $Candidate $oversized)
if ($LASTEXITCODE -ne 0 -or $openRows -notcontains 'open=0') {
    throw '巨大拡張ヘッダーで OpenArchive のホストが終了しました。'
}

# Windows の予約デバイス名は、拡張子付きでも通常の展開先として開かない。
$deviceRoot = Join-Path $Workspace 'devices'
New-Item -ItemType Directory -Path $deviceRoot | Out-Null
[byte[]]$payload = @(0x73, 0x61, 0x66, 0x65)
foreach ($name in 'CON', 'CON.txt', 'NUL.dat', 'AUX', 'PRN.log', 'COM1.bin', 'LPT9') {
    $caseRoot = Join-Path $deviceRoot ($name.Replace('.', '-'))
    $output = Join-Path $caseRoot 'out'
    New-Item -ItemType Directory -Path $output -Force | Out-Null
    $archive = Join-Path $caseRoot 'input.lzh'
    Write-Level0Fixture $archive $name $payload
    $command = 'x -y1 -n1 -gm1 "' + $archive + '" "' + $output.Replace('\', '/') + '/"'
    $rows = @(& $runner --timeout-seconds 20 $TestProgram --command-probe $Candidate $command)
    if ($LASTEXITCODE -ne 0 -or $rows -contains 'result=0' -or
        @(Get-ChildItem -LiteralPath $output -Force).Count -ne 0) {
        throw "予約デバイス名を展開しました: $name / $($rows -join ';')"
    }
}
foreach ($name in 'CONX.txt', 'COM10.bin') {
    $caseRoot = Join-Path $deviceRoot ($name.Replace('.', '-'))
    $output = Join-Path $caseRoot 'out'
    New-Item -ItemType Directory -Path $output -Force | Out-Null
    $archive = Join-Path $caseRoot 'input.lzh'
    Write-Level0Fixture $archive $name $payload
    $command = 'x -y1 -n1 -gm1 "' + $archive + '" "' + $output.Replace('\', '/') + '/"'
    $rows = @(& $runner --timeout-seconds 20 $TestProgram --command-probe $Candidate $command)
    if ($LASTEXITCODE -ne 0 -or $rows -notcontains 'result=0' -or
        -not (Test-Path -LiteralPath (Join-Path $output $name))) {
        throw "通常名の展開を拒否しました: $name / $($rows -join ';')"
    }
}

# 32 ビット時刻が負値へ見える level-2 項目も、一覧表示で localtime を参照しない。
$listArchive = Join-Path $Workspace 'negative-list-time.lzh'
[byte[]]$listName = [Text.Encoding]::ASCII.GetBytes('future.txt')
$extensionSize = 1 + $listName.Length + 2
$headerSize = 26 + $extensionSize
[byte[]]$listBytes = New-Object byte[] ($headerSize + 1)
[BitConverter]::GetBytes([uint16]$headerSize).CopyTo($listBytes, 0)
[Text.Encoding]::ASCII.GetBytes('-lh0-').CopyTo($listBytes, 2)
[BitConverter]::GetBytes([Convert]::ToUInt32('ffffffff', 16)).CopyTo($listBytes, 15)
$listBytes[19] = 32
$listBytes[20] = 2
$listBytes[23] = [byte][char]'M'
[BitConverter]::GetBytes([uint16]$extensionSize).CopyTo($listBytes, 24)
$listBytes[26] = 1
$listName.CopyTo($listBytes, 27)
[IO.File]::WriteAllBytes($listArchive, $listBytes)
foreach ($commandName in 'l', 'v') {
    $listCommand = $commandName + ' -gm1 "' + $listArchive + '"'
    $rows = @(& $runner --timeout-seconds 20 $TestProgram --command-probe $Candidate $listCommand)
    if ($LASTEXITCODE -ne 0 -or @($rows -match '^result=').Count -ne 1) {
        throw "範囲外日時の一覧表示に失敗しました: $commandName / $($rows -join ';')"
    }
}

# level 0/1 の DOS 日時は表現範囲へ固定し、localtime の範囲外でもクラッシュしない。
$timeRoot = Join-Path $Workspace 'times'
New-Item -ItemType Directory -Path $timeRoot | Out-Null
$source = Join-Path $timeRoot 'source.txt'
[IO.File]::WriteAllText($source, 'time')
$timeCases = @(
    @{ Name = 'minimum'; Time = [datetime]'1960-01-01T00:00:00Z'; Stamp = [uint32]0 },
    @{ Name = 'maximum'; Time = [datetime]'2200-01-01T00:00:00Z'; Stamp = [Convert]::ToUInt32('ff9fbf7d', 16) }
)
foreach ($case in $timeCases) {
    foreach ($level in 0, 1) {
        [IO.File]::SetLastWriteTimeUtc($source, $case.Time)
        $archive = Join-Path $timeRoot ($case.Name + '-h' + $level + '.lzh')
        $command = 'a -h' + $level + ' -y1 -gm1 "' + $archive + '" "' + $source + '"'
        $rows = @(& $runner --timeout-seconds 20 $TestProgram --command-probe $Candidate $command)
        if ($LASTEXITCODE -ne 0 -or $rows -notcontains 'result=0' -or
            -not (Test-Path -LiteralPath $archive)) {
            throw "範囲外日時の圧縮に失敗しました: $($case.Name)/h$level / $($rows -join ';')"
        }
        [byte[]]$archiveBytes = [IO.File]::ReadAllBytes($archive)
        if ($archiveBytes.Length -lt 21 -or $archiveBytes[20] -ne $level -or
            [BitConverter]::ToUInt32($archiveBytes, 15) -ne $case.Stamp) {
            throw "DOS 日時のクランプ結果が不正です: $($case.Name)/h$level"
        }
    }
}

# ---- セキュリティ監査 run-1 の上位 4 件の回帰試験 ----

# level 0 の項目（ヘッダーと本文）を作る。original は本文長と別に指定できる。
function New-Level0Member([string]$Name, [uint32]$Original, [byte[]]$Body) {
    [byte[]]$leaf = [Text.Encoding]::ASCII.GetBytes($Name)
    [byte[]]$header = @(0, 0) + [Text.Encoding]::ASCII.GetBytes('-lh0-') +
        [BitConverter]::GetBytes([uint32]$Body.Length) + [BitConverter]::GetBytes($Original) +
        [byte[]]@(0, 0, 0, 0, 32, 0, $leaf.Length) + $leaf +
        [BitConverter]::GetBytes((Get-LhaCrc $Body))
    $header[0] = $header.Length - 2
    $sum = 0
    foreach ($value in $header[2..($header.Length - 1)]) { $sum = ($sum + $value) -band 255 }
    $header[1] = $sum
    return [byte[]]($header + $Body)
}

# level 2 の空項目（本文 0 バイト）を、指定した拡張ヘッダー列で作る。
# Method はディレクトリ項目なら '-lhd-'、Os は OS 識別子（'M' = MS-DOS、'U' = UNIX）。
# UnixTime は level 2 の更新日時（UNIX 時刻）。
function New-Level2Member([object[]]$Extensions, [string]$Method = '-lh0-', [char]$Os = 'M', [uint32]$UnixTime = 0) {
    # 先頭にヘッダー CRC 拡張（0x00）を置き、全体を組んだ後に CRC を埋める。
    $Extensions = @(@{ Type = 0; Data = [byte[]]@(0, 0) }) + $Extensions
    $body = New-Object System.Collections.Generic.List[byte]
    foreach ($ext in $Extensions) {
        [byte[]]$data = $ext.Data
        $body.Add([byte]$ext.Type)
        $body.AddRange($data)
        $body.AddRange([BitConverter]::GetBytes([uint16]0))  # 次の拡張長（後で埋める）
    }
    [byte[]]$exts = $body.ToArray()
    # 各拡張の末尾にある「次の拡張長」を、次の拡張の全長で埋める。
    $offset = 0
    for ($i = 0; $i -lt $Extensions.Count; ++$i) {
        $size = 1 + ([byte[]]$Extensions[$i].Data).Length + 2
        $next = if ($i + 1 -lt $Extensions.Count) { 1 + ([byte[]]$Extensions[$i + 1].Data).Length + 2 } else { 0 }
        [BitConverter]::GetBytes([uint16]$next).CopyTo($exts, $offset + $size - 2)
        $offset += $size
    }
    $first = 1 + ([byte[]]$Extensions[0].Data).Length + 2
    $headerSize = 26 + $exts.Length
    [byte[]]$fixed = New-Object byte[] 26
    [BitConverter]::GetBytes([uint16]$headerSize).CopyTo($fixed, 0)
    [Text.Encoding]::ASCII.GetBytes($Method).CopyTo($fixed, 2)
    [BitConverter]::GetBytes($UnixTime).CopyTo($fixed, 15)
    $fixed[19] = 32
    $fixed[20] = 2
    $fixed[23] = [byte]$Os
    [BitConverter]::GetBytes([uint16]$first).CopyTo($fixed, 24)
    [byte[]]$member = $fixed + $exts
    # CRC 欄（固定部 26 バイト + 型 1 バイトの直後）を 0 のまま計算した値で埋める。
    [BitConverter]::GetBytes((Get-LhaCrc $member)).CopyTo($member, 27)
    return $member
}

function Get-UnicodeBytes([string]$Text) {
    return [Text.Encoding]::Unicode.GetBytes($Text.Replace('\', [string][char]0xffff))
}

# (1) y/j -x1 の書き換えで、書庫由来の Unicode 名・ディレクトリ（各 1023 語）が
#     write_header の data[4096] を超えても、ホストを壊さずエラーで戻る。
$writerRoot = Join-Path $Workspace 'header-writer'
New-Item -ItemType Directory -Path $writerRoot | Out-Null
$longText = [string]::new([char]0xAC00, 1023)
[byte[]]$longMember = New-Level2Member @(
    @{ Type = 1; Data = [Text.Encoding]::ASCII.GetBytes('a') },
    @{ Type = 0x44; Data = [Text.Encoding]::Unicode.GetBytes($longText) },
    @{ Type = 0x45; Data = [Text.Encoding]::Unicode.GetBytes($longText) })
foreach ($writerCase in @(
    @{ Name = 'y'; Command = { param($a) 'y -x1 -gm1 "' + $a + '"' } },
    @{ Name = 'j'; Command = { param($a) 'j -x1 -gm1 "' + (Join-Path $writerRoot 'joined.lzh') + '" "' + $a + '"' } })) {
    $archive = Join-Path $writerRoot ($writerCase.Name + '-long-unicode.lzh')
    [byte[]]$original = [byte[]]($longMember + [byte[]]@(0))
    [IO.File]::WriteAllBytes($archive, $original)
    $command = & $writerCase.Command $archive
    $rows = @(& $runner --timeout-seconds 20 $TestProgram --command-probe $Candidate $command)
    if ($LASTEXITCODE -ne 0 -or @($rows -match '^result=').Count -ne 1 -or $rows -contains 'result=0') {
        throw "長い Unicode 拡張の書き換えでホストが異常終了したか成功扱いになりました: $($writerCase.Name) / exit=$LASTEXITCODE / $($rows -join ';')"
    }
    # 失敗理由が書込みヘッダーの上限であること（別の理由での拒否を合格にしない）と、
    # README の約束どおり元書庫を保持し、j の出力書庫を作らないことを確かめる。
    # 上限超過は WriteHeaderGuarded の失敗として ERROR_CANNOT_WRITE(0x8013 = 32787) になる。
    # 解析失敗なら別のコードになり、下の対照ケースで fixture 自体が解析できることも確かめる。
    if ($rows -notcontains 'result=32787') {
        throw "長い Unicode 拡張の書き換えが、ヘッダー上限以外の理由で失敗しました: $($writerCase.Name) / $($rows -join ';')"
    }
    if (-not [Linq.Enumerable]::SequenceEqual([byte[]][IO.File]::ReadAllBytes($archive), $original) -or
        (Test-Path -LiteralPath (Join-Path $writerRoot 'joined.lzh'))) {
        throw "ヘッダー上限で失敗した書き換えが書庫を変更しました: $($writerCase.Name)"
    }
}
# 対照: 上限に届かない短い Unicode 名なら、同じ y -x1 の書き換えは成功する（fixture 自体が解析可能）。
$shortArchive = Join-Path $writerRoot 'y-short-unicode.lzh'
[IO.File]::WriteAllBytes($shortArchive, [byte[]]((New-Level2Member @(
    @{ Type = 1; Data = [Text.Encoding]::ASCII.GetBytes('a') },
    @{ Type = 0x44; Data = [Text.Encoding]::Unicode.GetBytes([string]::new([char]0xAC00, 8)) })) + [byte[]]@(0)))
$rows = @(& $runner --timeout-seconds 20 $TestProgram --command-probe $Candidate ('y -x1 -gm1 "' + $shortArchive + '"'))
if ($LASTEXITCODE -ne 0 -or $rows -notcontains 'result=0') {
    throw "上限未満の Unicode 名の書き換えに失敗しました: $($rows -join ';')"
}
$leftovers = @(Get-ChildItem -LiteralPath $writerRoot -File | Where-Object { $_.Extension -ne '.lzh' })
if ($leftovers.Count -ne 0) { throw "書き換えの一時ファイルが残りました: $($leftovers.Name -join ', ')" }

# (2) 展開先オペランドなしの x で、Unicode ディレクトリのドライブ指定付き名前を
#     絶対パスとして書き込まない（ルートを除いた相対名としてカレントへ展開する）。
$driveRoot = Join-Path $Workspace 'drive-qualified'
$driveCwd = Join-Path $driveRoot 'cwd'
$outside = Join-Path $driveRoot 'outside'
New-Item -ItemType Directory -Path $driveCwd, $outside | Out-Null
$driveArchive = Join-Path $driveRoot 'drive.lzh'
[byte[]]$driveMember = New-Level2Member @(
    @{ Type = 1; Data = [Text.Encoding]::ASCII.GetBytes('probe.txt') },
    @{ Type = 0x45; Data = (Get-UnicodeBytes ($outside + '\')) })
[IO.File]::WriteAllBytes($driveArchive, [byte[]]($driveMember + [byte[]]@(0)))
# PowerShell は外部コマンド起動時に $PWD を作業ディレクトリとして渡すため、Push-Location で切り替える。
Push-Location -LiteralPath $driveCwd
try {
    $rows = @(& $runner --timeout-seconds 20 $TestProgram --command-probe $Candidate ('x -gm1 "' + $driveArchive + '"'))
} finally {
    Pop-Location
}
# 外へ書かないことに加え、ルートを除いた相対名としてカレント配下へ展開されたことも確かめる。
$relativeOutside = $outside.Substring([IO.Path]::GetPathRoot($outside).Length)
if ($LASTEXITCODE -ne 0 -or (Test-Path -LiteralPath (Join-Path $outside 'probe.txt')) -or
    -not (Test-Path -LiteralPath (Join-Path (Join-Path $driveCwd $relativeOutside) 'probe.txt'))) {
    throw "ドライブ指定付きの書庫内名を展開先外の絶対パスへ書き込みました: $($rows -join ';')"
}

# (3) t の読み取り失敗後の再走査（ガード外）で、不正な後続ヘッダーがあってもホストが exit しない。
$rescanArchive = Join-Path $Workspace 'rescan-exit.lzh'
[byte[]]$shortBody = @(0x61, 0x62, 0x63, 0x64)
[byte[]]$first = New-Level0Member 'first.txt' 0x10000 $shortBody
# header_size=22・name_length=1 で extend_size が -1 になり、get_header が exit(1) する level 0 ヘッダー。
[byte[]]$bad = @(22, 0) + [Text.Encoding]::ASCII.GetBytes('-lh0-') + (New-Object byte[] 12) +
    [byte[]]@(32, 0, 1, [byte][char]'a', 0)
$sum = 0
foreach ($value in $bad[2..23]) { $sum = ($sum + $value) -band 255 }
$bad[1] = $sum
[IO.File]::WriteAllBytes($rescanArchive, [byte[]]($first + $bad + [byte[]]@(0)))
$rows = @(& $runner --timeout-seconds 20 $TestProgram --command-probe $Candidate ('t -gm1 "' + $rescanArchive + '"'))
if ($LASTEXITCODE -ne 0 -or @($rows -match '^result=').Count -ne 1) {
    throw "t の再走査でホストが終了しました: exit=$LASTEXITCODE / $($rows -join ';')"
}

# (4) MZ 先頭の保存先へ written 付きの UnlhaCompressMemW を行っても、事後走査でホストが exit しない。
$memoryRoot = Join-Path $Workspace 'compress-mem-sfx'
$memoryTemp = Join-Path $memoryRoot 'temp'
New-Item -ItemType Directory -Path $memoryTemp -Force | Out-Null
[byte[]]$stub = New-Object byte[] 0x200
$stub[0] = [byte][char]'M'
$stub[1] = [byte][char]'Z'
$stub[20] = 0      # level 0 として解析される位置
$stub[21] = 0xff   # name_length: extend_size が -2 以外の負値になる
# header_size は 'M'(77)、checksum は 'Z'(0x5A)。オフセット 2..78 の和を 0x5A にそろえる。
$sum = 0
foreach ($value in $stub[2..78]) { $sum = ($sum + $value) -band 255 }
$stub[40] = [byte]((0x5A - $sum + 256) -band 255)
$sfxTarget = Join-Path $memoryRoot 'target.lzh'
[IO.File]::WriteAllBytes($sfxTarget, [byte[]]($stub + (New-Level0Member 'inner.txt' 4 $shortBody) + [byte[]]@(0)))
$previousTemp = $env:TEMP
$previousTmp = $env:TMP
try {
    $env:TEMP = $memoryTemp
    $env:TMP = $memoryTemp
    $rows = @(& $runner --timeout-seconds 20 $TestProgram --compress-mem-written-probe $Candidate ('"' + $sfxTarget + '" "dummy.txt"'))
} finally {
    $env:TEMP = $previousTemp
    $env:TMP = $previousTmp
}
if ($LASTEXITCODE -ne 0 -or @($rows -match '^result=').Count -ne 1) {
    throw "MZ 先頭の保存先への CompressMemW でホストが終了しました: exit=$LASTEXITCODE / $($rows -join ';')"
}
# (K1) 追加データが失われないこと。A 版と同じ規則で、MZ 先頭の保存先（拡張子 .lzh）は
# その名前自体へ出力されるため、成功を返したなら保存先に追加項目が入っている。TEMP に残骸を残さない。
$tempLeftovers = @(Get-ChildItem -LiteralPath $memoryTemp -Force)
if ($tempLeftovers.Count -ne 0) {
    throw "CompressMemW が TEMP に一時書庫を残しました: $($tempLeftovers.Name -join ', ')"
}
if ($rows -notcontains 'result=0') {
    throw "MZ 先頭の保存先への CompressMemW が成功しませんでした: $($rows -join ';')"
}
$listRows = @(& $runner --timeout-seconds 20 $TestProgram --command-probe $Candidate ('l -gm1 "' + $sfxTarget + '"'))
if (-not (($listRows -join ';') -match 'dummy\.txt')) {
    throw "CompressMemW が成功を返したのに追加項目が保存先にありません: $($listRows -join ';')"
}

# (B-3) A 版も、既存の保存先が SFX（.exe）なら、実際の出力先（拡張子を .lzh に替えた書庫）から
# 圧縮後のサイズ（written）を求める。SFX 本体（未更新、MZ 先頭）を走査して 0 を返さない。
$memoryRootA = Join-Path $Workspace 'compress-mem-sfx-a'
New-Item -ItemType Directory -Path $memoryRootA | Out-Null
[byte[]]$stubA = New-Object byte[] 0x200
$stubA[0] = [byte][char]'M'
$stubA[1] = [byte][char]'Z'
$sfxTargetA = Join-Path $memoryRootA 'target-a.exe'
[IO.File]::WriteAllBytes($sfxTargetA, [byte[]]($stubA + (New-Level0Member 'inner.txt' 4 $shortBody) + [byte[]]@(0)))
$rowsA = @(& $runner --timeout-seconds 20 $TestProgram --compress-mem-written-probe-a $Candidate ('"' + $sfxTargetA + '" "dummy-a.txt"'))
$writtenA = @($rowsA -match '^written=([0-9]+)$')
$lzhA = Join-Path $memoryRootA 'target-a.lzh'
if ($LASTEXITCODE -ne 0 -or $rowsA -notcontains 'result=0' -or $writtenA.Count -ne 1 -or
    $writtenA[0] -eq 'written=0' -or -not (Test-Path -LiteralPath $lzhA)) {
    throw "SFX の保存先への CompressMemA が実際の出力先のサイズを返しません: $($rowsA -join ';')"
}

# ---- rere（包括レビュー）の採用指摘の回帰試験 ----

# (K2) TEMP と保存先が別ボリュームでも UnlhaCompressMemW が置換できる。
# 試験領域と既定の TEMP が同じボリュームなら条件を作れないため、未実行として明示する。
$k2Status = 'skipped (same volume)'
$defaultTemp = [IO.Path]::GetTempPath()
if ([IO.Path]::GetPathRoot($defaultTemp) -ine [IO.Path]::GetPathRoot($Workspace)) {
    $crossTarget = Join-Path $Workspace 'cross-volume.lzh'
    [IO.File]::WriteAllBytes($crossTarget, [byte[]]((New-Level0Member 'inner.txt' 4 $shortBody) + [byte[]]@(0)))
    $rows = @(& $runner --timeout-seconds 20 $TestProgram --compress-mem-written-probe $Candidate ('"' + $crossTarget + '" "cross.txt"'))
    $listRows = @(& $runner --timeout-seconds 20 $TestProgram --command-probe $Candidate ('l -gm1 "' + $crossTarget + '"'))
    if ($LASTEXITCODE -ne 0 -or $rows -notcontains 'result=0' -or -not (($listRows -join ';') -match 'cross\.txt')) {
        throw "別ボリュームの TEMP で CompressMemW が失敗しました: $($rows -join ';') / $($listRows -join ';')"
    }
    $k2Status = 'passed'
}

# (L6) e の葉が '..'（親ディレクトリ）の通常ファイルを、-m2 の自動改名で展開先の外へ書かない。
$leafRoot = Join-Path $Workspace 'leaf-parent'
$leafParent = Join-Path $leafRoot 'parent'
$leafOut = Join-Path $leafParent 'out'
New-Item -ItemType Directory -Path $leafOut | Out-Null
$leafArchive = Join-Path $leafRoot 'leaf.lzh'
[IO.File]::WriteAllBytes($leafArchive, [byte[]]((New-Level0Member 'a/..' 4 $shortBody) + [byte[]]@(0)))
$before = @(Get-ChildItem -LiteralPath $leafRoot -Recurse -Force | ForEach-Object FullName)
$rows = @(& $runner --timeout-seconds 20 $TestProgram --command-probe $Candidate ('e -m2 -gm1 "' + $leafArchive + '" "' + $leafOut.Replace('\', '/') + '/"'))
$after = @(Get-ChildItem -LiteralPath $leafRoot -Recurse -Force | ForEach-Object FullName)
if ($LASTEXITCODE -ne 0 -or $rows -contains 'result=0' -or @(Compare-Object $before $after).Count -ne 0) {
    throw "葉が '..' の項目を展開先の外へ書きました: $($rows -join ';') / $(@(Compare-Object $before $after).InputObject -join ', ')"
}
# 対照: 上流 LHa が作る './' のディレクトリ項目は、従来どおり x で展開できる。
$dotRoot = Join-Path $Workspace 'dot-directory'
$dotOut = Join-Path $dotRoot 'out'
New-Item -ItemType Directory -Path $dotOut | Out-Null
$dotArchive = Join-Path $dotRoot 'dot.lzh'
[IO.File]::WriteAllBytes($dotArchive, [byte[]]((New-Level2Member @(
    @{ Type = 1; Data = [byte[]]@() },
    @{ Type = 2; Data = [byte[]]@([byte][char]'.', 0xff) }) '-lhd-') + [byte[]]@(0)))
$rows = @(& $runner --timeout-seconds 20 $TestProgram --command-probe $Candidate ('x -gm1 "' + $dotArchive + '" "' + $dotOut.Replace('\', '/') + '/"'))
if ($LASTEXITCODE -ne 0 -or $rows -notcontains 'result=0') {
    throw "'./' のディレクトリ項目の展開を拒否しました: $($rows -join ';')"
}

# (L14) 拡張 0x42 の負の packed_size でも、一覧・展開・OpenArchive が同じヘッダーへ戻り続けず終了する。
$negativeArchive = Join-Path $Workspace 'negative-packed.lzh'
# packed_size をちょうど「-ヘッダー長」にすると、次ヘッダー位置が同じヘッダーの先頭へ戻る
# （書庫先頭より前を指す値では seek が失敗して止まるだけで、ループを再現できない）。
# 拡張の長さは値に依存しないので、一度組み立てて長さを測ってから負値を埋める。
$negativeExtensions = {
    param([int64]$Packed)
    @(@{ Type = 1; Data = [Text.Encoding]::ASCII.GetBytes('loop.txt') },
      @{ Type = 0x42; Data = [byte[]]([BitConverter]::GetBytes($Packed) + [BitConverter]::GetBytes([int64]0)) })
}
$negativeLength = (New-Level2Member (& $negativeExtensions 0)).Length
[IO.File]::WriteAllBytes($negativeArchive,
    [byte[]]((New-Level2Member (& $negativeExtensions (-[int64]$negativeLength))) + [byte[]]@(0)))
$negativeOut = Join-Path $Workspace 'negative-out'
New-Item -ItemType Directory -Path $negativeOut | Out-Null
foreach ($command in @(('l -gm1 "' + $negativeArchive + '"'),
        ('x -gm1 "' + $negativeArchive + '" "' + $negativeOut.Replace('\', '/') + '/"'))) {
    $rows = @(& $runner --timeout-seconds 20 $TestProgram --command-probe $Candidate $command)
    if ($LASTEXITCODE -ne 0 -or @($rows -match '^result=').Count -ne 1) {
        throw "負の packed_size でコマンドが戻りませんでした: $command / exit=$LASTEXITCODE"
    }
}
$openRows = @(& $runner --timeout-seconds 20 $TestProgram $Candidate $negativeArchive)
if ($LASTEXITCODE -ne 0) { throw "負の packed_size で OpenArchive が戻りませんでした: exit=$LASTEXITCODE" }

# (L12) 種別不明の UNIX モードの項目は展開せず、同名の既存ファイルの日時と属性も変えない。
$modeRoot = Join-Path $Workspace 'unknown-mode'
New-Item -ItemType Directory -Path $modeRoot | Out-Null
$existing = Join-Path $modeRoot 'keep.txt'
[IO.File]::WriteAllText($existing, 'keep')
$keepTime = [datetime]::new(2020, 2, 2, 2, 2, 2, [DateTimeKind]::Utc)
[IO.File]::SetLastWriteTimeUtc($existing, $keepTime)
$modeArchive = Join-Path $Workspace 'unknown-mode.lzh'
# 0x50 の UNIX モード 0xC1A4 は socket（通常・ディレクトリ・シンボリックリンクのいずれでもない種別）。
# 書庫側の日時を既存ファイルより新しくし（2024-01-01）、「既存が新しい」で読み飛ばされずに
# 種別不明の分岐まで届くようにする。
[IO.File]::WriteAllBytes($modeArchive, [byte[]]((New-Level2Member @(
    @{ Type = 1; Data = [Text.Encoding]::ASCII.GetBytes('keep.txt') },
    @{ Type = 0x50; Data = [BitConverter]::GetBytes([uint16]0xC1A4) }) '-lh0-' 'U' 1704067200) + [byte[]]@(0)))
# -gm1（エラー抑止）は force を有効にして種別不明の項目も通常ファイルとして展開させるため、
# この経路（force 偽で読み飛ばす分岐）を通すには付けない。エラーは出力へ記録されダイアログは出ない。
$rows = @(& $runner --timeout-seconds 20 $TestProgram --command-probe $Candidate ('e "' + $modeArchive + '" "' + $modeRoot.Replace('\', '/') + '/"'))
$keepInfo = Get-Item -LiteralPath $existing
if ($LASTEXITCODE -ne 0 -or $rows -contains 'result=0' -or
    $keepInfo.LastWriteTimeUtc -ne $keepTime -or $keepInfo.IsReadOnly -or
    [IO.File]::ReadAllText($existing) -ne 'keep') {
    throw "種別不明の UNIX モードの項目が既存ファイルの日時・属性を変えました: $($keepInfo.LastWriteTimeUtc.ToString('o')) / readonly=$($keepInfo.IsReadOnly) / $($rows -join ';')"
}

# (B-1) CP932 の 2 バイト文字は後続バイトが 0x5C（'\\'）になることがある（表=95 5C、ソ=83 5C）。
# 圧縮入力のパス分割が後続バイトを区切りと誤認すると、名前が別の名前へ連結されて、
# 成功を返したまま何も格納されない。リテラル指定とワイルドカード指定の両方で確かめる。
$trailRoot = Join-Path $Workspace 'cp932-trail-backslash'
New-Item -ItemType Directory -Path $trailRoot | Out-Null
$trailSource = Join-Path $trailRoot 'source'
New-Item -ItemType Directory -Path $trailSource | Out-Null
$trailNames = @([string][char]0x8868 + '.txt', [string][char]0x30BD + '.txt')
foreach ($trailName in $trailNames) { [IO.File]::WriteAllText((Join-Path $trailSource $trailName), "body-$trailName") }
$trailSelections = @(
    @{ Label = 'literal'; Names = $trailNames; Selection = ($trailNames | ForEach-Object { '"' + $_ + '"' }) -join ' ' },
    @{ Label = 'wildcard'; Names = $trailNames; Selection = '*.txt' },
    @{ Label = 'wildcard-prefix'; Names = @($trailNames[0]); Selection = ([string][char]0x8868 + '*.txt') }
)
foreach ($case in $trailSelections) {
    $caseRoot = Join-Path $trailRoot $case.Label
    New-Item -ItemType Directory -Path $caseRoot | Out-Null
    $trailArchive = Join-Path $caseRoot 'out.lzh'
    $rows = @(& $runner --timeout-seconds 30 $TestProgram --command-probe-a $Candidate ('a -gm1 -y1 "' + $trailArchive + '" "' + $trailSource + '\" ' + $case.Selection))
    if ($LASTEXITCODE -ne 0 -or $rows -notcontains 'result=0' -or -not (Test-Path -LiteralPath $trailArchive)) {
        throw "CP932 の後続バイトが 0x5C の名前を圧縮できませんでした: $($case.Label) / $($rows -join ';')"
    }
    $trailOutput = Join-Path $caseRoot 'extracted'
    New-Item -ItemType Directory -Path $trailOutput | Out-Null
    $rows = @(& $runner --timeout-seconds 30 $TestProgram --command-probe-a $Candidate ('x -gm1 -y1 "' + $trailArchive + '" "' + $trailOutput + '\"'))
    foreach ($trailName in $case.Names) {
        $extractedPath = Join-Path $trailOutput $trailName
        if ($LASTEXITCODE -ne 0 -or -not (Test-Path -LiteralPath $extractedPath) -or
            [IO.File]::ReadAllText($extractedPath) -ne "body-$trailName") {
            throw "CP932 の後続バイトが 0x5C の名前が書庫へ格納されていません: $($case.Label) / $trailName / $($rows -join ';')"
        }
    }
    if (@(Get-ChildItem -LiteralPath $trailOutput -File).Count -ne $case.Names.Count) {
        throw "CP932 の後続バイトが 0x5C の名前で余分な項目が格納されました: $($case.Label)"
    }
}

# (B-1) 名前が 0x5C の後続バイトで終わるディレクトリ（表）を -r2 で圧縮しても、末尾を区切りと
# 誤認せず配下のファイルが格納される（兄弟の 表.txt があっても存在しない名前を入力にしない）。
$dirRoot = Join-Path $trailRoot 'directory'
$dirSource = Join-Path $dirRoot 'source'
$trailDirName = [string][char]0x8868
New-Item -ItemType Directory -Path (Join-Path $dirSource $trailDirName) | Out-Null
[IO.File]::WriteAllText((Join-Path (Join-Path $dirSource $trailDirName) 'child.txt'), 'child-body')
[IO.File]::WriteAllText((Join-Path $dirSource ($trailDirName + '.txt')), 'sibling-body')
$dirArchive = Join-Path $dirRoot 'out.lzh'
$rows = @(& $runner --timeout-seconds 30 $TestProgram --command-probe-a $Candidate ('a -r2 -gm1 -y1 "' + $dirArchive + '" "' + $dirSource + '\" ' + $trailDirName))
$dirOutput = Join-Path $dirRoot 'extracted'
New-Item -ItemType Directory -Path $dirOutput | Out-Null
$extractRows = @(& $runner --timeout-seconds 30 $TestProgram --command-probe-a $Candidate ('x -gm1 -y1 "' + $dirArchive + '" "' + $dirOutput + '\"'))
# -r2 は選択したディレクトリの配下を、そのディレクトリ名を付けずに格納する（ASCII 名でも同じ）。
$dirChild = Join-Path $dirOutput 'child.txt'
if ($rows -notcontains 'result=0' -or -not (Test-Path -LiteralPath $dirChild) -or
    [IO.File]::ReadAllText($dirChild) -ne 'child-body' -or
    (Test-Path -LiteralPath (Join-Path $dirOutput ($trailDirName + '.txt')))) {
    throw "CP932 の後続バイトが 0x5C で終わるディレクトリを -r2 で圧縮できませんでした: $($rows -join ';') / $($extractRows -join ';')"
}

# (B-3) 保存先の親フォルダー名に '.' があり、葉に拡張子がない SFX でも、実際の出力先（葉へ .lzh を付けた書庫）から求める。
$dotRoot = Join-Path (Join-Path $Workspace 'compress-mem-sfx-dot') 'first.last'
New-Item -ItemType Directory -Path $dotRoot -Force | Out-Null
$dotTarget = Join-Path $dotRoot 'arc'
[IO.File]::WriteAllBytes($dotTarget, [byte[]]($stubA + (New-Level0Member 'inner.txt' 4 $shortBody) + [byte[]]@(0)))
$dotRows = @(& $runner --timeout-seconds 20 $TestProgram --compress-mem-written-probe-a $Candidate ('"' + $dotTarget + '" "dummy-dot.txt"'))
$dotWritten = @($dotRows -match '^written=([0-9]+)$')
if ($LASTEXITCODE -ne 0 -or $dotRows -notcontains 'result=0' -or $dotWritten.Count -ne 1 -or
    $dotWritten[0] -eq 'written=0' -or -not (Test-Path -LiteralPath ($dotTarget + '.lzh'))) {
    throw "親フォルダー名に '.' がある SFX の保存先で CompressMemA の written が誤っています: $($dotRows -join ';')"
}

# (持越し) CompressMemA が書庫内のメンバーを照合して written を返すとき、メンバー名の '\\'→'/' 置換が
# CP932 の後続バイト 0x5C（「表」=95 5C）を区切りとして壊さない。「表」を末尾・途中に含む名前で written が 0 にならない。
# （一時ファイルの親ディレクトリ作成とコマンド解析の同種の修正は、この試験では区別して観測できない。
# ディレクトリ付きの名前は ASCII でも格納名が一致せず written=0 になる別の挙動のため、ここでは扱わない。）
$cpMemRoot = Join-Path $Workspace 'compress-mem-cp932-member'
New-Item -ItemType Directory -Path $cpMemRoot | Out-Null
$cpMemArchive = Join-Path $cpMemRoot 'target.lzh'
foreach ($cpMemName in @(([string][char]0x8868), ([string][char]0x8868 + '.txt'))) {
    if (Test-Path -LiteralPath $cpMemArchive) { Remove-Item -LiteralPath $cpMemArchive -Force }
    $cpMemRows = @(& $runner --timeout-seconds 20 $TestProgram --compress-mem-written-probe-a $Candidate ('"' + $cpMemArchive + '" "' + $cpMemName + '"'))
    $cpMemWritten = @($cpMemRows -match '^written=([0-9]+)$')
    if ($LASTEXITCODE -ne 0 -or $cpMemRows -notcontains 'result=0' -or $cpMemWritten.Count -ne 1 -or
        $cpMemWritten[0] -ne 'written=5' -or -not (Test-Path -LiteralPath $cpMemArchive)) {
        throw "CP932 の後続バイト 0x5C を含むメンバー名 '$cpMemName' で CompressMemA が失敗または written が不正です: $($cpMemRows -join ';')"
    }
}
Write-Host "Untrusted input safety: oversized extension, 7 reserved devices, 2 boundary names, 2 listing, 4 DOS timestamp, 2 header-writer (+control), drive-qualified path, rescan exit, CompressMemW/CompressMemA SFX target, leaf '..' and './' directory, negative packed size, unknown UNIX mode, 3 CP932 trail-byte 0x5C compression cases, and 2 CompressMemA CP932 member names passed; cross-volume CompressMemW $k2Status"
