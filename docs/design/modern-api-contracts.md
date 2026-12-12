# 近代化版 UnLhaRe の構成と API 契約

作成方式はLH0/LH4/LH5/LH6/LH7。圧縮の強さは方式と独立した`CompressionEffort`で指定し、既定は標準。高圧縮ではoxiarc-lzhufの標準候補と2パス最適化候補を順番に生成し、実本文が小さい方を採用する。LH0へのフォールバック、ヘッダー、CRC、公開契約は共通。高圧縮候補の作業メモリは単一入力全体に比例するため、入力上限とプロセスメモリ上限を同一視しない。API level 6でLH4とJSONの任意`effort`を公開し、既存C ABIと.NETオーバーロードの標準動作を維持する。

| 場所 | 責務 |
| --- | --- |
| `UnLhaRe/src/lib.rs` | 公開Rust API、64bitサイズと呼び出し単位のLimits、入力ディレクトリ列挙 |
| `UnLhaRe/src/directory.rs` | ファイルシステムルートまたは検査済みハンドルからの要素単位・リンク非追跡のディレクトリ走査とファイルオープン |
| `UnLhaRe/src/reader.rs` | delharcによるヘッダー読取・一覧・CRC検査・展開、一時出力からのno-replace公開 |
| `UnLhaRe/src/writer.rs` | oxiarc-lzhufによる圧縮、レベル2/Unicode/64bitサイズ拡張、検査済み出力親内での新規書庫の作成・確定 |
| `UnLhaRe/src/pathname.rs` | UTF-8/UTF-16/旧コードページの解釈と共通のファイル名制約 |
| `UnLhaRe/src/ffi.rs`、`include/unlhare.h` | C ABI 1、UTF-8文字列、固定幅整数、呼び出し元所有のバッファ、スレッド別エラー |
| `UnLhaRe/src/main.rs` | create/list/test/extract CLI |
| `UnLhaRe/src/operation.rs`、`UnLhaRe/src/ffi/app.rs` | API level 2〜5の進捗・キャンセル、選択操作・上限指定・結果通知JSON・エラー分類・項目単位一覧通知 |
| `UnLhaRe/bindings/dotnet/` | Native AOT対応C# API、CPU別DLLとライセンスのNuGet同梱 |
| `UnLhaRe/tests/`、`UnLhaRe/bindings/dotnet/tests/`、`UnLhaRe/scripts/` | Rust・C・.NETの契約試験、ローカルbundle作成 |
| `.github/workflows/modern.yml`、`.github/workflows/publish-unlhare-nuget.yml` | 3環境のネイティブ検証（すべてGitHub提供ランナー）、Native AOT試験、署名済みDLLからのNuGet作成・検証・公開 |
| `.github/workflows/release-unlhare.yml`、`UnLha32Re/scripts/sign-release.ps1` | main のコミットに付けた軽量タグ `unlhare-v<版>` のpushで、modern.ymlを同じrunで呼び出して得た成果物をSigilune（Certumクラウド署名、Environment `release`）で署名し、配布ZIP・SHA256SUMS・release.jsonを作成して、`UnLhaRe/scripts/Publish-R2.ps1` でCloudflare R2（`unlhare-updates`、`https://unlhare.kagayoi.com`）へ配信（GitHub Releaseは使わず、タグは配信の起点にだけ使う）。署名と配信は別ジョブで、配信失敗時は署名済みの同じバイト列を再配信できる |

Rust APIは呼び出し単位の入力・上限・進捗コールバックをreaderまたはwriterへ渡す。API level 2のC入口は未知フィールドを拒否するJSONを同じ操作へ変換し、従来のABI 1関数は既定上限を使う経路として維持する。書庫の選択展開は名前の完全一致で本文を選ぶ一方、ヘッダー走査と上限判定は未選択項目を含む書庫全体へ適用する。

進捗コールバックは操作を実行したスレッドで同期呼び出しし、Rustの`false`またはCの非0をキャンセルとして扱う。圧縮器が単一項目を処理している間は中断できないため、その前後をキャンセル点とする。.NETラッパーはABI 1とAPI level 2を検査してJSONを受け渡し、GCHandleをnative呼び出し中だけ保持する。managed例外をC境界の外へ出さず、nativeから戻った後に再送出する。

