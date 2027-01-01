pub fn lookup(english: &str) -> Option<&'static str> {
    Some(match english {
        "Done" => "완료",
        "Account sharing changed." => "계정 공유 상태가 변경되었습니다.",
        "Dim account remote access" => "Dim 계정 원격 액세스",
        "Add device" => "기기 추가",
        "Authorized devices" => "승인된 기기",
        "Allow connections" => "연결 허용",
        "Revoke all local pairings" => "모든 로컬 페어링 해제",
        "Disconnect LAN and Tailscale terminals and require pairing again?" => {
            "LAN 및 Tailscale 터미널 연결을 끊고 다시 페어링할까요?"
        }
        "Account sharing is unavailable in this build." => {
            "이 빌드에서는 계정 공유를 사용할 수 없습니다."
        }
        "Authorize and enable" => "승인하고 켜기",
        "Enable a connection method first." => "먼저 연결 방식을 켜세요.",
        "No authorized devices" => "승인된 기기 없음",
        "Lists Dim-account authorizations only; LAN and Tailscale pairings stay under their own method." => {
            "Dim 계정 승인만 표시합니다. LAN 및 Tailscale 페어링은 각 방식 아래에 남습니다."
        }
        "Revoke access" => "접근 권한 취소",
        "Device authorization" => "기기 승인",
        "Revoke access?" => "접근 권한을 취소할까요?",
        "Paired computers" => "페어링된 컴퓨터",
        "Paired computer" => "페어링된 컴퓨터",
        "Pre-upgrade pairings (shared credential)" => "업그레이드 전 페어링(공용 자격 증명)",
        "Online" => "온라인",
        "Offline" => "오프라인",
        "Removing" => "제거 중",
        "Never" => "없음",
        "LAN / Tailscale" => "LAN / Tailscale",
        "Lists computers paired via LAN or Tailscale." => {
            "LAN 또는 Tailscale로 페어링된 컴퓨터를 표시합니다."
        }
        "No paired computers" => "페어링된 컴퓨터가 없습니다",
        "Method: {method}" => "연결 방식: {method}",
        "Status: {status}" => "상태: {status}",
        "Paired: {time}" => "페어링 시간: {time}",
        "Last connected: {time}" => "마지막 연결: {time}",
        "Remove computer" => "컴퓨터 제거",
        "Remove computer?" => "컴퓨터를 제거할까요?",
        "Disconnects this computer and requires pairing again. Other paired computers stay connected." => {
            "이 컴퓨터의 연결을 끊고 다시 페어링해야 합니다. 다른 페어링된 컴퓨터는 유지됩니다."
        }
        "Show QR code" => "QR 코드 표시",
        "Account invitation" => "계정 초대",
        "Generate a new code" => "새 코드 생성",
        "Device authorized" => "기기 승인됨",
        "Enlarge the terminal to show the QR code." => "QR 코드를 보려면 터미널을 확대하세요.",
        "Space toggle · Enter open · Esc back" => "Space 전환 · Enter 열기 · Esc 뒤로",
        "↑↓ move · Enter select · Esc back" => "↑↓ 이동 · Enter 선택 · Esc 뒤로",
        "Sharing helper stopped." => "공유 프로세스가 중지되었습니다.",
        "Your Dim plan has expired; Dim-hosted models are unavailable" => {
            "Dim 요금제가 만료되어 Dim에서 호스팅하는 모델을 사용할 수 없습니다."
        }
        "Renew your Dim plan: {url}" => "Dim 요금제 갱신: {url}",
        "Computers" => "컴퓨터",
        "Reconnect {name}" => "{name}에 다시 연결",
        "Resume this view" => "이 화면 복원",
        "Current" => "현재",
        "Ctrl+X forget pairing" => "Ctrl+X 페어링 삭제",
        "Forget the saved pairing for {name}?" => "{name}의 저장된 페어링을 삭제할까요?",
        "Remembered" => "저장됨",
        "Pairing required" => "페어링 필요",
        "New pairing code" => "새 페어링 코드",
        "Pairing code" => "페어링 코드",
        "Revoke all pairings" => "모든 페어링 해제",
        "Disconnect all shared terminals and require pairing again?" => {
            "공유 터미널을 모두 연결 해제하고 다시 페어링할까요?"
        }
        "Valid for five minutes and one computer." => {
            "5분 동안 컴퓨터 한 대에서 사용할 수 있습니다."
        }
        "Pairing code expired." => "페어링 코드가 만료되었습니다.",
        "Enter the pairing code shown on the other computer" => {
            "다른 컴퓨터에 표시된 페어링 코드를 입력하세요"
        }
        "Pairing code is invalid or expired. Generate a new code on the other computer." => {
            "코드가 잘못되었거나 만료되었습니다. 다른 컴퓨터에서 새 코드를 발급하세요."
        }
        "Pairing was reset. Generate a new code on the other computer." => {
            "페어링이 초기화되었습니다. 다른 컴퓨터에서 새 코드를 발급하세요."
        }
        "Add by address…" => "주소로 추가…",
        "Connection method" => "연결 방식",
        "Backend" => "백엔드",
        "Allowed node or tag" => "허용할 노드 또는 태그",
        "Backend (system or node hostname)" => "백엔드(system 또는 노드 호스트 이름)",
        "Pairing" => "페어링",
        "Terminal" => "터미널",
        "Ready" => "사용 가능",
        "Starting…" => "시작 중…",
        "Tailscale is not running" => "Tailscale이 실행 중이지 않습니다",
        "Sign in to Tailscale" => "Tailscale에 로그인하세요",
        "Tailscale node key expired" => "Tailscale 노드 키가 만료되었습니다",
        "Choose an allowed node or tag" => "허용할 노드 또는 태그를 선택하세요",
        "LAN or Tailscale" => "LAN 또는 Tailscale",
        "Connecting…" => "연결 중…",
        "New session…" => "새 세션…",
        "Choose a directory" => "디렉터리 선택",
        "Drives" => "드라이브",
        "Parent" => "상위 디렉터리",
        "PROJECTS" => "프로젝트",
        "RECENT SESSIONS" => "최근 세션",
        "1 session · {time}" => "세션 1개 · {time}",
        "{count} sessions · {time}" => "세션 {count}개 · {time}",
        "New session in this project" => "이 프로젝트에서 새 세션 시작",
        "Enter open · N new session · Esc back" => "Enter 열기 · N 새 세션 · Esc 뒤로",
        "Enter open · Esc back" => "Enter 열기 · Esc 뒤로",
        "Enter open · Ctrl+S start here · Esc back" => {
            "Enter 열기 · Ctrl+S 여기서 시작 · Esc 뒤로"
        }
        "Set TS_AUTHKEY for embedded node" => "내장 노드용 TS_AUTHKEY를 설정하세요",
        "No other computers found." => "다른 컴퓨터를 찾지 못했습니다.",
        "Other computer: enable sharing (dimcode share enable). LAN discovery uses mDNS on the same network. For Tailscale, run dimcode share method tailscale on, dimcode share tailscale allow <node|tag>, and tag the host with tag:dim-share." => {
            "상대 컴퓨터: 공유를 활성화하세요(dimcode share enable). LAN 탐색은 같은 네트워크의 mDNS를 사용합니다. Tailscale의 경우 dimcode share method tailscale on, dimcode share tailscale allow <node|tag>를 실행하고 호스트에 tag:dim-share 태그를 지정하세요."
        }
        "This computer: start Tailscale (tailscaled) to discover or reach Tailscale computers." => {
            "이 컴퓨터: Tailscale 컴퓨터를 찾거나 연결하려면 Tailscale(tailscaled)을 시작하세요."
        }
        "This computer: sign in to Tailscale (tailscale up) to discover or reach Tailscale computers." => {
            "이 컴퓨터: Tailscale 컴퓨터를 찾거나 연결하려면 Tailscale에 로그인하세요(tailscale up)."
        }
        "This computer: renew the expired Tailscale node key (tailscale up)." => {
            "이 컴퓨터: 만료된 Tailscale 노드 키를 갱신하세요(tailscale up)."
        }
        "This computer: set TS_AUTHKEY to enroll the embedded Tailscale node, or switch backend to system." => {
            "이 컴퓨터: 내장 Tailscale 노드를 등록하려면 TS_AUTHKEY를 설정하거나 백엔드를 system으로 전환하세요."
        }
        "This computer: Tailscale is ready; peers need tag:dim-share in ACLs for discovery, or use Add by address…." => {
            "이 컴퓨터: Tailscale이 준비되었습니다. 자동 탐색에는 상대 노드의 ACL에 tag:dim-share가 필요하며, 그렇지 않으면 '주소로 추가…'를 사용하세요."
        }
        "This computer: Tailscale is not running. Start Tailscale (tailscaled) or configure an embedded backend with dimcode share tailscale backend <hostname>." => {
            "이 컴퓨터: Tailscale이 실행 중이지 않습니다. Tailscale(tailscaled)을 시작하거나 dimcode share tailscale backend <hostname>으로 내장 백엔드를 설정하세요."
        }
        "This computer: Tailscale is not signed in. Run tailscale up, or set TS_AUTHKEY for an embedded node." => {
            "이 컴퓨터: Tailscale에 로그인되어 있지 않습니다. tailscale up을 실행하거나 내장 노드용 TS_AUTHKEY를 설정하세요."
        }
        "This computer: Tailscale node key expired. Run tailscale up to renew it." => {
            "이 컴퓨터: Tailscale 노드 키가 만료되었습니다. tailscale up을 실행해 갱신하세요."
        }
        "This computer: enter the other computer's MagicDNS name instead of a raw Tailscale IPv6 address." => {
            "이 컴퓨터: 원시 Tailscale IPv6 주소 대신 상대 컴퓨터의 MagicDNS 이름을 입력하세요."
        }
        "This computer: enter a Tailscale MagicDNS name or IPv4 address (for example, host.tailnet.ts.net or 100.x.y.z)." => {
            "이 컴퓨터: Tailscale MagicDNS 이름 또는 IPv4 주소를 입력하세요(예: host.tailnet.ts.net 또는 100.x.y.z)."
        }
        "This computer: embedded Tailscale node needs TS_AUTHKEY to sign in." => {
            "이 컴퓨터: 내장 Tailscale 노드에 로그인하려면 TS_AUTHKEY가 필요합니다."
        }
        "Other computer: Tailscale sharing is off. Run dimcode share enable and dimcode share method tailscale on." => {
            "상대 컴퓨터: Tailscale 공유가 꺼져 있습니다. dimcode share enable 및 dimcode share method tailscale on을 실행하세요."
        }
        "Other computer: allow this computer with dimcode share tailscale allow <this node or tag>." => {
            "상대 컴퓨터: dimcode share tailscale allow <이 노드 또는 태그>로 이 컴퓨터를 허용하세요."
        }
        "Other computer: Tailscale host not found. Check its MagicDNS name or IPv4 address and ensure both computers are on the same tailnet." => {
            "상대 컴퓨터: Tailscale 호스트를 찾을 수 없습니다. MagicDNS 이름 또는 IPv4 주소와 두 컴퓨터가 같은 tailnet에 있는지 확인하세요."
        }
        "Other computer: could not connect over Tailscale. On the other computer, run dimcode share enable, dimcode share method tailscale on, and dimcode share tailscale allow <this node or tag>." => {
            "상대 컴퓨터: Tailscale로 연결할 수 없습니다. 상대 컴퓨터에서 dimcode share enable, dimcode share method tailscale on, dimcode share tailscale allow <이 노드 또는 태그>를 실행하세요."
        }
        "Other computer: incompatible Dim sharing version. Update dimcode on both computers." => {
            "상대 컴퓨터: 호환되지 않는 Dim 공유 버전입니다. 두 컴퓨터 모두에서 dimcode를 업데이트하세요."
        }
        "Other computer: saved computer identity changed. Press Ctrl+X on the computer to forget its pairing, then pair again." => {
            "상대 컴퓨터: 저장된 컴퓨터 ID가 변경되었습니다. 해당 컴퓨터에서 Ctrl+X를 눌러 페어링을 삭제한 뒤 다시 페어링하세요."
        }
        "Live now" => "실행 중",
        "Live now ({count})" => "실행 중 ({count})",
        "Loading live sessions..." => "실행 중인 세션 불러오는 중...",
        "No sessions are running on this computer." => "이 컴퓨터에서 실행 중인 세션이 없습니다.",
        "No sessions are running on {name}." => "{name}에서 실행 중인 세션이 없습니다.",
        "Live sessions are not available on this server version." => {
            "이 서버 버전에서는 실행 중인 세션을 볼 수 없습니다."
        }
        "Enter attach · Ctrl+R refresh · Esc back" => "Enter 연결 · Ctrl+R 새로고침 · Esc 뒤로",
        "attached" => "연결됨",
        "(current)" => "(현재)",
        "Enter a path…" => "경로 입력…",
        "Computer address" => "컴퓨터 주소",
        "Directory path" => "디렉터리 경로",
        "Remember on this computer" => "이 컴퓨터에 저장",
        "Enter confirm · Esc back" => "Enter 확인 · Esc 뒤로",
        "choose a computer and session" => "컴퓨터와 세션 선택",
        "Finding computers…" => "컴퓨터 찾는 중…",
        "No computers" => "컴퓨터 없음",
        "This computer" => "이 컴퓨터",
        "Remote access" => "원격 접근",
        "Allow connections to this computer" => "이 컴퓨터에 연결 허용",
        "Computer name" => "컴퓨터 이름",
        "Addresses" => "주소",
        "y confirm · Esc cancel" => "y 확인 · Esc 취소",
        "Enter save · Esc cancel" => "Enter 저장 · Esc 취소",
        "Loading…" => "불러오는 중…",
        "Beginning of conversation" => "대화의 시작입니다",
        "Tab / Enter complete" => "Tab / Enter 완성",
        "Queue" => "대기열",
        "Export session" => "세션 내보내기",
        "Enter steer · x delete held · Esc close" => {
            "Enter steer · x 보류 중인 메시지 삭제 · Esc 닫기"
        }
        "No queued messages." => "대기열에 메시지가 없습니다.",
        "Held · awaiting application" => "보류 중 · 적용 대기",
        "Held" => "보류 중",
        "Unread" => "읽지 않음",
        "Enter export · Esc cancel" => "Enter 내보내기 · Esc 취소",
        "Messages with attachments stay queued; use /queue to steer or delete them" => {
            "첨부 파일이 있는 메시지는 대기열에 남습니다. /queue에서 steer하거나 삭제하세요"
        }
        "/queue · Shift+← edit last · empty: {key} steer · Ctrl+Enter send now" => {
            "/queue · Shift+← 마지막 편집 · 초안이 비어 있으면 {key}로 steer · Ctrl+Enter로 즉시 전송"
        }
        "+{count} more · {hint}" => "+{count}개 더 · {hint}",
        "steer or delete queued messages" => "대기열 메시지 steer 또는 삭제",
        "export this conversation" => "이 대화 내보내기",
        "copy the last assistant message as Markdown" => {
            "마지막 어시스턴트 메시지를 Markdown으로 복사"
        }
        "No assistant message to copy." => "복사할 어시스턴트 메시지가 없습니다.",
        "Copied the last assistant message as Markdown." => {
            "마지막 어시스턴트 메시지를 Markdown으로 복사했습니다."
        }
        "Copy request sent to terminal." => "터미널에 복사 요청을 보냈습니다.",
        "Could not copy: clipboard unavailable." => {
            "클립보드를 사용할 수 없어 복사하지 못했습니다."
        }
        "Usage: /copy" => "사용법: /copy",
        "The centre moved before /copy ran; nothing was copied" => {
            "/copy 실행 전에 화면이 바뀌어 아무것도 복사하지 않았습니다."
        }
        "That message has already left the queue." => "해당 메시지는 이미 대기열에서 나갔습니다.",
        "Exported {format}: {path}" => "{format} 내보내기 완료: {path}",
        "Enter output / interrupt member · x stop command · Esc close" => {
            "Enter 출력/멤버 중단 · x 명령 중지 · Esc 닫기"
        }
        "Enter output / interrupt member · x stop command · Ctrl+X stop all · Esc close" => {
            "Enter 출력/멤버 중단 · x 명령 중지 · Ctrl+X 모두 중지 · Esc 닫기"
        }
        "Loading branch history... Stop-all unavailable" => {
            "브랜치 기록 불러오는 중… 모두 중지 불가"
        }
        "Branch history failed; reopen to retry" => "브랜치 기록 실패, 다시 열어 재시도",
        "Branch history is incomplete; stop-all unavailable" => {
            "브랜치 기록 불완전, 모두 중지 불가"
        }
        "Running" => "실행 중",
        "Lines" => "라인",
        "Enter show · p continue from here · x end it · Esc close" => {
            "Enter 보기 · p 여기서 계속 · x 종료 · Esc 닫기"
        }
        "Main line" => "메인 라인",
        "Start" => "시작점",
        "the default branch and the lines it continues from stay open; continue on another line first" => {
            "기본 브랜치와 그 브랜치가 이어지는 라인은 닫을 수 없습니다. 먼저 다른 라인에서 계속하세요"
        }
        "The old default branch stays open and keeps the lines it opened. The root keeps its own right to open a line in either direction." => {
            "이전 기본 브랜치는 열린 채로 남고 연 라인을 유지합니다. 루트는 어느 방향에서든 라인을 열 권리를 그대로 가집니다."
        }
        "The old default branch stays open and keeps the lines it opened. The two lines swap the right to open a line." => {
            "이전 기본 브랜치는 열린 채로 남고 연 라인을 유지합니다. 두 라인이 라인을 열 권리를 교환합니다."
        }
        "This session has no lines." => "이 세션에는 아직 라인이 없습니다.",
        "No matching lines." => "일치하는 라인이 없습니다.",
        "the session itself" => "세션 자체",
        "working" => "작업 중",
        "ended itself" => "스스로 종료됨",
        "ended by an operation" => "작업으로 종료됨",
        "ended with {id}" => "{id}와 함께 종료됨",
        "creation failed" => "생성 실패",
        "shown" => "표시 중",
        "line" => "라인",
        "line {id}" => "라인 {id}",
        "jump to a message of the shown line" => "표시 중인 라인의 메시지로 이동",
        "Timeline" => "타임라인",
        "Enter actions · Esc close" => "Enter 작업 · Esc 닫기",
        "Timeline actions" => "타임라인 작업",
        "↑↓ select · Enter confirm · Esc cancel" => "↑↓ 선택 · Enter 확인 · Esc 취소",
        "Jump to message" => "메시지로 이동",
        "Edit as a new draft" => "새 초안으로 편집",
        "Quote message" => "메시지 인용",
        "Create branch from here" => "여기서 브랜치 생성",
        "Before this message" => "이 메시지 이전",
        "Fork session" => "세션 포크",
        "1. Create fork" => "1. 포크 생성",
        "2. Cancel" => "2. 취소",
        "Creates a new session; the current session stays unchanged." => {
            "새 세션을 만듭니다. 현재 세션은 변경되지 않습니다."
        }
        "No messages yet." => "아직 메시지가 없습니다.",
        "Already on screen above; /tui jumps to it" => "이미 위에 있음. /tui 에서 바로 이동",
        "{count} earlier messages · Enter or click to load" => {
            "이전 메시지 {count}개 · Enter 또는 클릭으로 불러오기"
        }
        "follow, talk to and end this session's lines" => "이 세션의 라인을 보고, 대화하고, 종료",
        "End line {id}?" => "{id} 라인을 종료할까요?",
        "y end it" => "y 종료",
        "n cancel" => "n 취소",
        "main is the session itself; a line ends, main does not" => {
            "main은 세션 자체입니다. 라인은 종료되지만 main은 그렇지 않습니다"
        }
        "Line has ended:" => "라인이 종료되었습니다:",
        "Esc close" => "Esc 닫기",
        "/{name} needs {argument}" => "/{name}에는 {argument}이(가) 필요합니다",
        "/{name} takes text only; remove {label} to send" => {
            "/{name}은(는) 텍스트만 받습니다. {label}을(를) 지우고 보내세요"
        }
        "e edit · b branch · f fork" => "e 편집 · b 브랜치 · f 포크",
        "[Copy]" => "[복사]",
        "[Copy with attachments]" => "[첨부 파일 포함 복사]",
        "e edit" => "e 편집",
        "Fork the session before “{message}”?" => "“{message}” 앞에서 세션을 포크할까요?",
        "Fork the session after the last turn?" => "마지막 턴 뒤에서 세션을 포크할까요?",
        "⑂ new line from {id} · Esc cancel" => "⑂ {id}에서 새 라인 · Esc 취소",
        "⑂ new line from {id}" => "⑂ {id}에서 새 라인",
        "Title (optional)" => "제목 (선택)",
        "Task" => "작업",
        "Tab switch field · Enter open · Esc cancel" => "Tab 항목 전환 · Enter 열기 · Esc 취소",
        "Line title must be a single line" => "라인 제목은 한 줄이어야 합니다",
        "Line title must be at most {limit} characters" => {
            "라인 제목은 최대 {limit}자까지 입력할 수 있습니다"
        }
        "A fork copies main; b opens a line here" => {
            "포크는 main만 복사합니다. b로 여기서 라인을 여세요"
        }
        "A line opens from text; images and files were not included" => {
            "라인은 텍스트로 열립니다. 이미지와 파일은 포함되지 않았습니다"
        }
        "No finished turn to cut at yet" => "잘라낼 끝난 턴이 아직 없습니다",
        "forked {id} · {count} messages" => "{id} 포크됨 · 메시지 {count}개",
        "after message {count}" => "메시지 {count}개 이후",
        "open a line from the end of the shown line" => "표시 중인 라인의 끝에서 라인 열기",
        "fork the session at its last finished turn" => "마지막으로 끝난 턴에서 세션 포크",
        "rename this session" => "이 세션 이름 바꾸기",
        "Renamed to {title}" => "{title}(으)로 이름을 바꿨습니다",
        "The Session is now untitled." => "세션에 이제 제목이 없습니다.",
        "The report preview expired. Prepare it again." => {
            "보고서 미리보기가 만료되었습니다. 다시 준비하세요."
        }
        "This daemon does not support renaming Sessions" => {
            "이 데몬은 세션 이름 바꾸기를 지원하지 않습니다"
        }
        "Renaming failed" => "이름 바꾸기에 실패했습니다",
        "Delete \"{name}\"?" => "“{name}”을(를) 삭제할까요?",
        "Deleted {name}." => "{name} 삭제했습니다.",
        "Nothing was removed: no stored Session {name}." => {
            "삭제된 항목이 없습니다: 저장된 세션 {name}이(가) 없습니다."
        }
        "Delete failed" => "삭제에 실패했습니다",
        "This daemon does not support deleting Sessions" => {
            "이 데몬은 세션 삭제를 지원하지 않습니다"
        }
        "Starting" => "시작 중",
        "Delegation result" => "위임 결과",
        "Enter details · x stop selected · Ctrl+X stop all · Esc close" => {
            "Enter 상세 · x 선택 중지 · Ctrl+X 모두 중지 · Esc 닫기"
        }
        "x interrupt member · Esc back" => "x 멤버 중단 · Esc 뒤로",
        "read-only" => "읽기 전용",
        "Member Session" => "멤버 세션",
        "Loading conversation..." => "대화 불러오는 중…",
        "No conversation yet" => "아직 대화 없음",
        "Observing conversation" => "대화 관찰 중",
        "Conversation unavailable" => "대화 볼 수 없음",
        "Session closed" => "세션 종료됨",
        "Member conversation" => "멤버 대화",
        "x stop command · Esc back" => "x 명령 중지 · Esc 뒤로",
        "x stop command · Esc close" => "x 명령 중지 · Esc 닫기",
        "x stop workflow · Esc close" => "x 워크플로 중지 · Esc 닫기",
        "Esc back" => "Esc 뒤로",
        "Tail preview - last 2,000 lines / 50 KiB" => "미리보기 - 마지막 2,000줄 / 50 KiB",
        "Loading output..." => "출력 불러오는 중…",
        "No output yet" => "아직 출력 없음",
        "Live output unavailable" => "실시간 출력 불가",
        "Live output unavailable in this profile" => "이 프로필은 실시간 출력 불가",
        "Output read failed" => "출력 읽기 실패",
        "Completed" => "완료",
        "Failed" => "실패",
        "Cancelled" => "취소됨",
        "workflow" => "워크플로",
        "Stopping" => "중지 중",
        "Stopped" => "중지됨",
        "Interrupted" => "중단됨",
        "last observed" => "마지막 관찰",
        "Loading Workflow runs... Stop-all unavailable" => {
            "워크플로 실행 불러오는 중… 모두 중지 불가"
        }
        "Workflow: last observed; refresh failed, reopen to retry" => {
            "워크플로: 마지막 관찰, 새로고침 실패, 다시 열어 재시도"
        }
        "Workflow runs unavailable; reopen to retry" => "워크플로 실행 불가, 다시 열어 재시도",
        "The selected Workflow run is no longer available" => "선택한 워크플로 실행이 더는 없음",
        "Workflow inventory is incomplete; stop-all unavailable" => {
            "워크플로 목록 불완전, 모두 중지 불가"
        }
        "Workflow stop unavailable" => "워크플로 중지 불가",
        "Run no longer available; last observed record" => "실행이 더는 없음, 마지막 관찰 기록",
        "x stop workflow · Esc back" => "x 워크플로 중지 · Esc 뒤로",
        "Run" => "실행",
        "Source" => "출처",
        "Stages" => "단계",
        "result" => "결과",
        "Log" => "로그",
        "Report" => "보고서",
        "waiting" => "대기 중",
        "launching" => "시작 중",
        "completed" => "완료",
        "failed" => "실패",
        "stopped" => "중지됨",
        "skipped" => "건너뜀",
        "lost" => "유실됨",
        "none" => "없음",
        "pending" => "대기 중",
        "delivered" => "전달됨",
        "undeliverable" => "전달 불가",
        "Agent is starting; no member Session to stop yet" => {
            "에이전트 시작 중, 아직 중지할 멤버 세션 없음"
        }
        "Provider members are controlled by the leader; no stop here" => {
            "프로바이더 멤버는 리더가 제어, 여기서 중지 불가"
        }
        "Provider members have no conversation to open here" => "프로바이더 멤버는 열 대화 없음",
        "That delegation is no longer in this transcript" => "해당 위임이 대화 기록에 더는 없음",
        "Member model" => "멤버 모델",
        "No model observed" => "관찰된 모델 없음",
        "Observing member..." => "멤버 관찰 중…",
        "{model} (observation unavailable)" => "{model} (관찰 불가)",
        "{model} (Session closed)" => "{model} (세션 종료됨)",
        "{model} (last observed)" => "{model} (마지막 관찰)",
        "Agent: {name}" => "에이전트: {name}",
        "Provider member: {name}" => "프로바이더 멤버: {name}",
        "Task: {task}" => "작업: {task}",
        "Activity: {activity}" => "활동: {activity}",
        "Activity: not observed on this attachment" => "활동: 이번 연결에서 미관찰",
        "Result: {result}" => "결과: {result}",
        "Controlled by the leader" => "리더가 제어",
        "› Open member conversation" => "› 멤버 대화 열기",
        "Not started" => "시작 안 함",
        "Reason: {reason}" => "이유: {reason}",
        "Copied to clipboard" => "클립보드에 복사됨",
        "Copy shortened for privacy." => "개인정보 보호를 위해 일부 내용을 생략하고 복사했습니다.",
        "Opened link" => "링크 열림",
        "Link: {url}" => "링크: {url}",
        "Not available" => "사용 불가",
        "Compaction window" => "압축 창",
        "Enter edit · r reset" => "Enter 편집 · r 초기화",
        "↑↓ move · Esc close" => "↑↓ 이동 · Esc 닫기",
        "Compaction window: {error}" => "압축 창: {error}",
        "Enter save the saved preference · Esc cancel" => "Enter 저장된 기본값 저장 · Esc 취소",
        "set at startup" => "시작 시 설정됨",
        "raised to the floor" => "하한으로 올림",
        "over capacity" => "용량 초과",
        "{effective} · saved {literal} ({reason})" => "{effective} · 저장됨 {literal} ({reason})",
        "Compaction settings are not available" => "압축 설정을 사용할 수 없습니다",
        "Compaction window {configured} raised to the shaping floor {tokens} for the current model" => {
            "현재 모델에서 압축 창 {configured}이(가) 셰이핑 하한 {tokens}(으)로 상향되었습니다"
        }
        "files changed  {count}" => "변경된 파일  {count}",
        "active session" => "활성 세션",
        "new-session draft" => "새 세션 초안",
        "Tool approvals: {title} ({target})" => "도구 승인: {title} ({target})",
        "Reconnecting to App Server…" => "App Server에 다시 연결하는 중…",
        "Reconnecting to App Server… draft kept" => "App Server에 다시 연결하는 중… 초안 보존됨",
        "Reconnected to App Server." => "App Server에 다시 연결되었습니다.",
        "Reconnected to App Server; previous turn interrupted. Continue below." => {
            "App Server에 다시 연결되었습니다. 이전 턴이 중단되었습니다. 아래에서 계속하세요."
        }
        "Disconnected · draft kept" => "연결 끊김 · 초안 보존됨",
        "The App Server closed this interface: {reason}" => "App Server가 화면을 닫음: {reason}",
        "Could not open this Session; draft kept. Exit and run: {command}" => {
            "이 세션을 열 수 없습니다, 초안 보존됨. 종료 후 실행: {command}"
        }
        "Could not open this Session; draft kept. Exit and resume this Session." => {
            "이 세션을 열 수 없습니다, 초안 보존됨. 종료 후 세션 재개."
        }
        "Could not open this Session; draft kept. Exit and start again." => {
            "이 세션을 열 수 없습니다, 초안 보존됨. 종료 후 다시 시작하세요."
        }
        "Could not open this Session · draft kept" => "이 세션을 열 수 없습니다 · 초안 보존됨",
        "Disconnected; draft kept. Exit and resume this Session." => {
            "연결 끊김, 초안 보존됨. 종료 후 세션 재개"
        }
        "Cannot open this Session; draft kept." => "이 세션을 열 수 없습니다, 초안 보존됨.",
        "Disconnected; draft kept. Exit and run: {command}" => {
            "연결 끊김, 초안 보존됨. 종료 후 실행: {command}"
        }
        "Disconnected; command outcome unknown" => "연결 끊김, 명령 결과 알 수 없음",
        "Message queued" => "메시지 대기 중",
        "Run a shell command · Esc to exit" => "shell 명령 실행 · Esc 나가기",
        "! shell mode" => "! shell 모드",
        "!! shell mode · not sent to the model" => "!! shell 모드 · 모델에 전송 안 됨",
        "Leave shell mode to quote a message" => "인용하려면 shell 모드 종료",
        "A shell command is already running" => "shell 명령 이미 실행 중",
        "Running… · Ctrl+C to interrupt · {seconds}s" => "실행 중… · Ctrl+C 중단 · {seconds}s",
        "exit code {code}" => "종료 코드 {code}",
        "killed by {signal}" => "{signal}로 종료됨",
        "interrupted" => "중단됨",
        "done" => "완료",
        "failed: {reason}" => "실패: {reason}",
        "Shell output was not recorded: {reason}" => "Shell 출력 기록 안 됨: {reason}",
        "Shell: {reason}" => "Shell: {reason}",
        "Reading clipboard…" => "클립보드 읽는 중…",
        "Reading image…" => "이미지 읽는 중…",
        "Wait for the image insertion before sending" => "이미지 삽입 후 전송하세요",
        "The image could not be read" => "이미지를 읽을 수 없습니다",
        "An image is still being inserted; paste again when it is in" => {
            "이미지 삽입 중입니다. 완료 후 다시 붙여넣으세요"
        }
        "The clipboard is still being inserted; paste again when it is in" => {
            "클립보드 삽입 중입니다. 완료 후 다시 붙여넣으세요"
        }
        "Clipboard: {reason}" => "클립보드: {reason}",
        "Wait for clipboard insertion before sending" => "클립보드 삽입 완료 후 전송",
        "A submission accepts at most 20 images" => "한 번에 이미지 최대 20개",
        "first frame" => "첫 프레임만",
        "re-encoded" => "재인코딩됨",
        "The current model does not accept images; remove {label} to send" => {
            "현재 모델은 이미지 미지원, {label} 삭제 후 전송"
        }
        "Files" => "파일",
        "Searching…" => "검색 중…",
        "type filter · enter select · esc back · closes at /" => {
            "필터 입력 · enter 선택 · esc 뒤로 · / 에서 닫기"
        }
        "↑↓ select · enter/tab insert · esc close" => "↑↓ 선택 · enter/tab 삽입 · esc 닫기",
        "not sent to the model" => "모델에 전송 안 됨",
        "… {count} more lines" => "… {count}줄 더",
        "… {count} earlier lines" => "… 이전 {count}줄",
        "Interrupt requested; Ctrl+C again to exit" => "중단 요청됨, Ctrl+C 다시 누르면 종료",
        "Press Ctrl+C again to exit" => "Ctrl+C 다시 누르면 종료",
        "User interrupted the run." => "사용자가 실행을 중단함",
        "Could not save the language: {error}" => "언어 저장 실패: {error}",
        "Language set to {locale}" => "언어 설정됨: {locale}",
        "Language set to system default" => "언어 설정됨: 시스템 기본값",
        "Connected {provider}" => "{provider} 연결됨",
        "Opened {url}" => "{url} 열림",
        "Tool details not saved: {error}" => "도구 상세 저장 실패: {error}",
        "Thinking details not saved: {error}" => "생각 상세 저장 실패: {error}",
        "/{name} needs a session — send a message first" => {
            "/{name}에는 세션 필요 — 먼저 메시지 전송"
        }
        "Nothing is running" => "실행 중인 작업 없음",
        "No queued message" => "대기 중인 메시지 없음",
        "Only in fullscreen (/tui)" => "전체 화면에서만 가능 (/tui)",
        "new session" => "새 세션",
        "resumed {id} · {count} messages" => "{id} 재개됨 · 메시지 {count}개",
        "Earlier messages · {key}" => "이전 메시지 · {key}",
        "Clears terminal output from before Dim started" => "Dim 시작 전의 터미널 출력을 지웁니다",
        "Error: {message}" => "오류: {message}",
        "working…  {elapsed}" => "작업 중…  {elapsed}",
        "thinking…  {elapsed}" => "생각 중…  {elapsed}",
        "Ask anything... · Ctrl+J newline" => "무엇이든 물어보세요… · Ctrl+J 줄바꿈",
        "Earlier history · {id} · {count} messages" => "이전 기록 · {id} · 메시지 {count}개",
        "No active session" => "활성 세션 없음",
        "answer required" => "답변 필요",
        "permission required" => "권한 필요",
        "shift+← edit last · ctrl+s steer now" => "shift+← 마지막 편집 · ctrl+s 지금 steer",
        "+{count} more · shift+← edit last · ctrl+s steer now" => {
            "+{count}개 더 · shift+← 마지막 편집 · ctrl+s 지금 steer"
        }
        "Queue ({count})" => "대기열 ({count})",
        "Thinking…" => "생각 중…",
        "Thought" => "생각함",
        "Thought for {duration}" => "{duration} 생각함",
        "Welcome to DIM {version}!" => "DIM {version}에 오신 것을 환영합니다!",
        "Type / for commands · Ctrl+P for the palette" => "/ 명령 · Ctrl+P 팔레트",
        "Workspace" => "작업 공간",
        "Git branch" => "Git 브랜치",
        "Bye!" => "안녕히 가세요!",
        "DIM Web is ready" => "DIM Web 준비됨",
        "Opened in your browser" => "브라우저에서 열림",
        "Open the sign-in link below" => "아래 로그인 링크 열기",
        "Web" => "Web",
        "Sign-in link:" => "로그인 링크:",
        "Resume" => "재개",
        "Press Ctrl+C to stop the Web workspace." => "Ctrl+C로 Web 작업 공간 중지",
        "Feedback or ideas? Join us on Discord:" => {
            "피드백이나 아이디어가 있다면 Discord로 오세요:"
        }
        "To resume this session:" => "세션 재개:",

        "start a new session" => "새 세션 시작",
        "show or set the reasoning effort" => "추론 강도 보기/설정",
        "show or set the priority service tier (on|off)" => "우선 서비스 등급 보기/설정 (on|off)",
        "list agents or switch this session's agent" => "에이전트 목록 또는 세션 에이전트 전환",
        "list MCP servers, sign in or out (login|logout ID)" => {
            "MCP 서버 목록, 로그인/로그아웃 (login|logout ID)"
        }
        "resume a previous session" => "이전 세션 재개",
        "turn the web interface on or off" => "웹 인터페이스 켜기 또는 끄기",
        "show the context window usage" => "컨텍스트 창 사용량 보기",
        "interrupt the run" => "실행 중단",
        "steer with the next queued message" => "다음 대기 메시지로 steer",
        "scroll to the top" => "맨 위로 스크롤",
        "scroll to the bottom" => "맨 아래로 스크롤",
        "pick an earlier message to edit or quote" => "편집/인용할 이전 메시지 선택",
        "cycle tool details and compaction summaries" => "도구 상세와 압축 요약 순환 전환",
        "switch between fullscreen and scrollback" => "전체 화면/스크롤백 전환",
        "switch theme" => "테마 전환",
        "switch language" => "언어 전환",
        "select a model" => "모델 선택",
        "connect a provider" => "프로바이더 연결",
        "sign in to DimAgent" => "DimAgent에 로그인",
        "DimAgent account · usage · sign out" => "DimAgent 계정 · 사용량 · 로그아웃",
        "configure tool approvals" => "도구 승인 설정",
        "choose ask or full access" => "확인 또는 전체 액세스 선택",
        "open settings" => "설정 열기",
        "exit" => "종료",

        "Default for new sessions in {folder}: {model}" => "새 세션의 {folder} 기본 모델: {model}",
        "Default for new sessions: {model}" => "새 세션 기본 모델: {model}",
        "Enter select · Esc clear/close" => "Enter 선택 · Esc 지우기/닫기",
        "esc close" => "esc 닫기",
        "Suggestions" => "추천",
        "Skills" => "스킬",
        "Skill loaded: {name}" => "스킬 로드됨: {name}",
        "Hook context · {count} line" => "훅 컨텍스트 · {count}줄",
        "Hook context · {count} lines" => "훅 컨텍스트 · {count}줄",
        "Stop hook follow-up · {count} line" => "Stop 훅 후속 입력 · {count}줄",
        "Stop hook follow-up · {count} lines" => "Stop 훅 후속 입력 · {count}줄",
        "Commands" => "명령",
        "Command Palette" => "명령 팔레트",
        "No matches" => "결과 없음",

        "[Text: {preview} ({count} chars)]" => "[텍스트: {preview} ({count}자)]",
        "[... {count} lines]" => "[… {count}줄]",
        "pasted text" => "붙여넣은 텍스트",

        "on" => "켜짐",
        "off" => "꺼짐",
        "Interface" => "인터페이스",
        "Theme" => "테마",
        "Language" => "언어",
        "Startup UI form" => "시작 UI 형태",
        "Default send mode" => "기본 전송 모드",
        "fullscreen" => "전체 화면",
        "scrollback" => "스크롤백",
        "Tool details" => "도구 상세",
        "Thinking details" => "생각 상세",
        "expanded" => "펼침",
        "collapsed" => "접힘",
        "Mouse" => "마우스",
        "Permissions" => "권한",
        "Tool approvals" => "도구 승인",
        "Execution" => "실행",
        "Models" => "모델",
        "Settings" => "설정",
        "↑↓ move · Enter select · ←→/Space change · Esc close" => {
            "↑↓ 이동 · Enter 선택 · ←→/Space 변경 · Esc 닫기"
        }

        "↑↓ preview · Enter save · Esc restore" => "↑↓ 미리보기 · Enter 저장 · Esc 복원",
        "System default ({locale})" => "시스템 기본값 ({locale})",

        "↑↓ preview · Enter apply · Esc cancel" => "↑↓ 미리보기 · Enter 적용 · Esc 취소",
        "System" => "시스템",
        "Could not save the theme: {error}" => "테마를 저장할 수 없음: {error}",

        "Sessions" => "세션",
        "Recent sessions unavailable: {error}" => "최근 세션을 불러올 수 없습니다: {error}",
        "An attachment is still being prepared; wait or cancel it before switching computers." => {
            "첨부 파일을 준비하는 중입니다. 컴퓨터를 전환하기 전에 기다리거나 취소하세요."
        }
        "Two drafts are still here; clear one before opening the command palette." => {
            "아직 초안이 두 개 있습니다. 명령 팔레트를 열기 전에 하나를 지우세요."
        }
        "Sessions · This workspace" => "세션 · 이 워크스페이스",
        "Sessions · This repository" => "세션 · 이 저장소",
        "Sessions · All workspaces" => "세션 · 모든 워크스페이스",
        "No saved sessions in this workspace. Ctrl+S shows more." => {
            "이 워크스페이스에 저장된 세션 없음. Ctrl+S로 더 보기."
        }
        "Enter open · Ctrl+X delete · Ctrl+S scope · Ctrl+R refresh · Esc close" => {
            "Enter 열기 · Ctrl+X 삭제 · Ctrl+S 범위 · Ctrl+R 새로고침 · Esc 닫기"
        }
        "Loading sessions..." => "세션 불러오는 중…",
        "No saved sessions yet." => "저장된 세션 없음",
        "No matching sessions." => "일치하는 세션 없음",
        "now" => "방금",
        "{count}m ago" => "{count}분 전",
        "{count}h ago" => "{count}시간 전",
        "{count}d ago" => "{count}일 전",

        "Select a model" => "모델 선택",
        "Loading models..." => "모델 불러오는 중…",
        "No models available. Connect a provider first." => {
            "사용 가능한 모델 없음. 먼저 프로바이더 연결"
        }
        "No matching models." => "일치하는 모델 없음",
        "current" => "현재",
        "Edit models" => "모델 편집",
        "{provider}: 1 model unavailable · dimcode models {id}" => {
            "{provider}: 모델 1개 사용 불가 · dimcode models {id}"
        }
        "{provider}: {count} models unavailable · dimcode models {id}" => {
            "{provider}: 모델 {count}개 사용 불가 · dimcode models {id}"
        }
        "{provider}: 1 model needs a window · dimcode models {id} --set-missing-limits" => {
            "{provider}: 모델 1개에 윈도가 필요합니다 · dimcode models {id} --set-missing-limits"
        }
        "{provider}: {count} models need a window · dimcode models {id} --set-missing-limits" => {
            "{provider}: 모델 {count}개에 윈도가 필요합니다 · dimcode models {id} --set-missing-limits"
        }
        "{provider}: no models · dimcode models {id} --refresh" => {
            "{provider}: 모델 없음 · dimcode models {id} --refresh"
        }
        "{provider}: no models · add a model with provider.models.create" => {
            "{provider}: 모델 없음 · provider.models.create로 모델 추가"
        }
        "{provider}: {unavailable} unavailable and {disabled} disabled · dimcode models {id}" => {
            "{provider}: {unavailable}개 사용 불가, {disabled}개 비활성 · dimcode models {id}"
        }
        "{provider}: catalog unreadable · dimcode models {id}" => {
            "{provider}: 카탈로그를 읽을 수 없음 · dimcode models {id}"
        }
        "A model whose limits are undeclared cannot be selected; declare them with dimcode models {id} --set-missing-limits --context-window N --max-output-tokens N." => {
            "한도가 선언되지 않은 모델은 선택할 수 없습니다. dimcode models {id} --set-missing-limits --context-window N --max-output-tokens N로 선언하세요."
        }
        "Declare them with dimcode models {provider} --set-limits {model} --context-window N --max-output-tokens N." => {
            "dimcode models {provider} --set-limits {model} --context-window N --max-output-tokens N로 선언하세요."
        }
        "No cached catalog. Sign in and run models PROVIDER --refresh." => {
            "캐시된 카탈로그가 없습니다. 로그인한 뒤 models PROVIDER --refresh를 실행하세요."
        }
        "Saved model preferences cleared" => "저장된 모델 환경설정을 지웠습니다",
        "{provider}: 1 model disabled · dimcode models {id}" => {
            "{provider}: 모델 1개 사용 안 함 · dimcode models {id}"
        }
        "{provider}: {count} models disabled · dimcode models {id}" => {
            "{provider}: 모델 {count}개 사용 안 함 · dimcode models {id}"
        }
        "No models. Run dimcode models {id} --refresh to list them." => {
            "모델이 없습니다. dimcode models {id} --refresh 로 확인하세요."
        }
        "No models. The provider listed none." => {
            "모델이 없습니다. 이 제공자는 아무것도 나열하지 않았습니다."
        }
        "Enter select · Esc back" => "Enter 선택 · Esc 뒤로",
        "Subagent models" => "서브에이전트 모델",
        "Subagent models: {policy}" => "서브에이전트 모델: {policy}",
        "Fixed subagent model" => "고정 서브에이전트 모델",
        "Agent choice (default)" => "에이전트가 선택 (기본값)",
        "Agent choice" => "에이전트가 선택",
        "Inherit requesting branch" => "요청한 브랜치 상속",
        "Fixed model" => "고정 모델",
        "Applies to new members, including named Agents." => {
            "이름 있는 에이전트 포함, 새 멤버에 적용"
        }
        "Existing members keep their models." => "기존 멤버는 모델 유지",
        "Conversation model" => "대화 모델",
        "Selected: {model}" => "선택됨: {model}",
        "Model management" => "모델 관리",
        "Manage models" => "모델 관리하기",
        "1 provider" => "프로바이더 1개",
        "{count} providers" => "프로바이더 {count}개",
        "ready" => "준비됨",
        "no models" => "모델 없음",
        "catalog unreadable" => "catalog를 읽을 수 없음",
        "{count} with missing limits" => "{count}개 한도 미선언",
        "{count} unavailable" => "{count}개 사용 불가",
        "{count} disabled" => "{count}개 비활성",
        "{count} without models" => "{count}개 모델 없음",
        "{count} unreadable" => "{count}개 읽을 수 없음",
        "{unavailable} unavailable, {disabled} disabled" => {
            "{unavailable}개 사용 불가, {disabled}개 비활성"
        }
        "Enter select + default · ←/→ effort · Tab section · Esc clear/close" => {
            "Enter 선택 및 기본 설정 · ←/→ 추론 강도 · Tab 섹션 · Esc 지우기/닫기"
        }
        "Enter change · Tab section · Esc clear/close" => {
            "Enter 변경 · Tab 섹션 · Esc 지우기/닫기"
        }
        "Enter manage · Tab section · Esc clear/close" => {
            "Enter 관리 · Tab 섹션 · Esc 지우기/닫기"
        }
        "Enter manage · Esc back" => "Enter 관리 · Esc 뒤로",
        "unknown" => "알 수 없음",
        "Subagent model policy saved" => "서브에이전트 모델 정책 저장됨",
        "Subagent model policy changed elsewhere; choose again to reread it" => {
            "서브에이전트 모델 정책이 외부에서 변경됨, 다시 선택해 새로 읽기"
        }
        "Subagent model policy: {error}" => "서브에이전트 모델 정책: {error}",
        "drawing diagram… {count} lines" => "다이어그램 그리는 중… {count}줄",
        "Task complete" => "작업 완료",
        "Background task finished: {label}" => "백그라운드 작업 완료: {label}",
        "Background task failed: {label}" => "백그라운드 작업 실패: {label}",
        "Background task stopped: {label}" => "백그라운드 작업 중지됨: {label}",
        "Background tasks" => "백그라운드 작업",
        "Nothing runs in the background." => "백그라운드에서 실행 중인 작업이 없습니다.",
        "No matching tasks." => "일치하는 작업이 없습니다.",
        "Permission needed: {tool}" => "권한 필요: {tool}",
        "Question waiting for your answer" => "답변 대기 중인 질문",
        "Notify when agent needs you" => "에이전트 요청 시 알림",
        "Show ACP sessions" => "ACP 세션 표시",
        "Prompt suggestion" => "프롬프트 제안",
        "Prompt suggestion: {error}" => "프롬프트 제안: {error}",
        "Suggestions are paused in this session because offers went unused. Turn them off and on in /settings to resume." => {
            "이 세션에서는 제안이 사용되지 않아 프롬프트 제안이 일시 중지되었습니다. /settings에서 끄고 다시 켜면 재개됩니다."
        }
        "show the key bindings" => "단축키 보기",
        "check for a newer version" => "새 버전 확인",
        "Application keys" => "앱 단축키",
        "Enter submit when idle · Shift+Enter / Alt+Enter / Ctrl+J newline · ↑↓ history" => {
            "대기 중 Enter로 제출 · Shift+Enter / Alt+Enter / Ctrl+J 줄바꿈 · ↑↓ 기록"
        }
        "Running with a draft: Enter {default} · Ctrl+S {alternate}" => {
            "실행 중 초안 전송: Enter {default} · Ctrl+S {alternate}"
        }
        "Empty draft: {keys} steer first queued" => {
            "초안이 비어 있으면 {keys}로 대기열 첫 메시지 steer"
        }
        "Ctrl+P commands · Ctrl+O expand or collapse tools and thinking · Esc interrupt, queued messages return · Shift+← edit last queued" => {
            "Ctrl+P 명령 · Ctrl+O 도구와 사고 펼치기/접기 · Esc 중단, 대기 메시지는 입력란으로 복귀 · Shift+← 마지막 대기 메시지 편집"
        }
        "Reading file" => "파일 읽는 중",
        "Searching" => "검색 중",
        "Editing file" => "파일 편집 중",
        "Running command" => "명령 실행 중",
        "Running tool" => "도구 실행 중",
        "Ctrl+Enter interrupt and send now: the draft and every held message, as one message" => {
            "Ctrl+Enter로 중단 후 즉시 전송: 초안과 보류 중인 모든 메시지를 하나로 보냅니다"
        }
        "Send now failed: {error}; the draft was kept" => {
            "즉시 전송 실패: {error}. 초안은 유지되었습니다"
        }
        "Send now failed: {error}" => "즉시 전송 실패: {error}",
        "Send now cancelled; the draft was kept" => {
            "즉시 전송이 취소되었습니다. 초안은 유지되었습니다"
        }
        "Send now is still stopping the run; the draft was kept" => {
            "즉시 전송이 아직 실행을 중지하는 중입니다. 초안은 유지되었습니다"
        }
        "Send now is stopping the run; paste again when the draft is sent" => {
            "즉시 전송이 실행을 중지하는 중입니다. 초안이 전송된 뒤에 붙여넣으세요"
        }
        "Send now is waiting for the insertion before sending" => {
            "즉시 전송이 삽입을 기다린 뒤 전송합니다"
        }
        "Ctrl+C clear, twice to exit · Ctrl+D exit on an empty draft" => {
            "Ctrl+C 지우기, 두 번 누르면 종료 · 빈 초안에서 Ctrl+D 종료"
        }
        "Shift+Tab cycle permissions (composer focused)" => {
            "Shift+Tab 권한 순환 전환 (입력창에 포커스가 있을 때)"
        }
        "Shift+Tab newer target while picked · Esc return to composer" => {
            "선택 중 Shift+Tab으로 더 최근 항목 선택 · Esc 입력창으로 돌아가기"
        }
        "Permission unavailable" => "권한을 사용할 수 없음",
        "Fullscreen" => "전체 화면",
        "PageUp/PageDown scroll · Home/End top or bottom (empty draft) · Tab pick a message, e edit it, q quote it" => {
            "PageUp/PageDown 스크롤 · Home/End 맨 위/아래 (초안이 비어 있을 때) · Tab 메시지 선택, e 편집, q 인용"
        }
        "wheel scroll · drag select and copy · click a link to open it, a tool group to expand it" => {
            "휠 스크롤 · 드래그 선택·복사 · 링크 클릭 시 열기, 도구 그룹 클릭 시 펼치기"
        }
        "mouse off (/settings): the terminal selects and copies" => {
            "마우스 꺼짐 (/settings): 터미널이 선택·복사"
        }
        "Terminal-owned history" => "터미널 관리 기록",
        "scroll: {value}" => "스크롤: {value}",
        "search: {value}" => "검색: {value}",
        "copy: {value}" => "복사: {value}",
        "terminal search" => "터미널 검색",
        "terminal scrollback" => "터미널 스크롤백",
        "terminal copy" => "터미널 복사",
        "drag to select" => "드래그 선택",
        "drag or {shortcut}" => "드래그 또는 {shortcut}",
        "Compacting context…" => "컨텍스트 압축 중…",
        "Context compacted" => "컨텍스트가 압축되었습니다",
        "Context compaction skipped" => "컨텍스트 압축을 건너뜀",
        "Context compaction failed" => "컨텍스트 압축 실패",
        "Context compaction cancelled" => "컨텍스트 압축 취소됨",
        "Context" => "컨텍스트",
        "Context unavailable until the model answers" => {
            "모델이 응답하면 컨텍스트 사용량이 표시됩니다"
        }
        "Context available after the next model request" => {
            "다음 모델 요청 후 컨텍스트 사용량이 표시됩니다"
        }
        "Context usage unavailable" => "컨텍스트 사용량을 확인할 수 없습니다",
        "near the compaction threshold" => "압축 임계값에 근접",
        "This daemon does not support context compaction" => {
            "이 데몬은 컨텍스트 압축을 지원하지 않습니다"
        }
        "compact the context of the shown line" => "표시된 라인의 컨텍스트 압축",
        "follow or change the shown line's goal" => "표시된 라인의 목표 추적 또는 변경",
        "◎ goal active" => "◎ 목표 진행 중",
        "◎ goal paused" => "◎ 목표 일시정지",
        "Context compacted without a new model summary" => {
            "새 모델 요약 없이 컨텍스트를 압축했습니다"
        }
        "missing sections: {parts}" => "누락된 섹션: {parts}",
        "insufficient space: {parts}" => "공간 부족: {parts}",
        "system prompt" => "시스템 프롬프트",
        "tools" => "도구",
        "appended messages" => "추가 메시지",
        "keyed baseline" => "키가 지정된 기준선",
        "pinned inputs" => "고정된 입력",
        "digest" => "다이제스트",
        "summary" => "요약",
        "The first message was not sent; your new draft was kept." => {
            "첫 메시지는 전송되지 않았습니다. 새 초안은 유지되었습니다."
        }
        "The App Server is still {server} because other clients are using it; this {client} client uses it too. Run `dimcode daemon stop` when they are done, and the next start runs {client}." => {
            "App Server가 아직 {server}입니다. 다른 클라이언트가 사용 중이라 이 {client} 클라이언트도 그것을 사용합니다. 끝나면 `dimcode daemon stop`을 실행하세요. 다음 시작에서는 {client}가 실행됩니다."
        }
        "The App Server is still {server} because other clients are using it, and it speaks protocol v{protocol}, which this {client} client cannot use. No Session was started. Run `dimcode daemon stop` when they are done, and the next start runs {client}." => {
            "App Server가 아직 {server}입니다. 다른 클라이언트가 사용 중이고, 이 서버는 프로토콜 v{protocol}을(를) 사용하므로 이 {client} 클라이언트는 사용할 수 없습니다. 세션은 시작되지 않았습니다. 끝나면 `dimcode daemon stop`을 실행하세요. 다음 시작에서는 {client}가 실행됩니다."
        }
        "The App Server is still {server} because other clients are using it (connections: {connections}, attached Sessions: {attached}, running turns: {running}), and it speaks protocol v{protocol}, which this {client} client cannot use. No Session was started. Run `dimcode daemon stop` when they are done, and the next start runs {client}." => {
            "App Server가 아직 {server}입니다. 다른 클라이언트가 사용 중이며(연결: {connections}, 연결된 세션: {attached}, 실행 중인 턴: {running}), 이 서버는 프로토콜 v{protocol}을(를) 사용하므로 이 {client} 클라이언트는 사용할 수 없습니다. 세션은 시작되지 않았습니다. 끝나면 `dimcode daemon stop`을 실행하세요. 다음 시작에서는 {client}가 실행됩니다."
        }
        "The App Server is still {server} because other clients are using it (connections: {connections}, attached Sessions: {attached}, running turns: {running}); this {client} client uses it too. Run `dimcode daemon stop` when they are done, and the next start runs {client}." => {
            "App Server가 아직 {server}입니다. 다른 클라이언트가 사용 중입니다(연결: {connections}, 연결된 세션: {attached}, 실행 중인 턴: {running}). 이 {client} 클라이언트도 그것을 사용합니다. 끝나면 `dimcode daemon stop`을 실행하세요. 다음 시작에서는 {client}가 실행됩니다."
        }
        "The App Server is still using a different build of {server}. Some features may be unavailable. After active work finishes, exit this client, run `{command}`, then reopen it." => {
            "App Server가 아직 {server}의 다른 빌드를 사용하고 있습니다. 일부 기능을 사용할 수 없을 수 있습니다. 작업이 끝나면 이 클라이언트를 종료하고 `{command}`를 실행한 뒤 다시 여십시오."
        }
        "The App Server's build could not be verified as this client's. If features are missing after an update, wait for active work to finish, exit this client, run `{command}`, then reopen it." => {
            "App Server의 빌드가 이 클라이언트와 같은지 확인하지 못했습니다. 업데이트 후 기능이 빠져 있다면 작업이 끝날 때까지 기다렸다가 이 클라이언트를 종료하고 `{command}`를 실행한 뒤 다시 여십시오."
        }
        "Upgrading the local store from format v{from} to v{to}; this can take a while on a large store." => {
            "로컬 저장소를 포맷 v{from}에서 v{to}(으)로 업그레이드하는 중입니다. 큰 저장소에서는 시간이 걸릴 수 있습니다."
        }
        "Upgrading the local store · {seconds} s · {stage}" => {
            "로컬 저장소 업그레이드 중 · {seconds}초 경과 · {stage}"
        }
        "moving retained images into Session files" => "보관된 이미지를 세션 파일로 옮기는 중",
        "updating the text index of the rows that changed" => {
            "변경된 행의 텍스트 인덱스를 갱신하는 중"
        }
        "checking and committing the upgraded store" => {
            "업그레이드된 저장소를 검사하고 커밋하는 중"
        }
        "A prompt save is still in progress" => "프롬프트 저장이 아직 진행 중입니다",
        "Base prompt" => "기본 프롬프트",
        "Before/after comparison is unavailable for this record." => {
            "이 기록에는 변경 전후 비교가 없습니다."
        }
        "Cancelling generation…" => "생성을 취소하는 중…",
        "Changes" => "변경 사항",
        "Compaction prompt" => "압축 프롬프트",
        "Could not open the share destination" => "공유 대상을 열지 못했습니다",
        "Could not save ZIP" => "ZIP을 저장하지 못했습니다",
        "Default: current-session diagnostics only." => "기본값: 현재 세션 진단 정보만.",
        "Draft a GitHub issue" => "GitHub 이슈 초안 작성",
        "Email the ZIP to {email}" => "ZIP을 {email}(으)로 이메일 전송",
        "Enter apply · Esc back" => "Enter 적용 · Esc 뒤로",
        "This report contains error diagnostics only; session text is unavailable." => {
            "이 보고서에는 오류 진단 정보만 포함되며 세션 텍스트는 사용할 수 없습니다."
        }
        "Esc back · x stop agent · ↑↓ PgUp PgDn scroll · Home/End jump" => {
            "Esc 뒤로 · x 에이전트 중지 · ↑↓ PgUp PgDn 스크롤 · Home/End 이동"
        }
        "Esc back · ↑↓ PgUp PgDn scroll · Home/End jump" => {
            "Esc 뒤로 · ↑↓ PgUp PgDn 스크롤 · Home/End 이동"
        }
        "[x] Include chat context (redacted)" => "[x] 채팅 맥락 포함 (가려짐)",
        "[x] Include chat context (not redacted)" => "[x] 채팅 맥락 포함 (가려지지 않음)",
        "[ ] Include chat context" => "[ ] 채팅 맥락 포함",
        "[x] Omit recent activity" => "[x] 최근 활동 생략",
        "[ ] Omit recent activity" => "[ ] 최근 활동 생략",
        "[x] Omit error codes" => "[x] 오류 코드 생략",
        "[ ] Omit error codes" => "[ ] 오류 코드 생략",
        "[x] Omit correlation IDs" => "[x] 상관 ID 생략",
        "[ ] Omit correlation IDs" => "[ ] 상관 ID 생략",
        "Save report ZIP locally" => "ZIP을 로컬에 저장",
        "Includes app version, system info, and session diagnostics; recent activity is included when available." => {
            "앱 버전, 시스템 정보, 세션 진단 정보를 포함합니다. 최근 활동은 캡처된 경우에 포함됩니다."
        }
        "Includes app version, system info, provider errors, and recent activity when available. No chat text." => {
            "앱 버전, 시스템 정보, 공급자 오류 세부 정보, 그리고 캡처된 경우 최근 활동을 포함합니다. 채팅 내용은 없습니다."
        }
        "No chat text is included; without it the team may be unable to debug the bug." => {
            "채팅 내용은 포함되지 않습니다. 포함하지 않으면 팀이 원인을 파악하기 어려울 수 있습니다."
        }
        "Built on your computer. Nothing is sent until you choose to share it." => {
            "이 컴퓨터에서 생성됩니다. 공유를 선택하기 전까지는 아무것도 전송되지 않습니다."
        }
        "Includes recent chat messages. Obvious secrets are removed; review before sharing." => {
            "최근 채팅 메시지를 포함합니다. 뚜렷한 비밀 정보는 가립니다. 공유 전에 확인하세요."
        }
        "Includes recent chat messages. Common credentials are still removed; other sensitive text stays. Review before sharing." => {
            "최근 채팅 메시지를 포함합니다. 일반 자격 증명은 계속 제거되며, 그 외 민감한 내용은 그대로 남습니다. 공유 전에 확인하세요."
        }
        "Review the preview before sharing: chat messages may contain sensitive information." => {
            "공유 전에 미리 보기를 확인하세요. 채팅 내용에 민감한 정보가 있을 수 있습니다."
        }
        "Recent activity · no records to include" => "최근 활동 · 포함할 기록 없음",
        "Recent activity · included in the diagnostics" => "최근 활동 · 진단 정보에 포함됨",
        "Recent activity · not included in the report" => "최근 활동 · 보고서에 포함되지 않음",
        "Recent activity · could not be read" => "최근 활동 · 읽지 못함",
        "Recent activity · unavailable" => "최근 활동 · 사용 불가",
        "Recent activity · no records; only the error is included" => {
            "최근 활동 · 기록 없음, 오류 정보만 포함됨"
        }
        "Generate report" => "보고서 생성",
        "Nothing is uploaded. The ZIP stays on this computer until you share it." => {
            "아무것도 업로드되지 않습니다. ZIP은 공유하기 전까지 이 컴퓨터에 남습니다."
        }
        "Generating report…" => "보고서를 생성하는 중…",
        "Give feedback on Discord" => "Discord에서 피드백",
        "Input" => "입력",
        "Invalid report ZIP" => "잘못된 보고서 ZIP",
        "Local generation does not call a model." => "로컬 생성은 모델을 호출하지 않습니다.",
        "Model · Generate locally" => "모델 · 로컬에서 생성",
        "New" => "신규",
        "No content changes." => "내용 변경이 없습니다.",
        "No session to report." => "보고할 세션이 없습니다.",
        "Old" => "이전",
        "Opened Discord" => "Discord를 열었습니다",
        "Opened GitHub issue draft" => "GitHub 이슈 초안을 열었습니다",
        "Options" => "옵션",
        "Prepare report again" => "보고서 다시 준비",
        "Preparing report…" => "보고서를 준비하는 중…",
        "Prompt saved; applies to new Sessions" => "프롬프트를 저장했습니다. 새 세션에 적용됩니다",
        "Prompt settings are not available" => "프롬프트 설정을 사용할 수 없습니다",
        "Prompts" => "프롬프트",
        "Read-only: this agent has finished." => "읽기 전용: 이 에이전트는 종료되었습니다.",
        "Read-only: you can watch this agent or stop it." => {
            "읽기 전용: 이 에이전트를 보거나 중지할 수 있습니다."
        }
        "[x] Redact" => "[x] 가리기",
        "[ ] Redact" => "[ ] 가리기",
        "Redact is off. The ZIP may contain sensitive text from recent messages." => {
            "가리기가 꺼져 있습니다. ZIP에 최근 메시지의 민감한 텍스트가 포함될 수 있습니다."
        }
        "Refresh report plan" => "보고서 계획 새로 고침",
        "Report ready" => "보고서 준비됨",
        "Create an error report" => "오류 보고서 생성",
        "More options…" => "추가 옵션…",
        "Collapse extra options" => "추가 옵션 접기",
        "[x] Sensitive values are redacted (off = keep originals for evaluation)" => {
            "[x] 민감한 값이 가려져 있습니다 (끄면 원본이 유지되어 평가에 사용됩니다)"
        }
        "[ ] Not redacted — originals kept for evaluation" => {
            "[ ] 가리지 않음 — 원본을 유지하여 평가에 사용"
        }
        "Save ZIP + email draft" => "ZIP 저장 + 메일 초안",
        "Sensitive values are automatically redacted; the report is built on your computer and nothing is sent until you choose to share it." => {
            "민감한 값은 자동으로 가려집니다. 보고서는 이 컴퓨터에서 생성되며 공유를 선택하기 전까지는 아무것도 전송되지 않습니다."
        }
        "The email draft is for investigating this issue only." => {
            "메일 초안은 이 문제 원인 파악에만 사용됩니다."
        }
        "Redaction is off — originals are kept for evaluation; nothing is sent until you choose to share it." => {
            "가리기가 꺼져 있습니다 — 원본을 유지하여 평가에 사용합니다. 공유 전까지는 전송되지 않습니다."
        }
        "Create a session report" => "세션 보고서 생성",
        "Resetting {field}; the old text is kept in {path}" => {
            "{field}을(를) 초기화하는 중입니다. 이전 텍스트는 {path}에 보관됩니다"
        }
        "Result" => "결과",
        "Run /report to create a report." => "/report를 실행해 보고서를 만드세요.",
        "Running…" => "실행 중…",
        "Save ZIP" => "ZIP 저장",
        "Saved ZIP" => "ZIP 저장됨",
        "Only diagnostics are included. No chat text." => {
            "진단 정보만 포함됩니다. 채팅 텍스트는 없습니다."
        }
        "This report has no chat text." => "이 보고서에는 채팅 텍스트가 없습니다.",
        "Conversation included; redaction does not remove all sensitive text." => {
            "대화가 포함되었습니다. 가리기를 해도 모든 민감한 텍스트가 제거되지는 않습니다."
        }
        "Conversation included without redaction." => "대화가 가리기 없이 포함되었습니다.",
        "Conversation requested; check the updated preview." => {
            "대화가 요청되었습니다. 업데이트된 미리보기를 확인하세요."
        }
        "Report plan included conversation without permission." => {
            "보고서 계획에 권한 없이 대화가 포함되었습니다."
        }
        "[ ] Include conversation" => "[ ] 대화 포함",
        "[x] Include conversation" => "[x] 대화 포함",
        "Review the ZIP before sharing; it may contain sensitive text." => {
            "공유하기 전에 ZIP을 확인하세요. 민감한 내용이 포함될 수 있습니다."
        }
        "Preview ZIP files" => "ZIP 파일 미리보기",
        "Preview pending" => "미리보기 대기 중",
        "Preview unavailable" => "미리보기를 사용할 수 없음",
        "↑↓/PgUp/PgDn scroll · Esc back" => "↑↓/PgUp/PgDn 스크롤 · Esc 뒤로",
        "PgUp/PgDn details · ↑↓ move · Enter select · Esc close" => {
            "PgUp/PgDn 세부 정보 · ↑↓ 이동 · Enter 선택 · Esc 닫기"
        }
        "PgUp/PgDn details · ↑↓ move · Enter/Space select · Esc close" => {
            "PgUp/PgDn 세부 정보 · ↑↓ 이동 · Enter/Space 선택 · Esc 닫기"
        }
        "No plan preview was generated; the email draft needs a matching preview." => {
            "대조할 미리 보기가 없습니다. 메일 초안에는 일치하는 미리 보기가 필요합니다."
        }
        "Generated files differ from the plan preview. Email is unavailable." => {
            "생성된 파일이 보고서 계획 미리보기와 다릅니다. 이메일을 사용할 수 없습니다."
        }
        "Email unavailable without matching plan and ZIP previews." => {
            "보고서 계획과 ZIP 미리보기가 일치해야 이메일을 사용할 수 있습니다."
        }
        "Preview report files" => "보고서 파일 미리보기",
        "Email is for investigating this report only, not regression testing." => {
            "이 이메일은 이 보고서 조사용이며 회귀 테스트용이 아닙니다."
        }
        "Open email draft" => "이메일 초안 열기",
        "Email details" => "이메일 세부 정보",
        "To: {email}" => "받는 사람: {email}",
        "Subject: {subject}" => "제목: {subject}",
        "Attach the saved ZIP manually. If no draft opens, use these details. Nothing was sent." => {
            "저장한 ZIP을 직접 첨부하세요. 초안이 열리지 않으면 이 세부 정보를 사용하세요. 아무것도 전송되지 않았습니다."
        }
        "Could not launch email. Compose manually and attach the saved ZIP." => {
            "이메일을 열지 못했습니다. 직접 작성하고 저장한 ZIP을 첨부하세요."
        }
        "Compose manually and attach the saved ZIP. Nothing was sent." => {
            "직접 작성하고 저장한 ZIP을 첨부하세요. 아무것도 전송되지 않았습니다."
        }
        "Saved ZIP missing, unreadable, or changed. Save a new copy." => {
            "저장한 ZIP이 없거나, 읽을 수 없거나, 변경되었습니다. 새 복사본을 저장하세요."
        }
        "Current model" => "현재 모델",
        "Mail purpose · email text only; it does not change the ZIP" => {
            "메일 용도 · 메일 본문에만 기록되며 ZIP 내용은 바뀌지 않습니다"
        }
        "Skills instructions" => "스킬 지침",
        "Some options were unsupported." => "일부 옵션은 지원되지 않습니다.",
        "Tab also picks tool headers · Enter/Space toggle the focused tool" => {
            "Tab으로도 도구 제목 선택 · Enter/스페이스로 선택한 도구 전환"
        }
        "This session is closed and cannot be resumed. Read its stored history with dimcode export {id} using the same --home." => {
            "이 세션은 닫혀 있어 이어갈 수 없습니다. 같은 --home으로 dimcode export {id}를 실행하면 저장된 기록을 읽을 수 있습니다."
        }
        "Turn Redact off to attach recent user/assistant text to ZIP; it may contain sensitive data." => {
            "가리기를 끄면 최근 사용자와 어시스턴트 본문이 ZIP에 첨부됩니다. 민감한 정보가 포함될 수 있습니다."
        }
        "Updating report plan…" => "보고서 계획을 업데이트하는 중…",
        "Usage: /report" => "사용법: /report",
        "Waiting for result…" => "결과를 기다리는 중…",
        "ZIP contents: report.md, diagnostics.json" => "ZIP 내용: report.md, diagnostics.json",
        "agent result" => "에이전트 결과",
        "built-in" => "내장",
        "custom" => "사용자 지정",
        "create a local report for this session" => "이 세션의 로컬 보고서 생성",
        "skills replaces the marker and call shape; the skill tool and list stay · r reset" => {
            "skills는 표시와 호출 형식을 바꿉니다. 스킬 도구와 목록은 그대로 · r 초기화"
        }
        "… {count} unchanged lines" => "… 변경되지 않은 {count}줄",
        "↑↓ move · Enter edit · r reset · Esc close" => {
            "↑↓ 이동 · Enter 편집 · r 초기화 · Esc 닫기"
        }
        "↑↓ move · Enter select · ←→/Space change · r reset · Esc close" => {
            "↑↓ 이동 · Enter 선택 · ←→/스페이스 변경 · r 초기화 · Esc 닫기"
        }
        "↑↓/Tab move · Enter select · Esc close" => "↑↓/Tab 이동 · Enter 선택 · Esc 닫기",
        "Permission mode" => "권한 모드",
        "Related settings" => "관련 설정",
        "open" => "열기",
        "User-wide command rules. Allow skips asks, never denials." => {
            "사용자 전체 명령 규칙. 허용은 확인을 건너뛰지만 거부를 넘지 않습니다."
        }
        "keep mode" => "모드 유지",
        "use mode" => "모드 사용",
        "Current session; remembered for new sessions. {consequence}" => {
            "현재 세션만. 새 세션을 위해 기억됩니다. {consequence}"
        }
        "↑↓/Tab move · Enter {action} · Esc close" => {
            "↑↓/Tab 이동 · Enter {action} · Esc 닫기"
        }
        "Writes and commands denied; external reads may ask." => {
            "쓰기와 명령은 거부됩니다. 외부 읽기는 확인을 요청할 수 있습니다."
        }
        "Files and commands run without prompts. Explicit denies remain." => {
            "파일 작업과 명령을 확인 없이 실행합니다. 명시적 거부는 유지됩니다."
        }
        "↑↓ move · Enter select · Esc close" => "↑↓ 이동 · Enter 선택 · Esc 닫기",
        "Sandbox is unavailable on this host: {reason}" => {
            "이 호스트에서는 샌드박스를 사용할 수 없습니다: {reason}"
        }
        "Off" => "끔",
        "selected" => "선택됨",
        "Save" => "저장",
        "Reset to defaults" => "기본값으로 초기화",
        "Reload" => "다시 로드",
        "Discard edits and read the current settings" => "편집을 버리고 현재 설정 읽기",
        "Yes (y)" => "예 (y)",
        "Cancel (n)" => "취소 (n)",
        "y confirm · Enter/Esc cancel" => "y 확인 · Enter/Esc 취소",
        "On" => "켬",
        "Sandbox" => "샌드박스",
        "Network access" => "네트워크 액세스",
        "switch" => "전환",
        "Sandbox off" => "샌드박스 꺼짐",
        "No network" => "네트워크 없음",
        "Not used in Full access" => "전체 액세스에서는 적용되지 않음",
        "Not used while the sandbox is off" => "샌드박스가 꺼져 있으면 적용되지 않음",
        "Command sandbox" => "명령 샌드박스",
        "Command sandbox · all sessions on this computer" => {
            "명령 샌드박스 · 이 컴퓨터의 모든 세션"
        }
        "Command sandbox · all sessions on {computer}" => "명령 샌드박스 · {computer}의 모든 세션",
        "Confines commands in Workspace write and Auto review. Applies to new commands." => {
            "작업 공간 쓰기와 자동 검토에서 명령을 제한합니다. 새 명령에 적용됩니다."
        }
        "Network access for sandboxed commands. Applies to new commands." => {
            "샌드박스 안 명령의 네트워크 액세스입니다. 새 명령에 적용됩니다."
        }
        "The connected server is too old for Auto review. Update Dim there to use it." => {
            "연결된 서버가 오래되어 자동 검토를 지원하지 않습니다. 해당 컴퓨터의 Dim을 업데이트하세요."
        }
        "Now: this server keeps commands inside its workspace in every mode." => {
            "현재: 이 서버는 모든 모드에서 명령을 작업 공간 안으로 제한합니다."
        }
        "Confines commands in every mode on this server. Applies to new commands." => {
            "이 서버에서는 모든 모드에서 명령을 제한합니다. 새 명령에 적용됩니다."
        }
        "Now: commands run without a sandbox, unless this server confines them to a workspace." => {
            "현재: 이 서버가 작업 공간으로 제한하지 않는 한 명령이 샌드박스 없이 실행됩니다."
        }
        "Now: commands run without a sandbox." => "현재: 명령이 샌드박스 없이 실행됩니다.",
        "Now: commands run without a sandbox; only file tools stay in the workspace." => {
            "현재: 명령이 샌드박스 없이 실행되며 파일 도구만 작업 공간으로 제한됩니다."
        }
        "Now: commands write only the workspace and granted paths, cannot read credentials, and can use the network." => {
            "현재: 명령은 작업 공간과 허용된 경로에만 쓸 수 있고, 자격 증명은 읽을 수 없으며, 네트워크를 사용할 수 있습니다."
        }
        "Now: commands write only the workspace and granted paths, cannot read credentials, and have no network." => {
            "현재: 명령은 작업 공간과 허용된 경로에만 쓸 수 있고, 자격 증명을 읽을 수 없으며, 네트워크도 사용할 수 없습니다."
        }
        "Workspace and granted paths writable; other risks usually ask." => {
            "작업 공간 및 허용된 경로 쓰기 가능. 기타 위험은 보통 확인을 요청합니다."
        }
        "No sandbox" => "샌드박스 없음",
        "Commands refused" => "명령 거부됨",
        "Write-only sandbox" => "쓰기 전용 샌드박스",
        "On (write-only)" => "켜짐 (쓰기 전용)",
        "On (cannot turn off)" => "켜짐 (끌 수 없음)",
        "Off (refuses commands)" => "꺼짐 (명령 거부)",
        "keep on" => "켜짐 유지",
        "Now: new commands are refused because this server requires strict isolation that this write-only sandbox does not support." => {
            "현재: 이 서버는 엄격한 격리를 요구하지만 쓰기 전용 샌드박스가 이를 지원하지 않아 새 명령이 거부됩니다."
        }
        "Now: commands write only the workspace and granted paths and can use the network, but credential reads are not blocked on this host." => {
            "현재: 명령은 작업 공간과 허용된 경로에만 쓸 수 있고 네트워크를 사용할 수 있지만, 이 호스트에서는 자격 증명 읽기가 차단되지 않습니다."
        }
        "Now: new commands are refused because this write-only sandbox cannot disable network access." => {
            "현재: 이 쓰기 전용 샌드박스는 네트워크 액세스를 비활성화할 수 없어 새 명령이 거부됩니다."
        }
        "Write-only confinement in Workspace write and Auto review (credential reads are not blocked). Applies to new commands." => {
            "작업 공간 쓰기 및 자동 검토에서 쓰기 전용 제한을 적용합니다(자격 증명 읽기는 차단되지 않음). 새 명령에 적용됩니다."
        }
        "This write-only sandbox cannot disable network access; turning it off refuses commands. Turn it on to run commands." => {
            "이 쓰기 전용 샌드박스는 네트워크 액세스를 끌 수 없으며 끄면 명령이 거부됩니다. 명령을 실행하려면 켜세요."
        }
        "This write-only sandbox cannot disable network access; disabling it would refuse commands." => {
            "이 쓰기 전용 샌드박스는 네트워크 액세스를 비활성화할 수 없으며 비활성화하면 명령이 거부됩니다."
        }
        "Read only" => "읽기 전용",
        "Workspace write" => "작업 공간 쓰기",
        "Auto review" => "자동 검토",
        "Auto-review model" => "자동 검토 모델",
        "Choose the model used for Auto review." => "자동 검토에 사용할 모델을 선택합니다.",
        "Safe asks are auto-reviewed; risky actions escalate to you with a summary." => {
            "안전한 요청은 자동 검토되며 위험한 작업은 요약과 함께 확인을 요청합니다."
        }
        "Loading auto-review settings…" => "자동 검토 설정을 불러오는 중…",
        "Follow session model" => "세션 모델 따르기",
        "Fast approval" => "빠른 승인",
        "Optional decision model for faster approval checks." => {
            "승인 판단 속도를 높이기 위한 선택적 결정 모델입니다."
        }
        "Auto-review model falls back to manual approval on error or timeout." => {
            "오류나 시간 초과 시 수동 승인으로 전환됩니다."
        }
        "auto-approved" => "자동 승인됨",
        "auto-denied" => "자동 거부됨",
        "Agent" => "에이전트",
        "agent" => "에이전트",
        "command" => "명령",
        "ended" => "종료됨",
        "Signed in" => "로그인됨",
        "Retry" => "재시도",
        "Provider changed; review the retained draft and press Apply again" => {
            "프로바이더가 변경되었습니다. 보관된 초안을 확인하고 다시 적용을 누르세요"
        }
        "y allow · a always · n reject · ←→/Tab move · Enter confirm" => {
            "y 허용 · a 항상 · n 거부 · ←→/Tab 이동 · Enter 확인"
        }
        "1 subagent" => "하위 에이전트 1개",
        "{count} subagents" => "하위 에이전트 {count}개",
        "1 loop" => "루프 1개",
        "{count} loops" => "루프 {count}개",
        "Loops unavailable" => "루프 상태를 확인할 수 없음",
        "{field}: {error} Your text is kept in {path}" => {
            "{field}: {error} 입력한 텍스트는 {path}에 보관됩니다"
        }
        "{field}: {error}" => "{field}: {error}",
        "Prompts: {error}" => "프롬프트: {error}",
        "Tools" => "도구",
        "Tool mode" => "도구 모드",
        "Normal" => "일반",
        "Code Mode" => "코드 모드",
        "Shell" => "셸",
        "Paused" => "일시 중지됨",
        "Pausing" => "일시 중지 중",
        "Resuming" => "재개 중",
        "Activities" => "활동",
        "Only the first page of activities is shown" => "활동의 첫 페이지만 표시됩니다",
        "Final result" => "최종 결과",
        "The preview is cut; the run archive holds the whole result" => {
            "미리보기가 잘렸습니다. 실행 아카이브에 전체 결과가 있습니다"
        }
        "No result yet" => "아직 결과 없음",
        "p pause · r resume · x stop workflow · Esc back" => {
            "p 일시 중지 · r 재개 · x 워크플로 중지 · Esc 뒤로"
        }
        "p pause · r resume · x stop workflow · Esc close" => {
            "p 일시 중지 · r 재개 · x 워크플로 중지 · Esc 닫기"
        }
        "manage execution environments" => "실행 환경 관리",
        "Environments" => "실행 환경",
        "Enter default/attach · Ctrl+X detach · Ctrl+R refresh · Esc close" => {
            "Enter 기본값/연결 · Ctrl+X 분리 · Ctrl+R 새로고침 · Esc 닫기"
        }
        "Loading environments…" => "실행 환경 불러오는 중…",
        "No environments available" => "사용 가능한 실행 환경이 없습니다",
        "No matching environments" => "일치하는 실행 환경이 없습니다",
        "New E2B sandbox" => "새 E2B 샌드박스",
        "Session environments" => "세션 환경",
        "Available environments" => "추가 가능한 환경",
        _ => return None,
    })
}
