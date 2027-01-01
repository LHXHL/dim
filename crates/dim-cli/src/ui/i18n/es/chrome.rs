pub fn lookup(english: &str) -> Option<&'static str> {
    Some(match english {
        "Done" => "Listo",
        "Account sharing changed." => "Ha cambiado el acceso compartido de la cuenta.",
        "Dim account remote access" => "Acceso remoto con cuenta Dim",
        "Add device" => "Añadir dispositivo",
        "Authorized devices" => "Dispositivos autorizados",
        "Allow connections" => "Permitir conexiones",
        "Revoke all local pairings" => "Revocar todos los emparejamientos locales",
        "Disconnect LAN and Tailscale terminals and require pairing again?" => {
            "¿Desconectar los terminales LAN y Tailscale y volver a emparejarlos?"
        }
        "Account sharing is unavailable in this build." => {
            "El acceso remoto con cuenta no está disponible en esta versión."
        }
        "Authorize and enable" => "Autorizar y activar",
        "Enable a connection method first." => "Activa primero un método de conexión.",
        "No authorized devices" => "No hay dispositivos autorizados",
        "Lists Dim-account authorizations only; LAN and Tailscale pairings stay under their own method." => {
            "Solo muestra autorizaciones de la cuenta Dim; los emparejamientos LAN y Tailscale siguen en su método."
        }
        "Revoke access" => "Revocar acceso",
        "Device authorization" => "Autorización del dispositivo",
        "Revoke access?" => "¿Revocar el acceso?",
        "Paired computers" => "Equipos emparejados",
        "Paired computer" => "Equipo emparejado",
        "Pre-upgrade pairings (shared credential)" => {
            "Emparejamientos anteriores a la actualización (credencial compartida)"
        }
        "Online" => "En línea",
        "Offline" => "Sin conexión",
        "Removing" => "Eliminando",
        "Never" => "Nunca",
        "LAN / Tailscale" => "LAN / Tailscale",
        "Lists computers paired via LAN or Tailscale." => {
            "Muestra los equipos emparejados por LAN o Tailscale."
        }
        "No paired computers" => "No hay equipos emparejados",
        "Method: {method}" => "Método: {method}",
        "Status: {status}" => "Estado: {status}",
        "Paired: {time}" => "Emparejado: {time}",
        "Last connected: {time}" => "Última conexión: {time}",
        "Remove computer" => "Eliminar equipo",
        "Remove computer?" => "¿Eliminar equipo?",
        "Disconnects this computer and requires pairing again. Other paired computers stay connected." => {
            "Desconecta este equipo y requiere volver a emparejarlo. Los demás equipos emparejados siguen conectados."
        }
        "Show QR code" => "Mostrar código QR",
        "Account invitation" => "Invitación de cuenta",
        "Generate a new code" => "Generar otro código",
        "Device authorized" => "Dispositivo autorizado",
        "Enlarge the terminal to show the QR code." => "Amplía el terminal para ver el código QR.",
        "Space toggle · Enter open · Esc back" => {
            "Espacio activar/desactivar · Enter abrir · Esc volver"
        }
        "↑↓ move · Enter select · Esc back" => "↑↓ mover · Enter seleccionar · Esc volver",
        "Sharing helper stopped." => "El proceso de acceso remoto se ha detenido.",
        "Your Dim plan has expired; Dim-hosted models are unavailable" => {
            "Tu plan de Dim ha caducado. Los modelos alojados por Dim no están disponibles."
        }
        "Renew your Dim plan: {url}" => "Renueva tu plan de Dim: {url}",
        "Computers" => "Equipos",
        "Reconnect {name}" => "Volver a conectar con {name}",
        "Resume this view" => "Recuperar esta vista",
        "Current" => "Actual",
        "Ctrl+X forget pairing" => "Ctrl+X olvidar vinculación",
        "Forget the saved pairing for {name}?" => "¿Olvidar la vinculación guardada con {name}?",
        "Remembered" => "Guardado",
        "Pairing required" => "Se requiere emparejamiento",
        "New pairing code" => "Nuevo código de emparejamiento",
        "Pairing code" => "Código de emparejamiento",
        "Revoke all pairings" => "Revocar todos los emparejamientos",
        "Disconnect all shared terminals and require pairing again?" => {
            "¿Desconectar todos los terminales compartidos y volver a emparejar los equipos?"
        }
        "Valid for five minutes and one computer." => {
            "Válido durante cinco minutos para un solo equipo."
        }
        "Pairing code expired." => "El código de emparejamiento ha caducado.",
        "Enter the pairing code shown on the other computer" => {
            "Introduce el código de emparejamiento que aparece en el otro equipo"
        }
        "Pairing code is invalid or expired. Generate a new code on the other computer." => {
            "El código no es válido o ha caducado. Genera uno nuevo en el otro equipo."
        }
        "Pairing was reset. Generate a new code on the other computer." => {
            "Se ha restablecido el emparejamiento. Genera un código nuevo en el otro equipo."
        }
        "Add by address…" => "Añadir por dirección…",
        "Connection method" => "Método de conexión",
        "Backend" => "Backend",
        "Allowed node or tag" => "Nodo o etiqueta permitidos",
        "Backend (system or node hostname)" => "Backend (system o nombre del nodo)",
        "Pairing" => "Vinculación",
        "Terminal" => "Terminal",
        "Ready" => "Disponible",
        "Starting…" => "Iniciando…",
        "Tailscale is not running" => "Tailscale no se está ejecutando",
        "Sign in to Tailscale" => "Inicia sesión en Tailscale",
        "Tailscale node key expired" => "La clave del nodo de Tailscale ha caducado",
        "Choose an allowed node or tag" => "Elige un nodo o una etiqueta permitidos",
        "LAN or Tailscale" => "LAN o Tailscale",
        "Connecting…" => "Conectando…",
        "New session…" => "Nueva sesión…",
        "Choose a directory" => "Elegir un directorio",
        "Drives" => "Unidades",
        "Parent" => "Directorio superior",
        "PROJECTS" => "PROYECTOS",
        "RECENT SESSIONS" => "SESIONES RECIENTES",
        "1 session · {time}" => "1 sesión · {time}",
        "{count} sessions · {time}" => "{count} sesiones · {time}",
        "New session in this project" => "Nueva sesión en este proyecto",
        "Enter open · N new session · Esc back" => "Intro abrir · N nueva sesión · Esc volver",
        "Enter open · Esc back" => "Intro abrir · Esc volver",
        "Enter open · Ctrl+S start here · Esc back" => {
            "Intro abrir · Ctrl+S iniciar aquí · Esc volver"
        }
        "Set TS_AUTHKEY for embedded node" => "Define TS_AUTHKEY para el nodo integrado",
        "No other computers found." => "No se encontraron otros equipos.",
        "Other computer: enable sharing (dimcode share enable). LAN discovery uses mDNS on the same network. For Tailscale, run dimcode share method tailscale on, dimcode share tailscale allow <node|tag>, and tag the host with tag:dim-share." => {
            "Otro equipo: habilita el uso compartido (dimcode share enable). El descubrimiento LAN usa mDNS en la misma red. Para Tailscale, ejecuta dimcode share method tailscale on, dimcode share tailscale allow <node|tag> y etiqueta el host con tag:dim-share."
        }
        "This computer: start Tailscale (tailscaled) to discover or reach Tailscale computers." => {
            "Este equipo: inicia Tailscale (tailscaled) para descubrir o conectarte a equipos de Tailscale."
        }
        "This computer: sign in to Tailscale (tailscale up) to discover or reach Tailscale computers." => {
            "Este equipo: inicia sesión en Tailscale (tailscale up) para descubrir o conectarte a equipos de Tailscale."
        }
        "This computer: renew the expired Tailscale node key (tailscale up)." => {
            "Este equipo: renueva la clave caducada del nodo de Tailscale (tailscale up)."
        }
        "This computer: set TS_AUTHKEY to enroll the embedded Tailscale node, or switch backend to system." => {
            "Este equipo: define TS_AUTHKEY para registrar el nodo integrado de Tailscale o cambia el backend a system."
        }
        "This computer: Tailscale is ready; peers need tag:dim-share in ACLs for discovery, or use Add by address…." => {
            "Este equipo: Tailscale está listo; los pares necesitan tag:dim-share en sus ACL para descubrirse, o usa Añadir por dirección…."
        }
        "This computer: Tailscale is not running. Start Tailscale (tailscaled) or configure an embedded backend with dimcode share tailscale backend <hostname>." => {
            "Este equipo: Tailscale no se está ejecutando. Inicia Tailscale (tailscaled) o configura un backend integrado con dimcode share tailscale backend <hostname>."
        }
        "This computer: Tailscale is not signed in. Run tailscale up, or set TS_AUTHKEY for an embedded node." => {
            "Este equipo: no has iniciado sesión en Tailscale. Ejecuta tailscale up o define TS_AUTHKEY para un nodo integrado."
        }
        "This computer: Tailscale node key expired. Run tailscale up to renew it." => {
            "Este equipo: la clave del nodo de Tailscale ha caducado. Ejecuta tailscale up para renovarla."
        }
        "This computer: enter the other computer's MagicDNS name instead of a raw Tailscale IPv6 address." => {
            "Este equipo: introduce el nombre MagicDNS del otro equipo en lugar de una dirección IPv6 de Tailscale."
        }
        "This computer: enter a Tailscale MagicDNS name or IPv4 address (for example, host.tailnet.ts.net or 100.x.y.z)." => {
            "Este equipo: introduce un nombre MagicDNS o una dirección IPv4 de Tailscale (por ejemplo, host.tailnet.ts.net o 100.x.y.z)."
        }
        "This computer: embedded Tailscale node needs TS_AUTHKEY to sign in." => {
            "Este equipo: el nodo integrado de Tailscale necesita TS_AUTHKEY para iniciar sesión."
        }
        "Other computer: Tailscale sharing is off. Run dimcode share enable and dimcode share method tailscale on." => {
            "Otro equipo: el uso compartido por Tailscale está desactivado. Ejecuta dimcode share enable y dimcode share method tailscale on."
        }
        "Other computer: allow this computer with dimcode share tailscale allow <this node or tag>." => {
            "Otro equipo: permite este equipo con dimcode share tailscale allow <este nodo o etiqueta>."
        }
        "Other computer: Tailscale host not found. Check its MagicDNS name or IPv4 address and ensure both computers are on the same tailnet." => {
            "Otro equipo: no se encontró el host de Tailscale. Comprueba su nombre MagicDNS o dirección IPv4 y que ambos equipos estén en la misma tailnet."
        }
        "Other computer: could not connect over Tailscale. On the other computer, run dimcode share enable, dimcode share method tailscale on, and dimcode share tailscale allow <this node or tag>." => {
            "Otro equipo: no se pudo conectar por Tailscale. En el otro equipo, ejecuta dimcode share enable, dimcode share method tailscale on y dimcode share tailscale allow <este nodo o etiqueta>."
        }
        "Other computer: incompatible Dim sharing version. Update dimcode on both computers." => {
            "Otro equipo: versión incompatible de uso compartido de Dim. Actualiza dimcode en ambos equipos."
        }
        "Other computer: saved computer identity changed. Press Ctrl+X on the computer to forget its pairing, then pair again." => {
            "Otro equipo: la identidad guardada del equipo cambió. Pulsa Ctrl+X en el equipo para olvidar su vinculación y vuelve a vincularlo."
        }
        "Live now" => "Activas ahora",
        "Live now ({count})" => "Activas ahora ({count})",
        "Loading live sessions..." => "Cargando sesiones activas...",
        "No sessions are running on this computer." => "No hay sesiones activas en este equipo.",
        "No sessions are running on {name}." => "No hay sesiones activas en {name}.",
        "Live sessions are not available on this server version." => {
            "Las sesiones activas no están disponibles en esta versión del servidor."
        }
        "Enter attach · Ctrl+R refresh · Esc back" => {
            "Intro conectar · Ctrl+R actualizar · Esc volver"
        }
        "attached" => "conectada",
        "(current)" => "(actual)",
        "Enter a path…" => "Introducir una ruta…",
        "Computer address" => "Dirección del equipo",
        "Directory path" => "Ruta del directorio",
        "Remember on this computer" => "Recordar en este equipo",
        "Enter confirm · Esc back" => "Intro confirmar · Esc volver",
        "choose a computer and session" => "elegir un equipo y una sesión",
        "Finding computers…" => "Buscando equipos…",
        "No computers" => "No hay equipos",
        "This computer" => "Este equipo",
        "Remote access" => "Acceso remoto",
        "Allow connections to this computer" => "Permitir conexiones a este equipo",
        "Computer name" => "Nombre del equipo",
        "Addresses" => "Direcciones",
        "y confirm · Esc cancel" => "y confirmar · Esc cancelar",
        "Enter save · Esc cancel" => "Enter guardar · Esc cancelar",
        "Loading…" => "Cargando…",
        "Beginning of conversation" => "Inicio de la conversación",
        "Tab / Enter complete" => "Tab / Enter completar",
        "Queue" => "Cola",
        "Export session" => "Exportar sesión",
        "Enter steer · x delete held · Esc close" => {
            "Enter steer · x eliminar mensaje retenido · Esc cerrar"
        }
        "No queued messages." => "No hay mensajes en cola.",
        "Held · awaiting application" => "Retenido · pendiente de aplicación",
        "Held" => "Retenido",
        "Unread" => "Sin leer",
        "Enter export · Esc cancel" => "Enter exportar · Esc cancelar",
        "Messages with attachments stay queued; use /queue to steer or delete them" => {
            "Los mensajes con archivos adjuntos permanecen en cola; usa /queue para hacer steer o eliminarlos"
        }
        "/queue · Shift+← edit last · empty: {key} steer · Ctrl+Enter send now" => {
            "/queue · Shift+← editar última · borrador vacío: {key} para steer · Ctrl+Enter envía ya"
        }
        "+{count} more · {hint}" => "+{count} más · {hint}",
        "steer or delete queued messages" => "hacer steer con mensajes en cola o eliminarlos",
        "export this conversation" => "exportar esta conversación",
        "copy the last assistant message as Markdown" => {
            "copiar el último mensaje del asistente en Markdown"
        }
        "No assistant message to copy." => "No hay ningún mensaje del asistente que copiar.",
        "Copied the last assistant message as Markdown." => {
            "Se ha copiado el último mensaje del asistente en Markdown."
        }
        "Copy request sent to terminal." => "Se ha enviado la solicitud de copia al terminal.",
        "Could not copy: clipboard unavailable." => {
            "No se pudo copiar: el portapapeles no está disponible."
        }
        "Usage: /copy" => "Uso: /copy",
        "The centre moved before /copy ran; nothing was copied" => {
            "La vista cambió antes de ejecutar /copy. No se copió nada."
        }
        "That message has already left the queue." => "Ese mensaje ya ha salido de la cola.",
        "Exported {format}: {path}" => "Exportado {format}: {path}",
        "Enter output / interrupt member · x stop command · Esc close" => {
            "Enter salida / interrumpir miembro · x parar comando · Esc cerrar"
        }
        "Enter output / interrupt member · x stop command · Ctrl+X stop all · Esc close" => {
            "Enter salida / interrumpir miembro · x parar comando · Ctrl+X parar todo · Esc cerrar"
        }
        "Loading branch history... Stop-all unavailable" => {
            "Cargando historial de ramas… Parar todo no disponible"
        }
        "Branch history failed; reopen to retry" => {
            "Falló historial de ramas; reabre para reintentar"
        }
        "Branch history is incomplete; stop-all unavailable" => {
            "Historial de ramas incompleto; parar todo no disponible"
        }
        "Running" => "En curso",
        "Lines" => "Líneas",
        "Enter show · p continue from here · x end it · Esc close" => {
            "Enter ver · p continuar desde aquí · x terminar · Esc cerrar"
        }
        "Main line" => "línea principal",
        "Start" => "inicio",
        "the default branch and the lines it continues from stay open; continue on another line first" => {
            "La rama predeterminada y las líneas de las que continúa no se cierran; continúa primero en otra línea"
        }
        "The old default branch stays open and keeps the lines it opened. The root keeps its own right to open a line in either direction." => {
            "La rama predeterminada anterior sigue abierta y conserva las líneas que abrió. La raíz conserva su propio derecho a abrir una línea en ambas direcciones."
        }
        "The old default branch stays open and keeps the lines it opened. The two lines swap the right to open a line." => {
            "La rama predeterminada anterior sigue abierta y conserva las líneas que abrió. Las dos líneas intercambian el derecho a abrir una."
        }
        "This session has no lines." => "Esta sesión no tiene líneas.",
        "No matching lines." => "Ninguna línea coincide.",
        "the session itself" => "la propia sesión",
        "working" => "trabajando",
        "ended itself" => "se terminó",
        "ended by an operation" => "terminada por una operación",
        "ended with {id}" => "terminada con {id}",
        "creation failed" => "creación fallida",
        "shown" => "mostrada",
        "line" => "línea",
        "line {id}" => "línea {id}",
        "jump to a message of the shown line" => "saltar a un mensaje de la línea mostrada",
        "Timeline" => "Cronología",
        "Enter actions · Esc close" => "Enter acciones · Esc cerrar",
        "Timeline actions" => "Acciones de cronología",
        "↑↓ select · Enter confirm · Esc cancel" => {
            "↑↓ elegir · Enter confirmar · Esc cancelar"
        }
        "Jump to message" => "Ir al mensaje",
        "Edit as a new draft" => "Editar como nuevo borrador",
        "Quote message" => "Citar mensaje",
        "Create branch from here" => "Crear rama desde aquí",
        "Before this message" => "Antes de este mensaje",
        "Fork session" => "Bifurcar sesión",
        "1. Create fork" => "1. Crear bifurcación",
        "2. Cancel" => "2. Cancelar",
        "Creates a new session; the current session stays unchanged." => {
            "Crea una sesión nueva; la actual permanece sin cambios."
        }
        "No messages yet." => "Aún no hay mensajes.",
        "Already on screen above; /tui jumps to it" => "Ya está arriba; /tui salta hasta él",
        "{count} earlier messages · Enter or click to load" => {
            "{count} mensajes anteriores · Enter o clic para cargar"
        }
        "follow, talk to and end this session's lines" => {
            "seguir, hablar y terminar las líneas de esta sesión"
        }
        "End line {id}?" => "¿Terminar la línea {id}?",
        "y end it" => "y terminar",
        "n cancel" => "n cancelar",
        "main is the session itself; a line ends, main does not" => {
            "main es la propia sesión; una línea termina, main no"
        }
        "Line has ended:" => "La línea ha terminado:",
        "Esc close" => "Esc cerrar",
        "/{name} needs {argument}" => "/{name} necesita {argument}",
        "/{name} takes text only; remove {label} to send" => {
            "/{name} solo admite texto; quita {label} para enviar"
        }
        "e edit · b branch · f fork" => "e editar · b rama · f bifurcar",
        "[Copy]" => "[Copiar]",
        "[Copy with attachments]" => "[Copiar con adjuntos]",
        "e edit" => "e editar",
        "Fork the session before “{message}”?" => "¿Bifurcar la sesión antes de «{message}»?",
        "Fork the session after the last turn?" => "¿Bifurcar la sesión tras el último turno?",
        "⑂ new line from {id} · Esc cancel" => "⑂ nueva línea desde {id} · Esc cancelar",
        "⑂ new line from {id}" => "⑂ nueva línea desde {id}",
        "Title (optional)" => "Título (opcional)",
        "Task" => "Tarea",
        "Tab switch field · Enter open · Esc cancel" => {
            "Tab cambiar campo · Enter abrir · Esc cancelar"
        }
        "Line title must be a single line" => "El título de la línea debe ser de una sola línea",
        "Line title must be at most {limit} characters" => {
            "El título de la línea debe tener como máximo {limit} caracteres"
        }
        "A fork copies main; b opens a line here" => {
            "Una bifurcación copia main; b abre una línea aquí"
        }
        "A line opens from text; images and files were not included" => {
            "Una línea se abre con texto; no se incluyeron imágenes ni archivos"
        }
        "No finished turn to cut at yet" => "Aún no hay un turno terminado donde cortar",
        "forked {id} · {count} messages" => "bifurcada {id} · {count} mensajes",
        "after message {count}" => "después del mensaje {count}",
        "open a line from the end of the shown line" => {
            "abrir una línea desde el final de la línea mostrada"
        }
        "fork the session at its last finished turn" => {
            "bifurcar la sesión en su último turno terminado"
        }
        "rename this session" => "renombrar esta sesión",
        "Renamed to {title}" => "Renombrada a {title}",
        "The Session is now untitled." => "La sesión ya no tiene título.",
        "The report preview expired. Prepare it again." => {
            "La vista previa del informe ha caducado. Prepárala de nuevo."
        }
        "This daemon does not support renaming Sessions" => {
            "Este daemon no admite renombrar sesiones"
        }
        "Renaming failed" => "Error al renombrar",
        "Delete \"{name}\"?" => "¿Eliminar «{name}»?",
        "Deleted {name}." => "{name} eliminada.",
        "Nothing was removed: no stored Session {name}." => {
            "No se eliminó nada: no hay ninguna sesión guardada {name}."
        }
        "Delete failed" => "Error al eliminar",
        "This daemon does not support deleting Sessions" => {
            "Este daemon no admite eliminar sesiones"
        }
        "Starting" => "Iniciando",
        "Delegation result" => "Resultado de delegación",
        "Enter details · x stop selected · Ctrl+X stop all · Esc close" => {
            "Enter detalles · x parar selección · Ctrl+X parar todo · Esc cerrar"
        }
        "x interrupt member · Esc back" => "x interrumpir miembro · Esc volver",
        "read-only" => "solo lectura",
        "Member Session" => "Sesión de miembro",
        "Loading conversation..." => "Cargando conversación…",
        "No conversation yet" => "Sin conversación aún",
        "Observing conversation" => "Observando conversación",
        "Conversation unavailable" => "Conversación no disponible",
        "Session closed" => "Sesión cerrada",
        "Member conversation" => "Conversación de miembro",
        "x stop command · Esc back" => "x parar comando · Esc volver",
        "x stop command · Esc close" => "x parar comando · Esc cerrar",
        "x stop workflow · Esc close" => "x parar workflow · Esc cerrar",
        "Esc back" => "Esc volver",
        "Tail preview - last 2,000 lines / 50 KiB" => "Final - últimas 2000 líneas / 50 KiB",
        "Loading output..." => "Cargando salida…",
        "No output yet" => "Sin salida aún",
        "Live output unavailable" => "Salida en vivo no disponible",
        "Live output unavailable in this profile" => "Salida en vivo no disponible en este perfil",
        "Output read failed" => "Error al leer salida",
        "Completed" => "Completado",
        "Failed" => "Fallido",
        "Cancelled" => "Cancelado",
        "workflow" => "workflow",
        "Stopping" => "Parando",
        "Stopped" => "Detenido",
        "Interrupted" => "Interrumpido",
        "last observed" => "última observación",
        "Loading Workflow runs... Stop-all unavailable" => {
            "Cargando ejecuciones de Workflow… Parar todo no disponible"
        }
        "Workflow: last observed; refresh failed, reopen to retry" => {
            "Workflow: última observación; error al actualizar, reabre para reintentar"
        }
        "Workflow runs unavailable; reopen to retry" => {
            "Ejecuciones de Workflow no disponibles; reabre y reintenta"
        }
        "The selected Workflow run is no longer available" => {
            "Ejecución de Workflow elegida ya no disponible"
        }
        "Workflow inventory is incomplete; stop-all unavailable" => {
            "Inventario de Workflow incompleto; parar todo no disponible"
        }
        "Workflow stop unavailable" => "No se puede parar Workflow",
        "Run no longer available; last observed record" => {
            "Ejecución ya no disponible; último registro observado"
        }
        "x stop workflow · Esc back" => "x parar workflow · Esc volver",
        "Run" => "Ejecución",
        "Source" => "Origen",
        "Stages" => "Etapas",
        "result" => "resultado",
        "Log" => "Registro",
        "Report" => "Informe",
        "waiting" => "esperando",
        "launching" => "lanzando",
        "completed" => "completado",
        "failed" => "fallido",
        "stopped" => "detenido",
        "skipped" => "omitido",
        "lost" => "perdido",
        "none" => "ninguno",
        "pending" => "pendiente",
        "delivered" => "entregado",
        "undeliverable" => "no entregable",
        "Agent is starting; no member Session to stop yet" => {
            "Agente iniciando; aún sin Sesión de miembro que parar"
        }
        "Provider members are controlled by the leader; no stop here" => {
            "El líder controla los miembros del proveedor; no se paran aquí"
        }
        "Provider members have no conversation to open here" => {
            "Miembros del proveedor sin conversación que abrir aquí"
        }
        "That delegation is no longer in this transcript" => {
            "Esa delegación ya no está en la transcripción"
        }
        "Member model" => "Modelo de miembro",
        "No model observed" => "Sin modelo observado",
        "Observing member..." => "Observando miembro…",
        "{model} (observation unavailable)" => "{model} (observación no disponible)",
        "{model} (Session closed)" => "{model} (Sesión cerrada)",
        "{model} (last observed)" => "{model} (última observación)",
        "Agent: {name}" => "Agente: {name}",
        "Provider member: {name}" => "Miembro del proveedor: {name}",
        "Task: {task}" => "Tarea: {task}",
        "Activity: {activity}" => "Actividad: {activity}",
        "Activity: not observed on this attachment" => "Actividad: no observada en esta conexión",
        "Result: {result}" => "Resultado: {result}",
        "Controlled by the leader" => "Controlado por el líder",
        "› Open member conversation" => "› Abrir conversación del miembro",
        "Not started" => "Sin iniciar",
        "Reason: {reason}" => "Motivo: {reason}",
        "Copied to clipboard" => "Copiado al portapapeles",
        "Copy shortened for privacy." => "Copia abreviada por privacidad.",
        "Opened link" => "Enlace abierto",
        "Link: {url}" => "Enlace: {url}",
        "Not available" => "No disponible",
        "Compaction window" => "Ventana de compactación",
        "Enter edit · r reset" => "Enter editar · r restablecer",
        "↑↓ move · Esc close" => "↑↓ mover · Esc cerrar",
        "Compaction window: {error}" => "Ventana de compactación: {error}",
        "Enter save the saved preference · Esc cancel" => {
            "Enter guardar la preferencia guardada · Esc cancelar"
        }
        "set at startup" => "establecido al iniciar",
        "raised to the floor" => "elevado al mínimo",
        "over capacity" => "sobre la capacidad",
        "{effective} · saved {literal} ({reason})" => {
            "{effective} · guardado {literal} ({reason})"
        }
        "Compaction settings are not available" => {
            "Los ajustes de compactación no están disponibles"
        }
        "Compaction window {configured} raised to the shaping floor {tokens} for the current model" => {
            "Ventana de compactación {configured} elevada al suelo de forma {tokens} para el modelo actual"
        }
        "files changed  {count}" => "archivos cambiados  {count}",
        "active session" => "sesión activa",
        "new-session draft" => "borrador de nueva sesión",
        "Tool approvals: {title} ({target})" => "Aprobaciones: {title} ({target})",
        "Reconnecting to App Server…" => "Reconectando al App Server…",
        "Reconnecting to App Server… draft kept" => {
            "Reconectando al App Server… borrador guardado"
        }
        "Reconnected to App Server." => "Reconectado al App Server.",
        "Reconnected to App Server; previous turn interrupted. Continue below." => {
            "Reconectado al App Server; el turno anterior se interrumpió. Continúa abajo."
        }
        "Disconnected · draft kept" => "Desconectado · borrador guardado",
        "The App Server closed this interface: {reason}" => {
            "El App Server cerró esta interfaz: {reason}"
        }
        "Could not open this Session; draft kept. Exit and run: {command}" => {
            "No se puede abrir esta Sesión; borrador guardado. Sal y ejecuta: {command}"
        }
        "Could not open this Session; draft kept. Exit and resume this Session." => {
            "No se puede abrir esta Sesión; borrador guardado. Sal y reanuda esta Sesión."
        }
        "Could not open this Session; draft kept. Exit and start again." => {
            "No se puede abrir esta Sesión; borrador guardado. Sal y vuelve a empezar."
        }
        "Could not open this Session · draft kept" => {
            "No se puede abrir esta Sesión · borrador guardado"
        }
        "Disconnected; draft kept. Exit and resume this Session." => {
            "Desconectado; borrador guardado. Sal y reanuda esta Sesión."
        }
        "Cannot open this Session; draft kept." => {
            "No se puede abrir esta Sesión; borrador guardado."
        }
        "Disconnected; draft kept. Exit and run: {command}" => {
            "Desconectado; borrador guardado. Sal y ejecuta: {command}"
        }
        "Disconnected; command outcome unknown" => {
            "Desconectado; resultado del comando desconocido"
        }
        "Message queued" => "Mensaje en cola",
        "Run a shell command · Esc to exit" => "Ejecutar comando shell · Esc salir",
        "! shell mode" => "! modo shell",
        "!! shell mode · not sent to the model" => "!! modo shell · no se envía al modelo",
        "Leave shell mode to quote a message" => "Sal del modo shell para citar",
        "A shell command is already running" => "Ya hay un comando shell en curso",
        "Running… · Ctrl+C to interrupt · {seconds}s" => {
            "Ejecutando… · Ctrl+C interrumpir · {seconds}s"
        }
        "exit code {code}" => "código de salida {code}",
        "killed by {signal}" => "terminado por {signal}",
        "interrupted" => "interrumpido",
        "done" => "hecho",
        "failed: {reason}" => "error: {reason}",
        "Shell output was not recorded: {reason}" => "Salida del shell no registrada: {reason}",
        "Shell: {reason}" => "Shell: {reason}",
        "Reading clipboard…" => "Leyendo portapapeles…",
        "Reading image…" => "Leyendo imagen…",
        "Wait for the image insertion before sending" => {
            "Espera a que se inserte la imagen antes de enviar"
        }
        "The image could not be read" => "No se pudo leer la imagen",
        "An image is still being inserted; paste again when it is in" => {
            "Se está insertando una imagen; pega de nuevo cuando termine"
        }
        "The clipboard is still being inserted; paste again when it is in" => {
            "Se está insertando el portapapeles; pega de nuevo cuando termine"
        }
        "Clipboard: {reason}" => "Portapapeles: {reason}",
        "Wait for clipboard insertion before sending" => {
            "Espera a pegar el portapapeles antes de enviar"
        }
        "A submission accepts at most 20 images" => "Máximo 20 imágenes por envío",
        "first frame" => "solo el primer fotograma",
        "re-encoded" => "recodificada",
        "The current model does not accept images; remove {label} to send" => {
            "El modelo actual no admite imágenes; quita {label} para enviar"
        }
        "Files" => "Archivos",
        "Searching…" => "Buscando…",
        "type filter · enter select · esc back · closes at /" => {
            "escribe filtro · enter elegir · esc atrás · cierra en /"
        }
        "↑↓ select · enter/tab insert · esc close" => {
            "↑↓ elegir · enter/tab insertar · esc cerrar"
        }
        "not sent to the model" => "no se envía al modelo",
        "… {count} more lines" => "… {count} líneas más",
        "… {count} earlier lines" => "… {count} líneas anteriores",
        "Interrupt requested; Ctrl+C again to exit" => {
            "Interrupción solicitada; Ctrl+C de nuevo para salir"
        }
        "Press Ctrl+C again to exit" => "Ctrl+C otra vez para salir",
        "User interrupted the run." => "Interrumpido por el usuario.",
        "Could not save the language: {error}" => "No se pudo guardar el idioma: {error}",
        "Language set to {locale}" => "Idioma: {locale}",
        "Language set to system default" => "Idioma: predeterminado del sistema",
        "Connected {provider}" => "{provider} conectado",
        "Opened {url}" => "Abierto {url}",
        "Tool details not saved: {error}" => "Detalles no guardados: {error}",
        "Thinking details not saved: {error}" => "Detalles de razonamiento no guardados: {error}",
        "/{name} needs a session — send a message first" => {
            "/{name} requiere sesión: envía un mensaje primero"
        }
        "Nothing is running" => "Nada en ejecución",
        "No queued message" => "Sin mensajes en cola",
        "Only in fullscreen (/tui)" => "Solo en pantalla completa (/tui)",
        "new session" => "nueva sesión",
        "resumed {id} · {count} messages" => "reanudada {id} · {count} mensajes",
        "Earlier messages · {key}" => "Mensajes anteriores · {key}",
        "Clears terminal output from before Dim started" => {
            "Borra la salida del terminal anterior al inicio de Dim"
        }
        "Error: {message}" => "Error: {message}",
        "working…  {elapsed}" => "trabajando…  {elapsed}",
        "thinking…  {elapsed}" => "pensando…  {elapsed}",
        "Ask anything... · Ctrl+J newline" => "Pregunta algo… · Ctrl+J nueva línea",
        "Earlier history · {id} · {count} messages" => {
            "Historial anterior · {id} · {count} mensajes"
        }
        "No active session" => "Sin sesión activa",
        "answer required" => "respuesta requerida",
        "permission required" => "permiso requerido",
        "shift+← edit last · ctrl+s steer now" => {
            "shift+← editar la última · ctrl+s steer ahora"
        }
        "+{count} more · shift+← edit last · ctrl+s steer now" => {
            "+{count} más · shift+← editar la última · ctrl+s steer ahora"
        }
        "Queue ({count})" => "Cola ({count})",
        "Thinking…" => "Pensando…",
        "Thought" => "Pensado",
        "Thought for {duration}" => "Pensó {duration}",
        "Welcome to DIM {version}!" => "¡Bienvenido a DIM {version}!",
        "Type / for commands · Ctrl+P for the palette" => {
            "Escribe / para comandos · Ctrl+P paleta"
        }
        "Workspace" => "Área de trabajo",
        "Git branch" => "Rama de Git",
        "Bye!" => "¡Adiós!",
        "DIM Web is ready" => "DIM Web listo",
        "Opened in your browser" => "Abierto en el navegador",
        "Open the sign-in link below" => "Abre el enlace de acceso de abajo",
        "Web" => "Web",
        "Sign-in link:" => "Enlace de acceso:",
        "Resume" => "Reanudar",
        "Press Ctrl+C to stop the Web workspace." => {
            "Pulsa Ctrl+C para parar el área de trabajo Web."
        }
        "Feedback or ideas? Join us on Discord:" => {
            "¿Tienes comentarios o ideas? Únete a nosotros en Discord:"
        }
        "To resume this session:" => "Para reanudar esta sesión:",

        "start a new session" => "iniciar nueva sesión",
        "show or set the reasoning effort" => "ver o ajustar esfuerzo de razonamiento",
        "show or set the priority service tier (on|off)" => {
            "ver o ajustar nivel de servicio prioritario (on|off)"
        }
        "list agents or switch this session's agent" => {
            "listar agentes o cambiar el de esta sesión"
        }
        "list MCP servers, sign in or out (login|logout ID)" => {
            "listar servidores MCP, iniciar/cerrar sesión (login|logout ID)"
        }
        "resume a previous session" => "reanudar sesión anterior",
        "turn the web interface on or off" => "activar o desactivar la interfaz web",
        "show the context window usage" => "ver uso de la ventana de contexto",
        "interrupt the run" => "interrumpir ejecución",
        "steer with the next queued message" => "steer con el próximo mensaje en cola",
        "scroll to the top" => "ir al principio",
        "scroll to the bottom" => "ir al final",
        "pick an earlier message to edit or quote" => "elegir mensaje anterior para editar o citar",
        "cycle tool details and compaction summaries" => {
            "alternar detalles de herramientas y resúmenes de compactación"
        }
        "switch between fullscreen and scrollback" => "alternar pantalla completa y desplazamiento",
        "switch theme" => "cambiar tema",
        "switch language" => "cambiar idioma",
        "select a model" => "elegir modelo",
        "connect a provider" => "conectar proveedor",
        "sign in to DimAgent" => "iniciar sesión en DimAgent",
        "DimAgent account · usage · sign out" => "cuenta DimAgent · uso · cerrar sesión",
        "configure tool approvals" => "configurar aprobaciones",
        "choose ask or full access" => "elegir preguntar o acceso total",
        "open settings" => "abrir ajustes",
        "exit" => "salir",

        "Default for new sessions in {folder}: {model}" => {
            "Modelo por defecto para sesiones nuevas en {folder}: {model}"
        }
        "Default for new sessions: {model}" => "Modelo por defecto para sesiones nuevas: {model}",
        "Enter select · Esc clear/close" => "Enter elegir · Esc borrar/cerrar",
        "esc close" => "esc cerrar",
        "Suggestions" => "Sugerencias",
        "Skills" => "Skills",
        "Skill loaded: {name}" => "Skill cargado: {name}",
        "Hook context · {count} line" => "Contexto del hook · {count} línea",
        "Hook context · {count} lines" => "Contexto del hook · {count} líneas",
        "Stop hook follow-up · {count} line" => "Seguimiento del hook Stop · {count} línea",
        "Stop hook follow-up · {count} lines" => "Seguimiento del hook Stop · {count} líneas",
        "Commands" => "Comandos",
        "Command Palette" => "Paleta de comandos",
        "No matches" => "Sin coincidencias",

        "[Text: {preview} ({count} chars)]" => "[Texto: {preview} ({count} caracteres)]",
        "[... {count} lines]" => "[… {count} líneas]",
        "pasted text" => "texto pegado",

        "on" => "sí",
        "off" => "no",
        "Interface" => "Interfaz",
        "Theme" => "Tema",
        "Language" => "Idioma",
        "Startup UI form" => "Interfaz al iniciar",
        "Default send mode" => "Modo de envío predeterminado",
        "fullscreen" => "pantalla completa",
        "scrollback" => "desplazamiento",
        "Tool details" => "Detalles de herramientas",
        "Thinking details" => "Detalles de razonamiento",
        "expanded" => "expandido",
        "collapsed" => "contraído",
        "Mouse" => "Ratón",
        "Permissions" => "Permisos",
        "Tool approvals" => "Aprobaciones",
        "Execution" => "Ejecución",
        "Models" => "Modelos",
        "Settings" => "Ajustes",
        "↑↓ move · Enter select · ←→/Space change · Esc close" => {
            "↑↓ mover · Enter elegir · ←→/Space cambiar · Esc cerrar"
        }

        "↑↓ preview · Enter save · Esc restore" => {
            "↑↓ vista previa · Enter guardar · Esc restaurar"
        }
        "System default ({locale})" => "Del sistema ({locale})",

        "↑↓ preview · Enter apply · Esc cancel" => {
            "↑↓ vista previa · Enter aplicar · Esc cancelar"
        }
        "System" => "Sistema",
        "Could not save the theme: {error}" => "No se pudo guardar el tema: {error}",

        "Sessions" => "Sesiones",
        "Recent sessions unavailable: {error}" => "Sesiones recientes no disponibles: {error}",
        "An attachment is still being prepared; wait or cancel it before switching computers." => {
            "Todavía se está preparando un archivo adjunto; espera o cancela antes de cambiar de equipo."
        }
        "Two drafts are still here; clear one before opening the command palette." => {
            "Todavía hay dos borradores; borra uno antes de abrir la paleta de comandos."
        }
        "Sessions · This workspace" => "Sesiones · Este espacio de trabajo",
        "Sessions · This repository" => "Sesiones · Este repositorio",
        "Sessions · All workspaces" => "Sesiones · Todos los espacios de trabajo",
        "No saved sessions in this workspace. Ctrl+S shows more." => {
            "No hay sesiones guardadas en este espacio de trabajo. Ctrl+S muestra más."
        }
        "Enter open · Ctrl+X delete · Ctrl+S scope · Ctrl+R refresh · Esc close" => {
            "Enter abrir · Ctrl+X eliminar · Ctrl+S ámbito · Ctrl+R actualizar · Esc cerrar"
        }
        "Loading sessions..." => "Cargando sesiones…",
        "No saved sessions yet." => "Sin sesiones guardadas aún.",
        "No matching sessions." => "Sin sesiones coincidentes.",
        "now" => "ahora",
        "{count}m ago" => "hace {count} min",
        "{count}h ago" => "hace {count} h",
        "{count}d ago" => "hace {count} d",

        "Select a model" => "Elige un modelo",
        "Loading models..." => "Cargando modelos…",
        "No models available. Connect a provider first." => {
            "Sin modelos. Conecta un proveedor primero."
        }
        "No matching models." => "Sin modelos coincidentes.",
        "current" => "actual",
        "Edit models" => "Editar modelos",
        "{provider}: 1 model unavailable · dimcode models {id}" => {
            "{provider}: 1 modelo no disponible · dimcode models {id}"
        }
        "{provider}: {count} models unavailable · dimcode models {id}" => {
            "{provider}: {count} modelos no disponibles · dimcode models {id}"
        }
        "{provider}: 1 model needs a window · dimcode models {id} --set-missing-limits" => {
            "{provider}: 1 modelo necesita una ventana · dimcode models {id} --set-missing-limits"
        }
        "{provider}: {count} models need a window · dimcode models {id} --set-missing-limits" => {
            "{provider}: {count} modelos necesitan una ventana · dimcode models {id} --set-missing-limits"
        }
        "{provider}: no models · dimcode models {id} --refresh" => {
            "{provider}: sin modelos · dimcode models {id} --refresh"
        }
        "{provider}: no models · add a model with provider.models.create" => {
            "{provider}: sin modelos · añade un modelo con provider.models.create"
        }
        "{provider}: {unavailable} unavailable and {disabled} disabled · dimcode models {id}" => {
            "{provider}: {unavailable} no disponibles y {disabled} desactivados · dimcode models {id}"
        }
        "{provider}: catalog unreadable · dimcode models {id}" => {
            "{provider}: catálogo ilegible · dimcode models {id}"
        }
        "A model whose limits are undeclared cannot be selected; declare them with dimcode models {id} --set-missing-limits --context-window N --max-output-tokens N." => {
            "Un modelo cuyos límites no están declarados no se puede seleccionar; decláralos con dimcode models {id} --set-missing-limits --context-window N --max-output-tokens N."
        }
        "Declare them with dimcode models {provider} --set-limits {model} --context-window N --max-output-tokens N." => {
            "Decláralos con dimcode models {provider} --set-limits {model} --context-window N --max-output-tokens N."
        }
        "No cached catalog. Sign in and run models PROVIDER --refresh." => {
            "Sin catálogo en caché. Inicia sesión y ejecuta models PROVIDER --refresh."
        }
        "Saved model preferences cleared" => "Preferencias de modelo guardadas borradas",
        "{provider}: 1 model disabled · dimcode models {id}" => {
            "{provider}: 1 modelo desactivado · dimcode models {id}"
        }
        "{provider}: {count} models disabled · dimcode models {id}" => {
            "{provider}: {count} modelos desactivados · dimcode models {id}"
        }
        "No models. Run dimcode models {id} --refresh to list them." => {
            "Sin modelos. Ejecuta dimcode models {id} --refresh para verlos."
        }
        "No models. The provider listed none." => "Sin modelos. El proveedor no enumeró ninguno.",
        "Enter select · Esc back" => "Enter elegir · Esc volver",
        "Subagent models" => "Modelos de subagentes",
        "Subagent models: {policy}" => "Modelos de subagentes: {policy}",
        "Fixed subagent model" => "Modelo fijo de subagente",
        "Agent choice (default)" => "Elección del agente (predeterminado)",
        "Agent choice" => "Elección del agente",
        "Inherit requesting branch" => "Heredar de la rama solicitante",
        "Fixed model" => "Modelo fijo",
        "Applies to new members, including named Agents." => {
            "Para miembros nuevos, incluidos Agentes con nombre."
        }
        "Existing members keep their models." => "Los miembros actuales mantienen su modelo.",
        "Conversation model" => "Modelo de conversación",
        "Selected: {model}" => "Seleccionado: {model}",
        "Model management" => "Gestión de modelos",
        "Manage models" => "Gestionar modelos",
        "1 provider" => "1 proveedor",
        "{count} providers" => "{count} proveedores",
        "ready" => "listo",
        "no models" => "sin modelos",
        "catalog unreadable" => "catálogo ilegible",
        "{count} with missing limits" => "{count} sin límites",
        "{count} unavailable" => "{count} no disponibles",
        "{count} disabled" => "{count} desactivados",
        "{count} without models" => "{count} sin modelos",
        "{count} unreadable" => "{count} ilegibles",
        "{unavailable} unavailable, {disabled} disabled" => {
            "{unavailable} no disponibles, {disabled} desactivados"
        }
        "Enter select + default · ←/→ effort · Tab section · Esc clear/close" => {
            "Enter elegir + predeterminado · ←/→ esfuerzo · Tab sección · Esc borrar/cerrar"
        }
        "Enter change · Tab section · Esc clear/close" => {
            "Enter cambiar · Tab sección · Esc borrar/cerrar"
        }
        "Enter manage · Tab section · Esc clear/close" => {
            "Enter gestionar · Tab sección · Esc borrar/cerrar"
        }
        "Enter manage · Esc back" => "Enter gestionar · Esc volver",
        "unknown" => "desconocido",
        "Subagent model policy saved" => "Política de modelos de subagentes guardada",
        "Subagent model policy changed elsewhere; choose again to reread it" => {
            "Política de modelos de subagentes cambiada en otro sitio; vuelve a elegir para releerla"
        }
        "Subagent model policy: {error}" => "Política de modelos de subagentes: {error}",
        "drawing diagram… {count} lines" => "dibujando diagrama… {count} líneas",
        "Task complete" => "Tarea completada",
        "Background task finished: {label}" => "Tarea en segundo plano completada: {label}",
        "Background task failed: {label}" => "Tarea en segundo plano fallida: {label}",
        "Background task stopped: {label}" => "Tarea en segundo plano detenida: {label}",
        "Background tasks" => "Tareas en segundo plano",
        "Nothing runs in the background." => "No hay nada en segundo plano.",
        "No matching tasks." => "Ninguna tarea coincide.",
        "Permission needed: {tool}" => "Permiso necesario: {tool}",
        "Question waiting for your answer" => "Pregunta pendiente de respuesta",
        "Notify when agent needs you" => "Avisar si el agente te necesita",
        "Show ACP sessions" => "Mostrar sesiones ACP",
        "Prompt suggestion" => "Sugerencia de prompt",
        "Prompt suggestion: {error}" => "Sugerencia de prompt: {error}",
        "Suggestions are paused in this session because offers went unused. Turn them off and on in /settings to resume." => {
            "Las sugerencias están en pausa en esta sesión porque algunas propuestas quedaron sin usar. Desactívalas y vuelve a activarlas en /settings para reanudar."
        }
        "show the key bindings" => "ver atajos de teclado",
        "check for a newer version" => "buscar una versión más reciente",
        "Application keys" => "Atajos de la app",
        "Enter submit when idle · Shift+Enter / Alt+Enter / Ctrl+J newline · ↑↓ history" => {
            "Enter envía sin ejecución activa · Shift+Enter / Alt+Enter / Ctrl+J nueva línea · ↑↓ historial"
        }
        "Running with a draft: Enter {default} · Ctrl+S {alternate}" => {
            "En ejecución con borrador: Enter {default} · Ctrl+S {alternate}"
        }
        "Empty draft: {keys} steer first queued" => {
            "Borrador vacío: {keys} dirige la primera de la cola a la ejecución"
        }
        "Ctrl+P commands · Ctrl+O expand or collapse tools and thinking · Esc interrupt, queued messages return · Shift+← edit last queued" => {
            "Ctrl+P comandos · Ctrl+O expandir o contraer herramientas y pensamiento · Esc interrumpir, los mensajes en cola vuelven · Shift+← editar la última en cola"
        }
        "Reading file" => "Leyendo archivo",
        "Searching" => "Buscando",
        "Editing file" => "Editando archivo",
        "Running command" => "Ejecutando comando",
        "Running tool" => "Ejecutando herramienta",
        "Ctrl+Enter interrupt and send now: the draft and every held message, as one message" => {
            "Ctrl+Enter interrumpe y envía ya: el borrador y todos los mensajes retenidos como uno solo"
        }
        "Send now failed: {error}; the draft was kept" => {
            "Enviar ya falló: {error}; el borrador se conserva"
        }
        "Send now failed: {error}" => "Enviar ya falló: {error}",
        "Send now cancelled; the draft was kept" => "Enviar ya cancelado; el borrador se conserva",
        "Send now is still stopping the run; the draft was kept" => {
            "El envío inmediato aún está deteniendo la ejecución; el borrador se conserva"
        }
        "Send now is stopping the run; paste again when the draft is sent" => {
            "El envío inmediato está deteniendo la ejecución; pega de nuevo cuando el borrador se haya enviado"
        }
        "Send now is waiting for the insertion before sending" => {
            "El envío inmediato espera la inserción antes de enviar"
        }
        "Ctrl+C clear, twice to exit · Ctrl+D exit on an empty draft" => {
            "Ctrl+C borrar, dos veces salir · Ctrl+D salir con borrador vacío"
        }
        "Shift+Tab cycle permissions (composer focused)" => {
            "Shift+Tab cambiar permisos (con el foco en la entrada)"
        }
        "Shift+Tab newer target while picked · Esc return to composer" => {
            "Con selección, Shift+Tab al siguiente elemento más reciente · Esc volver a la entrada"
        }
        "Permission unavailable" => "Permiso no disponible",
        "Fullscreen" => "Pantalla completa",
        "PageUp/PageDown scroll · Home/End top or bottom (empty draft) · Tab pick a message, e edit it, q quote it" => {
            "PageUp/PageDown desplazar · Home/End inicio o final (con el borrador vacío) · Tab elegir mensaje, e editar, q citar"
        }
        "wheel scroll · drag select and copy · click a link to open it, a tool group to expand it" => {
            "rueda desplazar · arrastrar selecciona y copia · clic abre enlaces y expande grupos de herramientas"
        }
        "mouse off (/settings): the terminal selects and copies" => {
            "sin ratón (/settings): el terminal selecciona y copia"
        }
        "Terminal-owned history" => "Historial del terminal",
        "scroll: {value}" => "desplazar: {value}",
        "search: {value}" => "buscar: {value}",
        "copy: {value}" => "copiar: {value}",
        "terminal search" => "búsqueda del terminal",
        "terminal scrollback" => "desplazamiento del terminal",
        "terminal copy" => "copia del terminal",
        "drag to select" => "seleccionar arrastrando",
        "drag or {shortcut}" => "arrastrar o {shortcut}",
        "Compacting context…" => "Comprimiendo el contexto…",
        "Context compacted" => "Contexto comprimido",
        "Context compaction skipped" => "Compresión del contexto omitida",
        "Context compaction failed" => "La compresión del contexto falló",
        "Context compaction cancelled" => "Compresión del contexto cancelada",
        "Context" => "Contexto",
        "Context unavailable until the model answers" => {
            "Contexto no disponible hasta que responda el modelo"
        }
        "Context available after the next model request" => {
            "Contexto disponible tras la próxima solicitud al modelo"
        }
        "Context usage unavailable" => "Uso del contexto no disponible",
        "near the compaction threshold" => "cerca del umbral de compresión",
        "This daemon does not support context compaction" => {
            "Este daemon no admite la compresión del contexto"
        }
        "compact the context of the shown line" => "comprimir el contexto de la línea mostrada",
        "follow or change the shown line's goal" => {
            "seguir o cambiar el objetivo de la línea mostrada"
        }
        "◎ goal active" => "◎ objetivo activo",
        "◎ goal paused" => "◎ objetivo en pausa",
        "Context compacted without a new model summary" => {
            "Contexto compactado sin un nuevo resumen del modelo"
        }
        "missing sections: {parts}" => "secciones faltantes: {parts}",
        "insufficient space: {parts}" => "espacio insuficiente: {parts}",
        "system prompt" => "indicación del sistema",
        "tools" => "herramientas",
        "appended messages" => "mensajes añadidos",
        "keyed baseline" => "línea base con claves",
        "pinned inputs" => "entradas fijadas",
        "digest" => "compendio",
        "summary" => "resumen",
        "The first message was not sent; your new draft was kept." => {
            "El primer mensaje no se envió; se conservó tu nuevo borrador."
        }
        "The App Server is still {server} because other clients are using it; this {client} client uses it too. Run `dimcode daemon stop` when they are done, and the next start runs {client}." => {
            "El App Server sigue siendo {server} porque otros clientes lo están usando; este cliente {client} también lo usa. Ejecuta `dimcode daemon stop` cuando terminen; el próximo inicio ejecutará {client}."
        }
        "The App Server is still {server} because other clients are using it, and it speaks protocol v{protocol}, which this {client} client cannot use. No Session was started. Run `dimcode daemon stop` when they are done, and the next start runs {client}." => {
            "El App Server sigue siendo {server} porque otros clientes lo están usando, y habla el protocolo v{protocol}, que este cliente {client} no puede usar. No se inició ninguna sesión. Ejecuta `dimcode daemon stop` cuando terminen; el próximo inicio ejecutará {client}."
        }
        "The App Server is still {server} because other clients are using it (connections: {connections}, attached Sessions: {attached}, running turns: {running}), and it speaks protocol v{protocol}, which this {client} client cannot use. No Session was started. Run `dimcode daemon stop` when they are done, and the next start runs {client}." => {
            "El App Server sigue siendo {server} porque otros clientes lo están usando (conexiones: {connections}, sesiones adjuntas: {attached}, turnos en ejecución: {running}), y habla el protocolo v{protocol}, que este cliente {client} no puede usar. No se inició ninguna sesión. Ejecuta `dimcode daemon stop` cuando terminen; el próximo inicio ejecutará {client}."
        }
        "The App Server is still {server} because other clients are using it (connections: {connections}, attached Sessions: {attached}, running turns: {running}); this {client} client uses it too. Run `dimcode daemon stop` when they are done, and the next start runs {client}." => {
            "El App Server sigue siendo {server} porque otros clientes lo están usando (conexiones: {connections}, sesiones adjuntas: {attached}, turnos en ejecución: {running}); este cliente {client} también lo usa. Ejecuta `dimcode daemon stop` cuando terminen; el próximo inicio ejecutará {client}."
        }
        "The App Server is still using a different build of {server}. Some features may be unavailable. After active work finishes, exit this client, run `{command}`, then reopen it." => {
            "El App Server sigue usando otra compilación de {server}. Puede que algunas funciones no estén disponibles. Cuando termine el trabajo en curso, sal de este cliente, ejecuta `{command}` y vuelve a abrirlo."
        }
        "The App Server's build could not be verified as this client's. If features are missing after an update, wait for active work to finish, exit this client, run `{command}`, then reopen it." => {
            "No se pudo confirmar que la compilación del App Server sea la de este cliente. Si faltan funciones tras una actualización, espera a que termine el trabajo en curso, sal de este cliente, ejecuta `{command}` y vuelve a abrirlo."
        }
        "Upgrading the local store from format v{from} to v{to}; this can take a while on a large store." => {
            "Se está actualizando el almacén local del formato v{from} al v{to}; esto puede tardar un rato en un almacén grande."
        }
        "Upgrading the local store · {seconds} s · {stage}" => {
            "Actualizando el almacén local · {seconds} s · {stage}"
        }
        "moving retained images into Session files" => {
            "moviendo las imágenes conservadas a archivos de sesión"
        }
        "updating the text index of the rows that changed" => {
            "actualizando el índice de texto de las filas modificadas"
        }
        "checking and committing the upgraded store" => {
            "comprobando y confirmando el almacén actualizado"
        }
        "A prompt save is still in progress" => "Todavía se está guardando un prompt",
        "Base prompt" => "Prompt base",
        "Before/after comparison is unavailable for this record." => {
            "La comparación antes/después no está disponible para este registro."
        }
        "Cancelling generation…" => "Cancelando la generación…",
        "Changes" => "Cambios",
        "Compaction prompt" => "Prompt de compactación",
        "Could not open the share destination" => "No se pudo abrir el destino de uso compartido",
        "Could not save ZIP" => "No se pudo guardar el ZIP",
        "Default: current-session diagnostics only." => {
            "Predeterminado: solo diagnóstico de la sesión actual."
        }
        "Draft a GitHub issue" => "Redactar una issue de GitHub",
        "Email the ZIP to {email}" => "Enviar el ZIP por correo a {email}",
        "Enter apply · Esc back" => "Enter aplicar · Esc volver",
        "This report contains error diagnostics only; session text is unavailable." => {
            "Este informe solo contiene diagnóstico de error; el texto de la sesión no está disponible."
        }
        "Esc back · x stop agent · ↑↓ PgUp PgDn scroll · Home/End jump" => {
            "Esc volver · x parar agente · ↑↓ PgUp PgDn desplazar · Home/End saltar"
        }
        "Esc back · ↑↓ PgUp PgDn scroll · Home/End jump" => {
            "Esc volver · ↑↓ PgUp PgDn desplazar · Home/End saltar"
        }
        "[x] Include chat context (redacted)" => "[x] Incluir contexto del chat (oculto)",
        "[x] Include chat context (not redacted)" => "[x] Incluir contexto del chat (sin ocultar)",
        "[ ] Include chat context" => "[ ] Incluir contexto del chat",
        "[x] Omit recent activity" => "[x] Omitir actividad reciente",
        "[ ] Omit recent activity" => "[ ] Omitir actividad reciente",
        "[x] Omit error codes" => "[x] Omitir códigos de error",
        "[ ] Omit error codes" => "[ ] Omitir códigos de error",
        "[x] Omit correlation IDs" => "[x] Omitir IDs de correlación",
        "[ ] Omit correlation IDs" => "[ ] Omitir IDs de correlación",
        "Save report ZIP locally" => "Guardar ZIP localmente",
        "Includes app version, system info, and session diagnostics; recent activity is included when available." => {
            "Incluye versión de la app, sistema, diagnósticos de la sesión y actividad reciente si disponible."
        }
        "Includes app version, system info, provider errors, and recent activity when available. No chat text." => {
            "Incluye versión de la app, sistema, detalles del error del proveedor y actividad reciente si disponible. Sin chat."
        }
        "No chat text is included; without it the team may be unable to debug the bug." => {
            "No se incluye texto del chat; sin él quizá el equipo no pueda diagnosticar el fallo."
        }
        "Built on your computer. Nothing is sent until you choose to share it." => {
            "Generado en tu equipo. No se envía nada hasta que decidas compartirlo."
        }
        "Includes recent chat messages. Obvious secrets are removed; review before sharing." => {
            "Incluye mensajes recientes del chat. Los secretos evidentes se eliminan; revisa antes de compartir."
        }
        "Includes recent chat messages. Common credentials are still removed; other sensitive text stays. Review before sharing." => {
            "Incluye mensajes recientes del chat. Las credenciales comunes se siguen eliminando; el resto del texto sensible permanece. Revisa antes de compartir."
        }
        "Review the preview before sharing: chat messages may contain sensitive information." => {
            "Revisa la vista previa antes de compartir: el chat puede contener información sensible."
        }
        "Recent activity · no records to include" => {
            "Actividad reciente · sin registros que incluir"
        }
        "Recent activity · included in the diagnostics" => {
            "Actividad reciente · incluida en los diagnósticos"
        }
        "Recent activity · not included in the report" => {
            "Actividad reciente · no incluida en el informe"
        }
        "Recent activity · could not be read" => "Actividad reciente · no se pudo leer",
        "Recent activity · unavailable" => "Actividad reciente · no disponible",
        "Recent activity · no records; only the error is included" => {
            "Actividad reciente · sin registros; solo se incluye el error"
        }
        "Generate report" => "Generar informe",
        "Nothing is uploaded. The ZIP stays on this computer until you share it." => {
            "No se sube nada. El ZIP permanece en este equipo hasta que lo compartas."
        }
        "Generating report…" => "Generando informe…",
        "Give feedback on Discord" => "Dar opinión en Discord",
        "Input" => "Entrada",
        "Invalid report ZIP" => "ZIP de informe no válido",
        "Local generation does not call a model." => {
            "La generación local no llama a ningún modelo."
        }
        "Model · Generate locally" => "Modelo · Generar en local",
        "New" => "Nuevo",
        "No content changes." => "Sin cambios de contenido.",
        "No session to report." => "No hay sesión que informar.",
        "Old" => "Antiguo",
        "Opened Discord" => "Discord abierto",
        "Opened GitHub issue draft" => "Borrador de issue de GitHub abierto",
        "Options" => "Opciones",
        "Prepare report again" => "Preparar el informe de nuevo",
        "Preparing report…" => "Preparando informe…",
        "Prompt saved; applies to new Sessions" => {
            "Prompt guardado; se aplica a las sesiones nuevas"
        }
        "Prompt settings are not available" => "Los ajustes de prompt no están disponibles",
        "Prompts" => "Prompts",
        "Read-only: this agent has finished." => "Solo lectura: este agente ya terminó.",
        "Read-only: you can watch this agent or stop it." => {
            "Solo lectura: puedes observar este agente o pararlo."
        }
        "[x] Redact" => "[x] Ocultar",
        "[ ] Redact" => "[ ] Ocultar",
        "Redact is off. The ZIP may contain sensitive text from recent messages." => {
            "Ocultar está desactivado. El ZIP puede contener texto sensible de mensajes recientes."
        }
        "Refresh report plan" => "Actualizar el plan del informe",
        "Report ready" => "Informe listo",
        "Create an error report" => "Crear un informe de error",
        "More options…" => "Más opciones…",
        "Collapse extra options" => "Ocultar las demás opciones",
        "[x] Sensitive values are redacted (off = keep originals for evaluation)" => {
            "[x] Los valores sensibles están ocultos (desactívalo para conservar los originales al evaluar)"
        }
        "[ ] Not redacted — originals kept for evaluation" => {
            "[ ] Sin ocultar — se conservan los originales para la evaluación"
        }
        "Save ZIP + email draft" => "Guardar ZIP + borrador",
        "Sensitive values are automatically redacted; the report is built on your computer and nothing is sent until you choose to share it." => {
            "Los valores sensibles se ocultan automáticamente; el informe se genera en tu equipo y no se envía nada hasta que decidas compartirlo."
        }
        "The email draft is for investigating this issue only." => {
            "El borrador de correo es solo para investigar este problema."
        }
        "Redaction is off — originals are kept for evaluation; nothing is sent until you choose to share it." => {
            "El ocultamiento está desactivado — se conservan los originales para la evaluación; no se envía nada hasta que decidas compartirlo."
        }
        "Create a session report" => "Crear un informe de la sesión",
        "Resetting {field}; the old text is kept in {path}" => {
            "Restableciendo {field}; el texto antiguo se conserva en {path}"
        }
        "Result" => "Resultado",
        "Run /report to create a report." => "Ejecuta /report para crear un informe.",
        "Running…" => "En curso…",
        "Save ZIP" => "Guardar ZIP",
        "Saved ZIP" => "ZIP guardado",
        "Only diagnostics are included. No chat text." => {
            "Solo se incluye diagnóstico. Sin texto de conversación."
        }
        "This report has no chat text." => "Este informe no incluye texto de conversación.",
        "Conversation included; redaction does not remove all sensitive text." => {
            "Conversación incluida; Ocultar no elimina todo el texto sensible."
        }
        "Conversation included without redaction." => "Conversación incluida sin Ocultar.",
        "Conversation requested; check the updated preview." => {
            "Conversación solicitada; revisa la vista previa actualizada."
        }
        "Report plan included conversation without permission." => {
            "El plan del informe incluyó conversación sin permiso."
        }
        "[ ] Include conversation" => "[ ] Incluir conversación",
        "[x] Include conversation" => "[x] Incluir conversación",
        "Review the ZIP before sharing; it may contain sensitive text." => {
            "Revisa el ZIP antes de compartirlo; puede contener texto sensible."
        }
        "Preview ZIP files" => "Previsualizar archivos del ZIP",
        "Preview pending" => "Vista previa pendiente",
        "Preview unavailable" => "Vista previa no disponible",
        "↑↓/PgUp/PgDn scroll · Esc back" => "↑↓/PgUp/PgDn desplazar · Esc volver",
        "PgUp/PgDn details · ↑↓ move · Enter select · Esc close" => {
            "PgUp/PgDn detalles · ↑↓ mover · Enter seleccionar · Esc cerrar"
        }
        "PgUp/PgDn details · ↑↓ move · Enter/Space select · Esc close" => {
            "PgUp/PgDn detalles · ↑↓ mover · Enter/Espacio elegir · Esc cerrar"
        }
        "No plan preview was generated; the email draft needs a matching preview." => {
            "No hay vista previa del plan con la que verificar; el borrador de correo necesita una vista previa coincidente."
        }
        "Generated files differ from the plan preview. Email is unavailable." => {
            "Los archivos generados difieren de la vista previa del plan. El correo no está disponible."
        }
        "Email unavailable without matching plan and ZIP previews." => {
            "El correo no está disponible sin vistas previas coincidentes del plan y del ZIP."
        }
        "Preview report files" => "Vista previa de los archivos del informe",
        "Email is for investigating this report only, not regression testing." => {
            "El correo solo sirve para investigar este informe, no para pruebas de regresión."
        }
        "Open email draft" => "Abrir borrador de correo",
        "Email details" => "Datos del correo",
        "To: {email}" => "Para: {email}",
        "Subject: {subject}" => "Asunto: {subject}",
        "Attach the saved ZIP manually. If no draft opens, use these details. Nothing was sent." => {
            "Adjunta el ZIP guardado manualmente. Si no se abre un borrador, usa estos datos. No se envió nada."
        }
        "Could not launch email. Compose manually and attach the saved ZIP." => {
            "No se pudo abrir el correo. Redacta el mensaje manualmente y adjunta el ZIP guardado."
        }
        "Compose manually and attach the saved ZIP. Nothing was sent." => {
            "Redacta el mensaje manualmente y adjunta el ZIP guardado. No se envió nada."
        }
        "Saved ZIP missing, unreadable, or changed. Save a new copy." => {
            "El ZIP guardado falta, no se puede leer o ha cambiado. Guarda una copia nueva."
        }
        "Current model" => "Modelo actual",
        "Mail purpose · email text only; it does not change the ZIP" => {
            "Motivo del correo · solo el texto del correo; no cambia el ZIP"
        }
        "Skills instructions" => "Instrucciones de skills",
        "Some options were unsupported." => "Algunas opciones no son compatibles.",
        "Tab also picks tool headers · Enter/Space toggle the focused tool" => {
            "Tab también elige las cabeceras de herramienta · Enter/Espacio abre o cierra la herramienta enfocada"
        }
        "This session is closed and cannot be resumed. Read its stored history with dimcode export {id} using the same --home." => {
            "Esta sesión está cerrada y no se puede reanudar. Lee su historial guardado con dimcode export {id} usando el mismo --home."
        }
        "Turn Redact off to attach recent user/assistant text to ZIP; it may contain sensitive data." => {
            "Desactiva Ocultar para adjuntar al ZIP el texto reciente del usuario y del asistente; puede contener datos sensibles."
        }
        "Updating report plan…" => "Actualizando el plan del informe…",
        "Usage: /report" => "Uso: /report",
        "Waiting for result…" => "Esperando el resultado…",
        "ZIP contents: report.md, diagnostics.json" => {
            "Contenido del ZIP: report.md, diagnostics.json"
        }
        "agent result" => "resultado del agente",
        "built-in" => "integrado",
        "custom" => "personalizado",
        "create a local report for this session" => "crear un informe local de esta sesión",
        "skills replaces the marker and call shape; the skill tool and list stay · r reset" => {
            "skills sustituye el marcador y la forma de llamada; la herramienta skill y su lista se mantienen · r restablecer"
        }
        "… {count} unchanged lines" => "… {count} líneas sin cambios",
        "↑↓ move · Enter edit · r reset · Esc close" => {
            "↑↓ mover · Enter editar · r restablecer · Esc cerrar"
        }
        "↑↓ move · Enter select · ←→/Space change · r reset · Esc close" => {
            "↑↓ mover · Enter elegir · ←→/Espacio cambiar · r restablecer · Esc cerrar"
        }
        "↑↓/Tab move · Enter select · Esc close" => {
            "↑↓/Tab mover · Enter elegir · Esc cerrar"
        }
        "Permission mode" => "Modo de permisos",
        "Related settings" => "Ajustes relacionados",
        "open" => "abrir",
        "User-wide command rules. Allow skips asks, never denials." => {
            "Reglas de comandos para todo el usuario. Permitir salta las preguntas, nunca las denegaciones."
        }
        "keep mode" => "mantener modo",
        "use mode" => "usar modo",
        "Current session; remembered for new sessions. {consequence}" => {
            "Solo la sesión actual; se recuerda para sesiones nuevas. {consequence}"
        }
        "↑↓/Tab move · Enter {action} · Esc close" => {
            "↑↓/Tab mover · Enter {action} · Esc cerrar"
        }
        "Writes and commands denied; external reads may ask." => {
            "Escrituras y comandos denegados; las lecturas externas pueden preguntar."
        }
        "Files and commands run without prompts. Explicit denies remain." => {
            "Archivos y comandos sin confirmación. Las denegaciones explícitas se mantienen."
        }
        "↑↓ move · Enter select · Esc close" => "↑↓ mover · Enter elegir · Esc cerrar",
        "Sandbox is unavailable on this host: {reason}" => {
            "El aislamiento no está disponible en este host: {reason}"
        }
        "Off" => "Desactivado",
        "selected" => "seleccionado",
        "Save" => "Guardar",
        "Reset to defaults" => "Restablecer valores predeterminados",
        "Reload" => "Recargar",
        "Discard edits and read the current settings" => {
            "Descartar los cambios y leer los ajustes actuales"
        }
        "Yes (y)" => "Sí (y)",
        "Cancel (n)" => "Cancelar (n)",
        "y confirm · Enter/Esc cancel" => "y confirmar · Enter/Esc cancelar",
        "On" => "Activado",
        "Sandbox" => "Sandbox",
        "Network access" => "Acceso a la red",
        "switch" => "cambiar",
        "Sandbox off" => "Sandbox desactivado",
        "No network" => "Sin red",
        "Not used in Full access" => "No se aplica en Acceso total",
        "Not used while the sandbox is off" => "No se aplica con el sandbox desactivado",
        "Command sandbox" => "Sandbox de comandos",
        "Command sandbox · all sessions on this computer" => {
            "Sandbox de comandos · todas las sesiones de este equipo"
        }
        "Command sandbox · all sessions on {computer}" => {
            "Sandbox de comandos · todas las sesiones de {computer}"
        }
        "Confines commands in Workspace write and Auto review. Applies to new commands." => {
            "Limita los comandos en los modos de escritura en el espacio de trabajo y revisión automática. Se aplica a comandos nuevos."
        }
        "Network access for sandboxed commands. Applies to new commands." => {
            "Acceso a la red de los comandos en el sandbox. Se aplica a comandos nuevos."
        }
        "The connected server is too old for Auto review. Update Dim there to use it." => {
            "El servidor conectado es demasiado antiguo para la revisión automática. Actualiza Dim en ese equipo."
        }
        "Now: this server keeps commands inside its workspace in every mode." => {
            "Ahora: este servidor limita los comandos a su espacio de trabajo en todos los modos."
        }
        "Confines commands in every mode on this server. Applies to new commands." => {
            "Limita los comandos en todos los modos en este servidor. Se aplica a comandos nuevos."
        }
        "Now: commands run without a sandbox, unless this server confines them to a workspace." => {
            "Ahora: los comandos se ejecutan sin sandbox, salvo que este servidor los limite a un espacio de trabajo."
        }
        "Now: commands run without a sandbox." => "Ahora: los comandos se ejecutan sin sandbox.",
        "Now: commands run without a sandbox; only file tools stay in the workspace." => {
            "Ahora: los comandos se ejecutan sin sandbox; solo las herramientas de archivos se limitan al espacio de trabajo."
        }
        "Now: commands write only the workspace and granted paths, cannot read credentials, and can use the network." => {
            "Ahora: los comandos solo escriben en el espacio de trabajo y las rutas autorizadas, no pueden leer credenciales y pueden usar la red."
        }
        "Now: commands write only the workspace and granted paths, cannot read credentials, and have no network." => {
            "Ahora: los comandos solo escriben en el espacio de trabajo y las rutas autorizadas, no pueden leer credenciales y no tienen red."
        }
        "Workspace and granted paths writable; other risks usually ask." => {
            "Escritura en el espacio de trabajo y rutas autorizadas; otros riesgos suelen preguntar."
        }
        "No sandbox" => "Sin sandbox",
        "Commands refused" => "Comandos rechazados",
        "Write-only sandbox" => "Sandbox solo escritura",
        "On (write-only)" => "Activado (solo escritura)",
        "On (cannot turn off)" => "Activado (no se puede desactivar)",
        "Off (refuses commands)" => "Desactivado (rechaza comandos)",
        "keep on" => "mantener activado",
        "Now: new commands are refused because this server requires strict isolation that this write-only sandbox does not support." => {
            "Ahora: se rechazan los comandos nuevos porque este servidor exige un aislamiento estricto que este sandbox de solo escritura no admite."
        }
        "Now: commands write only the workspace and granted paths and can use the network, but credential reads are not blocked on this host." => {
            "Ahora: los comandos solo escriben en el espacio de trabajo y rutas autorizadas y pueden usar la red, pero la lectura de credenciales no está bloqueada en este host."
        }
        "Now: new commands are refused because this write-only sandbox cannot disable network access." => {
            "Ahora: se rechazan los comandos nuevos porque este sandbox de solo escritura no puede desactivar el acceso a la red."
        }
        "Write-only confinement in Workspace write and Auto review (credential reads are not blocked). Applies to new commands." => {
            "Aislamiento de solo escritura en Escritura del espacio de trabajo y Revisión automática (la lectura de credenciales no está bloqueada). Se aplica a los comandos nuevos."
        }
        "This write-only sandbox cannot disable network access; turning it off refuses commands. Turn it on to run commands." => {
            "Este sandbox de solo escritura no puede desactivar el acceso a la red; desactivarlo rechaza los comandos. Actívalo para ejecutar comandos."
        }
        "This write-only sandbox cannot disable network access; disabling it would refuse commands." => {
            "Este sandbox de solo escritura no puede desactivar el acceso a la red; desactivarlo rechazaría los comandos."
        }
        "Read only" => "Solo lectura",
        "Workspace write" => "Escritura en espacio de trabajo",
        "Auto review" => "Revisión automática",
        "Auto-review model" => "Modelo de revisión automática",
        "Choose the model used for Auto review." => {
            "Elige el modelo usado para la revisión automática."
        }
        "Safe asks are auto-reviewed; risky actions escalate to you with a summary." => {
            "Las solicitudes seguras se revisan automáticamente; las riesgosas se escalan con un resumen."
        }
        "Loading auto-review settings…" => "Cargando configuración de revisión automática…",
        "Follow session model" => "Seguir modelo de la sesión",
        "Fast approval" => "Aprobación rápida",
        "Optional decision model for faster approval checks." => {
            "Modelo de decisión opcional para agilizar las aprobaciones."
        }
        "Auto-review model falls back to manual approval on error or timeout." => {
            "Si ocurre un error o tiempo agotado, pasa a aprobación manual."
        }
        "auto-approved" => "aprobado automáticamente",
        "auto-denied" => "rechazado automáticamente",
        "Agent" => "Agente",
        "agent" => "agente",
        "command" => "comando",
        "ended" => "terminada",
        "Signed in" => "Sesión iniciada",
        "Retry" => "Reintentar",
        "Provider changed; review the retained draft and press Apply again" => {
            "El proveedor cambió; revisa el borrador retenido y pulsa Aplicar otra vez"
        }
        "y allow · a always · n reject · ←→/Tab move · Enter confirm" => {
            "y permitir · a siempre · n denegar · ←→/Tab mover · Enter confirmar"
        }
        "1 subagent" => "1 subagente",
        "{count} subagents" => "{count} subagentes",
        "1 loop" => "1 bucle",
        "{count} loops" => "{count} bucles",
        "Loops unavailable" => "Bucles no disponibles",
        "{field}: {error} Your text is kept in {path}" => {
            "{field}: {error} Tu texto se conserva en {path}"
        }
        "{field}: {error}" => "{field}: {error}",
        "Prompts: {error}" => "Prompts: {error}",
        "Tools" => "Herramientas",
        "Tool mode" => "Modo de herramienta",
        "Normal" => "Normal",
        "Code Mode" => "Modo código",
        "Shell" => "Shell",
        "Paused" => "En pausa",
        "Pausing" => "Pausando",
        "Resuming" => "Reanudando",
        "Activities" => "Actividades",
        "Only the first page of activities is shown" => {
            "Solo se muestra la primera página de actividades"
        }
        "Final result" => "Resultado final",
        "The preview is cut; the run archive holds the whole result" => {
            "La vista previa está recortada; el archivo de la ejecución guarda el resultado completo"
        }
        "No result yet" => "Aún no hay resultado",
        "p pause · r resume · x stop workflow · Esc back" => {
            "p pausar · r reanudar · x detener flujo · Esc volver"
        }
        "p pause · r resume · x stop workflow · Esc close" => {
            "p pausar · r reanudar · x detener flujo · Esc cerrar"
        }
        "manage execution environments" => "administrar entornos de ejecución",
        "Environments" => "Entornos",
        "Enter default/attach · Ctrl+X detach · Ctrl+R refresh · Esc close" => {
            "Enter predeterminado/conectar · Ctrl+X quitar · Ctrl+R actualizar · Esc cerrar"
        }
        "Loading environments…" => "Cargando entornos…",
        "No environments available" => "No hay entornos disponibles",
        "No matching environments" => "No hay entornos coincidentes",
        "New E2B sandbox" => "Nuevo sandbox E2B",
        "Session environments" => "Entornos de la sesión",
        "Available environments" => "Entornos disponibles",
        _ => return None,
    })
}