新版は操作ごとにデコーダーと状態を所有し、レジストリやホストのシグナル設定を変更しない。ディレクトリ一括圧縮と展開では基点をシンボリックリンク非追跡で開く。`directory.rs`がOS差を受け持ち、Windowsではreparse pointを開いたまま検査し、macOSでは`openat`の`O_NOFOLLOW | O_DIRECTORY`を使う。どちらもファイルシステムルートから各要素を非追跡で開き、検査済みディレクトリハンドルを保持して次の要素を解決する。macOS標準の`/var`、`/tmp`、`/etc`は、ルート直下のlink先が既定の`/private/...`と一致する場合だけ物理パスへ正規化し、利用者が作成した中間symlinkは引き続き拒否する。欠けた展開先要素も1件ずつ作成して再検査し、書庫内の親ディレクトリと書庫出力先の親にも同じ規則を適用する。個別の圧縮元ファイルは非追跡で開いたハンドルの同一性を再検査する。読取書庫は事前検査から復号まで同じファイルハンドルを保持する。圧縮元は一度の読込みでCRCを計算し、同一書庫内ではエンコーダーの作業領域と圧縮バッファを再利用する。LH0と圧縮後の方が大きい項目は読込み済み入力を直接書き込む。作成先と展開先の既存ファイルを置換しない。作成は検査済み出力親ハンドル内の一時書庫へ書き、展開は各ファイルのサイズ・CRC一致後に同一ファイルシステム内の一時ファイルからhard linkで確定する。hard linkが使えなければ親ディレクトリのハンドルを基点とするno-replace renameで確定し、確定前の失敗時は一時ファイルだけを削除する。後続項目で失敗した場合、先に確定したファイルは残る。サイズ表現はu64だが圧縮は1項目をメモリに保持するため、既定の容量上限を設ける。読取書庫の実ファイルサイズと保持メタデータにも固定の余裕上限を設け、圧縮率や項目名を悪用した資源枯渇を拒否する。

公開Rust API・C ABI・.NET APIは特定のアプリやUIフレームワークへ依存しない。進捗・キャンセル・選択項目・Limitsは呼び出し単位で受け取り、設定保存、UIへの通知の転送・間引き、上書き確認、ファイル関連付け、製品更新は利用アプリが担当する。Lhamielは利用例の一つであり、その設定値やUIの型を公開契約に含めない。

API level 3はABI 1の追加exportとして提供する。一覧は走査中にキャンセル可能で、同期JSON結果通知によりサイズ照会のための二重走査を避ける。圧縮の結果通知版は入力I/Oエラーだけをスキップして入力順の成否を返し、従来の圧縮APIは全件成功を要求する。結果通知は書庫確定後でありキャンセルできない。書庫内名は圧縮入力の境界で区切りを正規化し、その後に安全性と重複を検証する。エントリの更新日時はUnix秒として公開し、タイムゾーンのないDOS日時は実行環境のローカル時間として解釈する。任意の日時復元はCRC検査済みの通常ファイルにのみ、ステージングハンドル経由・公開前に行う。ディレクトリ日時と既存出力のメタデータは変更しない。.NETの従来メソッドはAPI level 2、新機能を使う追加メソッドはAPI level 3を要求する。

API level 4もABI 1の追加exportとJSONフィールドで提供する。スレッド別の最終エラーに固定値の分類を併記し、既存statusとメッセージを維持する。結果通知版圧縮の`fail_if_all_skipped`は、書込み件数が0なら同一親上の一時書庫を破棄して確定前に失敗する。省略時はlevel 3の空書庫動作を維持する。.NETの通常一覧はlevel 3以上なら自動的に1回走査を選び、level 2だけ旧経路へ戻る。作成結果の状態は文字列JSONを保ったままmanaged enumへ変換する。

API level 5はABI 1の追加exportとして、一覧ヘッダーを1項目ずつ同期通知する。Rust visitorは所有権付き`Entry`、Cは1個のJSON object、.NETは`ArchiveEntry`を呼出し元スレッドで渡し、全件のEntry配列と集約JSONをnative側へ保持しない。従来の.NET `List`もlevel 5ではこの経路からmanaged結果だけを収集する。名前重複と上限検査の管理情報は全走査中保持し、後続ヘッダーの失敗やキャンセル以前に通知済みの項目は取り消さない。

NuGetはR2に配信済みの署名済みWindows DLL（`release.json` のcommitを基にした同じ版）を収録し、任意のWindows .NET 10アプリから参照できる。利用アプリは版とlockfileを固定する。各製品本体の配信はそれぞれのリリース工程で行う。

元のx86ソースやDLLを新ライブラリへリンクしない。Rust依存はCargo.lockで固定し、新版の第三者告知とライセンス原文をbundleに収録する。
