# 64bit版 UnLhaRe の作業規約

- このディレクトリは新APIのRust版。親のx86 ABI、stdcall、Windows専用試験の制約は `../UnLha32Re/` のみへ適用する。
- 対象はWindows x64/ARM64とmacOS ARM64。macOS Intelはサポート・ビルド・検証・配布の対象外とする。Rust toolchainとCargo.lockを使い、32bit対応を追加しない。
- `scripts/build.ps1 -Test`（Windows）または `bash scripts/build.sh --test`（macOS）でfmt、clippy、テスト、Releaseビルドとローカルbundleを確認する。
- クロスOSのcargo checkはネイティブビルド・実行検証と区別する。3環境のネイティブ検証は `../.github/workflows/modern.yml`。
- 公開C ABIを変える場合は `src/ffi.rs`、`include/unlhare.h`、`tests/ffi.rs`、C exampleを照合する。UTF-8、固定幅整数、呼び出し側所有バッファを維持する。
- JSON連携APIまたは.NET APIを変える場合は `src/operation.rs`、`src/ffi/app.rs`、`include/unlhare.h`、`tests/app_ffi.rs`、`tests/app_usability_ffi.rs`、`tests/create_report.rs`、`tests/reader_metadata.rs`、`tests/operation.rs`、`bindings/dotnet/src/`、同ContractTestsをまとめて照合する。Windowsではネイティブ対象のbundle作成後、`.github/workflows/modern.yml` と同じNative AOT publishと実行試験を行う。
- 既存出力の保持、CRC検査後のファイル公開、Limits、独立呼び出しの状態分離を維持する。圧縮元・展開先・書庫出力先の親はファイルシステムルートから各要素を非追跡で解決し、Windowsではreparse point、macOSではsymlinkを拒否する。検査済み親ハンドルを基点とする一時作成とno-replace公開を維持する。
- パス解決、一時ファイル、公開方法を変える場合は `src/directory.rs`、`src/lib.rs`、`src/reader.rs`、`src/writer.rs` と各モジュールのOS条件付き試験を照合し、変更対象OSでネイティブ試験を実行する。
- 公開Rust API・C ABI・.NET APIは汎用ライブラリとして維持し、Lhamielなど特定の利用アプリやUIフレームワークへ依存させない。設定保存、UIへの進捗転送・間引き、上書き確認、関連付け、製品の更新処理は呼び出し側の責務とする。利用アプリの都合による上限値は公開APIの既定値へ混入させず、呼び出しごとの引数で指定する。
- 設計はルートDESIGN.md、機能・制限・操作はこのREADME.mdを更新する。
- 依存監視の対象は `../.github/dependabot.yml` を正本とする。Rust依存変更では `Cargo.lock` と第三者告知・ライセンス全文を照合・更新し、上記の `-Test` / `--test` と3環境のネイティブCIで検証する。NuGet依存変更ではWindowsのNative AOT ContractTestsも実行する。GitHub Actionsの更新では `../.github/workflows/modern.yml` のビルド・C API consumer・Native AOT検証と、`release-unlhare.yml` の成功CI成果物・署名検証の前提を維持する。
- バージョン、ブランチ名、配布名、署名・公証、公開前の検証と送信結果の記録は `RELEASING.md` を正本とし、3環境のネイティブCIを確認する。配信は main のコミットに付けた軽量タグ `unlhare-v<版>` のpush（`git push origin unlhare-v<版>`。`git push --tags` は使わない）で始まる `../.github/workflows/release-unlhare.yml`（同じrunでmodern.ymlをビルド → Sigilune署名、Environment `release` → R2へ配信）で行い、GitHub Releaseは使わない。`scripts/R2Distribution.Common.ps1` と `scripts/R2Transfer.Core.cs` はSigilune・Edictoraと同じ転送実装の無改変の同梱コピー（計3か所）なので、片方だけを直さず、直すときは全リポジトリで同じ内容にそろえる。`../UnLha32Re/scripts/publish-r2.ps1` もこの転送実装（`Publish-R2Object` の引数と戻り値の `Changed`）を読み込むので、変更時はその配信への影響も確かめる。クロスOSのcargo checkだけで配布可と判断しない。
- 生成物はartifacts/、中間生成物はbuild/。コミット・公開は明示依頼時のみ。

WindowsでJSON連携APIまたは.NET APIを変更した場合は、次を実行する。

```powershell
$rid = if ($env:PROCESSOR_ARCHITECTURE -eq 'ARM64') { 'win-arm64' } else { 'win-x64' }
$target = if ($rid -eq 'win-arm64') { 'aarch64-pc-windows-msvc' } else { 'x86_64-pc-windows-msvc' }
pwsh -NoProfile -File scripts/build.ps1 -Target $target -Test
$project = 'bindings/dotnet/tests/Kagayoi.UnLhaRe.ContractTests/Kagayoi.UnLhaRe.ContractTests.csproj'
$output = "build/dotnet-contract/$rid"
$nativeRoot = Join-Path $PWD 'artifacts'
dotnet publish $project --configuration Release --runtime $rid --self-contained true --output $output -p:PublishAot=true -p:OS=Windows_NT -p:NativeArtifactsRoot="$nativeRoot"
& (Join-Path $output 'Kagayoi.UnLhaRe.ContractTests.exe')
```
