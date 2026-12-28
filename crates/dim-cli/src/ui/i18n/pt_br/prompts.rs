pub fn lookup(english: &str) -> Option<&'static str> {
    Some(match english {
        "Reasoning effort" => "Esforço de raciocínio",
        "Loading reasoning efforts…" => "Carregando opções de esforço de raciocínio…",
        "Current: {value}" => "Atual: {value}",
        "Model default" => "Padrão do modelo",
        "This model does not advertise reasoning efforts." => {
            "Este modelo não oferece opções de esforço de raciocínio."
        }
        "↑↓ move · 1-9 select · Enter apply · Esc cancel" => {
            "↑↓ mover · 1-9 escolher · Enter aplicar · Esc cancelar"
        }
        "Model changed; reopen /effort to choose its reasoning effort." => {
            "O modelo mudou; reabra /effort para escolher seu esforço de raciocínio."
        }
        "The agent is still running." => "Agente ainda em execução.",
        "AskUser is waiting for an answer." => "AskUser aguarda resposta.",
        "A permission request is waiting." => "Pedido de permissão pendente.",
        "Background work may still be active." => "Tarefas em segundo plano podem estar ativas.",
        "Exit dimcode?" => "Sair do dimcode?",
        "Exit" => "Sair",
        "Stay" => "Ficar",
        "y exit · n stay · ←→ move · enter confirm" => {
            "y sair · n ficar · ←→ mover · enter confirmar"
        }
        "Update available" => "Atualização disponível",
        "Version {latest} is available (you have {current})." => {
            "Versão {latest} disponível (você tem {current})."
        }
        "Update now" => "Atualizar agora",
        "To update, exit DimCode and run: {command}" => {
            "Para atualizar, saia do DimCode e execute: {command}"
        }
        "Finish or stop the current work first (a running turn, shell command, or pending prompt)." => {
            "Conclua ou pare primeiro o trabalho em andamento (turno, comando de shell ou pergunta pendente)."
        }
        "Waiting for this Session's state after the switch." => {
            "Aguardando o estado desta sessão após a troca."
        }
        "Waiting for the Session switch to finish." => "Aguardando o fim da troca de sessão.",
        "Checking for updates…" => "Verificando atualizações…",
        "DimCode {version} is up to date." => "O DimCode {version} está atualizado.",
        "Skip this version" => "Pular esta versão",
        "Skipped {version}." => "{version} pulada.",
        "Close" => "Fechar",
        "←→ move · Enter confirm · Esc close" => "←→ mover · Enter confirmar · Esc fechar",
        "Permission required" => "Permissão necessária",
        "Allow once" => "Permitir uma vez",
        "Allow always" => "Sempre permitir",
        "Allow for this session" => "Permitir para esta sessão",
        "Allow for workspace" => "Permitir no workspace",
        "y session · n reject · ←→/Tab move · Enter confirm" => {
            "y sessão · n recusar · ←→/Tab mover · Enter confirmar"
        }
        "Reject" => "Rejeitar",
        "Approve for me" => "Aprovar por mim",
        "Full access" => "Acesso total",
        "Run {tool}" => "Executar {tool}",
        "edit {count} replacement in {path}" => "edit {count} substituição em {path}",
        "edit {count} replacements in {path}" => "edit {count} substituições em {path}",
        "Changing the approvals mode from here is not yet available" => {
            "Mudar modo de aprovação aqui ainda indisponível"
        }
        "y allow · n reject · ←→/Tab move · Enter confirm" => {
            "y permitir · n rejeitar · ←→/Tab mover · Enter confirmar"
        }
        "Enter submit · Tab edit · / commands · Esc decline" => {
            "Enter enviar · Tab editar · / comandos · Esc recusar"
        }
        "Space toggle · Tab next · / commands · Esc decline" => {
            "Space alternar · Tab próxima · / comandos · Esc recusar"
        }
        "1-9 select · Tab next · / commands · Esc decline" => {
            "1-9 selecionar · Tab próxima · / comandos · Esc recusar"
        }
        "Question" => "Pergunta",
        "↑↓ scroll" => "↑↓ rolar",
        "replacements {from}-{to} of {count}" => "substituições {from}-{to} de {count}",
        "Question on branch {branch}" => "Pergunta no branch {branch}",
        "Permission on branch {branch}" => "Permissão no branch {branch}",
        "Sending answer…" => "Enviando resposta…",
        "Question not ready; press Enter to send again" => {
            "Pergunta não pronta; Enter para reenviar"
        }
        "Confirm" => "Confirmar",
        "Enter save · Esc back" => "Enter salvar · Esc voltar",
        "Enter submit · 1-9 edit · Tab/←→ back · / commands · Esc decline" => {
            "Enter enviar · 1-9 editar · Tab/←→ voltar · / comandos · Esc recusar"
        }
        "↑↓ move · Space toggle · Enter next · Tab/←→ switch · / commands · Esc decline" => {
            "↑↓ mover · Space marcar · Enter próxima · Tab/←→ trocar · / comandos · Esc recusar"
        }
        "↑↓ move · 1-9 select · Enter next · Tab/←→ switch · / commands · Esc decline" => {
            "↑↓ mover · 1-9 selecionar · Enter próxima · Tab/←→ trocar · / comandos · Esc recusar"
        }
        "AskUserQuestion received an invalid payload." => {
            "AskUserQuestion recebeu um payload inválido."
        }
        "Missing answer for Q{index}" => "Falta resposta para P{index}",
        "Type your own answer" => "Digite sua resposta",
        "Review your answers and press Enter to submit." => {
            "Revise as respostas; Enter para enviar."
        }
        "Not answered" => "Sem resposta",
        "Tool Approvals" => "Aprovações de ferramentas",
        "Approval" => "Aprovação",
        "Ask" => "Perguntar",
        "Ask before commands, network, outside writes and unclassified tools" => {
            "Perguntar antes de comandos, rede, gravações fora do espaço e ferramentas não classificadas"
        }
        "full access" => "acesso total",
        "All tools run automatically, bypass permissions" => {
            "Todas as ferramentas rodam sem pedir permissão"
        }
        "approve for me" => "aprovar por mim",
        "Agent automatically reviews commands and tool actions. Unsafe commands ask for confirmation; routine actions pass automatically, safe, smart, and convenient." => {
            "O agente revisa comandos e ações de ferramentas. Comandos inseguros pedem confirmação; ações rotineiras passam direto — seguro, inteligente e prático."
        }
        "Default permissions" => "Permissões padrão",
        "default" => "padrão",
        "Read tools run automatically, write tools require confirmation" => {
            "Leitura roda automaticamente; escrita pede confirmação"
        }
        "current" => "atual",
        "↑↓/Tab move · Enter apply · Esc back" => "↑↓/Tab mover · Enter aplicar · Esc voltar",
        "Confirm Full Access" => "Confirmar acesso total",
        "Cancel" => "Cancelar",
        "Tab switch  Enter confirm  Esc cancel" => "Tab alternar  Enter confirmar  Esc cancelar",
        "Full access reduces confirmation prompts and can run sensitive actions, file changes, or external commands directly. Use it only when you trust the current task." => {
            "O acesso total reduz confirmações e pode executar ações sensíveis, alterar arquivos ou rodar comandos externos diretamente. Use só se confiar na tarefa atual."
        }
        "ran" => "executou",
        "running" => "executando",
        "read" => "leu",
        "reading" => "lendo",
        "explored" => "explorou",
        "exploring" => "explorando",
        "edited" => "editou",
        "editing" => "editando",
        "changed" => "alterou",
        "changing" => "alterando",
        "Ran code" => "executou código",
        "Code" => "Código",
        "Running code" => "executando código",
        "checked on" => "verificou",
        "checking on" => "verificando",
        "Explored" => "Explorou",
        "Exploring" => "Explorando",
        "Edited" => "Editou",
        "Editing" => "Editando",
        "Changed" => "Alterou",
        "Changing" => "Alterando",
        "1 file" => "1 arquivo",
        "{count} files" => "{count} arquivos",
        "… {count} more" => "… mais {count}",
        "1 web page" => "1 página web",
        "{count} web pages" => "{count} páginas web",
        "1 skill" => "1 skill",
        "{count} skills" => "{count} skills",
        "1 search" => "1 pesquisa",
        "{count} searches" => "{count} pesquisas",
        "1 command" => "1 comando",
        "{count} commands" => "{count} comandos",
        "1 task" => "1 tarefa",
        "{count} tasks" => "{count} tarefas",
        "1 tool" => "1 ferramenta",
        "{count} tools" => "{count} ferramentas",
        "1 delegation rejected" => "1 delegação rejeitada",
        "{count} delegations rejected" => "{count} delegações rejeitadas",
        "{files} and {pages}" => "{files} e {pages}",
        ", " => ", ",
        " · {count} failed" => " · {count} com falha",
        " · {count} rejected" => " · {count} rejeitado",
        "Read" => "Ler",
        "List" => "Listar",
        "Grep" => "Grep",
        "Search the web" => "Buscar na web",
        "Read skill" => "Ler skill",
        "Search git history" => "Pesquisar histórico git",
        "Edit" => "Editar",
        "Write" => "Escrever",
        "Create" => "Criar",
        " (detached)" => " (em segundo plano)",
        "Checked on background task" => "Verificou tarefa em segundo plano",
        "Waiting…" => "Aguardando…",
        "… +{count} lines" => "… +{count} linhas",
        "New members from main inherit this policy; existing members retain theirs." => {
            "Novos membros de main herdam esta política; membros existentes mantêm a sua."
        }
        "Subagent tool approval" => "Aprovação de ferramenta do subagente",
        "Resolves to: {path}" => "Aponta para: {path}",
        _ => return None,
    })
}
