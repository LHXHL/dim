pub fn lookup(english: &str) -> Option<&'static str> {
    Some(match english {
        "Reasoning effort" => "Esfuerzo de razonamiento",
        "Loading reasoning efforts…" => "Cargando opciones de razonamiento…",
        "Current: {value}" => "Actual: {value}",
        "Model default" => "Predeterminado del modelo",
        "This model does not advertise reasoning efforts." => {
            "Este modelo no ofrece opciones de esfuerzo de razonamiento."
        }
        "↑↓ move · 1-9 select · Enter apply · Esc cancel" => {
            "↑↓ mover · 1-9 elegir · Enter aplicar · Esc cancelar"
        }
        "Model changed; reopen /effort to choose its reasoning effort." => {
            "El modelo cambió; vuelve a abrir /effort para elegir su esfuerzo de razonamiento."
        }
        "The agent is still running." => "El agente sigue activo.",
        "AskUser is waiting for an answer." => "AskUser espera una respuesta.",
        "A permission request is waiting." => "Solicitud de permiso pendiente.",
        "Background work may still be active." => "Puede haber trabajo en segundo plano.",
        "Exit dimcode?" => "¿Salir de dimcode?",
        "Exit" => "Salir",
        "Stay" => "Quedarse",
        "y exit · n stay · ←→ move · enter confirm" => {
            "y salir · n quedarse · ←→ mover · enter confirmar"
        }
        "Update available" => "Actualización disponible",
        "Version {latest} is available (you have {current})." => {
            "Versión {latest} disponible (tienes {current})."
        }
        "Update now" => "Actualizar ahora",
        "To update, exit DimCode and run: {command}" => {
            "Para actualizar, sal de DimCode y ejecuta: {command}"
        }
        "Finish or stop the current work first (a running turn, shell command, or pending prompt)." => {
            "Termina o detén primero el trabajo en curso (un turno, un comando de shell o una pregunta pendiente)."
        }
        "Waiting for this Session's state after the switch." => {
            "Esperando el estado de esta sesión tras el cambio."
        }
        "Waiting for the Session switch to finish." => {
            "Esperando a que termine el cambio de sesión."
        }
        "Checking for updates…" => "Buscando actualizaciones…",
        "DimCode {version} is up to date." => "DimCode {version} está actualizado.",
        "Skip this version" => "Omitir esta versión",
        "Skipped {version}." => "{version} omitida.",
        "Close" => "Cerrar",
        "←→ move · Enter confirm · Esc close" => "←→ mover · Enter confirmar · Esc cerrar",
        "Permission required" => "Permiso requerido",
        "Allow once" => "Permitir una vez",
        "Allow always" => "Permitir siempre",
        "Allow for this session" => "Permitir para esta sesión",
        "Allow for workspace" => "Permitir en el espacio",
        "y session · n reject · ←→/Tab move · Enter confirm" => {
            "y sesión · n rechazar · ←→/Tab mover · Enter confirmar"
        }
        "Reject" => "Rechazar",
        "Approve for me" => "Aprobar por mí",
        "Full access" => "Acceso total",
        "Run {tool}" => "Ejecutar {tool}",
        "edit {count} replacement in {path}" => "edit {count} reemplazo en {path}",
        "edit {count} replacements in {path}" => "edit {count} reemplazos en {path}",
        "Changing the approvals mode from here is not yet available" => {
            "Aún no se puede cambiar el modo de aprobación aquí"
        }
        "y allow · n reject · ←→/Tab move · Enter confirm" => {
            "y permitir · n rechazar · ←→/Tab mover · Enter confirmar"
        }
        "Enter submit · Tab edit · / commands · Esc decline" => {
            "Enter enviar · Tab editar · / comandos · Esc declinar"
        }
        "Space toggle · Tab next · / commands · Esc decline" => {
            "Space marcar · Tab siguiente · / comandos · Esc declinar"
        }
        "1-9 select · Tab next · / commands · Esc decline" => {
            "1-9 elegir · Tab siguiente · / comandos · Esc declinar"
        }
        "Question" => "Pregunta",
        "↑↓ scroll" => "↑↓ desplazar",
        "replacements {from}-{to} of {count}" => "reemplazos {from}-{to} de {count}",
        "Question on branch {branch}" => "Pregunta en la rama {branch}",
        "Permission on branch {branch}" => "Permiso en la rama {branch}",
        "Sending answer…" => "Enviando respuesta…",
        "Question not ready; press Enter to send again" => "Pregunta no lista; Enter para reenviar",
        "Confirm" => "Confirmar",
        "Enter save · Esc back" => "Enter guardar · Esc volver",
        "Enter submit · 1-9 edit · Tab/←→ back · / commands · Esc decline" => {
            "Enter enviar · 1-9 editar · Tab/←→ volver · / comandos · Esc declinar"
        }
        "↑↓ move · Space toggle · Enter next · Tab/←→ switch · / commands · Esc decline" => {
            "↑↓ mover · Space marcar · Enter siguiente · Tab/←→ cambiar · / comandos · Esc declinar"
        }
        "↑↓ move · 1-9 select · Enter next · Tab/←→ switch · / commands · Esc decline" => {
            "↑↓ mover · 1-9 elegir · Enter siguiente · Tab/←→ cambiar · / comandos · Esc declinar"
        }
        "AskUserQuestion received an invalid payload." => {
            "AskUserQuestion recibió datos no válidos."
        }
        "Missing answer for Q{index}" => "Falta la respuesta de P{index}",
        "Type your own answer" => "Escribe tu respuesta",
        "Review your answers and press Enter to submit." => {
            "Revisa tus respuestas y pulsa Enter para enviar."
        }
        "Not answered" => "Sin responder",
        "Tool Approvals" => "Aprobaciones de herramientas",
        "Approval" => "Aprobación",
        "Ask" => "Preguntar",
        "Ask before commands, network, outside writes and unclassified tools" => {
            "Preguntar antes de comandos, red, escrituras fuera del espacio y herramientas sin clasificar"
        }
        "full access" => "acceso total",
        "All tools run automatically, bypass permissions" => {
            "Todas las herramientas se ejecutan solas, sin permisos"
        }
        "approve for me" => "aprobar por mí",
        "Agent automatically reviews commands and tool actions. Unsafe commands ask for confirmation; routine actions pass automatically, safe, smart, and convenient." => {
            "El agente revisa comandos y acciones de herramientas. Los comandos inseguros piden confirmación; las acciones rutinarias pasan solas: seguro, inteligente y cómodo."
        }
        "Default permissions" => "Permisos predeterminados",
        "default" => "predeterminado",
        "Read tools run automatically, write tools require confirmation" => {
            "Lectura automática; la escritura pide confirmación"
        }
        "current" => "actual",
        "↑↓/Tab move · Enter apply · Esc back" => "↑↓/Tab mover · Enter aplicar · Esc volver",
        "Confirm Full Access" => "Confirmar acceso total",
        "Cancel" => "Cancelar",
        "Tab switch  Enter confirm  Esc cancel" => "Tab cambiar  Enter confirmar  Esc cancelar",
        "Full access reduces confirmation prompts and can run sensitive actions, file changes, or external commands directly. Use it only when you trust the current task." => {
            "El acceso total reduce confirmaciones y puede ejecutar directamente acciones sensibles, cambios de archivos o comandos externos. Úsalo solo si confías en la tarea."
        }
        "ran" => "ejecutó",
        "running" => "ejecutando",
        "read" => "leyó",
        "reading" => "leyendo",
        "explored" => "exploró",
        "exploring" => "explorando",
        "edited" => "editó",
        "editing" => "editando",
        "changed" => "cambió",
        "changing" => "cambiando",
        "Ran code" => "ejecutó código",
        "Code" => "Código",
        "Running code" => "ejecutando código",
        "checked on" => "revisó",
        "checking on" => "revisando",
        "Explored" => "Exploró",
        "Exploring" => "Explorando",
        "Edited" => "Editó",
        "Editing" => "Editando",
        "Changed" => "Cambió",
        "Changing" => "Cambiando",
        "1 file" => "1 archivo",
        "{count} files" => "{count} archivos",
        "… {count} more" => "… {count} más",
        "1 web page" => "1 página web",
        "{count} web pages" => "{count} páginas web",
        "1 skill" => "1 skill",
        "{count} skills" => "{count} skills",
        "1 search" => "1 búsqueda",
        "{count} searches" => "{count} búsquedas",
        "1 command" => "1 comando",
        "{count} commands" => "{count} comandos",
        "1 task" => "1 tarea",
        "{count} tasks" => "{count} tareas",
        "1 tool" => "1 herramienta",
        "{count} tools" => "{count} herramientas",
        "1 delegation rejected" => "1 delegación rechazada",
        "{count} delegations rejected" => "{count} delegaciones rechazadas",
        "{files} and {pages}" => "{files} y {pages}",
        ", " => ", ",
        " · {count} failed" => " · {count} fallidos",
        " · {count} rejected" => " · {count} rechazado",
        "Read" => "Leer",
        "List" => "Listar",
        "Grep" => "Grep",
        "Search the web" => "Buscar en la web",
        "Read skill" => "Leer skill",
        "Search git history" => "Buscar en historial git",
        "Edit" => "Editar",
        "Write" => "Escribir",
        "Create" => "Crear",
        " (detached)" => " (en segundo plano)",
        "Checked on background task" => "Revisó tarea en segundo plano",
        "Waiting…" => "Esperando…",
        "… +{count} lines" => "… +{count} líneas",
        "New members from main inherit this policy; existing members retain theirs." => {
            "Los miembros nuevos de main heredan esta política; los miembros existentes conservan la suya."
        }
        "Subagent tool approval" => "Aprobación de herramienta del subagente",
        "Resolves to: {path}" => "Apunta a: {path}",
        _ => return None,
    })
}
