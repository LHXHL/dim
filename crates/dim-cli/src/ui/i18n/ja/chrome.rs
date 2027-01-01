pub fn lookup(english: &str) -> Option<&'static str> {
    Some(match english {
        "Done" => "完了",
        "Account sharing changed." => "アカウントの共有状態が変わりました。",
        "Dim account remote access" => "Dim アカウントのリモートアクセス",
        "Add device" => "デバイスを追加",
        "Authorized devices" => "許可済みデバイス",
        "Allow connections" => "接続を許可",
        "Revoke all local pairings" => "ローカルのペアリングをすべて解除",
        "Disconnect LAN and Tailscale terminals and require pairing again?" => {
            "LAN と Tailscale の端末を切断して再ペアリングを求めますか？"
        }
        "Account sharing is unavailable in this build." => {
            "このビルドではアカウント共有を利用できません。"
        }
        "Authorize and enable" => "許可して有効化",
        "Enable a connection method first." => "先に接続方法を有効にしてください。",
        "No authorized devices" => "許可済みデバイスはありません",
        "Lists Dim-account authorizations only; LAN and Tailscale pairings stay under their own method." => {
            "Dim アカウントの認可のみ表示します。LAN と Tailscale のペアリングは各方式に残ります。"
        }
        "Revoke access" => "許可を取り消す",
        "Device authorization" => "デバイスの許可",
        "Revoke access?" => "許可を取り消しますか？",
        "Paired computers" => "ペアリング済みのコンピューター",
        "Paired computer" => "ペアリング済みコンピューター",
        "Pre-upgrade pairings (shared credential)" => {
            "アップグレード前のペアリング（共有認証情報）"
        }
        "Online" => "オンライン",
        "Offline" => "オフライン",
        "Removing" => "削除中",
        "Never" => "なし",
        "LAN / Tailscale" => "LAN / Tailscale",
        "Lists computers paired via LAN or Tailscale." => {
            "LAN または Tailscale でペアリングされたコンピューターを表示します。"
        }
        "No paired computers" => "ペアリング済みのコンピューターはありません",
        "Method: {method}" => "接続方式：{method}",
        "Status: {status}" => "状態：{status}",
        "Paired: {time}" => "ペアリング日時：{time}",
        "Last connected: {time}" => "最終接続：{time}",
        "Remove computer" => "コンピューターを削除",
        "Remove computer?" => "コンピューターを削除しますか？",
        "Disconnects this computer and requires pairing again. Other paired computers stay connected." => {
            "このコンピューターを切断し再ペアリングを求めます。他のペアリング済みコンピューターは維持されます。"
        }
        "Show QR code" => "QR コードを表示",
        "Account invitation" => "アカウントの招待",
        "Generate a new code" => "コードを再生成",
        "Device authorized" => "デバイスを許可しました",
        "Enlarge the terminal to show the QR code." => {
            "QR コードを表示するには端末を広げてください。"
        }
        "Space toggle · Enter open · Esc back" => "Space 切替 · Enter 詳細 · Esc 戻る",
        "↑↓ move · Enter select · Esc back" => "↑↓ 移動 · Enter 選択 · Esc 戻る",
        "Sharing helper stopped." => "共有プロセスが停止しました。",
        "Your Dim plan has expired; Dim-hosted models are unavailable" => {
            "Dim プランの有効期限が切れたため、Dim がホストするモデルは利用できません。"
        }
        "Renew your Dim plan: {url}" => "Dim プランを更新: {url}",
        "Computers" => "コンピューター",
        "Reconnect {name}" => "{name} に再接続",
        "Resume this view" => "この画面に戻る",
        "Current" => "現在",
        "Ctrl+X forget pairing" => "Ctrl+X ペアリングを削除",
        "Forget the saved pairing for {name}?" => "{name} との保存済みのペアリングを削除しますか？",
        "Remembered" => "保存済み",
        "Pairing required" => "ペアリングが必要",
        "New pairing code" => "新しいペアリングコード",
        "Pairing code" => "ペアリングコード",
        "Revoke all pairings" => "すべてのペアリングを解除",
        "Disconnect all shared terminals and require pairing again?" => {
            "すべての共有端末を切断し、再ペアリングを要求しますか？"
        }
        "Valid for five minutes and one computer." => {
            "5 分間有効で、1 台のコンピューターに使用できます。"
        }
        "Pairing code expired." => "ペアリングコードの有効期限が切れました。",
        "Enter the pairing code shown on the other computer" => {
            "もう一方のコンピューターに表示されたペアリングコードを入力してください"
        }
        "Pairing code is invalid or expired. Generate a new code on the other computer." => {
            "コードが無効か期限切れです。もう一方のコンピューターで新しいコードを発行してください。"
        }
        "Pairing was reset. Generate a new code on the other computer." => {
            "ペアリングがリセットされました。もう一方のコンピューターで新しいコードを発行してください。"
        }
        "Add by address…" => "アドレスで追加…",
        "Connection method" => "接続方式",
        "Backend" => "バックエンド",
        "Allowed node or tag" => "許可するノードまたはタグ",
        "Backend (system or node hostname)" => "バックエンド（system またはノードのホスト名）",
        "Pairing" => "ペアリング",
        "Terminal" => "端末",
        "Ready" => "利用可能",
        "Starting…" => "起動中…",
        "Tailscale is not running" => "Tailscale が停止しています",
        "Sign in to Tailscale" => "Tailscale にログインしてください",
        "Tailscale node key expired" => "Tailscale のノードキーの有効期限が切れました",
        "Choose an allowed node or tag" => "許可するノードまたはタグを選択してください",
        "LAN or Tailscale" => "LAN または Tailscale",
        "Connecting…" => "接続中…",
        "New session…" => "新しいセッション…",
        "Choose a directory" => "ディレクトリを選択",
        "Drives" => "ドライブ",
        "Parent" => "親ディレクトリ",
        "PROJECTS" => "プロジェクト",
        "RECENT SESSIONS" => "最近のセッション",
        "1 session · {time}" => "1 件のセッション · {time}",
        "{count} sessions · {time}" => "{count} 件のセッション · {time}",
        "New session in this project" => "このプロジェクトで新しいセッションを開始",
        "Enter open · N new session · Esc back" => "Enter 開く · N 新規セッション · Esc 戻る",
        "Enter open · Esc back" => "Enter 開く · Esc 戻る",
        "Enter open · Ctrl+S start here · Esc back" => {
            "Enter 開く · Ctrl+S ここで開始 · Esc 戻る"
        }
        "Set TS_AUTHKEY for embedded node" => "組み込みノード用に TS_AUTHKEY を設定してください",
        "No other computers found." => "他のコンピューターが見つかりません。",
        "Other computer: enable sharing (dimcode share enable). LAN discovery uses mDNS on the same network. For Tailscale, run dimcode share method tailscale on, dimcode share tailscale allow <node|tag>, and tag the host with tag:dim-share." => {
            "相手のコンピューター：共有を有効にしてください（dimcode share enable）。LAN 検出は同一ネットワーク上の mDNS を使用します。Tailscale の場合は dimcode share method tailscale on、dimcode share tailscale allow <node|tag> を実行し、ホストに tag:dim-share タグを付与してください。"
        }
        "This computer: start Tailscale (tailscaled) to discover or reach Tailscale computers." => {
            "このコンピューター：Tailscale のコンピューターを検出・接続するには Tailscale（tailscaled）を起動してください。"
        }
        "This computer: sign in to Tailscale (tailscale up) to discover or reach Tailscale computers." => {
            "このコンピューター：Tailscale のコンピューターを検出・接続するには Tailscale にログインしてください（tailscale up）。"
        }
        "This computer: renew the expired Tailscale node key (tailscale up)." => {
            "このコンピューター：期限切れの Tailscale ノードキーを更新してください（tailscale up）。"
        }
        "This computer: set TS_AUTHKEY to enroll the embedded Tailscale node, or switch backend to system." => {
            "このコンピューター：組み込み Tailscale ノードを登録するには TS_AUTHKEY を設定するか、バックエンドを system に切り替えてください。"
        }
        "This computer: Tailscale is ready; peers need tag:dim-share in ACLs for discovery, or use Add by address…." => {
            "このコンピューター：Tailscale は利用可能です。自動検出には相手の ACL に tag:dim-share が必要です。または「アドレスで追加…」を使用してください。"
        }
        "This computer: Tailscale is not running. Start Tailscale (tailscaled) or configure an embedded backend with dimcode share tailscale backend <hostname>." => {
            "このコンピューター：Tailscale が停止しています。Tailscale（tailscaled）を起動するか、dimcode share tailscale backend <hostname> で組み込みバックエンドを設定してください。"
        }
        "This computer: Tailscale is not signed in. Run tailscale up, or set TS_AUTHKEY for an embedded node." => {
            "このコンピューター：Tailscale にログインしていません。tailscale up を実行するか、組み込みノード用に TS_AUTHKEY を設定してください。"
        }
        "This computer: Tailscale node key expired. Run tailscale up to renew it." => {
            "このコンピューター：Tailscale のノードキーの有効期限が切れています。tailscale up を実行して更新してください。"
        }
        "This computer: enter the other computer's MagicDNS name instead of a raw Tailscale IPv6 address." => {
            "このコンピューター：生の Tailscale IPv6 アドレスではなく、相手コンピューターの MagicDNS 名を入力してください。"
        }
        "This computer: enter a Tailscale MagicDNS name or IPv4 address (for example, host.tailnet.ts.net or 100.x.y.z)." => {
            "このコンピューター：Tailscale の MagicDNS 名または IPv4 アドレスを入力してください（例：host.tailnet.ts.net または 100.x.y.z）。"
        }
        "This computer: embedded Tailscale node needs TS_AUTHKEY to sign in." => {
            "このコンピューター：組み込み Tailscale ノードのログインには TS_AUTHKEY が必要です。"
        }
        "Other computer: Tailscale sharing is off. Run dimcode share enable and dimcode share method tailscale on." => {
            "相手のコンピューター：Tailscale 共有が無効です。dimcode share enable と dimcode share method tailscale on を実行してください。"
        }
        "Other computer: allow this computer with dimcode share tailscale allow <this node or tag>." => {
            "相手のコンピューター：dimcode share tailscale allow <このノードまたはタグ> でこのコンピューターを許可してください。"
        }
        "Other computer: Tailscale host not found. Check its MagicDNS name or IPv4 address and ensure both computers are on the same tailnet." => {
            "相手のコンピューター：Tailscale ホストが見つかりません。MagicDNS 名または IPv4 アドレスと、両方が同じ tailnet にあることを確認してください。"
        }
        "Other computer: could not connect over Tailscale. On the other computer, run dimcode share enable, dimcode share method tailscale on, and dimcode share tailscale allow <this node or tag>." => {
            "相手のコンピューター：Tailscale 経由で接続できませんでした。相手のコンピューターで dimcode share enable、dimcode share method tailscale on、dimcode share tailscale allow <このノードまたはタグ> を実行してください。"
        }
        "Other computer: incompatible Dim sharing version. Update dimcode on both computers." => {
            "相手のコンピューター：Dim 共有バージョンに互換性がありません。両方のコンピューターで dimcode を更新してください。"
        }
        "Other computer: saved computer identity changed. Press Ctrl+X on the computer to forget its pairing, then pair again." => {
            "相手のコンピューター：保存されたコンピューター ID が変わりました。対象で Ctrl+X を押してペアリングを削除し、再度ペアリングしてください。"
        }
        "Live now" => "実行中",
        "Live now ({count})" => "実行中 ({count})",
        "Loading live sessions..." => "実行中のセッションを読み込み中...",
        "No sessions are running on this computer." => {
            "このコンピューターで実行中のセッションはありません。"
        }
        "No sessions are running on {name}." => "{name} で実行中のセッションはありません。",
        "Live sessions are not available on this server version." => {
            "このサーバーバージョンでは実行中のセッション一覧は利用できません。"
        }
        "Enter attach · Ctrl+R refresh · Esc back" => "Enter 接続 · Ctrl+R 更新 · Esc 戻る",
        "attached" => "接続済み",
        "(current)" => "(現在)",
        "Enter a path…" => "パスを入力…",
        "Computer address" => "コンピューターのアドレス",
        "Directory path" => "ディレクトリのパス",
        "Remember on this computer" => "このコンピューターに保存",
        "Enter confirm · Esc back" => "Enter 確認 · Esc 戻る",
        "choose a computer and session" => "コンピューターとセッションを選択",
        "Finding computers…" => "コンピューターを検索中…",
        "No computers" => "コンピューターがありません",
        "This computer" => "このコンピューター",
        "Remote access" => "リモートアクセス",
        "Allow connections to this computer" => "このコンピューターへの接続を許可",
        "Computer name" => "コンピューター名",
        "Addresses" => "アドレス",
        "y confirm · Esc cancel" => "y 確定 · Esc キャンセル",
        "Enter save · Esc cancel" => "Enter 保存 · Esc キャンセル",
        "Loading…" => "読み込み中…",
        "Beginning of conversation" => "会話の先頭です",
        "Tab / Enter complete" => "Tab / Enter 補完",
        "Queue" => "キュー",
        "Export session" => "セッションをエクスポート",
        "Enter steer · x delete held · Esc close" => {
            "Enter steer · x 保留中のメッセージを削除 · Esc 閉じる"
        }
        "No queued messages." => "キューにメッセージはありません。",
        "Held · awaiting application" => "保留中 · 適用待ち",
        "Held" => "保留中",
        "Unread" => "未読",
        "Enter export · Esc cancel" => "Enter エクスポート · Esc キャンセル",
        "Messages with attachments stay queued; use /queue to steer or delete them" => {
            "添付ファイル付きのメッセージはキューに残ります。/queue で steer または削除してください"
        }
        "/queue · Shift+← edit last · empty: {key} steer · Ctrl+Enter send now" => {
            "/queue · Shift+← 最後を編集 · 下書きが空なら {key} で steer · Ctrl+Enter で即送信"
        }
        "+{count} more · {hint}" => "+{count} 件 · {hint}",
        "steer or delete queued messages" => "キューのメッセージを steer または削除",
        "export this conversation" => "この会話をエクスポート",
        "copy the last assistant message as Markdown" => {
            "直近のアシスタントメッセージを Markdown としてコピー"
        }
        "No assistant message to copy." => "コピーできるアシスタントメッセージがありません。",
        "Copied the last assistant message as Markdown." => {
            "直近のアシスタントメッセージを Markdown としてコピーしました。"
        }
        "Copy request sent to terminal." => "コピー要求を端末に送信しました。",
        "Could not copy: clipboard unavailable." => {
            "クリップボードを利用できないためコピーできませんでした。"
        }
        "Usage: /copy" => "使い方: /copy",
        "The centre moved before /copy ran; nothing was copied" => {
            "/copy の実行前に表示先が変わったため、コピーしませんでした。"
        }
        "That message has already left the queue." => {
            "そのメッセージはすでにキューから外れています。"
        }
        "Exported {format}: {path}" => "{format} をエクスポートしました: {path}",
        "Enter output / interrupt member · x stop command · Esc close" => {
            "Enter 出力/メンバー中断 · x コマンド停止 · Esc 閉じる"
        }
        "Enter output / interrupt member · x stop command · Ctrl+X stop all · Esc close" => {
            "Enter 出力/メンバー中断 · x コマンド停止 · Ctrl+X 全停止 · Esc 閉じる"
        }
        "Loading branch history... Stop-all unavailable" => "ブランチ履歴を読込中… 全停止不可",
        "Branch history failed; reopen to retry" => "ブランチ履歴の取得失敗。開き直して再試行",
        "Branch history is incomplete; stop-all unavailable" => "ブランチ履歴が不完全。全停止不可",
        "Running" => "実行中",
        "Lines" => "ライン",
        "Enter show · p continue from here · x end it · Esc close" => {
            "Enter 表示 · p ここから続ける · x 終了 · Esc 閉じる"
        }
        "Main line" => "メインライン",
        "Start" => "起点",
        "the default branch and the lines it continues from stay open; continue on another line first" => {
            "デフォルトブランチとその元になるラインは閉じられません。先に別のラインで続けてください"
        }
        "The old default branch stays open and keeps the lines it opened. The root keeps its own right to open a line in either direction." => {
            "以前のデフォルトブランチは開いたままで、開いたラインを保持します。ルートはどちらの方向でもラインを開く権利を保ちます。"
        }
        "The old default branch stays open and keeps the lines it opened. The two lines swap the right to open a line." => {
            "以前のデフォルトブランチは開いたままで、開いたラインを保持します。2 本のラインはラインを開く権利を交換します。"
        }
        "This session has no lines." => "このセッションにはまだラインがありません。",
        "No matching lines." => "一致するラインがありません。",
        "the session itself" => "セッション自体",
        "working" => "作業中",
        "ended itself" => "自ら終了",
        "ended by an operation" => "操作で終了",
        "ended with {id}" => "{id} とともに終了",
        "creation failed" => "作成失敗",
        "shown" => "表示中",
        "line" => "ライン",
        "line {id}" => "ライン {id}",
        "jump to a message of the shown line" => "表示中のラインのメッセージへ移動",
        "Timeline" => "タイムライン",
        "Enter actions · Esc close" => "Enter 操作 · Esc 閉じる",
        "Timeline actions" => "タイムライン操作",
        "↑↓ select · Enter confirm · Esc cancel" => "↑↓ 選択 · Enter 確認 · Esc キャンセル",
        "Jump to message" => "メッセージへ移動",
        "Edit as a new draft" => "新しい下書きとして編集",
        "Quote message" => "メッセージを引用",
        "Create branch from here" => "ここからブランチを作成",
        "Before this message" => "このメッセージの前",
        "Fork session" => "セッションをフォーク",
        "1. Create fork" => "1. フォークを作成",
        "2. Cancel" => "2. キャンセル",
        "Creates a new session; the current session stays unchanged." => {
            "新しいセッションを作成します。現在のセッションは変更されません。"
        }
        "No messages yet." => "メッセージはまだありません。",
        "Already on screen above; /tui jumps to it" => "すでに上に表示中。/tui で移動できます",
        "{count} earlier messages · Enter or click to load" => {
            "過去のメッセージ {count} 件 · Enter かクリックで読込"
        }
        "follow, talk to and end this session's lines" => {
            "このセッションのラインを追い、話しかけ、終了"
        }
        "End line {id}?" => "{id} のラインを終了しますか？",
        "y end it" => "y 終了",
        "n cancel" => "n キャンセル",
        "main is the session itself; a line ends, main does not" => {
            "main はセッション自体です。ラインは終了できますが main は終了しません"
        }
        "Line has ended:" => "ラインは終了しました:",
        "Esc close" => "Esc 閉じる",
        "/{name} needs {argument}" => "/{name} には {argument} が必要です",
        "/{name} takes text only; remove {label} to send" => {
            "/{name} はテキストのみです。{label} を削除してから送信してください"
        }
        "e edit · b branch · f fork" => "e 編集 · b ブランチ · f フォーク",
        "[Copy]" => "[コピー]",
        "[Copy with attachments]" => "[添付ファイル付きでコピー]",
        "e edit" => "e 編集",
        "Fork the session before “{message}”?" => {
            "「{message}」の前でセッションをフォークしますか？"
        }
        "Fork the session after the last turn?" => {
            "最後のターンの後でセッションをフォークしますか？"
        }
        "⑂ new line from {id} · Esc cancel" => "⑂ {id} から新しいライン · Esc キャンセル",
        "⑂ new line from {id}" => "⑂ {id} から新しいライン",
        "Title (optional)" => "タイトル（任意）",
        "Task" => "タスク",
        "Tab switch field · Enter open · Esc cancel" => {
            "Tab 項目切替 · Enter 作成 · Esc キャンセル"
        }
        "Line title must be a single line" => "ラインのタイトルは1行にしてください",
        "Line title must be at most {limit} characters" => {
            "ラインのタイトルは最大 {limit} 文字です"
        }
        "A fork copies main; b opens a line here" => {
            "フォークは main のみ複製します。b でここにラインを開けます"
        }
        "A line opens from text; images and files were not included" => {
            "ラインはテキストで開きます。画像とファイルは含まれません"
        }
        "No finished turn to cut at yet" => "切り出せる終了済みのターンがまだありません",
        "forked {id} · {count} messages" => "{id} をフォーク · {count} 件",
        "after message {count}" => "{count} 件目のメッセージの後",
        "open a line from the end of the shown line" => "表示中のラインの末尾からラインを開く",
        "fork the session at its last finished turn" => {
            "最後に終了したターンでセッションをフォーク"
        }
        "rename this session" => "このセッションの名前を変更",
        "Renamed to {title}" => "{title} に名前を変更しました",
        "The Session is now untitled." => "セッションはタイトルなしになりました。",
        "The report preview expired. Prepare it again." => {
            "レポートのプレビューが期限切れです。もう一度準備してください。"
        }
        "This daemon does not support renaming Sessions" => {
            "このデーモンはセッションの名前変更に対応していません"
        }
        "Renaming failed" => "名前の変更に失敗しました",
        "Delete \"{name}\"?" => "「{name}」を削除しますか?",
        "Deleted {name}." => "{name} を削除しました。",
        "Nothing was removed: no stored Session {name}." => {
            "何も削除されませんでした: 保存されたセッション {name} はありません。"
        }
        "Delete failed" => "削除に失敗しました",
        "This daemon does not support deleting Sessions" => {
            "このデーモンはセッションの削除に対応していません"
        }
        "Starting" => "起動中",
        "Delegation result" => "委任結果",
        "Enter details · x stop selected · Ctrl+X stop all · Esc close" => {
            "Enter 詳細 · x 選択を停止 · Ctrl+X 全停止 · Esc 閉じる"
        }
        "x interrupt member · Esc back" => "x メンバー中断 · Esc 戻る",
        "read-only" => "読取専用",
        "Member Session" => "メンバーセッション",
        "Loading conversation..." => "会話を読込中…",
        "No conversation yet" => "会話なし",
        "Observing conversation" => "会話を表示中",
        "Conversation unavailable" => "会話は利用不可",
        "Session closed" => "セッション終了",
        "Member conversation" => "メンバーの会話",
        "x stop command · Esc back" => "x コマンド停止 · Esc 戻る",
        "x stop command · Esc close" => "x コマンド停止 · Esc 閉じる",
        "x stop workflow · Esc close" => "x ワークフロー停止 · Esc 閉じる",
        "Esc back" => "Esc 戻る",
        "Tail preview - last 2,000 lines / 50 KiB" => "末尾プレビュー - 直近 2,000 行 / 50 KiB",
        "Loading output..." => "出力を読込中…",
        "No output yet" => "出力なし",
        "Live output unavailable" => "ライブ出力不可",
        "Live output unavailable in this profile" => "このプロファイルではライブ出力不可",
        "Output read failed" => "出力の読込失敗",
        "Completed" => "完了",
        "Failed" => "失敗",
        "Cancelled" => "キャンセル済み",
        "workflow" => "ワークフロー",
        "Stopping" => "停止中",
        "Stopped" => "停止済み",
        "Interrupted" => "中断済み",
        "last observed" => "最終観測",
        "Loading Workflow runs... Stop-all unavailable" => "ワークフロー実行を読込中… 全停止不可",
        "Workflow: last observed; refresh failed, reopen to retry" => {
            "ワークフロー：最終観測。更新失敗、開き直して再試行"
        }
        "Workflow runs unavailable; reopen to retry" => {
            "ワークフロー実行を取得不可。開き直して再試行"
        }
        "The selected Workflow run is no longer available" => {
            "選択したワークフロー実行はもうありません"
        }
        "Workflow inventory is incomplete; stop-all unavailable" => {
            "ワークフロー一覧が不完全。全停止不可"
        }
        "Workflow stop unavailable" => "ワークフロー停止不可",
        "Run no longer available; last observed record" => "実行はもうありません。最終観測の記録",
        "x stop workflow · Esc back" => "x ワークフロー停止 · Esc 戻る",
        "Run" => "実行",
        "Source" => "ソース",
        "Stages" => "ステージ",
        "result" => "結果",
        "Log" => "ログ",
        "Report" => "レポート",
        "waiting" => "待機中",
        "launching" => "起動中",
        "completed" => "完了",
        "failed" => "失敗",
        "stopped" => "停止済み",
        "skipped" => "スキップ",
        "lost" => "消失",
        "none" => "なし",
        "pending" => "保留中",
        "delivered" => "配信済み",
        "undeliverable" => "配信不可",
        "Agent is starting; no member Session to stop yet" => {
            "エージェント起動中。停止対象のメンバーはまだなし"
        }
        "Provider members are controlled by the leader; no stop here" => {
            "プロバイダーメンバーはリーダー管理。ここでは停止不可"
        }
        "Provider members have no conversation to open here" => {
            "プロバイダーメンバーの会話はここで開けません"
        }
        "That delegation is no longer in this transcript" => {
            "その委任はトランスクリプトにもうありません"
        }
        "Member model" => "メンバーモデル",
        "No model observed" => "モデル未観測",
        "Observing member..." => "メンバーを観測中…",
        "{model} (observation unavailable)" => "{model}（観測不可）",
        "{model} (Session closed)" => "{model}（セッション終了）",
        "{model} (last observed)" => "{model}（最終観測）",
        "Agent: {name}" => "エージェント：{name}",
        "Provider member: {name}" => "プロバイダーメンバー：{name}",
        "Task: {task}" => "タスク：{task}",
        "Activity: {activity}" => "活動：{activity}",
        "Activity: not observed on this attachment" => "活動：この接続では未観測",
        "Result: {result}" => "結果：{result}",
        "Controlled by the leader" => "リーダーが管理",
        "› Open member conversation" => "› メンバーの会話を開く",
        "Not started" => "未開始",
        "Reason: {reason}" => "理由：{reason}",
        "Copied to clipboard" => "コピーしました",
        "Copy shortened for privacy." => "プライバシー保護のため一部を省略してコピーしました。",
        "Opened link" => "リンクを開きました",
        "Link: {url}" => "リンク：{url}",
        "Not available" => "利用不可",
        "Compaction window" => "圧縮ウィンドウ",
        "Enter edit · r reset" => "Enter 編集 · r リセット",
        "↑↓ move · Esc close" => "↑↓ 移動 · Esc 閉じる",
        "Compaction window: {error}" => "圧縮ウィンドウ: {error}",
        "Enter save the saved preference · Esc cancel" => {
            "Enter 保存済みの設定を保存 · Esc キャンセル"
        }
        "set at startup" => "起動時に設定",
        "raised to the floor" => "下限まで引き上げ",
        "over capacity" => "容量超過",
        "{effective} · saved {literal} ({reason})" => {
            "{effective} · 保存済み {literal}（{reason}）"
        }
        "Compaction settings are not available" => "圧縮設定は利用できません",
        "Compaction window {configured} raised to the shaping floor {tokens} for the current model" => {
            "圧縮ウィンドウ {configured} は現在のモデルのシェーピング下限 {tokens} に引き上げられました"
        }
        "files changed  {count}" => "変更ファイル  {count}",
        "active session" => "アクティブセッション",
        "new-session draft" => "新規セッション下書き",
        "Tool approvals: {title} ({target})" => "ツール承認：{title}（{target}）",
        "Reconnecting to App Server…" => "App Server に再接続中…",
        "Reconnecting to App Server… draft kept" => "App Server に再接続中… 下書きを保持しました",
        "Reconnected to App Server." => "App Server に再接続しました。",
        "Reconnected to App Server; previous turn interrupted. Continue below." => {
            "App Server に再接続しました。前のターンは中断されました。以下から続けてください。"
        }
        "Disconnected · draft kept" => "切断 · 下書き保持",
        "The App Server closed this interface: {reason}" => {
            "App Server が画面を閉じました：{reason}"
        }
        "Could not open this Session; draft kept. Exit and run: {command}" => {
            "このセッションは開けません。下書きは保持。終了して実行：{command}"
        }
        "Could not open this Session; draft kept. Exit and resume this Session." => {
            "このセッションは開けません。下書きは保持。終了してセッションを再開。"
        }
        "Could not open this Session; draft kept. Exit and start again." => {
            "このセッションは開けません。下書きは保持。終了してもう一度始めてください。"
        }
        "Could not open this Session · draft kept" => "このセッションは開けません · 下書きは保持",
        "Disconnected; draft kept. Exit and resume this Session." => {
            "切断。下書きは保持。終了してセッションを再開"
        }
        "Cannot open this Session; draft kept." => "このセッションは開けません。下書きは保持。",
        "Disconnected; draft kept. Exit and run: {command}" => {
            "切断。下書きは保持。終了して実行：{command}"
        }
        "Disconnected; command outcome unknown" => "切断。コマンド結果は不明",
        "Message queued" => "キューに追加",
        "Run a shell command · Esc to exit" => "shell コマンドを実行 · Esc 終了",
        "! shell mode" => "! shell モード",
        "!! shell mode · not sent to the model" => "!! shell モード · モデルへ未送信",
        "Leave shell mode to quote a message" => "引用するには shell モードを終了",
        "A shell command is already running" => "shell コマンド実行中",
        "Running… · Ctrl+C to interrupt · {seconds}s" => "実行中… · Ctrl+C 中断 · {seconds}s",
        "exit code {code}" => "終了コード {code}",
        "killed by {signal}" => "{signal} で強制終了",
        "interrupted" => "中断済み",
        "done" => "完了",
        "failed: {reason}" => "失敗：{reason}",
        "Shell output was not recorded: {reason}" => "Shell 出力は未記録：{reason}",
        "Shell: {reason}" => "Shell：{reason}",
        "Reading clipboard…" => "クリップボード読込中…",
        "Reading image…" => "画像を読み込み中…",
        "Wait for the image insertion before sending" => "画像の挿入完了後に送信",
        "The image could not be read" => "画像を読み込めませんでした",
        "An image is still being inserted; paste again when it is in" => {
            "画像を挿入中です。完了後にもう一度貼り付けてください"
        }
        "The clipboard is still being inserted; paste again when it is in" => {
            "クリップボードを挿入中です。完了後にもう一度貼り付けてください"
        }
        "Clipboard: {reason}" => "クリップボード：{reason}",
        "Wait for clipboard insertion before sending" => "クリップボード挿入の完了後に送信",
        "A submission accepts at most 20 images" => "送信できる画像は最大 20 枚",
        "first frame" => "先頭フレームのみ",
        "re-encoded" => "再エンコード",
        "The current model does not accept images; remove {label} to send" => {
            "このモデルは画像非対応。{label} を削除して送信"
        }
        "Files" => "ファイル",
        "Searching…" => "検索中…",
        "type filter · enter select · esc back · closes at /" => {
            "フィルタを入力 · enter 選択 · esc 戻る · / で閉じる"
        }
        "↑↓ select · enter/tab insert · esc close" => "↑↓ 選択 · enter/tab 挿入 · esc 閉じる",
        "not sent to the model" => "モデルへ未送信",
        "… {count} more lines" => "… 残り {count} 行",
        "… {count} earlier lines" => "… 前に {count} 行",
        "Interrupt requested; Ctrl+C again to exit" => "中断を要求。再度 Ctrl+C で終了",
        "Press Ctrl+C again to exit" => "再度 Ctrl+C で終了",
        "User interrupted the run." => "ユーザーが中断しました。",
        "Could not save the language: {error}" => "言語を保存できません：{error}",
        "Language set to {locale}" => "言語を {locale} に設定",
        "Language set to system default" => "言語をシステム既定に設定",
        "Connected {provider}" => "{provider} に接続済み",
        "Opened {url}" => "{url} を開きました",
        "Tool details not saved: {error}" => "ツール詳細の保存失敗：{error}",
        "Thinking details not saved: {error}" => "思考詳細の保存失敗：{error}",
        "/{name} needs a session — send a message first" => {
            "/{name} はセッションが必要。先にメッセージを送信"
        }
        "Nothing is running" => "実行中の処理なし",
        "No queued message" => "キューは空",
        "Only in fullscreen (/tui)" => "全画面のみ（/tui）",
        "new session" => "新規セッション",
        "resumed {id} · {count} messages" => "{id} を再開 · {count} 件",
        "Earlier messages · {key}" => "以前のメッセージ · {key}",
        "Clears terminal output from before Dim started" => "Dim 起動前の端末出力は消去されます",
        "Error: {message}" => "エラー：{message}",
        "working…  {elapsed}" => "処理中…  {elapsed}",
        "thinking…  {elapsed}" => "思考中…  {elapsed}",
        "Ask anything... · Ctrl+J newline" => "何でも質問… · Ctrl+J 改行",
        "Earlier history · {id} · {count} messages" => "過去の履歴 · {id} · {count} 件",
        "No active session" => "アクティブセッションなし",
        "answer required" => "要回答",
        "permission required" => "要許可",
        "shift+← edit last · ctrl+s steer now" => "shift+← 最後をedit · ctrl+s 今すぐ steer",
        "+{count} more · shift+← edit last · ctrl+s steer now" => {
            "+{count} 件 · shift+← 最後をedit · ctrl+s 今すぐ steer"
        }
        "Queue ({count})" => "キュー（{count}）",
        "Thinking…" => "思考中…",
        "Thought" => "思考済み",
        "Thought for {duration}" => "{duration} 思考",
        "Welcome to DIM {version}!" => "DIM {version} へようこそ！",
        "Type / for commands · Ctrl+P for the palette" => "/ でコマンド · Ctrl+P でパレット",
        "Workspace" => "ワークスペース",
        "Git branch" => "Git ブランチ",
        "Bye!" => "さようなら！",
        "DIM Web is ready" => "DIM Web 準備完了",
        "Opened in your browser" => "ブラウザで開きました",
        "Open the sign-in link below" => "下のサインインリンクを開く",
        "Web" => "Web",
        "Sign-in link:" => "サインインリンク：",
        "Resume" => "再開",
        "Press Ctrl+C to stop the Web workspace." => "Ctrl+C で Web ワークスペースを停止。",
        "Feedback or ideas? Join us on Discord:" => "フィードバックやアイデアは Discord へ：",
        "To resume this session:" => "セッションの再開：",

        "start a new session" => "新規セッションを開始",
        "show or set the reasoning effort" => "推論強度を表示・設定",
        "show or set the priority service tier (on|off)" => {
            "優先サービス階層を表示・設定（on|off）"
        }
        "list agents or switch this session's agent" => "エージェント一覧・切替",
        "list MCP servers, sign in or out (login|logout ID)" => {
            "MCP サーバー一覧・サインイン/アウト（login|logout ID）"
        }
        "resume a previous session" => "過去のセッションを再開",
        "turn the web interface on or off" => "Web インターフェースをオン・オフ",
        "show the context window usage" => "コンテキスト使用量を表示",
        "interrupt the run" => "実行を中断",
        "steer with the next queued message" => "次のキューメッセージで steer",
        "scroll to the top" => "先頭へスクロール",
        "scroll to the bottom" => "末尾へスクロール",
        "pick an earlier message to edit or quote" => "過去のメッセージを編集・引用",
        "cycle tool details and compaction summaries" => "ツール詳細と圧縮サマリーの表示を順に切替",
        "switch between fullscreen and scrollback" => "全画面/スクロールバック切替",
        "switch theme" => "テーマを切替",
        "switch language" => "言語を切替",
        "select a model" => "モデルを選択",
        "connect a provider" => "プロバイダーに接続",
        "sign in to DimAgent" => "DimAgent にサインイン",
        "DimAgent account · usage · sign out" => "DimAgent アカウント · 使用量 · サインアウト",
        "configure tool approvals" => "ツール承認を設定",
        "choose ask or full access" => "確認かフルアクセスを選ぶ",
        "open settings" => "設定を開く",
        "exit" => "終了",

        "Default for new sessions in {folder}: {model}" => {
            "新規セッションの {folder} での既定モデル：{model}"
        }
        "Default for new sessions: {model}" => "新規セッションの既定モデル：{model}",
        "Enter select · Esc clear/close" => "Enter 選択 · Esc 消去/閉じる",
        "esc close" => "esc 閉じる",
        "Suggestions" => "候補",
        "Skills" => "スキル",
        "Skill loaded: {name}" => "スキル読み込み：{name}",
        "Hook context · {count} line" => "フックのコンテキスト · {count} 行",
        "Hook context · {count} lines" => "フックのコンテキスト · {count} 行",
        "Stop hook follow-up · {count} line" => "Stop フックのフォローアップ入力 · {count} 行",
        "Stop hook follow-up · {count} lines" => "Stop フックのフォローアップ入力 · {count} 行",
        "Commands" => "コマンド",
        "Command Palette" => "コマンドパレット",
        "No matches" => "一致なし",

        "[Text: {preview} ({count} chars)]" => "[テキスト：{preview}（{count} 文字）]",
        "[... {count} lines]" => "[... {count} 行]",
        "pasted text" => "貼り付けテキスト",

        "on" => "オン",
        "off" => "オフ",
        "Interface" => "UI",
        "Theme" => "テーマ",
        "Language" => "言語",
        "Startup UI form" => "起動時の UI",
        "Default send mode" => "既定の送信モード",
        "fullscreen" => "全画面",
        "scrollback" => "スクロールバック",
        "Tool details" => "ツール詳細",
        "Thinking details" => "思考詳細",
        "expanded" => "展開",
        "collapsed" => "折りたたみ",
        "Mouse" => "マウス",
        "Permissions" => "権限",
        "Tool approvals" => "ツール承認",
        "Execution" => "実行",
        "Models" => "モデル",
        "Settings" => "設定",
        "↑↓ move · Enter select · ←→/Space change · Esc close" => {
            "↑↓ 移動 · Enter 選択 · ←→/Space 変更 · Esc 閉じる"
        }

        "↑↓ preview · Enter save · Esc restore" => "↑↓ プレビュー · Enter 保存 · Esc 復元",
        "System default ({locale})" => "システム既定（{locale}）",

        "↑↓ preview · Enter apply · Esc cancel" => {
            "↑↓ プレビュー · Enter 適用 · Esc キャンセル"
        }
        "System" => "システム",
        "Could not save the theme: {error}" => "テーマを保存できません：{error}",

        "Sessions" => "セッション",
        "Recent sessions unavailable: {error}" => "最近のセッションを取得できません: {error}",
        "An attachment is still being prepared; wait or cancel it before switching computers." => {
            "添付ファイルを準備中です。コンピューターを切り替える前に待つかキャンセルしてください。"
        }
        "Two drafts are still here; clear one before opening the command palette." => {
            "下書きが 2 つ残っています。コマンドパレットを開く前に 1 つ消してください。"
        }
        "Sessions · This workspace" => "セッション · このワークスペース",
        "Sessions · This repository" => "セッション · このリポジトリ",
        "Sessions · All workspaces" => "セッション · すべてのワークスペース",
        "No saved sessions in this workspace. Ctrl+S shows more." => {
            "このワークスペースに保存済みセッションはありません。Ctrl+S で他のワークスペースを表示します。"
        }
        "Enter open · Ctrl+X delete · Ctrl+S scope · Ctrl+R refresh · Esc close" => {
            "Enter 開く · Ctrl+X 削除 · Ctrl+S 範囲 · Ctrl+R 更新 · Esc 閉じる"
        }
        "Loading sessions..." => "セッションを読込中…",
        "No saved sessions yet." => "保存済みセッションなし。",
        "No matching sessions." => "一致するセッションなし。",
        "now" => "たった今",
        "{count}m ago" => "{count}分前",
        "{count}h ago" => "{count}時間前",
        "{count}d ago" => "{count}日前",

        "Select a model" => "モデルを選択",
        "Loading models..." => "モデルを読込中…",
        "No models available. Connect a provider first." => {
            "利用可能なモデルなし。先にプロバイダーに接続"
        }
        "No matching models." => "一致するモデルなし。",
        "current" => "現在",
        "Edit models" => "モデルを編集",
        "{provider}: 1 model unavailable · dimcode models {id}" => {
            "{provider}：1 モデル利用不可 · dimcode models {id}"
        }
        "{provider}: {count} models unavailable · dimcode models {id}" => {
            "{provider}：{count} モデル利用不可 · dimcode models {id}"
        }
        "{provider}: 1 model needs a window · dimcode models {id} --set-missing-limits" => {
            "{provider}：1 モデルにウィンドウが必要です · dimcode models {id} --set-missing-limits"
        }
        "{provider}: {count} models need a window · dimcode models {id} --set-missing-limits" => {
            "{provider}：{count} モデルにウィンドウが必要です · dimcode models {id} --set-missing-limits"
        }
        "{provider}: no models · dimcode models {id} --refresh" => {
            "{provider}：モデルなし · dimcode models {id} --refresh"
        }
        "{provider}: no models · add a model with provider.models.create" => {
            "{provider}：モデルなし · provider.models.create でモデルを追加"
        }
        "{provider}: {unavailable} unavailable and {disabled} disabled · dimcode models {id}" => {
            "{provider}：{unavailable} 個利用不可、{disabled} 個無効 · dimcode models {id}"
        }
        "{provider}: catalog unreadable · dimcode models {id}" => {
            "{provider}：カタログを読み取れません · dimcode models {id}"
        }
        "A model whose limits are undeclared cannot be selected; declare them with dimcode models {id} --set-missing-limits --context-window N --max-output-tokens N." => {
            "上限が未宣言のモデルは選択できません。dimcode models {id} --set-missing-limits --context-window N --max-output-tokens N で宣言してください。"
        }
        "Declare them with dimcode models {provider} --set-limits {model} --context-window N --max-output-tokens N." => {
            "dimcode models {provider} --set-limits {model} --context-window N --max-output-tokens N で宣言してください。"
        }
        "No cached catalog. Sign in and run models PROVIDER --refresh." => {
            "キャッシュされたカタログがありません。サインインして models PROVIDER --refresh を実行してください。"
        }
        "Saved model preferences cleared" => "保存したモデル設定を消去しました",
        "{provider}: 1 model disabled · dimcode models {id}" => {
            "{provider}：1 モデル無効 · dimcode models {id}"
        }
        "{provider}: {count} models disabled · dimcode models {id}" => {
            "{provider}：{count} モデル無効 · dimcode models {id}"
        }
        "No models. Run dimcode models {id} --refresh to list them." => {
            "モデルがありません。dimcode models {id} --refresh で一覧できます。"
        }
        "No models. The provider listed none." => {
            "モデルがありません。このプロバイダーは何も一覧しませんでした。"
        }
        "Enter select · Esc back" => "Enter 選択 · Esc 戻る",
        "Subagent models" => "サブエージェントモデル",
        "Subagent models: {policy}" => "サブエージェントモデル：{policy}",
        "Fixed subagent model" => "サブエージェントモデル固定",
        "Agent choice (default)" => "エージェント選択（既定）",
        "Agent choice" => "エージェント選択",
        "Inherit requesting branch" => "依頼元ブランチを継承",
        "Fixed model" => "固定モデル",
        "Applies to new members, including named Agents." => {
            "名前付きエージェント含む新規メンバーに適用。"
        }
        "Existing members keep their models." => "既存メンバーはモデルを維持。",
        "Conversation model" => "会話モデル",
        "Selected: {model}" => "選択中：{model}",
        "Model management" => "モデル管理",
        "Manage models" => "モデルを管理",
        "1 provider" => "1 Provider",
        "{count} providers" => "{count} Providers",
        "ready" => "準備完了",
        "no models" => "モデルなし",
        "catalog unreadable" => "catalog を読めません",
        "{count} with missing limits" => "{count} 件が上限未宣言",
        "{count} unavailable" => "{count} 件が利用不可",
        "{count} disabled" => "{count} 件が無効",
        "{count} without models" => "{count} 件がモデルなし",
        "{count} unreadable" => "{count} 件が読み取り不可",
        "{unavailable} unavailable, {disabled} disabled" => {
            "{unavailable} 件利用不可、{disabled} 件無効"
        }
        "Enter select + default · ←/→ effort · Tab section · Esc clear/close" => {
            "Enter 選択して既定に設定 · ←/→ 推論強度 · Tab セクション · Esc 消去/閉じる"
        }
        "Enter change · Tab section · Esc clear/close" => {
            "Enter 変更 · Tab セクション · Esc 消去/閉じる"
        }
        "Enter manage · Tab section · Esc clear/close" => {
            "Enter 管理 · Tab セクション · Esc 消去/閉じる"
        }
        "Enter manage · Esc back" => "Enter 管理 · Esc 戻る",
        "unknown" => "不明",
        "Subagent model policy saved" => "サブエージェントモデル方針を保存",
        "Subagent model policy changed elsewhere; choose again to reread it" => {
            "サブエージェントモデル方針が他で変更済み。再選択で再読込"
        }
        "Subagent model policy: {error}" => "サブエージェントモデル方針：{error}",
        "drawing diagram… {count} lines" => "図を描画中… {count} 行",
        "Task complete" => "タスク完了",
        "Background task finished: {label}" => "バックグラウンドタスク完了：{label}",
        "Background task failed: {label}" => "バックグラウンドタスク失敗：{label}",
        "Background task stopped: {label}" => "バックグラウンドタスク停止：{label}",
        "Background tasks" => "バックグラウンドタスク",
        "Nothing runs in the background." => "バックグラウンドで実行中のものはありません。",
        "No matching tasks." => "一致するタスクがありません。",
        "Permission needed: {tool}" => "許可が必要：{tool}",
        "Question waiting for your answer" => "回答待ちの質問あり",
        "Notify when agent needs you" => "要対応時に通知",
        "Show ACP sessions" => "ACP セッションを表示",
        "Prompt suggestion" => "プロンプト候補",
        "Prompt suggestion: {error}" => "プロンプト候補：{error}",
        "Suggestions are paused in this session because offers went unused. Turn them off and on in /settings to resume." => {
            "このセッションでは提案が使われなかったため、プロンプト候補を一時停止しました。再開するには /settings でオフにしてからオンにします。"
        }
        "show the key bindings" => "キーバインドを表示",
        "check for a newer version" => "新しいバージョンを確認",
        "Application keys" => "アプリキー",
        "Enter submit when idle · Shift+Enter / Alt+Enter / Ctrl+J newline · ↑↓ history" => {
            "待機中は Enter で送信 · Shift+Enter / Alt+Enter / Ctrl+J で改行 · ↑↓ 履歴"
        }
        "Running with a draft: Enter {default} · Ctrl+S {alternate}" => {
            "実行中の下書き: Enter {default} · Ctrl+S {alternate}"
        }
        "Empty draft: {keys} steer first queued" => "下書きが空なら {keys} でキューの先頭を steer",
        "Ctrl+P commands · Ctrl+O expand or collapse tools and thinking · Esc interrupt, queued messages return · Shift+← edit last queued" => {
            "Ctrl+P コマンド · Ctrl+O でツールと思考を展開/折りたたみ · Esc 中断、キューのメッセージは入力欄へ戻る · Shift+← 最後のキューを編集"
        }
        "Reading file" => "ファイルを読み取り中",
        "Searching" => "検索中",
        "Editing file" => "ファイルを編集中",
        "Running command" => "コマンドを実行中",
        "Running tool" => "ツールを実行中",
        "Ctrl+Enter interrupt and send now: the draft and every held message, as one message" => {
            "Ctrl+Enter で中断して即送信：下書きと保留中の全メッセージを 1 通にまとめます"
        }
        "Send now failed: {error}; the draft was kept" => {
            "即時送信に失敗しました: {error}。下書きは残しました"
        }
        "Send now failed: {error}" => "即時送信に失敗しました: {error}",
        "Send now cancelled; the draft was kept" => "即時送信を取り消しました。下書きは残しました",
        "Send now is still stopping the run; the draft was kept" => {
            "送信即時はまだ実行を停止中です。下書きは保持されました"
        }
        "Send now is stopping the run; paste again when the draft is sent" => {
            "送信即時は実行を停止中です。下書きの送信後に貼り付けてください"
        }
        "Send now is waiting for the insertion before sending" => {
            "送信即時は挿入を待ってから送信します"
        }
        "Ctrl+C clear, twice to exit · Ctrl+D exit on an empty draft" => {
            "Ctrl+C クリア、2 回で終了 · 空なら Ctrl+D で終了"
        }
        "Shift+Tab cycle permissions (composer focused)" => {
            "Shift+Tab 権限を切り替え（入力欄にフォーカス時）"
        }
        "Shift+Tab newer target while picked · Esc return to composer" => {
            "選択中は Shift+Tab で新しい項目へ · Esc 入力欄に戻る"
        }
        "Permission unavailable" => "権限を利用できません",
        "Fullscreen" => "全画面",
        "PageUp/PageDown scroll · Home/End top or bottom (empty draft) · Tab pick a message, e edit it, q quote it" => {
            "PageUp/PageDown スクロール · Home/End 先頭/末尾 (下書きが空の場合) · Tab メッセージ選択、e 編集、q 引用"
        }
        "wheel scroll · drag select and copy · click a link to open it, a tool group to expand it" => {
            "ホイール スクロール · ドラッグ 選択・コピー · クリック リンクを開く/ツールグループ展開"
        }
        "mouse off (/settings): the terminal selects and copies" => {
            "マウスオフ（/settings）：端末で選択・コピー"
        }
        "Terminal-owned history" => "端末管理の履歴",
        "scroll: {value}" => "スクロール：{value}",
        "search: {value}" => "検索：{value}",
        "copy: {value}" => "コピー：{value}",
        "terminal search" => "端末検索",
        "terminal scrollback" => "端末のスクロールバック",
        "terminal copy" => "端末コピー",
        "drag to select" => "ドラッグで選択",
        "drag or {shortcut}" => "ドラッグまたは {shortcut}",
        "Compacting context…" => "コンテキストを圧縮しています…",
        "Context compacted" => "コンテキストを圧縮しました",
        "Context compaction skipped" => "コンテキストの圧縮をスキップしました",
        "Context compaction failed" => "コンテキストの圧縮に失敗しました",
        "Context compaction cancelled" => "コンテキストの圧縮をキャンセルしました",
        "Context" => "コンテキスト",
        "Context unavailable until the model answers" => {
            "モデルの応答後にコンテキスト使用量を表示します"
        }
        "Context available after the next model request" => {
            "次のモデルリクエスト後にコンテキスト使用量を表示します"
        }
        "Context usage unavailable" => "コンテキスト使用量を取得できません",
        "near the compaction threshold" => "圧縮しきい値に接近",
        "This daemon does not support context compaction" => {
            "このデーモンはコンテキストの圧縮に対応していません"
        }
        "compact the context of the shown line" => "表示中のラインのコンテキストを圧縮",
        "follow or change the shown line's goal" => "表示中のラインのゴールを追従または変更",
        "◎ goal active" => "◎ ゴール実行中",
        "◎ goal paused" => "◎ ゴール一時停止",
        "Context compacted without a new model summary" => {
            "モデルによる新しい要約なしでコンテキストを圧縮しました"
        }
        "missing sections: {parts}" => "不足している項目：{parts}",
        "insufficient space: {parts}" => "空き不足：{parts}",
        "system prompt" => "システムプロンプト",
        "tools" => "ツール",
        "appended messages" => "追加メッセージ",
        "keyed baseline" => "キー付きベースライン",
        "pinned inputs" => "固定された入力",
        "digest" => "ダイジェスト",
        "summary" => "要約",
        "The first message was not sent; your new draft was kept." => {
            "最初のメッセージは送信されませんでした。新しい下書きは保持されています。"
        }
        "The App Server is still {server} because other clients are using it; this {client} client uses it too. Run `dimcode daemon stop` when they are done, and the next start runs {client}." => {
            "App Server はまだ {server} です。他のクライアントが使用中のため、この {client} クライアントもそれを使います。終わったら `dimcode daemon stop` を実行してください。次回の起動では {client} が動きます。"
        }
        "The App Server is still {server} because other clients are using it, and it speaks protocol v{protocol}, which this {client} client cannot use. No Session was started. Run `dimcode daemon stop` when they are done, and the next start runs {client}." => {
            "App Server はまだ {server} です。他のクライアントが使用中で、プロトコル v{protocol} を使用しており、この {client} クライアントはそれを使用できません。セッションは開始していません。終わったら `dimcode daemon stop` を実行してください。次回の起動では {client} が動きます。"
        }
        "The App Server is still {server} because other clients are using it (connections: {connections}, attached Sessions: {attached}, running turns: {running}), and it speaks protocol v{protocol}, which this {client} client cannot use. No Session was started. Run `dimcode daemon stop` when they are done, and the next start runs {client}." => {
            "App Server はまだ {server} です。他のクライアントが使用中で（接続: {connections}、アタッチ中のセッション: {attached}、実行中のターン: {running}）、プロトコル v{protocol} を使用しており、この {client} クライアントはそれを使用できません。セッションは開始していません。終わったら `dimcode daemon stop` を実行してください。次回の起動では {client} が動きます。"
        }
        "The App Server is still {server} because other clients are using it (connections: {connections}, attached Sessions: {attached}, running turns: {running}); this {client} client uses it too. Run `dimcode daemon stop` when they are done, and the next start runs {client}." => {
            "App Server はまだ {server} です。他のクライアントが使用中です（接続: {connections}、アタッチ中のセッション: {attached}、実行中のターン: {running}）。この {client} クライアントもそれを使います。終わったら `dimcode daemon stop` を実行してください。次回の起動では {client} が動きます。"
        }
        "The App Server is still using a different build of {server}. Some features may be unavailable. After active work finishes, exit this client, run `{command}`, then reopen it." => {
            "App Server はまだ {server} の別のビルドを使用しています。一部の機能が使えない場合があります。作業が終わったらこのクライアントを終了し、`{command}` を実行してから再度開いてください。"
        }
        "The App Server's build could not be verified as this client's. If features are missing after an update, wait for active work to finish, exit this client, run `{command}`, then reopen it." => {
            "App Server のビルドがこのクライアントと同じか確認できませんでした。更新後に機能が足りない場合は、作業が終わるのを待ってこのクライアントを終了し、`{command}` を実行してから再度開いてください。"
        }
        "Upgrading the local store from format v{from} to v{to}; this can take a while on a large store." => {
            "ローカルストアをフォーマット v{from} から v{to} にアップグレードしています。大きなストアでは時間がかかることがあります。"
        }
        "Upgrading the local store · {seconds} s · {stage}" => {
            "ローカルストアをアップグレード中 · {seconds} 秒経過 · {stage}"
        }
        "moving retained images into Session files" => {
            "保持された画像をセッションファイルに移しています"
        }
        "updating the text index of the rows that changed" => {
            "変更された行のテキストインデックスを更新しています"
        }
        "checking and committing the upgraded store" => {
            "アップグレードしたストアを検証してコミットしています"
        }
        "A prompt save is still in progress" => "プロンプトの保存がまだ進行中です",
        "Base prompt" => "基本プロンプト",
        "Before/after comparison is unavailable for this record." => {
            "この記録には変更前後の比較がありません。"
        }
        "Cancelling generation…" => "生成をキャンセルしています…",
        "Changes" => "変更",
        "Compaction prompt" => "圧縮プロンプト",
        "Could not open the share destination" => "共有先を開けませんでした",
        "Could not save ZIP" => "ZIP を保存できませんでした",
        "Default: current-session diagnostics only." => "既定：現在のセッションの診断情報のみ。",
        "Draft a GitHub issue" => "GitHub Issue を下書き",
        "Email the ZIP to {email}" => "ZIP を {email} にメール送信",
        "Enter apply · Esc back" => "Enter 適用 · Esc 戻る",
        "This report contains error diagnostics only; session text is unavailable." => {
            "このレポートにはエラー診断情報のみが含まれます。セッション本文は利用できません。"
        }
        "Esc back · x stop agent · ↑↓ PgUp PgDn scroll · Home/End jump" => {
            "Esc 戻る · x エージェントを停止 · ↑↓ PgUp PgDn スクロール · Home/End 移動"
        }
        "Esc back · ↑↓ PgUp PgDn scroll · Home/End jump" => {
            "Esc 戻る · ↑↓ PgUp PgDn スクロール · Home/End 移動"
        }
        "[x] Include chat context (redacted)" => "[x] チャットの文脈を含める（秘匿済み）",
        "[x] Include chat context (not redacted)" => "[x] チャットの文脈を含める（未秘匿）",
        "[ ] Include chat context" => "[ ] チャットの文脈を含める",
        "[x] Omit recent activity" => "[x] 最近のアクティビティを省く",
        "[ ] Omit recent activity" => "[ ] 最近のアクティビティを省く",
        "[x] Omit error codes" => "[x] エラーコードを省く",
        "[ ] Omit error codes" => "[ ] エラーコードを省く",
        "[x] Omit correlation IDs" => "[x] 相関 ID を省く",
        "[ ] Omit correlation IDs" => "[ ] 相関 ID を省く",
        "Save report ZIP locally" => "ZIP をローカルに保存",
        "Includes app version, system info, and session diagnostics; recent activity is included when available." => {
            "アプリのバージョン、システム情報、セッション診断を含みます。最近のアクティビティは取得できた場合に含まれます。"
        }
        "Includes app version, system info, provider errors, and recent activity when available. No chat text." => {
            "アプリのバージョン、システム情報、プロバイダーのエラー詳細、および取得できた場合の最近のアクティビティを含みます。チャット文は含みません。"
        }
        "No chat text is included; without it the team may be unable to debug the bug." => {
            "チャット文は含みません。含めない場合、チームが原因を特定できない可能性があります。"
        }
        "Built on your computer. Nothing is sent until you choose to share it." => {
            "このコンピューター上で生成されます。共有を選ぶまで、何も送信されません。"
        }
        "Includes recent chat messages. Obvious secrets are removed; review before sharing." => {
            "最近のチャットメッセージを含みます。明らかな機密情報は秘匿されます。共有前に確認してください。"
        }
        "Includes recent chat messages. Common credentials are still removed; other sensitive text stays. Review before sharing." => {
            "最近のチャットメッセージを含みます。一般的な資格情報は引き続き除去されますが、その他の機密情報は残ります。共有前に確認してください。"
        }
        "Review the preview before sharing: chat messages may contain sensitive information." => {
            "共有前にプレビューを確認してください。チャット文に機密情報が含まれる可能性があります。"
        }
        "Recent activity · no records to include" => {
            "最近のアクティビティ · 含められる記録はありません"
        }
        "Recent activity · included in the diagnostics" => {
            "最近のアクティビティ · 診断情報に含まれます"
        }
        "Recent activity · not included in the report" => {
            "最近のアクティビティ · レポートには含まれません"
        }
        "Recent activity · could not be read" => "最近のアクティビティ · 読み取れませんでした",
        "Recent activity · unavailable" => "最近のアクティビティ · 利用できません",
        "Recent activity · no records; only the error is included" => {
            "最近のアクティビティ · 記録なし。エラー情報のみ含まれます"
        }
        "Generate report" => "レポートを生成",
        "Nothing is uploaded. The ZIP stays on this computer until you share it." => {
            "何もアップロードされません。ZIP は共有するまでこのコンピューターに残ります。"
        }
        "Generating report…" => "レポートを生成しています…",
        "Give feedback on Discord" => "Discord でフィードバック",
        "Input" => "入力",
        "Invalid report ZIP" => "レポート ZIP が無効です",
        "Local generation does not call a model." => "ローカル生成ではモデルを呼び出しません。",
        "Model · Generate locally" => "モデル · ローカルで生成",
        "New" => "新規",
        "No content changes." => "内容の変更はありません。",
        "No session to report." => "報告するセッションがありません。",
        "Old" => "旧",
        "Opened Discord" => "Discord を開きました",
        "Opened GitHub issue draft" => "GitHub Issue の下書きを開きました",
        "Options" => "オプション",
        "Prepare report again" => "レポートを再準備",
        "Preparing report…" => "レポートを準備しています…",
        "Prompt saved; applies to new Sessions" => {
            "プロンプトを保存しました。新しいセッションに適用されます"
        }
        "Prompt settings are not available" => "プロンプト設定は利用できません",
        "Prompts" => "プロンプト",
        "Read-only: this agent has finished." => "読み取り専用：このエージェントは終了しました。",
        "Read-only: you can watch this agent or stop it." => {
            "読み取り専用：このエージェントを観察するか停止できます。"
        }
        "[x] Redact" => "[x] 秘匿",
        "[ ] Redact" => "[ ] 秘匿",
        "Redact is off. The ZIP may contain sensitive text from recent messages." => {
            "秘匿はオフです。ZIP に最近のメッセージの機密テキストが含まれる可能性があります。"
        }
        "Refresh report plan" => "レポート計画を更新",
        "Report ready" => "レポートの準備ができました",
        "Create an error report" => "エラーレポートを作成",
        "More options…" => "その他のオプション…",
        "Collapse extra options" => "その他のオプションを閉じる",
        "[x] Sensitive values are redacted (off = keep originals for evaluation)" => {
            "[x] 機密値は秘匿済み（オフにすると原文を残して評価できます）"
        }
        "[ ] Not redacted — originals kept for evaluation" => {
            "[ ] 未秘匿 — 原文を残して評価用にします"
        }
        "Save ZIP + email draft" => "ZIP 保存 + メール下書き",
        "Sensitive values are automatically redacted; the report is built on your computer and nothing is sent until you choose to share it." => {
            "機密情報は自動的に秘匿されます。レポートはこのコンピューター上で生成され、共有を選ぶまで何も送信されません。"
        }
        "The email draft is for investigating this issue only." => {
            "メール下書きはこの問題の調査のみに使用します。"
        }
        "Redaction is off — originals are kept for evaluation; nothing is sent until you choose to share it." => {
            "秘匿はオフです — 原文を残して評価用になります。共有を選ぶまで何も送信されません。"
        }
        "Create a session report" => "セッションレポートを作成",
        "Resetting {field}; the old text is kept in {path}" => {
            "{field} をリセットしています。元のテキストは {path} に保持されます"
        }
        "Result" => "結果",
        "Run /report to create a report." => "/report でレポートを作成できます。",
        "Running…" => "実行中…",
        "Save ZIP" => "ZIP を保存",
        "Saved ZIP" => "ZIP を保存しました",
        "Only diagnostics are included. No chat text." => {
            "診断情報のみが含まれます。チャット本文は含まれません。"
        }
        "This report has no chat text." => "このレポートにはチャット本文が含まれていません。",
        "Conversation included; redaction does not remove all sensitive text." => {
            "会話を含みます。秘匿してもすべての機密テキストは除去されません。"
        }
        "Conversation included without redaction." => "会話を秘匿なしで含みます。",
        "Conversation requested; check the updated preview." => {
            "会話が要求されました。更新されたプレビューを確認してください。"
        }
        "Report plan included conversation without permission." => {
            "レポート計画に許可なく会話が含まれていました。"
        }
        "[ ] Include conversation" => "[ ] 会話を含める",
        "[x] Include conversation" => "[x] 会話を含める",
        "Review the ZIP before sharing; it may contain sensitive text." => {
            "共有する前に ZIP を確認してください。機密情報が含まれている可能性があります。"
        }
        "Preview ZIP files" => "ZIP 内のファイルをプレビュー",
        "Preview pending" => "プレビュー待機中",
        "Preview unavailable" => "プレビューを利用できません",
        "↑↓/PgUp/PgDn scroll · Esc back" => "↑↓/PgUp/PgDn スクロール · Esc 戻る",
        "PgUp/PgDn details · ↑↓ move · Enter select · Esc close" => {
            "PgUp/PgDn 詳細 · ↑↓ 移動 · Enter 選択 · Esc 閉じる"
        }
        "PgUp/PgDn details · ↑↓ move · Enter/Space select · Esc close" => {
            "PgUp/PgDn 詳細 · ↑↓ 移動 · Enter/Space 選択 · Esc 閉じる"
        }
        "No plan preview was generated; the email draft needs a matching preview." => {
            "照合できるプレビューがありません。メール下書きには一致するプレビューが必要です。"
        }
        "Generated files differ from the plan preview. Email is unavailable." => {
            "生成されたファイルがレポート計画のプレビューと一致しません。メールは利用できません。"
        }
        "Email unavailable without matching plan and ZIP previews." => {
            "レポート計画と ZIP のプレビューが一致しないとメールを利用できません。"
        }
        "Preview report files" => "レポートファイルをプレビュー",
        "Email is for investigating this report only, not regression testing." => {
            "このメールはこのレポートの調査専用で、回帰テストには使用しません。"
        }
        "Open email draft" => "メールの下書きを開く",
        "Email details" => "メールの詳細",
        "To: {email}" => "宛先: {email}",
        "Subject: {subject}" => "件名: {subject}",
        "Attach the saved ZIP manually. If no draft opens, use these details. Nothing was sent." => {
            "保存した ZIP を手動で添付してください。下書きが開かない場合は、この詳細を使用してください。何も送信されていません。"
        }
        "Could not launch email. Compose manually and attach the saved ZIP." => {
            "メールを開けませんでした。手動で作成し、保存した ZIP を添付してください。"
        }
        "Compose manually and attach the saved ZIP. Nothing was sent." => {
            "手動で作成し、保存した ZIP を添付してください。何も送信されていません。"
        }
        "Saved ZIP missing, unreadable, or changed. Save a new copy." => {
            "保存した ZIP が見つからないか、読み取れないか、変更されています。新しいコピーを保存してください。"
        }
        "Current model" => "現在のモデル",
        "Mail purpose · email text only; it does not change the ZIP" => {
            "メールの目的 · メール本文のみに記載され、ZIP の内容は変わりません"
        }
        "Skills instructions" => "スキル指示",
        "Some options were unsupported." => "一部のオプションはサポートされていません。",
        "Tab also picks tool headers · Enter/Space toggle the focused tool" => {
            "Tab でもツール見出しを選択 · Enter/スペースで対象ツールを切り替え"
        }
        "This session is closed and cannot be resumed. Read its stored history with dimcode export {id} using the same --home." => {
            "このセッションは閉じられており、再開できません。同じ --home で dimcode export {id} を実行すると保存済みの履歴を読めます。"
        }
        "Turn Redact off to attach recent user/assistant text to ZIP; it may contain sensitive data." => {
            "秘匿をオフにすると、最近のユーザーとアシスタントの本文が ZIP に添付されます。機密情報が含まれる可能性があります。"
        }
        "Updating report plan…" => "レポート計画を更新しています…",
        "Usage: /report" => "使い方：/report",
        "Waiting for result…" => "結果を待っています…",
        "ZIP contents: report.md, diagnostics.json" => "ZIP の内容：report.md、diagnostics.json",
        "agent result" => "エージェント結果",
        "built-in" => "組み込み",
        "custom" => "カスタム",
        "create a local report for this session" => "このセッションのローカルレポートを作成",
        "skills replaces the marker and call shape; the skill tool and list stay · r reset" => {
            "skills はマーカーと呼び出し形式を置き換えます。スキルツールと一覧はそのまま · r リセット"
        }
        "… {count} unchanged lines" => "… {count} 行が未変更",
        "↑↓ move · Enter edit · r reset · Esc close" => {
            "↑↓ 移動 · Enter 編集 · r リセット · Esc 閉じる"
        }
        "↑↓ move · Enter select · ←→/Space change · r reset · Esc close" => {
            "↑↓ 移動 · Enter 選択 · ←→/スペース 変更 · r リセット · Esc 閉じる"
        }
        "↑↓/Tab move · Enter select · Esc close" => "↑↓/Tab 移動 · Enter 選択 · Esc 閉じる",
        "Permission mode" => "権限モード",
        "Related settings" => "関連設定",
        "open" => "開く",
        "User-wide command rules. Allow skips asks, never denials." => {
            "ユーザー全体のコマンドルール。許可は確認を省略しますが、拒否を越えることはありません。"
        }
        "keep mode" => "モードを維持",
        "use mode" => "モードを使用",
        "Current session; remembered for new sessions. {consequence}" => {
            "現在のセッションのみ。新しいセッション用に記憶されます。{consequence}"
        }
        "↑↓/Tab move · Enter {action} · Esc close" => {
            "↑↓/Tab 移動 · Enter {action} · Esc 閉じる"
        }
        "Writes and commands denied; external reads may ask." => {
            "書き込みとコマンドは拒否されます。外部の読み取りは確認を求めることがあります。"
        }
        "Files and commands run without prompts. Explicit denies remain." => {
            "ファイル操作とコマンドを確認なしで実行します。明示的な拒否は有効なままです。"
        }
        "↑↓ move · Enter select · Esc close" => "↑↓ 移動 · Enter 選択 · Esc 閉じる",
        "Sandbox is unavailable on this host: {reason}" => {
            "このホストではサンドボックスを利用できません：{reason}"
        }
        "Off" => "オフ",
        "selected" => "選択中",
        "Save" => "保存",
        "Reset to defaults" => "既定値にリセット",
        "Reload" => "再読み込み",
        "Discard edits and read the current settings" => "編集を破棄して現在の設定を読み込む",
        "Yes (y)" => "はい (y)",
        "Cancel (n)" => "キャンセル (n)",
        "y confirm · Enter/Esc cancel" => "y 確認 · Enter/Esc キャンセル",
        "On" => "オン",
        "Sandbox" => "サンドボックス",
        "Network access" => "ネットワークアクセス",
        "switch" => "切り替え",
        "Sandbox off" => "サンドボックスオフ",
        "No network" => "ネットワークなし",
        "Not used in Full access" => "フルアクセスでは適用されません",
        "Not used while the sandbox is off" => "サンドボックスがオフの間は適用されません",
        "Command sandbox" => "コマンドサンドボックス",
        "Command sandbox · all sessions on this computer" => {
            "コマンドサンドボックス · このコンピューターの全セッション"
        }
        "Command sandbox · all sessions on {computer}" => {
            "コマンドサンドボックス · {computer} の全セッション"
        }
        "Confines commands in Workspace write and Auto review. Applies to new commands." => {
            "ワークスペース書き込みと自動レビューでコマンドを制限します。新しいコマンドに適用されます。"
        }
        "Network access for sandboxed commands. Applies to new commands." => {
            "サンドボックス内のコマンドのネットワークアクセス。新しいコマンドに適用されます。"
        }
        "The connected server is too old for Auto review. Update Dim there to use it." => {
            "接続先のサーバーは古く、自動レビューに対応していません。そのコンピューターの Dim を更新してください。"
        }
        "Now: this server keeps commands inside its workspace in every mode." => {
            "現在：このサーバーはすべてのモードでコマンドをワークスペース内に制限します。"
        }
        "Confines commands in every mode on this server. Applies to new commands." => {
            "このサーバーではすべてのモードでコマンドを制限します。新しいコマンドに適用されます。"
        }
        "Now: commands run without a sandbox, unless this server confines them to a workspace." => {
            "現在：このサーバーがワークスペース内に制限していない限り、コマンドはサンドボックスなしで実行されます。"
        }
        "Now: commands run without a sandbox." => {
            "現在：コマンドはサンドボックスなしで実行されます。"
        }
        "Now: commands run without a sandbox; only file tools stay in the workspace." => {
            "現在：コマンドはサンドボックスなしで実行され、ファイルツールだけがワークスペース内に制限されます。"
        }
        "Now: commands write only the workspace and granted paths, cannot read credentials, and can use the network." => {
            "現在：コマンドはワークスペースと許可済みパスにのみ書き込め、認証情報は読めず、ネットワークを使えます。"
        }
        "Now: commands write only the workspace and granted paths, cannot read credentials, and have no network." => {
            "現在：コマンドはワークスペースと許可済みパスにのみ書き込め、認証情報は読めず、ネットワークも使えません。"
        }
        "Workspace and granted paths writable; other risks usually ask." => {
            "ワークスペースと許可済みパスに書き込み可能。その他のリスクは通常確認します。"
        }
        "No sandbox" => "サンドボックスなし",
        "Commands refused" => "コマンド拒否",
        "Write-only sandbox" => "書き込み制限サンドボックス",
        "On (write-only)" => "オン（書き込み制限）",
        "On (cannot turn off)" => "オン（オフ不可）",
        "Off (refuses commands)" => "オフ（コマンド拒否）",
        "keep on" => "オンを維持",
        "Now: new commands are refused because this server requires strict isolation that this write-only sandbox does not support." => {
            "現在：このサーバーは厳格な分離を必要としますが、この書き込み制限サンドボックスは未対応のため新しいコマンドは拒否されます。"
        }
        "Now: commands write only the workspace and granted paths and can use the network, but credential reads are not blocked on this host." => {
            "現在：コマンドはワークスペースと許可パスへの書き込みのみ可能でネットワークも利用できますが、このホストでは認証情報の読み取りはブロックされません。"
        }
        "Now: new commands are refused because this write-only sandbox cannot disable network access." => {
            "現在：この書き込み制限サンドボックスはネットワークを無効化できないため、新しいコマンドは拒否されます。"
        }
        "Write-only confinement in Workspace write and Auto review (credential reads are not blocked). Applies to new commands." => {
            "ワークスペース書き込みと自動レビューで書き込み制限を適用します（認証情報の読み取りはブロックされません）。新しいコマンドに適用されます。"
        }
        "This write-only sandbox cannot disable network access; turning it off refuses commands. Turn it on to run commands." => {
            "この書き込み制限サンドボックスはネットワークを無効化できないため、オフにするとコマンドが拒否されます。実行するにはオンにしてください。"
        }
        "This write-only sandbox cannot disable network access; disabling it would refuse commands." => {
            "この書き込み制限サンドボックスはネットワークを無効化できません。無効にするとコマンドが拒否されます。"
        }
        "Read only" => "読み取り専用",
        "Workspace write" => "ワークスペース書き込み",
        "Auto review" => "自動レビュー",
        "Auto-review model" => "自動レビューモデル",
        "Choose the model used for Auto review." => "自動レビューに使用するモデルを選択します。",
        "Safe asks are auto-reviewed; risky actions escalate to you with a summary." => {
            "安全な確認は自動承認され、リスクのある操作は要約付きで確認を求めます。"
        }
        "Loading auto-review settings…" => "自動レビュー設定を読み込んでいます…",
        "Follow session model" => "セッションモデルに従う",
        "Fast approval" => "高速承認",
        "Optional decision model for faster approval checks." => {
            "承認判定を高速化するためのオプション判定モデル。"
        }
        "Auto-review model falls back to manual approval on error or timeout." => {
            "エラーまたはタイムアウト時は手動承認にフォールバックします。"
        }
        "auto-approved" => "自動承認",
        "auto-denied" => "自動拒否",
        "Agent" => "エージェント",
        "agent" => "エージェント",
        "command" => "コマンド",
        "ended" => "終了",
        "Signed in" => "サインイン済み",
        "Retry" => "再試行",
        "Provider changed; review the retained draft and press Apply again" => {
            "プロバイダーが変更されました。保持された下書きを確認して、もう一度「適用」を押してください"
        }
        "y allow · a always · n reject · ←→/Tab move · Enter confirm" => {
            "y 許可 · a 常に許可 · n 拒否 · ←→/Tab 移動 · Enter 確定"
        }
        "1 subagent" => "サブエージェント 1 件",
        "{count} subagents" => "サブエージェント {count} 件",
        "1 loop" => "ループ 1 件",
        "{count} loops" => "ループ {count} 件",
        "Loops unavailable" => "ループの状態を取得できません",
        "{field}: {error} Your text is kept in {path}" => {
            "{field}：{error} 入力したテキストは {path} に保持されています"
        }
        "{field}: {error}" => "{field}：{error}",
        "Prompts: {error}" => "プロンプト：{error}",
        "Tools" => "ツール",
        "Tool mode" => "ツールモード",
        "Normal" => "通常",
        "Code Mode" => "コードモード",
        "Shell" => "シェル",
        "Paused" => "一時停止中",
        "Pausing" => "一時停止しています",
        "Resuming" => "再開しています",
        "Activities" => "アクティビティ",
        "Only the first page of activities is shown" => {
            "アクティビティの最初のページのみ表示しています"
        }
        "Final result" => "最終結果",
        "The preview is cut; the run archive holds the whole result" => {
            "プレビューは切り詰められています。実行アーカイブに完全な結果があります"
        }
        "No result yet" => "結果はまだありません",
        "p pause · r resume · x stop workflow · Esc back" => {
            "p 一時停止 · r 再開 · x ワークフロー停止 · Esc 戻る"
        }
        "p pause · r resume · x stop workflow · Esc close" => {
            "p 一時停止 · r 再開 · x ワークフロー停止 · Esc 閉じる"
        }
        "manage execution environments" => "実行環境を管理",
        "Environments" => "実行環境",
        "Enter default/attach · Ctrl+X detach · Ctrl+R refresh · Esc close" => {
            "Enter デフォルト/接続 · Ctrl+X 解除 · Ctrl+R 更新 · Esc 閉じる"
        }
        "Loading environments…" => "実行環境を読み込み中…",
        "No environments available" => "利用可能な実行環境がありません",
        "No matching environments" => "一致する実行環境がありません",
        "New E2B sandbox" => "新しい E2B サンドボックス",
        "Session environments" => "セッション環境",
        "Available environments" => "利用可能な環境",
        _ => return None,
    })
}
