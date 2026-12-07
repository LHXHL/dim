pub fn lookup(english: &str) -> Option<&'static str> {
    Some(match english {
        "Using ChatGPT plan" => "正在使用 ChatGPT 套餐",
        "This sign-in method will be removed in a future version." => {
            "此登录方式将在未来版本中下线。"
        }
        "Switch to ChatGPT" => "切换到 ChatGPT",
        "Manage usage" => "管理用量",
        "OpenAI processes prompts, selected files and tool results." => {
            "OpenAI 会处理提示词、选定的文件和工具执行结果。"
        }
        "Dim stores your ChatGPT connection on this computer." => {
            "Dim 会将你的 ChatGPT 连接保存在这台电脑上。"
        }
        "Switch account" => "切换账号",
        "Google AI Ultra uses your plan quota. Google may use prompts, code and tool results to improve its products, including through human review." => {
            "Google AI Ultra 使用你的订阅配额。Google 可能使用提示词、代码和工具结果来改进产品，其中可能包括人工审核。"
        }
        "Continue with ChatGPT" => "使用 ChatGPT 继续",
        "Add ChatGPT account" => "添加 ChatGPT 账号",
        "Waiting for authorization in your browser" => "正在等待你在浏览器中授权",
        "{name} (Legacy)" => "{name}（旧版）",
        "Legacy" => "旧版",
        "Refresh model list" => "刷新模型列表",
        "Model list refreshed" => "模型列表已刷新",
        "Model list refresh failed: {reason}" => "刷新模型列表失败：{reason}",
        "Refreshing model list… · esc close" => "正在刷新模型列表… · Esc 关闭",
        "Providers" => "模型服务",
        "Enter open · Esc clear/close" => "Enter 打开 · Esc 清除/关闭",
        "↑↓/Tab move · Enter activate · Ctrl+R reread · Esc back" => {
            "↑↓/Tab 移动 · Enter 执行 · Ctrl+R 重新读取 · Esc 返回"
        }
        "↑↓/Tab move · Enter activate · Esc back" => "↑↓/Tab 移动 · Enter 执行 · Esc 返回",
        "Loading providers..." => "正在加载模型服务…",
        "No matching providers." => "无匹配的模型服务。",
        "Custom providers are not available yet" => "暂不支持自定义模型服务",
        "Testing connection..." => "正在测试连接…",
        "Connect {providerId}" => "连接 {providerId}",
        "(default)" => "（默认）",
        "(required)" => "（必填）",
        "Test + apply" => "测试并应用",
        "Testing sends the stored credential to this URL." => "测试会将已保存的凭据发送到此地址。",
        "Disconnect" => "断开",
        "Enable provider" => "启用模型服务",
        "Disable provider" => "禁用模型服务",
        "Error: {error}" => "错误：{error}",
        "disabled" => "已禁用",
        "current" => "当前",
        "Sign in" => "需登录",
        "ready" => "就绪",
        "error" => "错误",
        "not connected" => "未连接",
        "Add custom provider" => "添加自定义模型服务",
        "Checking account…" => "正在查询账号…",
        "Not signed in" => "未登录",
        "Signed in as {account}" => "已登录：{account}",
        "Open models" => "打开模型列表",
        "View plan" => "查看套餐",
        "Sign out" => "退出登录",
        "Checking usage…" => "正在查询用量…",
        "Usage: {reason}" => "用量：{reason}",
        "Credits" => "额度",
        "unlimited" => "不限量",
        "{hours}h window" => "{hours} 小时窗口",
        "/month" => "/月",
        "/year" => "/年",
        "expires {date}" => "{date} 到期",
        "resets {date}" => "{date} 重置",
        "↑↓ move · enter activate · ctrl+r refresh · esc close" => {
            "↑↓ 移动 · Enter 执行 · Ctrl+R 刷新 · Esc 关闭"
        }
        "Login with DimAgent" => "使用 DimAgent 登录",
        "Enterprise login" => "企业登录",
        "Device login" => "设备登录",
        "Email" => "邮箱",
        "Continue" => "继续",
        "Browser login" => "浏览器登录",
        "Restart device login" => "重新开始设备登录",
        "Select to copy · Enter opens link" => "拖选手动复制 · Enter 打开链接",
        "Link shortened · Enter opens link" => "链接已缩略 · Enter 打开完整链接",
        "Callback URL" => "回调 URL",
        "Submit callback" => "提交回调",
        "The browser could not be opened. Open the link manually, then return here." => {
            "无法打开浏览器，请手动打开链接，完成后返回。"
        }
        "Waiting for authorization" => "等待授权",
        "{name} device login" => "{name} 设备登录",
        "Open this URL: {url}" => "打开此 URL：{url}",
        "Enter code:    {code}" => "输入配对码：{code}",
        "Waiting after server slow-down" => "服务端要求减慢检查频率，继续等待",
        "DimAgent OAuth" => "DimAgent OAuth",
        "{name} OAuth" => "{name} OAuth",
        "OAuth login cancelled" => "OAuth 登录已取消",
        "Enter your work email" => "请输入工作邮箱",
        "Invalid OAuth state - possible CSRF attempt" => "无效的 OAuth state — 可能有 CSRF 尝试",
        "Preparing login... · esc cancel" => "准备登录… · Esc 取消",
        "Completing login... · esc cancel" => "完成登录… · Esc 取消",
        "enter restart · esc back" => "Enter 重新开始 · Esc 返回",
        "type value · ↑↓/tab move · enter submit · esc cancel" => {
            "输入值 · ↑↓/Tab 移动 · Enter 提交 · Esc 取消"
        }
        "↑↓ move · enter activate · esc back" => "↑↓ 移动 · Enter 执行 · Esc 返回",
        "↑↓ move · enter activate · esc close" => "↑↓ 移动 · Enter 执行 · Esc 关闭",
        "Model id prefix" => "模型 ID 前缀",
        "(none)" => "（无）",
        "identified: {model} at {provider}" => "已识别：{provider} 的 {model}",
        "inferred from several rows: {model} at {provider}" => "由多行推断：{provider} 的 {model}",
        "ambiguous: {candidates}" => "存在歧义：{candidates}",
        "unidentified" => "未识别",
        "Identified {rule}" => "识别方式：{rule}",
        "from the Provider's own list" => "来自该 Provider 自身的清单",
        "from the whole qualified id" => "来自完整限定 id",
        "by its tokens" => "按 token 匹配",
        "by its canonical id or display name" => "按规范 id 或显示名匹配",
        "from the custom-provider list" => "来自 custom-provider 清单",
        "by merging the rows that name it" => "合并命名它的各行",
        "ambiguous" => "歧义",
        "{field} {value} supplied by {provider}/{model}" => {
            "{field} {value} 由 {provider}/{model} 提供"
        }
        "(paste here)" => "（粘贴到这里）",
        _ => return None,
    })
}
