pub fn lookup(english: &str) -> Option<&'static str> {
    Some(match english {
        "This period's credits are used up." => "今期のクレジットを使い切りました。",
        "Your plan has expired." => "プランの有効期限が切れました。",
        "No active plan." => "有効なプランがありません。",
        "The plan or available credits do not cover this request. Run /usage for details." => {
            "プランまたは利用可能なクレジットではこのリクエストを処理できません。詳細は /usage を実行してください。"
        }
        "Buy top-up pack" => "トップアップパックを購入",
        "Upgrade plan" => "プランをアップグレード",
        "Renew current plan" => "現在のプランを更新",
        "Choose another plan" => "別のプランを選ぶ",
        "Subscribe to a plan" => "プランに申し込む",
        "Renew / upgrade" => "更新 / アップグレード",
        "Conversation state could not be read; retry the read before submitting" => {
            "会話の状態を読み取れませんでした。送信する前に再度読み込んでください"
        }
        "The centre moved before the command ran; the draft was kept" => {
            "送信前にセッションまたは会話の分岐が切り替わりました。下書きは保持されています"
        }
        "The selected device restarted during file search" => {
            "ファイル検索中に選択したデバイスが再起動しました"
        }
        "Target does not support file completion; type the remote path" => {
            "このデバイスはファイル補完に未対応です。リモートパスを入力してください"
        }
        "Select a regular file to upload" => "アップロードする通常ファイルを選択してください",
        "Target did not return an image" => "デバイスから画像が返されませんでした",
        "File search interrupted" => "ファイル検索が中断されました",
        "Target changed during attachment preparation" => {
            "添付ファイルの準備中に対象デバイスが変更されました"
        }
        "Attachment preparation cancelled" => "添付ファイルの準備をキャンセルしました",
        "The session or line changed during upload; the draft was kept" => {
            "アップロード中にセッションまたはラインが変わりました。下書きは保持されています"
        }
        "Preparing attachments · Ctrl+C to cancel" => "添付を準備中 · Ctrl+C でキャンセル",
        "{reason}; draft retained" => "{reason}。下書きは保持されています",
        "The previous attachment submission is pending; draft retained" => {
            "前の添付メッセージを処理中です。下書きは保持されています"
        }
        "Submitting attachments" => "添付メッセージを送信中",
        "Delivery unconfirmed · Enter on an empty draft to check and retry" => {
            "送信結果は未確認です · 空の下書きで Enter を押して確認・再試行"
        }
        "Delivery unconfirmed: {reason}" => "送信結果は未確認です：{reason}",
        "Delivery unconfirmed: {reason}. Enter to check and retry, Ctrl+C to exit" => {
            "送信結果は未確認です：{reason}。Enter で確認・再試行、Ctrl+C で終了"
        }
        "The selected device restarted" => "選択したデバイスが再起動しました",
        "The original submission was accepted" => "元のメッセージは受理されています",
        "The current model does not accept clipboard images; draft retained" => {
            "現在のモデルはクリップボードの画像に対応していません。下書きは保持されています"
        }
        "Details unavailable; collapse and expand to retry" => {
            "詳細を取得できません。閉じてから開き直してください"
        }
        "The context window is full." => "コンテキストウィンドウがいっぱいです。",
        "The response above is incomplete." => "上記の応答は不完全です。",
        "Could not reach the provider, or the connection dropped" => {
            "プロバイダーに接続できないか、接続が切断されました"
        }
        "The provider is rate limiting requests" => {
            "プロバイダーがリクエストをレート制限しています"
        }
        "The provider reported a server error" => "プロバイダーがサーバーエラーを報告しました",
        "The provider sent a response Dim could not use" => {
            "プロバイダーから Dim が使用できない応答が返されました"
        }
        "The provider rejected the credentials" => "プロバイダーが認証情報を拒否しました",
        "The account has no quota left" => "アカウントに残りのクォータがありません",
        "The provider did not find the model or endpoint" => {
            "プロバイダーがモデルまたはエンドポイントを見つけられませんでした"
        }
        "The conversation is longer than the model accepts" => {
            "会話がモデルの受け付ける長さを超えています"
        }
        "The provider's content filter blocked the response" => {
            "プロバイダーのコンテンツフィルターが応答をブロックしました"
        }
        "The provider rejected the request" => "プロバイダーがリクエストを拒否しました",
        "The model stopped at its output limit" => "モデルが出力上限で停止しました",
        "The model request failed" => "モデルリクエストが失敗しました",
        "Check the network or proxy." => "ネットワークまたはプロキシを確認してください。",
        "Wait and try again." => "しばらく待ってから再試行してください。",
        "Try again later or choose another model." => {
            "後で再試行するか、別のモデルを選んでください。"
        }
        "Try again; if it repeats, choose another model or check the proxy or gateway." => {
            "再試行してください。繰り返す場合は、別のモデルを選ぶか、プロキシまたはゲートウェイを確認してください。"
        }
        "Sign in again or check the API key." => {
            "再度サインインするか、API key を確認してください。"
        }
        "Check the plan or billing." => "プランまたは請求を確認してください。",
        "Check the model and the provider's base URL." => {
            "モデルとプロバイダーの base URL を確認してください。"
        }
        "Compact the conversation or start a new session." => {
            "会話を圧縮するか、新しいセッションを開始してください。"
        }
        "Rephrase the request." => "リクエストを書き換えてください。",
        "See the details." => "詳細を確認してください。",
        "Increase the output token limit and retry." => {
            "出力 token 上限を上げて再試行してください。"
        }
        "retrying {attempt}/{max} in {seconds} s: {reason}" => {
            "{seconds} 秒後に {attempt}/{max} 回目の再試行：{reason}"
        }
        "Retrying {attempt}/{max} in {seconds} s" => {
            "{seconds} 秒後に {attempt}/{max} 回目の再試行"
        }
        "Retrying {attempt}/{max} in {seconds} s · {reason} · Esc stops" => {
            "{seconds} 秒後に {attempt}/{max} 回目の再試行 · {reason} · Esc 停止"
        }
        "kind: {kind}" => "kind：{kind}",
        "status: {status}" => "ステータス：{status}",
        "provider code: {code}" => "プロバイダー code：{code}",
        "request id: {id}" => "リクエスト id：{id}",
        "tried {count} times over {seconds} s" => "{count} 回試行、{seconds} 秒経過",
        "the provider asked to wait {seconds} s" => {
            "プロバイダーは {seconds} 秒待つよう要求しました"
        }
        "cause:" => "原因：",
        "Tried {count} times over {seconds} s." => "{count} 回試行、{seconds} 秒経過。",
        "Waiting for the provider" => "プロバイダーを待機中",
        "Waiting for the provider · {reason} · Esc stops" => {
            "プロバイダーを待機中 · {reason} · Esc 停止"
        }
        _ => return None,
    })
}
