pub fn lookup(english: &str) -> Option<&'static str> {
    Some(match english {
        "Done" => "Concluir",
        "Account sharing changed." => "A partilha da conta mudou.",
        "Dim account remote access" => "Acesso remoto pela conta Dim",
        "Add device" => "Adicionar dispositivo",
        "Authorized devices" => "Dispositivos autorizados",
        "Allow connections" => "Permitir ligações",
        "Revoke all local pairings" => "Revogar todos os emparelhamentos locais",
        "Disconnect LAN and Tailscale terminals and require pairing again?" => {
            "Desligar os terminais LAN e Tailscale e exigir novo emparelhamento?"
        }
        "Account sharing is unavailable in this build." => {
            "O acesso pela conta está indisponível nesta versão."
        }
        "Authorize and enable" => "Autorizar e ativar",
        "Enable a connection method first." => "Ative primeiro um método de ligação.",
        "No authorized devices" => "Sem dispositivos autorizados",
        "Lists Dim-account authorizations only; LAN and Tailscale pairings stay under their own method." => {
            "Lista apenas autorizações da conta Dim; os emparelhamentos LAN e Tailscale ficam no próprio método."
        }
        "Revoke access" => "Revogar acesso",
        "Device authorization" => "Autorização do dispositivo",
        "Revoke access?" => "Revogar acesso?",
        "Paired computers" => "Computadores emparelhados",
        "Paired computer" => "Computador emparelhado",
        "Pre-upgrade pairings (shared credential)" => {
            "Emparelhamentos anteriores à atualização (credencial partilhada)"
        }
        "Online" => "Online",
        "Offline" => "Offline",
        "Removing" => "A remover",
        "Never" => "Nunca",
        "LAN / Tailscale" => "LAN / Tailscale",
        "Lists computers paired via LAN or Tailscale." => {
            "Lista computadores emparelhados por LAN ou Tailscale."
        }
        "No paired computers" => "Sem computadores emparelhados",
        "Method: {method}" => "Método: {method}",
        "Status: {status}" => "Estado: {status}",
        "Paired: {time}" => "Emparelhado: {time}",
        "Last connected: {time}" => "Última ligação: {time}",
        "Remove computer" => "Remover computador",
        "Remove computer?" => "Remover computador?",
        "Disconnects this computer and requires pairing again. Other paired computers stay connected." => {
            "Desliga este computador e exige novo emparelhamento. Outros computadores emparelhados permanecem ligados."
        }
        "Show QR code" => "Mostrar código QR",
        "Account invitation" => "Convite da conta",
        "Generate a new code" => "Gerar novo código",
        "Device authorized" => "Dispositivo autorizado",
        "Enlarge the terminal to show the QR code." => {
            "Amplie o terminal para mostrar o código QR."
        }
        "Space toggle · Enter open · Esc back" => "Espaço alternar · Enter abrir · Esc voltar",
        "↑↓ move · Enter select · Esc back" => "↑↓ mover · Enter selecionar · Esc voltar",
        "Sharing helper stopped." => "O processo de partilha parou.",
        "Your Dim plan has expired; Dim-hosted models are unavailable" => {
            "O seu plano Dim expirou. Os modelos alojados pela Dim não estão disponíveis."
        }
        "Renew your Dim plan: {url}" => "Renove o seu plano Dim: {url}",
        "Computers" => "Computadores",
        "Reconnect {name}" => "Voltar a ligar a {name}",
        "Resume this view" => "Retomar esta vista",
        "Current" => "Atual",
        "Ctrl+X forget pairing" => "Ctrl+X esquecer emparelhamento",
        "Forget the saved pairing for {name}?" => "Esquecer o emparelhamento guardado com {name}?",
        "Remembered" => "Guardado",
        "Pairing required" => "Emparelhamento necessário",
        "New pairing code" => "Novo código de emparelhamento",
        "Pairing code" => "Código de emparelhamento",
        "Revoke all pairings" => "Revogar todos os emparelhamentos",
        "Disconnect all shared terminals and require pairing again?" => {
            "Desligar todos os terminais partilhados e exigir novo emparelhamento?"
        }
        "Valid for five minutes and one computer." => {
            "Válido durante cinco minutos para um computador."
        }
        "Pairing code expired." => "O código de emparelhamento expirou.",
        "Enter the pairing code shown on the other computer" => {
            "Introduza o código de emparelhamento apresentado no outro computador"
        }
        "Pairing code is invalid or expired. Generate a new code on the other computer." => {
            "O código é inválido ou expirou. Gere um novo código no outro computador."
        }
        "Pairing was reset. Generate a new code on the other computer." => {
            "O emparelhamento foi reposto. Gere um novo código no outro computador."
        }
        "Add by address…" => "Adicionar por endereço…",
        "Connection method" => "Método de ligação",
        "Backend" => "Backend",
        "Allowed node or tag" => "Nó ou etiqueta permitidos",
        "Backend (system or node hostname)" => "Backend (system ou nome do nó)",
        "Pairing" => "Emparelhamento",
        "Terminal" => "Terminal",
        "Ready" => "Disponível",
        "Starting…" => "A iniciar…",
        "Tailscale is not running" => "O Tailscale não está em execução",
        "Sign in to Tailscale" => "Inicie sessão no Tailscale",
        "Tailscale node key expired" => "A chave do nó Tailscale expirou",
        "Choose an allowed node or tag" => "Escolha um nó ou uma etiqueta permitidos",
        "LAN or Tailscale" => "LAN ou Tailscale",
        "Connecting…" => "A ligar…",
        "New session…" => "Nova sessão…",
        "Choose a directory" => "Escolher um diretório",
        "Drives" => "Unidades",
        "Parent" => "Diretório superior",
        "PROJECTS" => "PROJETOS",
        "RECENT SESSIONS" => "SESSÕES RECENTES",
        "1 session · {time}" => "1 sessão · {time}",
        "{count} sessions · {time}" => "{count} sessões · {time}",
        "New session in this project" => "Nova sessão neste projeto",
        "Enter open · N new session · Esc back" => "Enter abrir · N nova sessão · Esc voltar",
        "Enter open · Esc back" => "Enter abrir · Esc voltar",
        "Enter open · Ctrl+S start here · Esc back" => {
            "Enter abrir · Ctrl+S iniciar aqui · Esc voltar"
        }
        "Set TS_AUTHKEY for embedded node" => "Defina TS_AUTHKEY para o nó integrado",
        "No other computers found." => "Não foram encontrados outros computadores.",
        "Other computer: enable sharing (dimcode share enable). LAN discovery uses mDNS on the same network. For Tailscale, run dimcode share method tailscale on, dimcode share tailscale allow <node|tag>, and tag the host with tag:dim-share." => {
            "Outro computador: ative a partilha (dimcode share enable). A descoberta na LAN usa mDNS na mesma rede. Para Tailscale, execute dimcode share method tailscale on, dimcode share tailscale allow <node|tag> e atribua a etiqueta tag:dim-share ao anfitrião."
        }
        "This computer: start Tailscale (tailscaled) to discover or reach Tailscale computers." => {
            "Este computador: inicie o Tailscale (tailscaled) para descobrir ou aceder a computadores Tailscale."
        }
        "This computer: sign in to Tailscale (tailscale up) to discover or reach Tailscale computers." => {
            "Este computador: inicie sessão no Tailscale (tailscale up) para descobrir ou aceder a computadores Tailscale."
        }
        "This computer: renew the expired Tailscale node key (tailscale up)." => {
            "Este computador: renove a chave expirada do nó Tailscale (tailscale up)."
        }
        "This computer: set TS_AUTHKEY to enroll the embedded Tailscale node, or switch backend to system." => {
            "Este computador: defina TS_AUTHKEY para registar o nó Tailscale integrado ou mude o backend para system."
        }
        "This computer: Tailscale is ready; peers need tag:dim-share in ACLs for discovery, or use Add by address…." => {
            "Este computador: o Tailscale está pronto; os pares precisam de tag:dim-share nas ACL para descoberta, ou use Adicionar por endereço…."
        }
        "This computer: Tailscale is not running. Start Tailscale (tailscaled) or configure an embedded backend with dimcode share tailscale backend <hostname>." => {
            "Este computador: o Tailscale não está em execução. Inicie o Tailscale (tailscaled) ou configure um backend integrado com dimcode share tailscale backend <hostname>."
        }
        "This computer: Tailscale is not signed in. Run tailscale up, or set TS_AUTHKEY for an embedded node." => {
            "Este computador: não tem sessão iniciada no Tailscale. Execute tailscale up ou defina TS_AUTHKEY para um nó integrado."
        }
        "This computer: Tailscale node key expired. Run tailscale up to renew it." => {
            "Este computador: a chave do nó Tailscale expirou. Execute tailscale up para a renovar."
        }
        "This computer: enter the other computer's MagicDNS name instead of a raw Tailscale IPv6 address." => {
            "Este computador: introduza o nome MagicDNS do outro computador em vez de um endereço IPv6 Tailscale direto."
        }
        "This computer: enter a Tailscale MagicDNS name or IPv4 address (for example, host.tailnet.ts.net or 100.x.y.z)." => {
            "Este computador: introduza um nome MagicDNS ou endereço IPv4 Tailscale (por exemplo, host.tailnet.ts.net ou 100.x.y.z)."
        }
        "This computer: embedded Tailscale node needs TS_AUTHKEY to sign in." => {
            "Este computador: o nó Tailscale integrado precisa de TS_AUTHKEY para iniciar sessão."
        }
        "Other computer: Tailscale sharing is off. Run dimcode share enable and dimcode share method tailscale on." => {
            "Outro computador: a partilha por Tailscale está desativada. Execute dimcode share enable e dimcode share method tailscale on."
        }
        "Other computer: allow this computer with dimcode share tailscale allow <this node or tag>." => {
            "Outro computador: autorize este computador com dimcode share tailscale allow <este nó ou etiqueta>."
        }
        "Other computer: Tailscale host not found. Check its MagicDNS name or IPv4 address and ensure both computers are on the same tailnet." => {
            "Outro computador: anfitrião Tailscale não encontrado. Verifique o nome MagicDNS ou endereço IPv4 e confirme que ambos os computadores estão na mesma tailnet."
        }
        "Other computer: could not connect over Tailscale. On the other computer, run dimcode share enable, dimcode share method tailscale on, and dimcode share tailscale allow <this node or tag>." => {
            "Outro computador: não foi possível ligar por Tailscale. No outro computador, execute dimcode share enable, dimcode share method tailscale on e dimcode share tailscale allow <este nó ou etiqueta>."
        }
        "Other computer: incompatible Dim sharing version. Update dimcode on both computers." => {
            "Outro computador: versão de partilha Dim incompatível. Atualize o dimcode em ambos os computadores."
        }
        "Other computer: saved computer identity changed. Press Ctrl+X on the computer to forget its pairing, then pair again." => {
            "Outro computador: a identidade guardada do computador mudou. Prima Ctrl+X no computador para esquecer o emparelhamento e volte a emparelhar."
        }
        "Live now" => "Ativas agora",
        "Live now ({count})" => "Ativas agora ({count})",
        "Loading live sessions..." => "A carregar sessões ativas...",
        "No sessions are running on this computer." => {
            "Não existem sessões em execução neste computador."
        }
        "No sessions are running on {name}." => "Não existem sessões em execução em {name}.",
        "Live sessions are not available on this server version." => {
            "As sessões ativas não estão disponíveis nesta versão do servidor."
        }
        "Enter attach · Ctrl+R refresh · Esc back" => {
            "Enter ligar · Ctrl+R atualizar · Esc voltar"
        }
        "attached" => "ligada",
        "(current)" => "(atual)",
        "Enter a path…" => "Introduzir um caminho…",
        "Computer address" => "Endereço do computador",
        "Directory path" => "Caminho do diretório",
        "Remember on this computer" => "Memorizar neste computador",
        "Enter confirm · Esc back" => "Enter confirmar · Esc voltar",
        "choose a computer and session" => "escolher um computador e uma sessão",
        "Finding computers…" => "A procurar computadores…",
        "No computers" => "Nenhum computador",
        "This computer" => "Este computador",
        "Remote access" => "Acesso remoto",
        "Allow connections to this computer" => "Permitir ligações a este computador",
        "Computer name" => "Nome do computador",
        "Addresses" => "Endereços",
        "y confirm · Esc cancel" => "y confirmar · Esc cancelar",
        "Enter save · Esc cancel" => "Enter guardar · Esc cancelar",
        "Loading…" => "A carregar…",
        "Beginning of conversation" => "Início da conversa",
        "Tab / Enter complete" => "Tab / Enter completar",
        "Queue" => "Fila",
        "Export session" => "Exportar sessão",
        "Enter steer · x delete held · Esc close" => {
            "Enter orientar · x eliminar mensagem retida · Esc fechar"
        }
        "No queued messages." => "Não há mensagens em fila.",
        "Held · awaiting application" => "Retida · a aguardar aplicação",
        "Held" => "Retida",
        "Unread" => "Não lida",
        "Enter export · Esc cancel" => "Enter exportar · Esc cancelar",
        "Messages with attachments stay queued; use /queue to steer or delete them" => {
            "As mensagens com anexos permanecem em fila; use /queue para orientar ou eliminá-las"
        }
        "/queue · Shift+← edit last · empty: {key} steer · Ctrl+Enter send now" => {
            "/queue · Shift+← editar a última · rascunho vazio: {key} para orientar · Ctrl+Enter envia já"
        }
        "+{count} more · {hint}" => "+{count} mais · {hint}",
        "steer or delete queued messages" => "orientar com mensagens em fila ou eliminá-las",
        "export this conversation" => "exportar esta conversa",
        "copy the last assistant message as Markdown" => {
            "copiar a última mensagem do assistente em Markdown"
        }
        "No assistant message to copy." => "Não há mensagens do assistente para copiar.",
        "Copied the last assistant message as Markdown." => {
            "A última mensagem do assistente foi copiada em Markdown."
        }
        "Copy request sent to terminal." => "Pedido de cópia enviado ao terminal.",
        "Could not copy: clipboard unavailable." => {
            "Não foi possível copiar: a área de transferência está indisponível."
        }
        "Usage: /copy" => "Utilização: /copy",
        "The centre moved before /copy ran; nothing was copied" => {
            "A vista mudou antes de executar /copy. Nada foi copiado."
        }
        "That message has already left the queue." => "Essa mensagem já saiu da fila.",
        "Exported {format}: {path}" => "Exportado em {format}: {path}",
        "Enter output / interrupt member · x stop command · Esc close" => {
            "Enter saída/interromper membro · x parar comando · Esc fechar"
        }
        "Enter output / interrupt member · x stop command · Ctrl+X stop all · Esc close" => {
            "Enter saída/interromper membro · x parar comando · Ctrl+X parar tudo · Esc fechar"
        }
        "Loading branch history... Stop-all unavailable" => {
            "A carregar histórico do ramo… Parar tudo indisponível"
        }
        "Branch history failed; reopen to retry" => {
            "Falha no histórico do ramo; reabra para repetir"
        }
        "Branch history is incomplete; stop-all unavailable" => {
            "Histórico do ramo incompleto; parar tudo indisponível"
        }
        "Running" => "Em execução",
        "Lines" => "Linhas",
        "Enter show · p continue from here · x end it · Esc close" => {
            "Enter ver · p continuar daqui · x terminar · Esc fechar"
        }
        "Main line" => "linha principal",
        "Start" => "início",
        "the default branch and the lines it continues from stay open; continue on another line first" => {
            "O ramo predefinido e as linhas de onde continua permanecem abertos; continue primeiro noutra linha"
        }
        "The old default branch stays open and keeps the lines it opened. The root keeps its own right to open a line in either direction." => {
            "O ramo predefinido anterior permanece aberto e mantém as linhas que abriu. A raiz mantém o seu próprio direito de abrir uma linha em qualquer direção."
        }
        "The old default branch stays open and keeps the lines it opened. The two lines swap the right to open a line." => {
            "O ramo predefinido anterior permanece aberto e mantém as linhas que abriu. As duas linhas trocam o direito de abrir uma."
        }
        "This session has no lines." => "Esta sessão não tem linhas.",
        "No matching lines." => "Nenhuma linha correspondente.",
        "the session itself" => "a própria sessão",
        "working" => "a trabalhar",
        "ended itself" => "terminou-se",
        "ended by an operation" => "terminada por uma operação",
        "ended with {id}" => "terminada com {id}",
        "creation failed" => "criação falhada",
        "shown" => "apresentada",
        "line" => "linha",
        "line {id}" => "linha {id}",
        "jump to a message of the shown line" => "ir para uma mensagem da linha mostrada",
        "Timeline" => "Cronologia",
        "Enter actions · Esc close" => "Enter ações · Esc fechar",
        "Timeline actions" => "Ações da cronologia",
        "↑↓ select · Enter confirm · Esc cancel" => {
            "↑↓ selecionar · Enter confirmar · Esc cancelar"
        }
        "Jump to message" => "Ir para a mensagem",
        "Edit as a new draft" => "Editar como novo rascunho",
        "Quote message" => "Citar mensagem",
        "Create branch from here" => "Criar ramo a partir daqui",
        "Before this message" => "Antes desta mensagem",
        "Fork session" => "Fazer fork da sessão",
        "1. Create fork" => "1. Criar fork",
        "2. Cancel" => "2. Cancelar",
        "Creates a new session; the current session stays unchanged." => {
            "Cria uma sessão; a sessão atual permanece inalterada."
        }
        "No messages yet." => "Ainda não há mensagens.",
        "Already on screen above; /tui jumps to it" => "Já está acima; /tui vai diretamente",
        "{count} earlier messages · Enter or click to load" => {
            "{count} mensagens anteriores · Enter ou clique para carregar"
        }
        "follow, talk to and end this session's lines" => {
            "seguir, falar e terminar as linhas desta sessão"
        }
        "End line {id}?" => "Terminar a linha {id}?",
        "y end it" => "y terminar",
        "n cancel" => "n cancelar",
        "main is the session itself; a line ends, main does not" => {
            "main é a própria sessão; uma linha termina, main não"
        }
        "Line has ended:" => "A linha terminou:",
        "Esc close" => "Esc fechar",
        "/{name} needs {argument}" => "/{name} precisa de {argument}",
        "/{name} takes text only; remove {label} to send" => {
            "/{name} aceita só texto; remova {label} para enviar"
        }
        "e edit · b branch · f fork" => "e editar · b ramo · f fork",
        "[Copy]" => "[Copiar]",
        "[Copy with attachments]" => "[Copiar com anexos]",
        "e edit" => "e editar",
        "Fork the session before “{message}”?" => "Fazer fork da sessão antes de “{message}”?",
        "Fork the session after the last turn?" => "Fazer fork da sessão após o último turno?",
        "⑂ new line from {id} · Esc cancel" => "⑂ nova linha a partir de {id} · Esc cancelar",
        "⑂ new line from {id}" => "⑂ nova linha a partir de {id}",
        "Title (optional)" => "Título (opcional)",
        "Task" => "Tarefa",
        "Tab switch field · Enter open · Esc cancel" => {
            "Tab mudar campo · Enter abrir · Esc cancelar"
        }
        "Line title must be a single line" => "O título da linha deve ter apenas uma linha",
        "Line title must be at most {limit} characters" => {
            "O título da linha deve ter no máximo {limit} caracteres"
        }
        "A fork copies main; b opens a line here" => "Um fork copia main; b abre uma linha aqui",
        "A line opens from text; images and files were not included" => {
            "Uma linha abre com texto; imagens e ficheiros não foram incluídos"
        }
        "No finished turn to cut at yet" => "Ainda não há turno terminado para cortar",
        "forked {id} · {count} messages" => "fork {id} · {count} mensagens",
        "after message {count}" => "após a mensagem {count}",
        "open a line from the end of the shown line" => {
            "abrir uma linha a partir do fim da linha mostrada"
        }
        "fork the session at its last finished turn" => {
            "fazer fork da sessão no último turno terminado"
        }
        "rename this session" => "renomear esta sessão",
        "Renamed to {title}" => "Renomeada para {title}",
        "The Session is now untitled." => "A sessão está agora sem título.",
        "The report preview expired. Prepare it again." => {
            "A pré-visualização do relatório expirou. Prepare novamente."
        }
        "This daemon does not support renaming Sessions" => {
            "Este daemon não suporta renomear sessões"
        }
        "Renaming failed" => "Falha ao renomear",
        "Delete \"{name}\"?" => "Eliminar \"{name}\"?",
        "Deleted {name}." => "{name} eliminada.",
        "Nothing was removed: no stored Session {name}." => {
            "Nada foi eliminado: nenhuma sessão guardada {name}."
        }
        "Delete failed" => "Falha ao eliminar",
        "This daemon does not support deleting Sessions" => {
            "Este daemon não suporta eliminar sessões"
        }
        "Starting" => "A iniciar",
        "Delegation result" => "Resultado da delegação",
        "Enter details · x stop selected · Ctrl+X stop all · Esc close" => {
            "Enter detalhes · x parar seleção · Ctrl+X parar tudo · Esc fechar"
        }
        "x interrupt member · Esc back" => "x interromper membro · Esc voltar",
        "read-only" => "só leitura",
        "Member Session" => "Sessão do membro",
        "Loading conversation..." => "A carregar conversa…",
        "No conversation yet" => "Ainda sem conversa",
        "Observing conversation" => "A observar conversa",
        "Conversation unavailable" => "Conversa indisponível",
        "Session closed" => "Sessão fechada",
        "Member conversation" => "Conversa do membro",
        "x stop command · Esc back" => "x parar comando · Esc voltar",
        "x stop command · Esc close" => "x parar comando · Esc fechar",
        "x stop workflow · Esc close" => "x parar workflow · Esc fechar",
        "Esc back" => "Esc voltar",
        "Tail preview - last 2,000 lines / 50 KiB" => {
            "Excerto final - últimas 2.000 linhas / 50 KiB"
        }
        "Loading output..." => "A carregar saída…",
        "No output yet" => "Ainda sem saída",
        "Live output unavailable" => "Saída em direto indisponível",
        "Live output unavailable in this profile" => "Saída em direto indisponível neste perfil",
        "Output read failed" => "Falha ao ler saída",
        "Completed" => "Concluído",
        "Failed" => "Falhou",
        "Cancelled" => "Cancelado",
        "workflow" => "workflow",
        "Stopping" => "A parar",
        "Stopped" => "Parado",
        "Interrupted" => "Interrompido",
        "last observed" => "última observação",
        "Loading Workflow runs... Stop-all unavailable" => {
            "A carregar execuções do Workflow… Parar tudo indisponível"
        }
        "Workflow: last observed; refresh failed, reopen to retry" => {
            "Workflow: última observação; falha ao atualizar, reabra para repetir"
        }
        "Workflow runs unavailable; reopen to retry" => {
            "Execuções do Workflow indisponíveis; reabra para repetir"
        }
        "The selected Workflow run is no longer available" => {
            "Execução do Workflow selecionada já não disponível"
        }
        "Workflow inventory is incomplete; stop-all unavailable" => {
            "Inventário do Workflow incompleto; parar tudo indisponível"
        }
        "Workflow stop unavailable" => "Impossível parar o Workflow",
        "Run no longer available; last observed record" => {
            "Execução já não disponível; último registo observado"
        }
        "x stop workflow · Esc back" => "x parar workflow · Esc voltar",
        "Run" => "Execução",
        "Source" => "Origem",
        "Stages" => "Etapas",
        "result" => "resultado",
        "Log" => "Registo",
        "Report" => "Relatório",
        "waiting" => "em espera",
        "launching" => "a iniciar",
        "completed" => "concluído",
        "failed" => "falhou",
        "stopped" => "parado",
        "skipped" => "ignorado",
        "lost" => "perdido",
        "none" => "nenhum",
        "pending" => "pendente",
        "delivered" => "entregue",
        "undeliverable" => "não entregue",
        "Agent is starting; no member Session to stop yet" => {
            "Agente a iniciar; ainda sem sessão de membro para parar"
        }
        "Provider members are controlled by the leader; no stop here" => {
            "Membros do fornecedor são controlados pelo líder; impossível parar aqui"
        }
        "Provider members have no conversation to open here" => {
            "Membros do fornecedor sem conversa para abrir aqui"
        }
        "That delegation is no longer in this transcript" => {
            "Essa delegação já não está nesta transcrição"
        }
        "Member model" => "Modelo do membro",
        "No model observed" => "Sem modelo observado",
        "Observing member..." => "A observar membro…",
        "{model} (observation unavailable)" => "{model} (observação indisponível)",
        "{model} (Session closed)" => "{model} (sessão fechada)",
        "{model} (last observed)" => "{model} (última observação)",
        "Agent: {name}" => "Agente: {name}",
        "Provider member: {name}" => "Membro do fornecedor: {name}",
        "Task: {task}" => "Tarefa: {task}",
        "Activity: {activity}" => "Atividade: {activity}",
        "Activity: not observed on this attachment" => "Atividade: não observada nesta ligação",
        "Result: {result}" => "Resultado: {result}",
        "Controlled by the leader" => "Controlado pelo líder",
        "› Open member conversation" => "› Abrir conversa do membro",
        "Not started" => "Não iniciado",
        "Reason: {reason}" => "Motivo: {reason}",
        "Copied to clipboard" => "Copiado",
        "Copy shortened for privacy." => "Cópia abreviada por privacidade.",
        "Opened link" => "Ligação aberta",
        "Link: {url}" => "Ligação: {url}",
        "Not available" => "Indisponível",
        "Compaction window" => "Janela de compactação",
        "Enter edit · r reset" => "Enter editar · r repor",
        "↑↓ move · Esc close" => "↑↓ mover · Esc fechar",
        "Compaction window: {error}" => "Janela de compactação: {error}",
        "Enter save the saved preference · Esc cancel" => {
            "Enter guardar a preferência guardada · Esc cancelar"
        }
        "set at startup" => "definido no arranque",
        "raised to the floor" => "elevado ao mínimo",
        "over capacity" => "acima da capacidade",
        "{effective} · saved {literal} ({reason})" => {
            "{effective} · guardado {literal} ({reason})"
        }
        "Compaction settings are not available" => {
            "As configurações de compactação não estão disponíveis"
        }
        "Compaction window {configured} raised to the shaping floor {tokens} for the current model" => {
            "Janela de compactação {configured} elevada ao piso de forma {tokens} para o modelo atual"
        }
        "files changed  {count}" => "ficheiros alterados  {count}",
        "active session" => "sessão ativa",
        "new-session draft" => "rascunho de nova sessão",
        "Tool approvals: {title} ({target})" => "Aprovações de ferramentas: {title} ({target})",
        "Reconnecting to App Server…" => "A voltar a ligar ao App Server…",
        "Reconnecting to App Server… draft kept" => {
            "A voltar a ligar ao App Server… rascunho mantido"
        }
        "Reconnected to App Server." => "Ligação restabelecida ao App Server.",
        "Reconnected to App Server; previous turn interrupted. Continue below." => {
            "Ligação restabelecida ao App Server; o turno anterior foi interrompido. Continue abaixo."
        }
        "Disconnected · draft kept" => "Desligado · rascunho mantido",
        "The App Server closed this interface: {reason}" => {
            "O App Server fechou esta interface: {reason}"
        }
        "Could not open this Session; draft kept. Exit and run: {command}" => {
            "Não é possível abrir esta sessão; rascunho mantido. Saia e execute: {command}"
        }
        "Could not open this Session; draft kept. Exit and resume this Session." => {
            "Não é possível abrir esta sessão; rascunho mantido. Saia e retome esta sessão."
        }
        "Could not open this Session; draft kept. Exit and start again." => {
            "Não é possível abrir esta sessão; rascunho mantido. Saia e recomece."
        }
        "Could not open this Session · draft kept" => {
            "Não é possível abrir esta sessão · rascunho mantido"
        }
        "Disconnected; draft kept. Exit and resume this Session." => {
            "Desligado; rascunho mantido. Saia e retome esta sessão."
        }
        "Cannot open this Session; draft kept." => {
            "Não é possível abrir esta sessão; rascunho mantido."
        }
        "Disconnected; draft kept. Exit and run: {command}" => {
            "Desligado; rascunho mantido. Saia e execute: {command}"
        }
        "Disconnected; command outcome unknown" => "Desligado; resultado do comando desconhecido",
        "Message queued" => "Mensagem em fila",
        "Run a shell command · Esc to exit" => "Executar comando shell · Esc sair",
        "! shell mode" => "! modo shell",
        "!! shell mode · not sent to the model" => "!! modo shell · não enviado ao modelo",
        "Leave shell mode to quote a message" => "Saia do modo shell para citar mensagem",
        "A shell command is already running" => "Já há um comando shell em execução",
        "Running… · Ctrl+C to interrupt · {seconds}s" => {
            "Em execução… · Ctrl+C interromper · {seconds}s"
        }
        "exit code {code}" => "código de saída {code}",
        "killed by {signal}" => "terminado por {signal}",
        "interrupted" => "interrompido",
        "done" => "concluído",
        "failed: {reason}" => "falhou: {reason}",
        "Shell output was not recorded: {reason}" => "Saída da shell não registada: {reason}",
        "Shell: {reason}" => "Shell: {reason}",
        "Reading clipboard…" => "A ler área de transferência…",
        "Reading image…" => "A ler imagem…",
        "Wait for the image insertion before sending" => {
            "Aguarde a inserção da imagem antes de enviar"
        }
        "The image could not be read" => "Não foi possível ler a imagem",
        "An image is still being inserted; paste again when it is in" => {
            "Uma imagem está a ser inserida; cole novamente quando terminar"
        }
        "The clipboard is still being inserted; paste again when it is in" => {
            "A área de transferência está a ser inserida; cole novamente quando terminar"
        }
        "Clipboard: {reason}" => "Área de transferência: {reason}",
        "Wait for clipboard insertion before sending" => "Aguarde a colagem antes de enviar",
        "A submission accepts at most 20 images" => "Máximo de 20 imagens por envio",
        "first frame" => "apenas o primeiro fotograma",
        "re-encoded" => "recodificada",
        "The current model does not accept images; remove {label} to send" => {
            "Modelo atual não aceita imagens; remova {label} para enviar"
        }
        "Files" => "Ficheiros",
        "Searching…" => "A pesquisar…",
        "type filter · enter select · esc back · closes at /" => {
            "escrever filtro · enter selecionar · esc voltar · fecha em /"
        }
        "↑↓ select · enter/tab insert · esc close" => {
            "↑↓ selecionar · enter/tab inserir · esc fechar"
        }
        "not sent to the model" => "não enviado ao modelo",
        "… {count} more lines" => "… mais {count} linhas",
        "… {count} earlier lines" => "… {count} linhas anteriores",
        "Interrupt requested; Ctrl+C again to exit" => {
            "Interrupção pedida; Ctrl+C de novo para sair"
        }
        "Press Ctrl+C again to exit" => "Prima Ctrl+C de novo para sair",
        "User interrupted the run." => "O utilizador interrompeu a execução.",
        "Could not save the language: {error}" => "Erro ao guardar idioma: {error}",
        "Language set to {locale}" => "Idioma definido: {locale}",
        "Language set to system default" => "Idioma definido: predefinição do sistema",
        "Connected {provider}" => "{provider} ligado",
        "Opened {url}" => "{url} aberto",
        "Tool details not saved: {error}" => "Detalhes das ferramentas não guardados: {error}",
        "Thinking details not saved: {error}" => "Detalhes de raciocínio não guardados: {error}",
        "/{name} needs a session — send a message first" => {
            "/{name} requer sessão — envie primeiro uma mensagem"
        }
        "Nothing is running" => "Nada em execução",
        "No queued message" => "Sem mensagens em fila",
        "Only in fullscreen (/tui)" => "Só em ecrã inteiro (/tui)",
        "new session" => "nova sessão",
        "resumed {id} · {count} messages" => "{id} retomada · {count} mensagens",
        "Earlier messages · {key}" => "Mensagens anteriores · {key}",
        "Clears terminal output from before Dim started" => {
            "Apaga a saída do terminal anterior ao início do Dim"
        }
        "Error: {message}" => "Erro: {message}",
        "working…  {elapsed}" => "a trabalhar…  {elapsed}",
        "thinking…  {elapsed}" => "a pensar…  {elapsed}",
        "Ask anything... · Ctrl+J newline" => "Pergunte o que quiser… · Ctrl+J nova linha",
        "Earlier history · {id} · {count} messages" => {
            "Histórico anterior · {id} · {count} mensagens"
        }
        "No active session" => "Sem sessão ativa",
        "answer required" => "resposta necessária",
        "permission required" => "permissão necessária",
        "shift+← edit last · ctrl+s steer now" => "shift+← editar a última · ctrl+s orientar já",
        "+{count} more · shift+← edit last · ctrl+s steer now" => {
            "+{count} mais · shift+← editar a última · ctrl+s orientar já"
        }
        "Queue ({count})" => "Fila ({count})",
        "Thinking…" => "A pensar…",
        "Thought" => "Pensou",
        "Thought for {duration}" => "Pensou durante {duration}",
        "Welcome to DIM {version}!" => "Bem-vindo ao DIM {version}!",
        "Type / for commands · Ctrl+P for the palette" => {
            "Escreva / para comandos · Ctrl+P paleta"
        }
        "Workspace" => "Espaço de trabalho",
        "Git branch" => "Ramo Git",
        "Bye!" => "Adeus!",
        "DIM Web is ready" => "DIM Web está pronto",
        "Opened in your browser" => "Aberto no navegador",
        "Open the sign-in link below" => "Abra a ligação de início de sessão abaixo",
        "Web" => "Web",
        "Sign-in link:" => "Ligação de início de sessão:",
        "Resume" => "Retomar",
        "Press Ctrl+C to stop the Web workspace." => {
            "Prima Ctrl+C para parar o espaço de trabalho Web."
        }
        "Feedback or ideas? Join us on Discord:" => {
            "Feedback ou ideias? Junte-se a nós no Discord:"
        }
        "To resume this session:" => "Para retomar esta sessão:",

        "start a new session" => "iniciar nova sessão",
        "show or set the reasoning effort" => "ver ou definir o esforço de raciocínio",
        "show or set the priority service tier (on|off)" => {
            "ver ou definir o nível de serviço prioritário (on|off)"
        }
        "list agents or switch this session's agent" => {
            "listar agentes ou mudar o agente desta sessão"
        }
        "list MCP servers, sign in or out (login|logout ID)" => {
            "listar servidores MCP, iniciar ou terminar sessão (login|logout ID)"
        }
        "resume a previous session" => "retomar uma sessão anterior",
        "turn the web interface on or off" => "ativar ou desativar a interface web",
        "show the context window usage" => "ver uso da janela de contexto",
        "interrupt the run" => "interromper a execução",
        "steer with the next queued message" => "orientar com a próxima mensagem em fila",
        "scroll to the top" => "ir para o topo",
        "scroll to the bottom" => "ir para o fundo",
        "pick an earlier message to edit or quote" => {
            "escolher mensagem anterior para editar ou citar"
        }
        "cycle tool details and compaction summaries" => {
            "alternar detalhes de ferramentas e resumos de compactação"
        }
        "switch between fullscreen and scrollback" => {
            "alternar entre ecrã inteiro e histórico do terminal"
        }
        "switch theme" => "mudar tema",
        "switch language" => "mudar idioma",
        "select a model" => "selecionar modelo",
        "connect a provider" => "ligar fornecedor",
        "sign in to DimAgent" => "iniciar sessão no DimAgent",
        "DimAgent account · usage · sign out" => "Conta DimAgent · uso · terminar sessão",
        "configure tool approvals" => "configurar aprovações de ferramentas",
        "choose ask or full access" => "escolher perguntar ou acesso total",
        "open settings" => "abrir definições",
        "exit" => "sair",

        "Default for new sessions in {folder}: {model}" => {
            "Modelo predefinido para novas sessões em {folder}: {model}"
        }
        "Default for new sessions: {model}" => "Modelo predefinido para novas sessões: {model}",
        "Enter select · Esc clear/close" => "Enter selecionar · Esc limpar/fechar",
        "esc close" => "esc fechar",
        "Suggestions" => "Sugestões",
        "Skills" => "Competências",
        "Skill loaded: {name}" => "Competência carregada: {name}",
        "Hook context · {count} line" => "Contexto do hook · {count} linha",
        "Hook context · {count} lines" => "Contexto do hook · {count} linhas",
        "Stop hook follow-up · {count} line" => "Seguimento do hook Stop · {count} linha",
        "Stop hook follow-up · {count} lines" => "Seguimento do hook Stop · {count} linhas",
        "Commands" => "Comandos",
        "Command Palette" => "Paleta de comandos",
        "No matches" => "Sem resultados",

        "[Text: {preview} ({count} chars)]" => "[Texto: {preview} ({count} carateres)]",
        "[... {count} lines]" => "[… {count} linhas]",
        "pasted text" => "texto colado",

        "on" => "ligado",
        "off" => "desligado",
        "Interface" => "Interface",
        "Theme" => "Tema",
        "Language" => "Idioma",
        "Startup UI form" => "Interface ao iniciar",
        "Default send mode" => "Modo de envio predefinido",
        "fullscreen" => "ecrã inteiro",
        "scrollback" => "histórico do terminal",
        "Tool details" => "Detalhes das ferramentas",
        "Thinking details" => "Detalhes de raciocínio",
        "expanded" => "expandido",
        "collapsed" => "recolhido",
        "Mouse" => "Rato",
        "Permissions" => "Permissões",
        "Tool approvals" => "Aprovações de ferramentas",
        "Execution" => "Execução",
        "Models" => "Modelos",
        "Settings" => "Definições",
        "↑↓ move · Enter select · ←→/Space change · Esc close" => {
            "↑↓ mover · Enter selecionar · ←→/Space alterar · Esc fechar"
        }

        "↑↓ preview · Enter save · Esc restore" => {
            "↑↓ pré-visualizar · Enter guardar · Esc repor"
        }
        "System default ({locale})" => "Predefinição do sistema ({locale})",

        "↑↓ preview · Enter apply · Esc cancel" => {
            "↑↓ pré-visualizar · Enter aplicar · Esc cancelar"
        }
        "System" => "Sistema",
        "Could not save the theme: {error}" => "Erro ao guardar tema: {error}",

        "Sessions" => "Sessões",
        "Recent sessions unavailable: {error}" => "Sessões recentes indisponíveis: {error}",
        "An attachment is still being prepared; wait or cancel it before switching computers." => {
            "Um anexo ainda está a ser preparado; aguarde ou cancele antes de mudar de computador."
        }
        "Two drafts are still here; clear one before opening the command palette." => {
            "Ainda há dois rascunhos; apague um antes de abrir a paleta de comandos."
        }
        "Sessions · This workspace" => "Sessões · Este espaço de trabalho",
        "Sessions · This repository" => "Sessões · Este repositório",
        "Sessions · All workspaces" => "Sessões · Todos os espaços de trabalho",
        "No saved sessions in this workspace. Ctrl+S shows more." => {
            "Sem sessões guardadas neste espaço de trabalho. Ctrl+S mostra mais."
        }
        "Enter open · Ctrl+X delete · Ctrl+S scope · Ctrl+R refresh · Esc close" => {
            "Enter abrir · Ctrl+X eliminar · Ctrl+S âmbito · Ctrl+R atualizar · Esc fechar"
        }
        "Loading sessions..." => "A carregar sessões…",
        "No saved sessions yet." => "Sem sessões guardadas.",
        "No matching sessions." => "Nenhuma sessão corresponde.",
        "now" => "agora",
        "{count}m ago" => "há {count} min",
        "{count}h ago" => "há {count} h",
        "{count}d ago" => "há {count} d",

        "Select a model" => "Selecionar modelo",
        "Loading models..." => "A carregar modelos…",
        "No models available. Connect a provider first." => {
            "Sem modelos disponíveis. Ligue primeiro um fornecedor."
        }
        "No matching models." => "Nenhum modelo corresponde.",
        "current" => "atual",
        "Edit models" => "Editar modelos",
        "{provider}: 1 model unavailable · dimcode models {id}" => {
            "{provider}: 1 modelo indisponível · dimcode models {id}"
        }
        "{provider}: {count} models unavailable · dimcode models {id}" => {
            "{provider}: {count} modelos indisponíveis · dimcode models {id}"
        }
        "{provider}: 1 model needs a window · dimcode models {id} --set-missing-limits" => {
            "{provider}: 1 modelo precisa de uma janela · dimcode models {id} --set-missing-limits"
        }
        "{provider}: {count} models need a window · dimcode models {id} --set-missing-limits" => {
            "{provider}: {count} modelos precisam de uma janela · dimcode models {id} --set-missing-limits"
        }
        "{provider}: no models · dimcode models {id} --refresh" => {
            "{provider}: sem modelos · dimcode models {id} --refresh"
        }
        "{provider}: no models · add a model with provider.models.create" => {
            "{provider}: sem modelos · adicione um modelo com provider.models.create"
        }
        "{provider}: {unavailable} unavailable and {disabled} disabled · dimcode models {id}" => {
            "{provider}: {unavailable} indisponíveis e {disabled} desativados · dimcode models {id}"
        }
        "{provider}: catalog unreadable · dimcode models {id}" => {
            "{provider}: catálogo ilegível · dimcode models {id}"
        }
        "A model whose limits are undeclared cannot be selected; declare them with dimcode models {id} --set-missing-limits --context-window N --max-output-tokens N." => {
            "Um modelo cujos limites não estão declarados não pode ser selecionado; declare-os com dimcode models {id} --set-missing-limits --context-window N --max-output-tokens N."
        }
        "Declare them with dimcode models {provider} --set-limits {model} --context-window N --max-output-tokens N." => {
            "Declare-os com dimcode models {provider} --set-limits {model} --context-window N --max-output-tokens N."
        }
        "No cached catalog. Sign in and run models PROVIDER --refresh." => {
            "Nenhum catálogo em cache. Inicie sessão e execute models PROVIDER --refresh."
        }
        "Saved model preferences cleared" => "Preferências de modelo guardadas apagadas",
        "{provider}: 1 model disabled · dimcode models {id}" => {
            "{provider}: 1 modelo desativado · dimcode models {id}"
        }
        "{provider}: {count} models disabled · dimcode models {id}" => {
            "{provider}: {count} modelos desativados · dimcode models {id}"
        }
        "No models. Run dimcode models {id} --refresh to list them." => {
            "Sem modelos. Execute dimcode models {id} --refresh para os listar."
        }
        "No models. The provider listed none." => "Sem modelos. O fornecedor não listou nenhum.",
        "Enter select · Esc back" => "Enter selecionar · Esc voltar",
        "Subagent models" => "Modelos de subagentes",
        "Subagent models: {policy}" => "Modelos de subagentes: {policy}",
        "Fixed subagent model" => "Modelo fixo de subagente",
        "Agent choice (default)" => "Escolha do agente (predefinição)",
        "Agent choice" => "Escolha do agente",
        "Inherit requesting branch" => "Herdar do ramo que pediu",
        "Fixed model" => "Modelo fixo",
        "Applies to new members, including named Agents." => {
            "Aplica-se a novos membros, incluindo agentes com nome."
        }
        "Existing members keep their models." => "Membros existentes mantêm os seus modelos.",
        "Conversation model" => "Modelo da conversa",
        "Selected: {model}" => "Selecionado: {model}",
        "Model management" => "Gestão de modelos",
        "Manage models" => "Gerir modelos",
        "1 provider" => "1 fornecedor",
        "{count} providers" => "{count} fornecedores",
        "ready" => "pronto",
        "no models" => "sem modelos",
        "catalog unreadable" => "catálogo ilegível",
        "{count} with missing limits" => "{count} sem limites",
        "{count} unavailable" => "{count} indisponíveis",
        "{count} disabled" => "{count} desativados",
        "{count} without models" => "{count} sem modelos",
        "{count} unreadable" => "{count} ilegíveis",
        "{unavailable} unavailable, {disabled} disabled" => {
            "{unavailable} indisponíveis, {disabled} desativados"
        }
        "Enter select + default · ←/→ effort · Tab section · Esc clear/close" => {
            "Enter selecionar + predefinido · ←/→ esforço · Tab secção · Esc limpar/fechar"
        }
        "Enter change · Tab section · Esc clear/close" => {
            "Enter alterar · Tab secção · Esc limpar/fechar"
        }
        "Enter manage · Tab section · Esc clear/close" => {
            "Enter gerir · Tab secção · Esc limpar/fechar"
        }
        "Enter manage · Esc back" => "Enter gerir · Esc voltar",
        "unknown" => "desconhecido",
        "Subagent model policy saved" => "Política de modelos de subagentes guardada",
        "Subagent model policy changed elsewhere; choose again to reread it" => {
            "Política de modelos de subagentes mudou noutro local; escolha de novo para reler"
        }
        "Subagent model policy: {error}" => "Política de modelos de subagentes: {error}",
        "drawing diagram… {count} lines" => "a desenhar diagrama… {count} linhas",
        "Task complete" => "Tarefa concluída",
        "Background task finished: {label}" => "Tarefa em segundo plano concluída: {label}",
        "Background task failed: {label}" => "Tarefa em segundo plano falhou: {label}",
        "Background task stopped: {label}" => "Tarefa em segundo plano interrompida: {label}",
        "Background tasks" => "Tarefas em segundo plano",
        "Nothing runs in the background." => "Nada está a ser executado em segundo plano.",
        "No matching tasks." => "Nenhuma tarefa corresponde.",
        "Permission needed: {tool}" => "Permissão necessária: {tool}",
        "Question waiting for your answer" => "Pergunta à espera de resposta",
        "Notify when agent needs you" => "Notificar quando o agente precisar de si",
        "Show ACP sessions" => "Mostrar sessões ACP",
        "Prompt suggestion" => "Sugestão de prompt",
        "Prompt suggestion: {error}" => "Sugestão de prompt: {error}",
        "Suggestions are paused in this session because offers went unused. Turn them off and on in /settings to resume." => {
            "As sugestões estão em pausa nesta sessão porque algumas propostas não foram utilizadas. Desative e volte a ativar em /settings para retomar."
        }
        "show the key bindings" => "ver atalhos de teclado",
        "check for a newer version" => "verificar se existe uma versão mais recente",
        "Application keys" => "Teclas da aplicação",
        "Enter submit when idle · Shift+Enter / Alt+Enter / Ctrl+J newline · ↑↓ history" => {
            "Enter envia sem execução ativa · Shift+Enter / Alt+Enter / Ctrl+J nova linha · ↑↓ histórico"
        }
        "Running with a draft: Enter {default} · Ctrl+S {alternate}" => {
            "Execução ativa com rascunho: Enter {default} · Ctrl+S {alternate}"
        }
        "Empty draft: {keys} steer first queued" => {
            "Rascunho vazio: {keys} envia a primeira da fila para a execução atual"
        }
        "Ctrl+P commands · Ctrl+O expand or collapse tools and thinking · Esc interrupt, queued messages return · Shift+← edit last queued" => {
            "Ctrl+P comandos · Ctrl+O expandir ou recolher ferramentas e pensamento · Esc interromper, as mensagens em fila voltam · Shift+← editar a última em fila"
        }
        "Reading file" => "A ler o ficheiro",
        "Searching" => "A pesquisar",
        "Editing file" => "A editar o ficheiro",
        "Running command" => "A executar o comando",
        "Running tool" => "A executar a ferramenta",
        "Ctrl+Enter interrupt and send now: the draft and every held message, as one message" => {
            "Ctrl+Enter interrompe e envia já: o rascunho e todas as mensagens retidas como uma só"
        }
        "Send now failed: {error}; the draft was kept" => {
            "Enviar já falhou: {error}; o rascunho foi mantido"
        }
        "Send now failed: {error}" => "Enviar já falhou: {error}",
        "Send now cancelled; the draft was kept" => "Enviar já cancelado; o rascunho foi mantido",
        "Send now is still stopping the run; the draft was kept" => {
            "O envio imediato ainda está a parar a execução; o rascunho foi mantido"
        }
        "Send now is stopping the run; paste again when the draft is sent" => {
            "O envio imediato está a parar a execução; cole novamente quando o rascunho for enviado"
        }
        "Send now is waiting for the insertion before sending" => {
            "O envio imediato espera a inserção antes de enviar"
        }
        "Ctrl+C clear, twice to exit · Ctrl+D exit on an empty draft" => {
            "Ctrl+C limpar, duas vezes para sair · Ctrl+D sair com rascunho vazio"
        }
        "Shift+Tab cycle permissions (composer focused)" => {
            "Shift+Tab alternar permissões (com foco na entrada)"
        }
        "Shift+Tab newer target while picked · Esc return to composer" => {
            "Com seleção, Shift+Tab para o alvo mais recente · Esc voltar à entrada"
        }
        "Permission unavailable" => "Permissão indisponível",
        "Fullscreen" => "Ecrã inteiro",
        "PageUp/PageDown scroll · Home/End top or bottom (empty draft) · Tab pick a message, e edit it, q quote it" => {
            "PageUp/PageDown deslocar · Home/End topo ou fundo (com rascunho vazio) · Tab escolher mensagem, e editar, q citar"
        }
        "wheel scroll · drag select and copy · click a link to open it, a tool group to expand it" => {
            "roda deslocar · arrastar selecionar e copiar · clicar ligação para abrir, grupo de ferramentas para expandir"
        }
        "mouse off (/settings): the terminal selects and copies" => {
            "rato desligado (/settings): o terminal seleciona e copia"
        }
        "Terminal-owned history" => "Histórico gerido pelo terminal",
        "scroll: {value}" => "deslocar: {value}",
        "search: {value}" => "pesquisar: {value}",
        "copy: {value}" => "copiar: {value}",
        "terminal search" => "pesquisa do terminal",
        "terminal scrollback" => "histórico do terminal",
        "terminal copy" => "cópia do terminal",
        "drag to select" => "arrastar para selecionar",
        "drag or {shortcut}" => "arrastar ou {shortcut}",
        "Compacting context…" => "A compactar o contexto…",
        "Context compacted" => "Contexto compactado",
        "Context compaction skipped" => "Compactação do contexto ignorada",
        "Context compaction failed" => "Falha na compactação do contexto",
        "Context compaction cancelled" => "Compactação do contexto cancelada",
        "Context" => "Contexto",
        "Context unavailable until the model answers" => {
            "Contexto indisponível até o modelo responder"
        }
        "Context available after the next model request" => {
            "Contexto disponível após o próximo pedido ao modelo"
        }
        "Context usage unavailable" => "Utilização do contexto indisponível",
        "near the compaction threshold" => "perto do limite de compactação",
        "This daemon does not support context compaction" => {
            "Este daemon não suporta a compactação do contexto"
        }
        "compact the context of the shown line" => "compactar o contexto da linha apresentada",
        "follow or change the shown line's goal" => {
            "seguir ou alterar o objetivo da linha apresentada"
        }
        "◎ goal active" => "◎ objetivo ativo",
        "◎ goal paused" => "◎ objetivo em pausa",
        "Context compacted without a new model summary" => {
            "Contexto compactado sem novo resumo do modelo"
        }
        "missing sections: {parts}" => "secções em falta: {parts}",
        "insufficient space: {parts}" => "espaço insuficiente: {parts}",
        "system prompt" => "prompt do sistema",
        "tools" => "ferramentas",
        "appended messages" => "mensagens anexadas",
        "keyed baseline" => "linha de base com chaves",
        "pinned inputs" => "entradas fixadas",
        "digest" => "compêndio",
        "summary" => "resumo",
        "The first message was not sent; your new draft was kept." => {
            "A primeira mensagem não foi enviada; o seu novo rascunho foi mantido."
        }
        "The App Server is still {server} because other clients are using it; this {client} client uses it too. Run `dimcode daemon stop` when they are done, and the next start runs {client}." => {
            "O App Server continua a ser {server} porque outros clientes o estão a utilizar; este cliente {client} também o utiliza. Execute `dimcode daemon stop` quando terminarem; o próximo arranque executa {client}."
        }
        "The App Server is still {server} because other clients are using it, and it speaks protocol v{protocol}, which this {client} client cannot use. No Session was started. Run `dimcode daemon stop` when they are done, and the next start runs {client}." => {
            "O App Server continua a ser {server} porque outros clientes o estão a utilizar, e fala o protocolo v{protocol}, que este cliente {client} não pode utilizar. Não foi iniciada nenhuma sessão. Execute `dimcode daemon stop` quando terminarem; o próximo arranque executa {client}."
        }
        "The App Server is still {server} because other clients are using it (connections: {connections}, attached Sessions: {attached}, running turns: {running}), and it speaks protocol v{protocol}, which this {client} client cannot use. No Session was started. Run `dimcode daemon stop` when they are done, and the next start runs {client}." => {
            "O App Server continua a ser {server} porque outros clientes o estão a utilizar (ligações: {connections}, sessões associadas: {attached}, turnos em execução: {running}), e fala o protocolo v{protocol}, que este cliente {client} não pode utilizar. Não foi iniciada nenhuma sessão. Execute `dimcode daemon stop` quando terminarem; o próximo arranque executa {client}."
        }
        "The App Server is still {server} because other clients are using it (connections: {connections}, attached Sessions: {attached}, running turns: {running}); this {client} client uses it too. Run `dimcode daemon stop` when they are done, and the next start runs {client}." => {
            "O App Server continua a ser {server} porque outros clientes o estão a utilizar (ligações: {connections}, sessões associadas: {attached}, turnos em execução: {running}); este cliente {client} também o utiliza. Execute `dimcode daemon stop` quando terminarem; o próximo arranque executa {client}."
        }
        "The App Server is still using a different build of {server}. Some features may be unavailable. After active work finishes, exit this client, run `{command}`, then reopen it." => {
            "O App Server continua a usar outra compilação de {server}. Algumas funcionalidades podem não estar disponíveis. Quando o trabalho em curso terminar, saia deste cliente, execute `{command}` e volte a abri-lo."
        }
        "The App Server's build could not be verified as this client's. If features are missing after an update, wait for active work to finish, exit this client, run `{command}`, then reopen it." => {
            "Não foi possível confirmar que a compilação do App Server é a deste cliente. Se faltarem funcionalidades após uma atualização, aguarde o fim do trabalho em curso, saia deste cliente, execute `{command}` e volte a abri-lo."
        }
        "Upgrading the local store from format v{from} to v{to}; this can take a while on a large store." => {
            "A atualizar o armazenamento local do formato v{from} para v{to}; isto pode demorar algum tempo num armazenamento grande."
        }
        "Upgrading the local store · {seconds} s · {stage}" => {
            "A atualizar o armazenamento local · {seconds} s · {stage}"
        }
        "moving retained images into Session files" => {
            "a mover as imagens mantidas para ficheiros de sessão"
        }
        "updating the text index of the rows that changed" => {
            "a atualizar o índice de texto das linhas alteradas"
        }
        "checking and committing the upgraded store" => {
            "a verificar e consolidar o armazenamento atualizado"
        }
        "A prompt save is still in progress" => "Ainda há uma gravação de prompt em curso",
        "Base prompt" => "Prompt base",
        "Before/after comparison is unavailable for this record." => {
            "A comparação antes/depois não está disponível para este registo."
        }
        "Cancelling generation…" => "A cancelar a geração…",
        "Changes" => "Alterações",
        "Compaction prompt" => "Prompt de compactação",
        "Could not open the share destination" => "Não foi possível abrir o destino de partilha",
        "Could not save ZIP" => "Não foi possível guardar o ZIP",
        "Default: current-session diagnostics only." => {
            "Predefinição: apenas diagnóstico da sessão atual."
        }
        "Draft a GitHub issue" => "Criar rascunho de issue no GitHub",
        "Email the ZIP to {email}" => "Enviar o ZIP por e-mail para {email}",
        "Enter apply · Esc back" => "Enter aplicar · Esc voltar",
        "This report contains error diagnostics only; session text is unavailable." => {
            "Este relatório contém apenas diagnóstico de erro; o texto da sessão não está disponível."
        }
        "Esc back · x stop agent · ↑↓ PgUp PgDn scroll · Home/End jump" => {
            "Esc voltar · x parar agente · ↑↓ PgUp PgDn deslocar · Home/End saltar"
        }
        "Esc back · ↑↓ PgUp PgDn scroll · Home/End jump" => {
            "Esc voltar · ↑↓ PgUp PgDn deslocar · Home/End saltar"
        }
        "[x] Include chat context (redacted)" => "[x] Incluir contexto da conversa (ocultado)",
        "[x] Include chat context (not redacted)" => {
            "[x] Incluir contexto da conversa (não ocultado)"
        }
        "[ ] Include chat context" => "[ ] Incluir contexto da conversa",
        "[x] Omit recent activity" => "[x] Omitir atividade recente",
        "[ ] Omit recent activity" => "[ ] Omitir atividade recente",
        "[x] Omit error codes" => "[x] Omitir códigos de erro",
        "[ ] Omit error codes" => "[ ] Omitir códigos de erro",
        "[x] Omit correlation IDs" => "[x] Omitir IDs de correlação",
        "[ ] Omit correlation IDs" => "[ ] Omitir IDs de correlação",
        "Save report ZIP locally" => "Guardar o ZIP localmente",
        "Includes app version, system info, and session diagnostics; recent activity is included when available." => {
            "Inclui versão da aplicação, sistema, diagnósticos da sessão e atividade recente quando disponível."
        }
        "Includes app version, system info, provider errors, and recent activity when available. No chat text." => {
            "Inclui versão da aplicação, sistema, detalhes de erro do fornecedor e atividade recente quando disponível. Sem conversa."
        }
        "No chat text is included; without it the team may be unable to debug the bug." => {
            "Nenhum texto de conversa é incluído; sem ele a equipa pode não conseguir diagnosticar o problema."
        }
        "Built on your computer. Nothing is sent until you choose to share it." => {
            "Gerado no seu computador. Nada é enviado até escolher partilhar."
        }
        "Includes recent chat messages. Obvious secrets are removed; review before sharing." => {
            "Inclui mensagens recentes da conversa. Segredos evidentes são ocultados; reveja antes de partilhar."
        }
        "Includes recent chat messages. Common credentials are still removed; other sensitive text stays. Review before sharing." => {
            "Inclui mensagens recentes da conversa. Credenciais comuns continuam a ser removidas; o restante do texto sensível permanece. Reveja antes de partilhar."
        }
        "Review the preview before sharing: chat messages may contain sensitive information." => {
            "Reveja a pré-visualização antes de partilhar: a conversa pode conter informações sensíveis."
        }
        "Recent activity · no records to include" => "Atividade recente · sem registos a incluir",
        "Recent activity · included in the diagnostics" => {
            "Atividade recente · incluída nos diagnósticos"
        }
        "Recent activity · not included in the report" => {
            "Atividade recente · não incluída no relatório"
        }
        "Recent activity · could not be read" => "Atividade recente · não foi possível ler",
        "Recent activity · unavailable" => "Atividade recente · indisponível",
        "Recent activity · no records; only the error is included" => {
            "Atividade recente · sem registos; apenas o erro é incluído"
        }
        "Generate report" => "Gerar relatório",
        "Nothing is uploaded. The ZIP stays on this computer until you share it." => {
            "Nada é enviado. O ZIP fica neste computador até o partilhares."
        }
        "Generating report…" => "A gerar relatório…",
        "Give feedback on Discord" => "Dar feedback no Discord",
        "Input" => "Entrada",
        "Invalid report ZIP" => "ZIP de relatório inválido",
        "Local generation does not call a model." => "A geração local não chama um modelo.",
        "Model · Generate locally" => "Modelo · Gerar localmente",
        "New" => "Novo",
        "No content changes." => "Sem alterações de conteúdo.",
        "No session to report." => "Nenhuma sessão para reportar.",
        "Old" => "Antigo",
        "Opened Discord" => "Discord aberto",
        "Opened GitHub issue draft" => "Rascunho de issue do GitHub aberto",
        "Options" => "Opções",
        "Prepare report again" => "Preparar o relatório novamente",
        "Preparing report…" => "A preparar relatório…",
        "Prompt saved; applies to new Sessions" => "Prompt guardado; aplica-se a sessões novas",
        "Prompt settings are not available" => "As definições de prompt não estão disponíveis",
        "Prompts" => "Prompts",
        "Read-only: this agent has finished." => "Apenas leitura: este agente terminou.",
        "Read-only: you can watch this agent or stop it." => {
            "Apenas leitura: pode acompanhar este agente ou pará-lo."
        }
        "[x] Redact" => "[x] Ocultar",
        "[ ] Redact" => "[ ] Ocultar",
        "Redact is off. The ZIP may contain sensitive text from recent messages." => {
            "Ocultar está desligado. O ZIP pode conter texto sensível de mensagens recentes."
        }
        "Refresh report plan" => "Atualizar o plano do relatório",
        "Report ready" => "Relatório pronto",
        "Create an error report" => "Criar um relatório de erro",
        "More options…" => "Mais opções…",
        "Collapse extra options" => "Ocultar as demais opções",
        "[x] Sensitive values are redacted (off = keep originals for evaluation)" => {
            "[x] Os valores sensíveis estão ocultos (desligue para manter os originais na avaliação)"
        }
        "[ ] Not redacted — originals kept for evaluation" => {
            "[ ] Não ocultado — originais mantidos para avaliação"
        }
        "Save ZIP + email draft" => "Guardar ZIP + rascunho",
        "Sensitive values are automatically redacted; the report is built on your computer and nothing is sent until you choose to share it." => {
            "Os valores sensíveis são ocultados automaticamente; o relatório é gerado no seu computador e nada é enviado até escolher partilhar."
        }
        "The email draft is for investigating this issue only." => {
            "O rascunho de e-mail é apenas para investigar este problema."
        }
        "Redaction is off — originals are kept for evaluation; nothing is sent until you choose to share it." => {
            "Ocultamento desligado — originais mantidos para avaliação; nada é enviado até escolher partilhar."
        }
        "Create a session report" => "Criar um relatório da sessão",
        "Resetting {field}; the old text is kept in {path}" => {
            "A repor {field}; o texto antigo é mantido em {path}"
        }
        "Result" => "Resultado",
        "Run /report to create a report." => "Execute /report para criar um relatório.",
        "Running…" => "Em execução…",
        "Save ZIP" => "Guardar ZIP",
        "Saved ZIP" => "ZIP guardado",
        "Only diagnostics are included. No chat text." => {
            "Apenas diagnóstico incluído. Sem texto de conversa."
        }
        "This report has no chat text." => "Este relatório não inclui texto de conversa.",
        "Conversation included; redaction does not remove all sensitive text." => {
            "Conversa incluída; Ocultar não remove todo o texto sensível."
        }
        "Conversation included without redaction." => "Conversa incluída sem Ocultar.",
        "Conversation requested; check the updated preview." => {
            "Conversa pedida; verifique a pré-visualização atualizada."
        }
        "Report plan included conversation without permission." => {
            "O plano do relatório incluiu conversa sem autorização."
        }
        "[ ] Include conversation" => "[ ] Incluir conversa",
        "[x] Include conversation" => "[x] Incluir conversa",
        "Review the ZIP before sharing; it may contain sensitive text." => {
            "Reveja o ZIP antes de o partilhar; pode conter texto sensível."
        }
        "Preview ZIP files" => "Pré-visualizar ficheiros do ZIP",
        "Preview pending" => "Pré-visualização pendente",
        "Preview unavailable" => "Pré-visualização indisponível",
        "↑↓/PgUp/PgDn scroll · Esc back" => "↑↓/PgUp/PgDn deslocar · Esc voltar",
        "PgUp/PgDn details · ↑↓ move · Enter select · Esc close" => {
            "PgUp/PgDn detalhes · ↑↓ mover · Enter selecionar · Esc fechar"
        }
        "PgUp/PgDn details · ↑↓ move · Enter/Space select · Esc close" => {
            "PgUp/PgDn detalhes · ↑↓ mover · Enter/Espaço selecionar · Esc fechar"
        }
        "No plan preview was generated; the email draft needs a matching preview." => {
            "Não há pré-visualização do plano para comparar; o rascunho de e-mail precisa de uma pré-visualização correspondente."
        }
        "Generated files differ from the plan preview. Email is unavailable." => {
            "Os ficheiros gerados diferem da pré-visualização do plano. O e-mail não está disponível."
        }
        "Email unavailable without matching plan and ZIP previews." => {
            "O e-mail não está disponível sem pré-visualizações correspondentes do plano e do ZIP."
        }
        "Preview report files" => "Pré-visualizar ficheiros do relatório",
        "Email is for investigating this report only, not regression testing." => {
            "O e-mail serve apenas para investigar este relatório, não para testes de regressão."
        }
        "Open email draft" => "Abrir rascunho de e-mail",
        "Email details" => "Detalhes do e-mail",
        "To: {email}" => "Para: {email}",
        "Subject: {subject}" => "Assunto: {subject}",
        "Attach the saved ZIP manually. If no draft opens, use these details. Nothing was sent." => {
            "Anexe o ZIP guardado manualmente. Se nenhum rascunho abrir, use estes detalhes. Nada foi enviado."
        }
        "Could not launch email. Compose manually and attach the saved ZIP." => {
            "Não foi possível abrir o e-mail. Escreva a mensagem manualmente e anexe o ZIP guardado."
        }
        "Compose manually and attach the saved ZIP. Nothing was sent." => {
            "Escreva a mensagem manualmente e anexe o ZIP guardado. Nada foi enviado."
        }
        "Saved ZIP missing, unreadable, or changed. Save a new copy." => {
            "O ZIP guardado está ausente, ilegível ou foi alterado. Guarde uma nova cópia."
        }
        "Current model" => "Modelo atual",
        "Mail purpose · email text only; it does not change the ZIP" => {
            "Finalidade do e-mail · apenas o texto do e-mail; não altera o ZIP"
        }
        "Skills instructions" => "Instruções de competências",
        "Some options were unsupported." => "Algumas opções não são suportadas.",
        "Tab also picks tool headers · Enter/Space toggle the focused tool" => {
            "Tab também escolhe os cabeçalhos de ferramentas · Enter/Espaço abre ou fecha a ferramenta em foco"
        }
        "This session is closed and cannot be resumed. Read its stored history with dimcode export {id} using the same --home." => {
            "Esta sessão está fechada e não pode ser retomada. Leia o histórico guardado com dimcode export {id} usando o mesmo --home."
        }
        "Turn Redact off to attach recent user/assistant text to ZIP; it may contain sensitive data." => {
            "Desligue Ocultar para anexar ao ZIP o texto recente do utilizador e do assistente; pode conter dados sensíveis."
        }
        "Updating report plan…" => "A atualizar o plano do relatório…",
        "Usage: /report" => "Utilização: /report",
        "Waiting for result…" => "A aguardar o resultado…",
        "ZIP contents: report.md, diagnostics.json" => {
            "Conteúdo do ZIP: report.md, diagnostics.json"
        }
        "agent result" => "resultado do agente",
        "built-in" => "integrado",
        "custom" => "personalizado",
        "create a local report for this session" => "criar um relatório local desta sessão",
        "skills replaces the marker and call shape; the skill tool and list stay · r reset" => {
            "skills substitui o marcador e a forma de chamada; a ferramenta skill e a lista mantêm-se · r repor"
        }
        "… {count} unchanged lines" => "… {count} linhas inalteradas",
        "↑↓ move · Enter edit · r reset · Esc close" => {
            "↑↓ mover · Enter editar · r repor · Esc fechar"
        }
        "↑↓ move · Enter select · ←→/Space change · r reset · Esc close" => {
            "↑↓ mover · Enter selecionar · ←→/Espaço alterar · r repor · Esc fechar"
        }
        "↑↓/Tab move · Enter select · Esc close" => {
            "↑↓/Tab mover · Enter selecionar · Esc fechar"
        }
        "Permission mode" => "Modo de permissões",
        "Related settings" => "Definições relacionadas",
        "open" => "abrir",
        "User-wide command rules. Allow skips asks, never denials." => {
            "Regras de comando para todo o utilizador. Permitir salta as perguntas, nunca as negações."
        }
        "keep mode" => "manter modo",
        "use mode" => "usar modo",
        "Current session; remembered for new sessions. {consequence}" => {
            "Apenas a sessão atual; memorizado para sessões novas. {consequence}"
        }
        "↑↓/Tab move · Enter {action} · Esc close" => {
            "↑↓/Tab mover · Enter {action} · Esc fechar"
        }
        "Writes and commands denied; external reads may ask." => {
            "Escritas e comandos negados; as leituras externas podem perguntar."
        }
        "Files and commands run without prompts. Explicit denies remain." => {
            "Ficheiros e comandos sem confirmação. As recusas explícitas mantêm-se."
        }
        "↑↓ move · Enter select · Esc close" => "↑↓ mover · Enter selecionar · Esc fechar",
        "Sandbox is unavailable on this host: {reason}" => {
            "O isolamento não está disponível neste anfitrião: {reason}"
        }
        "Off" => "Desligado",
        "selected" => "selecionado",
        "Save" => "Guardar",
        "Reset to defaults" => "Repor as predefinições",
        "Reload" => "Recarregar",
        "Discard edits and read the current settings" => {
            "Descartar as edições e ler as definições atuais"
        }
        "Yes (y)" => "Sim (y)",
        "Cancel (n)" => "Cancelar (n)",
        "y confirm · Enter/Esc cancel" => "y confirmar · Enter/Esc cancelar",
        "On" => "Ligado",
        "Sandbox" => "Sandbox",
        "Network access" => "Acesso à rede",
        "switch" => "alternar",
        "Sandbox off" => "Sandbox desligado",
        "No network" => "Sem rede",
        "Not used in Full access" => "Não se aplica em Acesso total",
        "Not used while the sandbox is off" => "Não se aplica com o sandbox desligado",
        "Command sandbox" => "Sandbox de comandos",
        "Command sandbox · all sessions on this computer" => {
            "Sandbox de comandos · todas as sessões neste computador"
        }
        "Command sandbox · all sessions on {computer}" => {
            "Sandbox de comandos · todas as sessões em {computer}"
        }
        "Confines commands in Workspace write and Auto review. Applies to new commands." => {
            "Limita os comandos nos modos de escrita no espaço de trabalho e revisão automática. Aplica-se a comandos novos."
        }
        "Network access for sandboxed commands. Applies to new commands." => {
            "Acesso à rede para comandos no sandbox. Aplica-se a comandos novos."
        }
        "The connected server is too old for Auto review. Update Dim there to use it." => {
            "O servidor ligado é demasiado antigo para a revisão automática. Atualize o Dim nesse computador."
        }
        "Now: this server keeps commands inside its workspace in every mode." => {
            "Agora: este servidor mantém os comandos no seu espaço de trabalho em todos os modos."
        }
        "Confines commands in every mode on this server. Applies to new commands." => {
            "Limita os comandos em todos os modos neste servidor. Aplica-se a comandos novos."
        }
        "Now: commands run without a sandbox, unless this server confines them to a workspace." => {
            "Agora: os comandos correm sem sandbox, a menos que este servidor os limite a um espaço de trabalho."
        }
        "Now: commands run without a sandbox." => "Agora: os comandos correm sem sandbox.",
        "Now: commands run without a sandbox; only file tools stay in the workspace." => {
            "Agora: os comandos correm sem sandbox; só as ferramentas de ficheiros ficam no espaço de trabalho."
        }
        "Now: commands write only the workspace and granted paths, cannot read credentials, and can use the network." => {
            "Agora: os comandos só escrevem no espaço de trabalho e nos caminhos autorizados, não leem credenciais e podem usar a rede."
        }
        "Now: commands write only the workspace and granted paths, cannot read credentials, and have no network." => {
            "Agora: os comandos só escrevem no espaço de trabalho e nos caminhos autorizados, não leem credenciais e ficam sem rede."
        }
        "Workspace and granted paths writable; other risks usually ask." => {
            "Escrita no espaço de trabalho e caminhos autorizados; outros riscos costumam perguntar."
        }
        "No sandbox" => "Sem sandbox",
        "Commands refused" => "Comandos recusados",
        "Write-only sandbox" => "Sandbox só de escrita",
        "On (write-only)" => "Ligado (só de escrita)",
        "On (cannot turn off)" => "Ligado (não pode desligar)",
        "Off (refuses commands)" => "Desligado (recusa comandos)",
        "keep on" => "manter ligado",
        "Now: new commands are refused because this server requires strict isolation that this write-only sandbox does not support." => {
            "Agora: novos comandos são recusados porque este servidor exige isolamento estrito não suportado por este sandbox só de escrita."
        }
        "Now: commands write only the workspace and granted paths and can use the network, but credential reads are not blocked on this host." => {
            "Agora: os comandos escrevem apenas no espaço de trabalho e caminhos autorizados e podem usar a rede, mas a leitura de credenciais não está bloqueada neste anfitrião."
        }
        "Now: new commands are refused because this write-only sandbox cannot disable network access." => {
            "Agora: novos comandos são recusados porque este sandbox só de escrita não consegue desativar o acesso à rede."
        }
        "Write-only confinement in Workspace write and Auto review (credential reads are not blocked). Applies to new commands." => {
            "Confinamento só de escrita em Escrita no espaço de trabalho e Revisão automática (a leitura de credenciais não está bloqueada). Aplica-se a novos comandos."
        }
        "This write-only sandbox cannot disable network access; turning it off refuses commands. Turn it on to run commands." => {
            "Este sandbox só de escrita não consegue desativar o acesso à rede; desligá-lo recusa comandos. Ligue-o para executar comandos."
        }
        "This write-only sandbox cannot disable network access; disabling it would refuse commands." => {
            "Este sandbox só de escrita não consegue desativar o acesso à rede; desativá-lo recusaria comandos."
        }
        "Read only" => "Apenas leitura",
        "Workspace write" => "Escrita no espaço de trabalho",
        "Auto review" => "Revisão automática",
        "Auto-review model" => "Modelo de revisão automática",
        "Choose the model used for Auto review." => {
            "Escolha o modelo utilizado para a revisão automática."
        }
        "Safe asks are auto-reviewed; risky actions escalate to you with a summary." => {
            "Pedidos seguros são revistos automaticamente; ações de risco seguem para si com um resumo."
        }
        "Loading auto-review settings…" => "A carregar definições de revisão automática…",
        "Follow session model" => "Seguir modelo da sessão",
        "Fast approval" => "Aprovação rápida",
        "Optional decision model for faster approval checks." => {
            "Modelo de decisão opcional para verificações de aprovação mais rápidas."
        }
        "Auto-review model falls back to manual approval on error or timeout." => {
            "Recorre à aprovação manual em caso de erro ou tempo excedido."
        }
        "auto-approved" => "aprovado automaticamente",
        "auto-denied" => "recusado automaticamente",
        "Agent" => "Agente",
        "agent" => "agente",
        "command" => "comando",
        "ended" => "terminada",
        "Signed in" => "Sessão iniciada",
        "Retry" => "Tentar novamente",
        "Provider changed; review the retained draft and press Apply again" => {
            "O fornecedor mudou; reveja o rascunho retido e prima Aplicar novamente"
        }
        "y allow · a always · n reject · ←→/Tab move · Enter confirm" => {
            "y permitir · a sempre · n recusar · ←→/Tab mover · Enter confirmar"
        }
        "1 subagent" => "1 subagente",
        "{count} subagents" => "{count} subagentes",
        "1 loop" => "1 ciclo",
        "{count} loops" => "{count} ciclos",
        "Loops unavailable" => "Ciclos indisponíveis",
        "{field}: {error} Your text is kept in {path}" => {
            "{field}: {error} O seu texto é mantido em {path}"
        }
        "{field}: {error}" => "{field}: {error}",
        "Prompts: {error}" => "Prompts: {error}",
        "Tools" => "Ferramentas",
        "Tool mode" => "Modo de ferramenta",
        "Normal" => "Normal",
        "Code Mode" => "Modo código",
        "Shell" => "Shell",
        "Paused" => "Em pausa",
        "Pausing" => "A colocar em pausa",
        "Resuming" => "A retomar",
        "Activities" => "Atividades",
        "Only the first page of activities is shown" => {
            "Apenas a primeira página de atividades é mostrada"
        }
        "Final result" => "Resultado final",
        "The preview is cut; the run archive holds the whole result" => {
            "A pré-visualização está cortada; o arquivo da execução guarda o resultado completo"
        }
        "No result yet" => "Ainda sem resultado",
        "p pause · r resume · x stop workflow · Esc back" => {
            "p pausar · r retomar · x parar fluxo · Esc voltar"
        }
        "p pause · r resume · x stop workflow · Esc close" => {
            "p pausar · r retomar · x parar fluxo · Esc fechar"
        }
        "manage execution environments" => "gerir ambientes de execução",
        "Environments" => "Ambientes",
        "Enter default/attach · Ctrl+X detach · Ctrl+R refresh · Esc close" => {
            "Enter predefinição/associar · Ctrl+X remover · Ctrl+R atualizar · Esc fechar"
        }
        "Loading environments…" => "A carregar ambientes…",
        "No environments available" => "Sem ambientes disponíveis",
        "No matching environments" => "Sem ambientes correspondentes",
        "New E2B sandbox" => "Nova sandbox E2B",
        "Session environments" => "Ambientes da sessão",
        "Available environments" => "Ambientes disponíveis",
        _ => return None,
    })
}
