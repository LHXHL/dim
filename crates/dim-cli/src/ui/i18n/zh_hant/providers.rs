pub fn lookup(english: &str) -> Option<&'static str> {
    Some(match english {
        "Using ChatGPT plan" => "正在使用 ChatGPT 方案",
        "This sign-in method will be removed in a future version." => {
            "此登入方式將在未來版本中移除。"
        }
        "Switch to ChatGPT" => "切換至 ChatGPT",
        "Manage usage" => "管理用量",
        "OpenAI processes prompts, selected files and tool results." => {
            "OpenAI 會處理提示詞、選取的檔案及工具執行結果。"
        }
        "Dim stores your ChatGPT connection on this computer." => {
            "Dim 會將你的 ChatGPT 連線儲存在這台電腦上。"
        }
        "Switch account" => "切換帳號",
        "Google AI Ultra uses your plan quota. Google may use prompts, code and tool results to improve its products, including through human review." => {
            "Google AI Ultra 使用你的訂閱額度。Google 可能使用提示詞、程式碼及工具結果來改善產品，其中可能包括人工審查。"
        }
        "Continue with ChatGPT" => "使用 ChatGPT 繼續",
        "Add ChatGPT account" => "新增 ChatGPT 帳號",
        "Waiting for authorization in your browser" => "正在等待你在瀏覽器中授權",
        "{name} (Legacy)" => "{name}（舊版）",
        "Legacy" => "舊版",
        "Refresh model list" => "重新整理模型清單",
        "Model list refreshed" => "模型清單已重新整理",
        "Model list refresh failed: {reason}" => "無法重新整理模型清單：{reason}",
        "Refreshing model list… · esc close" => "正在重新整理模型清單… · Esc 關閉",
        // providers_panel.rs
        "Providers" => "模型供應商",
        "Enter open · Esc clear/close" => "Enter 開啟 · Esc 清除/關閉",
        "↑↓/Tab move · Enter activate · Ctrl+R reread · Esc back" => {
            "↑↓/Tab 移動 · Enter 執行 · Ctrl+R 重新讀取 · Esc 返回"
        }
        "↑↓/Tab move · Enter activate · Esc back" => "↑↓/Tab 移動 · Enter 執行 · Esc 返回",
        "Loading providers..." => "正在載入模型供應商…",
        "No matching providers." => "無相符的模型供應商。",
        "Custom providers are not available yet" => "尚不支援自訂模型供應商",
        "Testing connection..." => "正在測試連線…",
        "Connect {providerId}" => "連線 {providerId}",
        "(default)" => "（預設）",
        "(required)" => "（必填）",
        "Test + apply" => "測試並套用",
        "Testing sends the stored credential to this URL." => "測試會將已儲存的憑證傳送到此 URL。",
        "Disconnect" => "中斷連線",
        "Enable provider" => "啟用模型供應商",
        "Disable provider" => "停用模型供應商",
        "Error: {error}" => "錯誤：{error}",
        "disabled" => "已停用",
        "current" => "目前",
        "Sign in" => "需登入",
        "ready" => "就緒",
        "error" => "錯誤",
        "not connected" => "未連線",
        "Add custom provider" => "新增自訂模型供應商",
        // oauth_view.rs
        "Checking account…" => "正在查詢帳號…",
        "Not signed in" => "未登入",
        "Signed in as {account}" => "已登入：{account}",
        "Open models" => "開啟模型清單",
        "View plan" => "檢視方案",
        "Sign out" => "登出",
        "Checking usage…" => "正在查詢用量…",
        "Usage: {reason}" => "用量：{reason}",
        "Credits" => "點數",
        "unlimited" => "無限制",
        "{hours}h window" => "{hours} 小時區間",
        "/month" => "/月",
        "/year" => "/年",
        "expires {date}" => "{date} 到期",
        "resets {date}" => "{date} 重設",
        "↑↓ move · enter activate · ctrl+r refresh · esc close" => {
            "↑↓ 移動 · enter 執行 · ctrl+r 重新整理 · esc 關閉"
        }
        "Login with DimAgent" => "使用 DimAgent 登入",
        "Enterprise login" => "企業登入",
        "Device login" => "裝置登入",
        "Email" => "電子郵件",
        "Continue" => "繼續",
        "Browser login" => "瀏覽器登入",
        "Restart device login" => "重新開始裝置登入",
        "Select to copy · Enter opens link" => "拖選手動複製 · Enter 開啟連結",
        "Link shortened · Enter opens link" => "連結已縮略 · Enter 開啟完整連結",
        "Callback URL" => "回呼 URL",
        "Submit callback" => "送出回呼",
        "The browser could not be opened. Open the link manually, then return here." => {
            "無法開啟瀏覽器，請手動開啟連結，完成後返回。"
        }
        "Waiting for authorization" => "等待授權",
        "{name} device login" => "{name} 裝置登入",
        "Open this URL: {url}" => "開啟此 URL：{url}",
        "Enter code:    {code}" => "輸入配對碼：{code}",
        "Waiting after server slow-down" => "伺服器要求放慢頻率，繼續等待",
        "DimAgent OAuth" => "DimAgent OAuth",
        "{name} OAuth" => "{name} OAuth",
        "OAuth login cancelled" => "已取消 OAuth 登入",
        "Enter your work email" => "輸入公司電子郵件",
        "Invalid OAuth state - possible CSRF attempt" => "無效的 OAuth state - 可能為 CSRF 攻擊",
        "Preparing login... · esc cancel" => "準備登入… · esc 取消",
        "Completing login... · esc cancel" => "完成登入… · esc 取消",
        "enter restart · esc back" => "enter 重新開始 · esc 返回",
        "type value · ↑↓/tab move · enter submit · esc cancel" => {
            "輸入值 · ↑↓/tab 移動 · enter 送出 · esc 取消"
        }
        "↑↓ move · enter activate · esc back" => "↑↓ 移動 · enter 執行 · esc 返回",
        "↑↓ move · enter activate · esc close" => "↑↓ 移動 · enter 執行 · esc 關閉",
        "Model id prefix" => "模型 ID 前綴",
        "(none)" => "（無）",
        "identified: {model} at {provider}" => "已識別：{provider} 的 {model}",
        "inferred from several rows: {model} at {provider}" => "由多行推斷：{provider} 的 {model}",
        "ambiguous: {candidates}" => "存在歧義：{candidates}",
        "unidentified" => "未識別",
        "Identified {rule}" => "識別方式：{rule}",
        "from the Provider's own list" => "來自該 Provider 自身的清單",
        "from the whole qualified id" => "來自完整限定 id",
        "by its tokens" => "按 token 比對",
        "by its canonical id or display name" => "按規範 id 或顯示名比對",
        "from the custom-provider list" => "來自 custom-provider 清單",
        "by merging the rows that name it" => "合併命名它的各行",
        "ambiguous" => "歧義",
        "{field} {value} supplied by {provider}/{model}" => {
            "{field} {value} 由 {provider}/{model} 提供"
        }
        "(paste here)" => "（貼在這裡）",
        _ => return None,
    })
}
