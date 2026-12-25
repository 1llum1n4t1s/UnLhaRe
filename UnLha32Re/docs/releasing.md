# ZIP リリース

リリース時は短時間の候補単独スモークを使う。原版との全比較・表示行列・長時間ストレスは、実装変更をまとめた時点や互換性調査で実行する。スモークの成功を全互換試験の成功とは扱わない。

## 通常の入口

作業ディレクトリーは `UnLha32Re/`。PowerShell 7、Visual Studio の C++ 開発環境を使う。

```powershell
# 開発中の短時間確認。ビルドとスモークだけを実行する。
pwsh -NoProfile -File .\scripts\test.ps1 -Profile Release

# 公開する変更をコミットした後、署名済み ZIP をローカルで準備する。
pwsh -NoProfile -File .\scripts\release.ps1
```

`release.ps1` は300秒のローカル予算でビルド→署名→スモーク→ZIPを直列に実行する。
スモークを通過した後の再ビルドは不要。署名は [Sigilune](https://github.com/1llum1n4t1s/Sigilune)（Certum SimplySign のクラウド鍵を SignTool の `/dlib` で使う CLI）と Windows SDK の SignTool を使う。
SimplySign Desktop や証明書ストアは不要。事前に `sigilune setup` で Certum アカウントを登録しておく（実行ファイルは `SIGILUNE_EXE` → PATH → `%USERPROFILE%\.local\Sigilune\bin` の順に探す）。
`-CertificateThumbprint` は互換のため残し、指定時は署名者の証明書がそのサムプリントであることも確認する。
秘密鍵のコピーや自己署名への切り替えは行わない。Sigilune のログインに失敗した場合は自動再試行しない。

配布版番号はルート `VERSION`、DLL の互換バージョンは `3.00.0.5` を使う。
スクリプトは版番号、Gitのブランチ、コミット、リモートを変更しない。
署名済みZIPの生成時は追跡ファイルに未コミット差分がないことが必要。
ZIPのソースは `git archive HEAD` から作り、試験用生成物や未追跡の調査ファイルを含めない。
ZIPとチェックサムは一時ディレクトリーで完成・照合し、ディレクトリーごと正式な出力先へ移す。
出力先は未作成のディレクトリーを指定する。既定の出力先が既にある場合は、空でも上書きせず `-OutputDirectory` で新しい場所を指定する。
同じ成果物を使うリリースの二重起動と、処理途中のGit HEAD変更は不合格にする。

## 検証内容と時間管理

| チェック | 判定 |
| --- | --- |
| x86 / ABI / version | x86 PE、原版130公開名＋既存拡張1件の名前と序数、互換版3.00.0.5 |
| ファイル・メモリ往復 | 65,539バイトの圧縮・展開・メモリ再圧縮を元本文と照合 |
| 列挙 | ANSI/Wide、32/64構造体の登録・解除・戻り値・件数 |
| lh0/lh1/lh5/lh6/lh7 | 実際の格納方式、元本文との全バイト一致、3メモリAPIの未使用領域・ガード、CRC |
| Unicode | 日本語とUnicode記号を含む書庫・階層名、件数、展開本文 |
| ホスト状態 | 圧縮・展開後のSIGINTハンドラー保持 |
| 競合・再利用 | 8スレッド×3反復で成功とbusyを判定 |
| データ保持 | Wide API・w64通知の更新拒否、共有違反、移動、同一DLL再利用の26件 |

プローブは正常書庫を毎回生成するため、比較元DLLや未追跡の `sample/` は不要。
`DesktopRunner` の非表示デスクトップと一時HKCUを使い、DWM監視も省略しない。
スモーク本体は既定90秒以下。時間切れは不合格とし、DWMの終了後観測と清掃を完了してから終了する。
ビルド・署名・ZIPの各工程も残り時間で制限し、失敗・期限超過時は後続工程に進まない。

実行ごとに工程の所要時間と結果を `build/release-runs/run-*/` に保存する。
`test-report.json` はDLLのSHA256、Git HEAD、プローブ・ランナーのハッシュ、環境、全チェックの結果を保持する。
ZIP生成は合格レポートと実物の署名・DLLハッシュ・HEADを照合する。失敗レポートや別のDLLには使えない。
成功した入力・展開物は清掃し、失敗時は診断用に保持する。

通常のリリースで引数なしの `test.ps1` を追加実行しない。
詳細な原版差分、全言語・全APIの交差、すべての表示応答、長時間ストレス、旧形式全般はこの経路の対象外。
それらが必要な変更の検証は開発時に対応する個別試験で行い、統合確認を明示的に実行する。

```powershell
# 長時間の原版比較が必要なときだけ実行する。
pwsh -NoProfile -File .\scripts\test.ps1 -Profile Full
```

## 計測記録

2026-09-17、Windows 11 / PowerShell 7.6.5 / MSVC 14.51.36231で、Release/x86をMSBuildのCleanターゲットで清掃してから `test.ps1 -Profile Release` を実行した。

| 工程・確認 | 実測・結果 |
| --- | --- |
| Releaseの全コンパイル | 12.846秒、0エラー。今回変更していないC++コードの警告7件 |
| 候補スモークとDWM監視 | 16.933秒、12チェック合格。データ保持26件を含む |
| 検証入口全体 | **30.036秒**。署名・ZIP作成・外部公開は未実行 |
| DWM | healthy、7有効サンプル、CPU最大14.846%、持続負荷なし、WPR採取不要 |
| スモークの時間切れ | 本体1秒制限でexit 124、不合格レポート、DWM正常終了まで13.191秒 |
| 外部プロセスの時間切れ | 2秒制限で2.082秒、親・子の終了を確認。異常終了コード7も拒否 |
| 配布レポート | 実コードの判定関数で正常1件・不正7件を確認。状態、件数、失敗した個別チェック、DLLのパス・ハッシュ、HEAD、プロファイルを照合 |
| 起動時の拒否 | 二重起動と未コミット差分を拒否し、ビルド・署名・試験・ZIPのいずれも開始しないことを確認 |

計測時のHEADは `17096403caf0b59fe369012550dac09688b1b32b`、今回のスクリプト変更は未コミット。
候補DLLのSHA256は `621b4290b33cf515930e69343727e3c11a4f8c9fab831af75c14d87e84ff4522`。
全互換試験の結果や、署名・ZIP・アップロードまで通したリリースの所要時間を示す計測ではない。

## 公開

配布元は Cloudflare R2（`https://unlhare.kagayoi.com/unlha32re/<VERSION>/`）だけで、GitHub Release とタグは使わない。
`release.ps1` が作った `artifacts/releases/<VERSION>/` の署名済み ZIP とチェックサムを、`publish-r2.ps1` で配信する。

公開の順序は次のとおり。ZIP に同梱するルート `README.md` は、`release.ps1` が `git archive HEAD` から取るコミット済みの内容になる。公開先は不変なので、README の版と URL は ZIP を作る前に新しい版へそろえる。

1. `VERSION` を上げるコミットで、ルート `README.md` の配布バージョンと `unlha32re/<VERSION>/` の URL、`CHANGELOG.md` も新しい版にする。
2. `release.ps1` で署名済み ZIP を作る。
3. `publish-r2.ps1` で配信する（下記）。
4. 公開 URL を確かめてから push する（リンクが実在するのは公開後）。

```powershell
# CLOUDFLARE_API_TOKEN（R2 書込み権限）を環境変数に設定しておく。値は引数・画面・ログへ出さない。
# release.ps1 を -OutputDirectory で作った場合は、-DistDirectory にその出力先を必ず指定する
# （省略すると既定の artifacts/releases/<VERSION>/ の古い ZIP を配信しうる。ZIP のコメントにあるコミットを表示するので確認する）。
pwsh -NoProfile -File .\scripts\publish-r2.ps1 -Version <VERSION> [-DistDirectory <release.ps1 の出力先>]

# ネットワークへ接続せず、入力検査だけを行う。
pwsh -NoProfile -File .\scripts\publish-r2.ps1 -Version <VERSION> -ValidateOnly
```

- 置き場は `unlha32re/<VERSION>/UnLha32Re-win-x86.zip` と `.zip.sha256`。版付きで不変（immutable）。同じ版を同一内容で再実行すると `unchanged` で成功し、内容が違えば上書きせず失敗する。
- 何も書く前に、ZIP とチェックサムの完全一致、ZIP の構成（`UnLha32Re-<VERSION>/` 配下の `bin/UNLHA32RE.DLL`・`LICENSE`・`THIRD_PARTY_NOTICES.md`・`README.md`・`COMPATIBILITY.md`・`README.txt`・`SHA256SUMS.txt`・`source/`）、同梱の `README.md` が今回の版の配布 URL を指していること、DLL の Authenticode 署名と互換版 3.00.0.5、ルート `VERSION` との一致を検査し、bucket の権限を確認する。
- ZIP を先、チェックサムを後に置き、公開 URL から取り直して全ファイルのハッシュを照合する。最新版を示すフィードは置かないので、CDN の purge は要らない。
- R2 の転送実装は UnLhaRe と共通（`UnLhaRe/scripts/R2Distribution.Common.ps1`）で、ここへコピーを増やさない。
- 配信が途中で失敗したときは、再ビルドせず同じ DistDirectory のまま再実行する（置き済みのものは `unchanged` になる）。再ビルドすると署名のタイムスタンプで ZIP が変わり、置き済みの ZIP と照合できず失敗し続ける。公開前後で再ビルドを挟まない。

300秒はローカル準備の予算で、署名のタイムスタンプ通信もこの予算に含む。時間を超えた実行は不合格になる。
Sigilune のクラウドログインもこの予算に含む（事前に `sigilune login` を実行するとセッションを再利用する）。R2への配信（`publish-r2.ps1`）は別に計測する。
ローカル検証の実測と署名・公開の所要時間を分けて報告し、外部サービス待ちを含む成功を一律5分保証とは記載しない。
