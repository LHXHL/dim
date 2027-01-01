pub fn lookup(english: &str) -> Option<&'static str> {
    Some(match english {
        "Done" => "Fertig",
        "Account sharing changed." => "Die Kontofreigabe hat sich geändert.",
        "Dim account remote access" => "Fernzugriff über das Dim-Konto",
        "Add device" => "Gerät hinzufügen",
        "Authorized devices" => "Autorisierte Geräte",
        "Allow connections" => "Verbindungen zulassen",
        "Revoke all local pairings" => "Alle lokalen Kopplungen widerrufen",
        "Disconnect LAN and Tailscale terminals and require pairing again?" => {
            "LAN- und Tailscale-Terminals trennen und erneut koppeln?"
        }
        "Account sharing is unavailable in this build." => {
            "Kontofreigabe ist in dieser Version nicht verfügbar."
        }
        "Authorize and enable" => "Autorisieren und aktivieren",
        "Enable a connection method first." => "Zuerst eine Verbindungsmethode aktivieren.",
        "No authorized devices" => "Keine autorisierten Geräte",
        "Lists Dim-account authorizations only; LAN and Tailscale pairings stay under their own method." => {
            "Listet nur Dim-Konto-Autorisierungen; LAN- und Tailscale-Kopplungen bleiben unter ihrer Methode."
        }
        "Revoke access" => "Zugriff widerrufen",
        "Device authorization" => "Geräteautorisierung",
        "Revoke access?" => "Zugriff widerrufen?",
        "Paired computers" => "Gekoppelte Computer",
        "Paired computer" => "Gekoppelter Computer",
        "Pre-upgrade pairings (shared credential)" => {
            "Kopplungen vor dem Upgrade (gemeinsame Zugangsdaten)"
        }
        "Online" => "Online",
        "Offline" => "Offline",
        "Removing" => "Wird entfernt",
        "Never" => "Nie",
        "LAN / Tailscale" => "LAN / Tailscale",
        "Lists computers paired via LAN or Tailscale." => {
            "Listet über LAN oder Tailscale gekoppelte Computer auf."
        }
        "No paired computers" => "Keine gekoppelten Computer",
        "Method: {method}" => "Methode: {method}",
        "Status: {status}" => "Status: {status}",
        "Paired: {time}" => "Gekoppelt: {time}",
        "Last connected: {time}" => "Zuletzt verbunden: {time}",
        "Remove computer" => "Computer entfernen",
        "Remove computer?" => "Computer entfernen?",
        "Disconnects this computer and requires pairing again. Other paired computers stay connected." => {
            "Trennt diesen Computer und erfordert eine neue Kopplung. Andere gekoppelte Computer bleiben verbunden."
        }
        "Show QR code" => "QR-Code anzeigen",
        "Account invitation" => "Kontoeinladung",
        "Generate a new code" => "Neuen Code erzeugen",
        "Device authorized" => "Gerät autorisiert",
        "Enlarge the terminal to show the QR code." => "Terminal für den QR-Code vergrößern.",
        "Space toggle · Enter open · Esc back" => {
            "Leertaste umschalten · Enter öffnen · Esc zurück"
        }
        "↑↓ move · Enter select · Esc back" => "↑↓ wählen · Enter bestätigen · Esc zurück",
        "Sharing helper stopped." => "Freigabeprozess beendet.",
        "Your Dim plan has expired; Dim-hosted models are unavailable" => {
            "Dein Dim-Abo ist abgelaufen. Von Dim gehostete Modelle sind nicht verfügbar."
        }
        "Renew your Dim plan: {url}" => "Verlängere dein Dim-Abo: {url}",
        "Computers" => "Computer",
        "Reconnect {name}" => "Erneut mit {name} verbinden",
        "Resume this view" => "Ansicht wiederherstellen",
        "Current" => "Aktuell",
        "Ctrl+X forget pairing" => "Ctrl+X Kopplung vergessen",
        "Forget the saved pairing for {name}?" => "Die gespeicherte Kopplung mit {name} vergessen?",
        "Remembered" => "Gespeichert",
        "Pairing required" => "Kopplung erforderlich",
        "New pairing code" => "Neuer Kopplungscode",
        "Pairing code" => "Kopplungscode",
        "Revoke all pairings" => "Alle Kopplungen widerrufen",
        "Disconnect all shared terminals and require pairing again?" => {
            "Alle freigegebenen Terminals trennen und erneut koppeln?"
        }
        "Valid for five minutes and one computer." => {
            "Fünf Minuten lang für einen Computer gültig."
        }
        "Pairing code expired." => "Kopplungscode abgelaufen.",
        "Enter the pairing code shown on the other computer" => {
            "Gib den Kopplungscode vom anderen Computer ein"
        }
        "Pairing code is invalid or expired. Generate a new code on the other computer." => {
            "Kopplungscode ungültig oder abgelaufen. Erzeuge am anderen Computer einen neuen Code."
        }
        "Pairing was reset. Generate a new code on the other computer." => {
            "Kopplung zurückgesetzt. Erzeuge am anderen Computer einen neuen Code."
        }
        "Add by address…" => "Per Adresse hinzufügen…",
        "Connection method" => "Verbindungsart",
        "Backend" => "Backend",
        "Allowed node or tag" => "Zugelassener Knoten oder Tag",
        "Backend (system or node hostname)" => "Backend (system oder Hostname des Knotens)",
        "Pairing" => "Kopplung",
        "Terminal" => "Terminal",
        "Ready" => "Bereit",
        "Starting…" => "Wird gestartet…",
        "Tailscale is not running" => "Tailscale läuft nicht",
        "Sign in to Tailscale" => "Bei Tailscale anmelden",
        "Tailscale node key expired" => "Der Tailscale-Knotenschlüssel ist abgelaufen",
        "Choose an allowed node or tag" => "Zugelassenen Knoten oder Tag wählen",
        "LAN or Tailscale" => "LAN oder Tailscale",
        "Connecting…" => "Verbindung wird hergestellt…",
        "New session…" => "Neue Sitzung…",
        "Choose a directory" => "Verzeichnis wählen",
        "Drives" => "Laufwerke",
        "Parent" => "Übergeordnet",
        "PROJECTS" => "PROJEKTE",
        "RECENT SESSIONS" => "LETZTE SITZUNGEN",
        "1 session · {time}" => "1 Sitzung · {time}",
        "{count} sessions · {time}" => "{count} Sitzungen · {time}",
        "New session in this project" => "Neue Sitzung in diesem Projekt",
        "Enter open · N new session · Esc back" => "Enter öffnen · N neue Sitzung · Esc zurück",
        "Enter open · Esc back" => "Enter öffnen · Esc zurück",
        "Enter open · Ctrl+S start here · Esc back" => {
            "Enter öffnen · Ctrl+S hier starten · Esc zurück"
        }
        "Set TS_AUTHKEY for embedded node" => "TS_AUTHKEY für den integrierten Knoten setzen",
        "No other computers found." => "Keine anderen Computer gefunden.",
        "Other computer: enable sharing (dimcode share enable). LAN discovery uses mDNS on the same network. For Tailscale, run dimcode share method tailscale on, dimcode share tailscale allow <node|tag>, and tag the host with tag:dim-share." => {
            "Anderer Computer: Freigabe aktivieren (dimcode share enable). Die LAN-Suche nutzt mDNS im selben Netzwerk. Für Tailscale dimcode share method tailscale on und dimcode share tailscale allow <node|tag> ausführen und den Host mit tag:dim-share markieren."
        }
        "This computer: start Tailscale (tailscaled) to discover or reach Tailscale computers." => {
            "Dieser Computer: Starte Tailscale (tailscaled), um Tailscale-Computer zu finden oder zu erreichen."
        }
        "This computer: sign in to Tailscale (tailscale up) to discover or reach Tailscale computers." => {
            "Dieser Computer: Melde dich bei Tailscale an (tailscale up), um Tailscale-Computer zu finden oder zu erreichen."
        }
        "This computer: renew the expired Tailscale node key (tailscale up)." => {
            "Dieser Computer: Erneuere den abgelaufenen Tailscale-Knotenschlüssel (tailscale up)."
        }
        "This computer: set TS_AUTHKEY to enroll the embedded Tailscale node, or switch backend to system." => {
            "Dieser Computer: Setze TS_AUTHKEY für den integrierten Tailscale-Knoten oder stelle das Backend auf system um."
        }
        "This computer: Tailscale is ready; peers need tag:dim-share in ACLs for discovery, or use Add by address…." => {
            "Dieser Computer: Tailscale ist bereit; Peers benötigen tag:dim-share in den ACLs zur Erkennung oder nutze „Per Adresse hinzufügen…“."
        }
        "This computer: Tailscale is not running. Start Tailscale (tailscaled) or configure an embedded backend with dimcode share tailscale backend <hostname>." => {
            "Dieser Computer: Tailscale läuft nicht. Starte Tailscale (tailscaled) oder richte mit dimcode share tailscale backend <hostname> ein integriertes Backend ein."
        }
        "This computer: Tailscale is not signed in. Run tailscale up, or set TS_AUTHKEY for an embedded node." => {
            "Dieser Computer: Nicht bei Tailscale angemeldet. Führe tailscale up aus oder setze TS_AUTHKEY für einen integrierten Knoten."
        }
        "This computer: Tailscale node key expired. Run tailscale up to renew it." => {
            "Dieser Computer: Der Tailscale-Knotenschlüssel ist abgelaufen. Führe tailscale up zur Erneuerung aus."
        }
        "This computer: enter the other computer's MagicDNS name instead of a raw Tailscale IPv6 address." => {
            "Dieser Computer: Gib statt einer rohen Tailscale-IPv6-Adresse den MagicDNS-Namen des anderen Computers ein."
        }
        "This computer: enter a Tailscale MagicDNS name or IPv4 address (for example, host.tailnet.ts.net or 100.x.y.z)." => {
            "Dieser Computer: Gib einen Tailscale-MagicDNS-Namen oder eine IPv4-Adresse ein (z. B. host.tailnet.ts.net oder 100.x.y.z)."
        }
        "This computer: embedded Tailscale node needs TS_AUTHKEY to sign in." => {
            "Dieser Computer: Der integrierte Tailscale-Knoten benötigt TS_AUTHKEY zur Anmeldung."
        }
        "Other computer: Tailscale sharing is off. Run dimcode share enable and dimcode share method tailscale on." => {
            "Anderer Computer: Die Tailscale-Freigabe ist aus. Führe dimcode share enable und dimcode share method tailscale on aus."
        }
        "Other computer: allow this computer with dimcode share tailscale allow <this node or tag>." => {
            "Anderer Computer: Erlaube diesen Computer mit dimcode share tailscale allow <dieser Knoten oder Tag>."
        }
        "Other computer: Tailscale host not found. Check its MagicDNS name or IPv4 address and ensure both computers are on the same tailnet." => {
            "Anderer Computer: Tailscale-Host nicht gefunden. Prüfe MagicDNS-Name oder IPv4-Adresse und stelle sicher, dass beide Computer im selben Tailnet sind."
        }
        "Other computer: could not connect over Tailscale. On the other computer, run dimcode share enable, dimcode share method tailscale on, and dimcode share tailscale allow <this node or tag>." => {
            "Anderer Computer: Verbindung über Tailscale fehlgeschlagen. Führe dort dimcode share enable, dimcode share method tailscale on und dimcode share tailscale allow <dieser Knoten oder Tag> aus."
        }
        "Other computer: incompatible Dim sharing version. Update dimcode on both computers." => {
            "Anderer Computer: Inkompatible Dim-Freigabeversion. Aktualisiere dimcode auf beiden Computern."
        }
        "Other computer: saved computer identity changed. Press Ctrl+X on the computer to forget its pairing, then pair again." => {
            "Anderer Computer: Die gespeicherte Computer-Identität hat sich geändert. Drücke Ctrl+X zum Entfernen der Kopplung und kopple erneut."
        }
        "Live now" => "Aktiv",
        "Live now ({count})" => "Aktiv ({count})",
        "Loading live sessions..." => "Aktive Sitzungen werden geladen...",
        "No sessions are running on this computer." => {
            "Auf diesem Computer laufen keine Sitzungen."
        }
        "No sessions are running on {name}." => "Auf {name} laufen keine Sitzungen.",
        "Live sessions are not available on this server version." => {
            "Aktive Sitzungen sind in dieser Serverversion nicht verfügbar."
        }
        "Enter attach · Ctrl+R refresh · Esc back" => {
            "Enter verbinden · Ctrl+R aktualisieren · Esc zurück"
        }
        "attached" => "verbunden",
        "(current)" => "(aktuell)",
        "Enter a path…" => "Pfad eingeben…",
        "Computer address" => "Computeradresse",
        "Directory path" => "Verzeichnispfad",
        "Remember on this computer" => "Auf diesem Computer speichern",
        "Enter confirm · Esc back" => "Enter bestätigen · Esc zurück",
        "choose a computer and session" => "Computer und Sitzung auswählen",
        "Finding computers…" => "Computer werden gesucht…",
        "No computers" => "Keine Computer",
        "This computer" => "Dieser Computer",
        "Remote access" => "Fernzugriff",
        "Allow connections to this computer" => "Verbindungen zu diesem Computer erlauben",
        "Computer name" => "Computername",
        "Addresses" => "Adressen",
        "y confirm · Esc cancel" => "y bestätigen · Esc abbrechen",
        "Enter save · Esc cancel" => "Enter speichern · Esc abbrechen",
        "Loading…" => "Wird geladen…",
        "Beginning of conversation" => "Anfang der Unterhaltung erreicht",
        "Tab / Enter complete" => "Tab / Enter vervollständigen",
        "Queue" => "Warteschlange",
        "Export session" => "Sitzung exportieren",
        "Enter steer · x delete held · Esc close" => {
            "Enter steuern · x zurückgehaltene Nachricht löschen · Esc schließen"
        }
        "No queued messages." => "Keine Nachrichten in der Warteschlange.",
        "Held · awaiting application" => "Zurückgehalten · wartet auf Anwendung",
        "Held" => "Zurückgehalten",
        "Unread" => "Ungelesen",
        "Enter export · Esc cancel" => "Enter exportieren · Esc abbrechen",
        "Messages with attachments stay queued; use /queue to steer or delete them" => {
            "Nachrichten mit Anhängen bleiben in der Warteschlange; mit /queue steuern oder löschen"
        }
        "/queue · Shift+← edit last · empty: {key} steer · Ctrl+Enter send now" => {
            "/queue · Shift+← letzte bearbeiten · bei leerem Entwurf mit {key} steuern · Ctrl+Enter sendet sofort"
        }
        "+{count} more · {hint}" => "+{count} weitere · {hint}",
        "steer or delete queued messages" => {
            "Nachrichten in der Warteschlange steuern oder löschen"
        }
        "export this conversation" => "dieses Gespräch exportieren",
        "copy the last assistant message as Markdown" => {
            "letzte Assistentenantwort als Markdown kopieren"
        }
        "No assistant message to copy." => "Keine Assistentenantwort zum Kopieren vorhanden.",
        "Copied the last assistant message as Markdown." => {
            "Letzte Assistentenantwort als Markdown kopiert."
        }
        "Copy request sent to terminal." => "Kopieranfrage an das Terminal gesendet.",
        "Could not copy: clipboard unavailable." => {
            "Kopieren fehlgeschlagen: Zwischenablage nicht verfügbar."
        }
        "Usage: /copy" => "Verwendung: /copy",
        "The centre moved before /copy ran; nothing was copied" => {
            "Die Ansicht hat vor /copy gewechselt. Es wurde nichts kopiert."
        }
        "That message has already left the queue." => {
            "Diese Nachricht ist nicht mehr in der Warteschlange."
        }
        "Exported {format}: {path}" => "{format} exportiert: {path}",
        "Enter output / interrupt member · x stop command · Esc close" => {
            "Enter Ausgabe/Mitglied unterbrechen · x Befehl stoppen · Esc schließen"
        }
        "Enter output / interrupt member · x stop command · Ctrl+X stop all · Esc close" => {
            "Enter Ausgabe/Mitglied unterbrechen · x Befehl stoppen · Ctrl+X alle stoppen · Esc schließen"
        }
        "Loading branch history... Stop-all unavailable" => {
            "Lade Zweigverlauf… Alle-stoppen nicht verfügbar"
        }
        "Branch history failed; reopen to retry" => "Zweigverlauf fehlgeschlagen; neu öffnen",
        "Branch history is incomplete; stop-all unavailable" => {
            "Zweigverlauf unvollständig; Alle-stoppen nicht verfügbar"
        }
        "Running" => "Läuft",
        "Lines" => "Zweige",
        "Enter show · p continue from here · x end it · Esc close" => {
            "Enter anzeigen · p hier fortsetzen · x beenden · Esc schließen"
        }
        "Main line" => "Hauptzweig",
        "Start" => "Ursprung",
        "the default branch and the lines it continues from stay open; continue on another line first" => {
            "Der Standardzweig und die Zweige, aus denen er fortgeführt wird, bleiben offen; fahre zuerst auf einem anderen Zweig fort"
        }
        "The old default branch stays open and keeps the lines it opened. The root keeps its own right to open a line in either direction." => {
            "Der bisherige Standardzweig bleibt offen und behält die Zweige, die er geöffnet hat. Die Wurzel behält ihr eigenes Recht, in beide Richtungen einen Zweig zu öffnen."
        }
        "The old default branch stays open and keeps the lines it opened. The two lines swap the right to open a line." => {
            "Der bisherige Standardzweig bleibt offen und behält die Zweige, die er geöffnet hat. Die beiden Zweige tauschen das Recht, einen zu öffnen."
        }
        "This session has no lines." => "Diese Sitzung hat keine Zweige.",
        "No matching lines." => "Keine passenden Zweige.",
        "the session itself" => "die Sitzung selbst",
        "working" => "arbeitet",
        "ended itself" => "hat sich selbst beendet",
        "ended by an operation" => "durch einen Vorgang beendet",
        "ended with {id}" => "mit {id} beendet",
        "creation failed" => "Erstellung fehlgeschlagen",
        "shown" => "angezeigt",
        "line" => "Zweig",
        "line {id}" => "Zweig {id}",
        "jump to a message of the shown line" => "zu einer Nachricht des gezeigten Zweigs springen",
        "Timeline" => "Zeitleiste",
        "Enter actions · Esc close" => "Enter Aktionen · Esc schließen",
        "Timeline actions" => "Zeitleistenaktionen",
        "↑↓ select · Enter confirm · Esc cancel" => {
            "↑↓ wählen · Enter bestätigen · Esc abbrechen"
        }
        "Jump to message" => "Zur Nachricht springen",
        "Edit as a new draft" => "Als neuen Entwurf bearbeiten",
        "Quote message" => "Nachricht zitieren",
        "Create branch from here" => "Zweig ab hier erstellen",
        "Before this message" => "Vor dieser Nachricht",
        "Fork session" => "Sitzung forken",
        "1. Create fork" => "1. Fork erstellen",
        "2. Cancel" => "2. Abbrechen",
        "Creates a new session; the current session stays unchanged." => {
            "Erstellt eine neue Sitzung; die aktuelle bleibt unverändert."
        }
        "No messages yet." => "Noch keine Nachrichten.",
        "Already on screen above; /tui jumps to it" => "Steht schon weiter oben; /tui springt hin",
        "{count} earlier messages · Enter or click to load" => {
            "{count} frühere Nachrichten · Enter oder Klick lädt"
        }
        "follow, talk to and end this session's lines" => {
            "Zweige dieser Sitzung verfolgen, ansprechen und beenden"
        }
        "End line {id}?" => "Zweig {id} beenden?",
        "y end it" => "y beenden",
        "n cancel" => "n abbrechen",
        "main is the session itself; a line ends, main does not" => {
            "main ist die Sitzung selbst; ein Zweig endet, main nicht"
        }
        "Line has ended:" => "Zweig wurde beendet:",
        "Esc close" => "Esc schließen",
        "/{name} needs {argument}" => "/{name} braucht {argument}",
        "/{name} takes text only; remove {label} to send" => {
            "/{name} nimmt nur Text; entferne {label} zum Senden"
        }
        "e edit · b branch · f fork" => "e bearbeiten · b Zweig · f Fork",
        "[Copy]" => "[Kopieren]",
        "[Copy with attachments]" => "[Mit Anhängen kopieren]",
        "e edit" => "e bearbeiten",
        "Fork the session before “{message}”?" => "Sitzung vor „{message}“ forken?",
        "Fork the session after the last turn?" => "Sitzung nach dem letzten Zug forken?",
        "⑂ new line from {id} · Esc cancel" => "⑂ neuer Zweig von {id} · Esc abbrechen",
        "⑂ new line from {id}" => "⑂ neuer Zweig von {id}",
        "Title (optional)" => "Titel (optional)",
        "Task" => "Aufgabe",
        "Tab switch field · Enter open · Esc cancel" => {
            "Tab Feld wechseln · Enter öffnen · Esc abbrechen"
        }
        "Line title must be a single line" => "Der Zweigtitel muss einzeilig sein",
        "Line title must be at most {limit} characters" => {
            "Der Zweigtitel darf höchstens {limit} Zeichen lang sein"
        }
        "A fork copies main; b opens a line here" => {
            "Ein Fork kopiert main; b öffnet hier einen Zweig"
        }
        "A line opens from text; images and files were not included" => {
            "Ein Zweig startet mit Text; Bilder und Dateien wurden nicht übernommen"
        }
        "No finished turn to cut at yet" => "Noch kein beendeter Zug zum Abzweigen",
        "forked {id} · {count} messages" => "{id} geforkt · {count} Nachrichten",
        "after message {count}" => "nach Nachricht {count}",
        "open a line from the end of the shown line" => {
            "einen Zweig am Ende des angezeigten Zweigs öffnen"
        }
        "fork the session at its last finished turn" => {
            "die Sitzung am letzten beendeten Zug forken"
        }
        "rename this session" => "diese Sitzung umbenennen",
        "Renamed to {title}" => "Umbenannt in {title}",
        "The Session is now untitled." => "Die Sitzung hat jetzt keinen Titel.",
        "The report preview expired. Prepare it again." => {
            "Die Berichtsvorschau ist abgelaufen. Bitte erneut vorbereiten."
        }
        "This daemon does not support renaming Sessions" => {
            "Dieser Daemon unterstützt das Umbenennen von Sitzungen nicht"
        }
        "Renaming failed" => "Umbenennen fehlgeschlagen",
        "Delete \"{name}\"?" => "Sitzung „{name}“ löschen?",
        "Deleted {name}." => "{name} gelöscht.",
        "Nothing was removed: no stored Session {name}." => {
            "Es wurde nichts entfernt: keine gespeicherte Sitzung {name}."
        }
        "Delete failed" => "Löschen fehlgeschlagen",
        "This daemon does not support deleting Sessions" => {
            "Dieser Daemon unterstützt das Löschen von Sitzungen nicht"
        }
        "Starting" => "Startet",
        "Delegation result" => "Delegationsergebnis",
        "Enter details · x stop selected · Ctrl+X stop all · Esc close" => {
            "Enter Details · x Auswahl stoppen · Ctrl+X alle stoppen · Esc schließen"
        }
        "x interrupt member · Esc back" => "x Mitglied unterbrechen · Esc zurück",
        "read-only" => "schreibgeschützt",
        "Member Session" => "Mitglieds-Session",
        "Loading conversation..." => "Lade Gespräch…",
        "No conversation yet" => "Noch kein Gespräch",
        "Observing conversation" => "Beobachte Gespräch",
        "Conversation unavailable" => "Gespräch nicht verfügbar",
        "Session closed" => "Session geschlossen",
        "Member conversation" => "Mitglieds-Gespräch",
        "x stop command · Esc back" => "x Befehl stoppen · Esc zurück",
        "x stop command · Esc close" => "x Befehl stoppen · Esc schließen",
        "x stop workflow · Esc close" => "x Workflow stoppen · Esc schließen",
        "Esc back" => "Esc zurück",
        "Tail preview - last 2,000 lines / 50 KiB" => "Endvorschau - letzte 2.000 Zeilen / 50 KiB",
        "Loading output..." => "Lade Ausgabe…",
        "No output yet" => "Noch keine Ausgabe",
        "Live output unavailable" => "Live-Ausgabe nicht verfügbar",
        "Live output unavailable in this profile" => {
            "Live-Ausgabe in diesem Profil nicht verfügbar"
        }
        "Output read failed" => "Ausgabe-Lesefehler",
        "Completed" => "Fertig",
        "Failed" => "Fehler",
        "Cancelled" => "Abgebrochen",
        "workflow" => "Workflow",
        "Stopping" => "Stoppt",
        "Stopped" => "Gestoppt",
        "Interrupted" => "Unterbrochen",
        "last observed" => "zuletzt beobachtet",
        "Loading Workflow runs... Stop-all unavailable" => {
            "Lade Workflow-Läufe… Alle-stoppen nicht verfügbar"
        }
        "Workflow: last observed; refresh failed, reopen to retry" => {
            "Workflow: zuletzt beobachtet; Aktualisierungsfehler, neu öffnen"
        }
        "Workflow runs unavailable; reopen to retry" => {
            "Workflow-Läufe nicht verfügbar; neu öffnen"
        }
        "The selected Workflow run is no longer available" => {
            "Gewählter Workflow-Lauf nicht mehr verfügbar"
        }
        "Workflow inventory is incomplete; stop-all unavailable" => {
            "Workflow-Liste unvollständig; Alle-stoppen nicht verfügbar"
        }
        "Workflow stop unavailable" => "Workflow-Stopp nicht verfügbar",
        "Run no longer available; last observed record" => {
            "Lauf nicht mehr verfügbar; letzter Stand"
        }
        "x stop workflow · Esc back" => "x Workflow stoppen · Esc zurück",
        "Run" => "Lauf",
        "Source" => "Quelle",
        "Stages" => "Phasen",
        "result" => "Ergebnis",
        "Log" => "Log",
        "Report" => "Bericht",
        "waiting" => "wartet",
        "launching" => "startet",
        "completed" => "fertig",
        "failed" => "Fehler",
        "stopped" => "gestoppt",
        "skipped" => "übersprungen",
        "lost" => "verloren",
        "none" => "keine",
        "pending" => "ausstehend",
        "delivered" => "zugestellt",
        "undeliverable" => "unzustellbar",
        "Agent is starting; no member Session to stop yet" => {
            "Agent startet; noch keine Mitglieds-Session zum Stoppen"
        }
        "Provider members are controlled by the leader; no stop here" => {
            "Provider-Mitglieder steuert der Leiter; hier kein Stopp"
        }
        "Provider members have no conversation to open here" => {
            "Provider-Mitglieder haben hier kein Gespräch"
        }
        "That delegation is no longer in this transcript" => "Delegation nicht mehr im Verlauf",
        "Member model" => "Mitgliedsmodell",
        "No model observed" => "Kein Modell beobachtet",
        "Observing member..." => "Beobachte Mitglied…",
        "{model} (observation unavailable)" => "{model} (Beobachtung nicht verfügbar)",
        "{model} (Session closed)" => "{model} (Session geschlossen)",
        "{model} (last observed)" => "{model} (zuletzt beobachtet)",
        "Agent: {name}" => "Agent: {name}",
        "Provider member: {name}" => "Provider-Mitglied: {name}",
        "Task: {task}" => "Aufgabe: {task}",
        "Activity: {activity}" => "Aktivität: {activity}",
        "Activity: not observed on this attachment" => {
            "Aktivität: in dieser Verbindung nicht beobachtet"
        }
        "Result: {result}" => "Ergebnis: {result}",
        "Controlled by the leader" => "Vom Leiter gesteuert",
        "› Open member conversation" => "› Mitglieds-Gespräch öffnen",
        "Not started" => "Nicht gestartet",
        "Reason: {reason}" => "Grund: {reason}",
        "Copied to clipboard" => "In Zwischenablage kopiert",
        "Copy shortened for privacy." => "Kopie aus Datenschutzgründen gekürzt.",
        "Opened link" => "Link geöffnet",
        "Link: {url}" => "Link: {url}",
        "Not available" => "Nicht verfügbar",
        "Compaction window" => "Kompaktierungsfenster",
        "Enter edit · r reset" => "Enter bearbeiten · r zurücksetzen",
        "↑↓ move · Esc close" => "↑↓ bewegen · Esc schließen",
        "Compaction window: {error}" => "Kompaktierungsfenster: {error}",
        "Enter save the saved preference · Esc cancel" => {
            "Enter gespeicherte Vorgabe speichern · Esc abbrechen"
        }
        "set at startup" => "beim Start gesetzt",
        "raised to the floor" => "auf die Untergrenze angehoben",
        "over capacity" => "über der Kapazität",
        "{effective} · saved {literal} ({reason})" => {
            "{effective} · gespeichert {literal} ({reason})"
        }
        "Compaction settings are not available" => {
            "Kompaktierungseinstellungen sind nicht verfügbar"
        }
        "Compaction window {configured} raised to the shaping floor {tokens} for the current model" => {
            "Kompaktierungsfenster {configured} für das aktuelle Modell auf die Untergrenze {tokens} angehoben"
        }
        "files changed  {count}" => "Dateien geändert  {count}",
        "active session" => "aktive Session",
        "new-session draft" => "Entwurf für neue Session",
        "Tool approvals: {title} ({target})" => "Tool-Freigaben: {title} ({target})",
        "Reconnecting to App Server…" => "Verbindung zum App Server wird wiederhergestellt…",
        "Reconnecting to App Server… draft kept" => {
            "Verbindung zum App Server wird wiederhergestellt… Entwurf behalten"
        }
        "Reconnected to App Server." => "Verbindung zum App Server wiederhergestellt.",
        "Reconnected to App Server; previous turn interrupted. Continue below." => {
            "Verbindung zum App Server wiederhergestellt; vorheriger Durchlauf unterbrochen. Unten fortfahren."
        }
        "Disconnected · draft kept" => "Getrennt · Entwurf behalten",
        "The App Server closed this interface: {reason}" => {
            "App Server hat Oberfläche geschlossen: {reason}"
        }
        "Could not open this Session; draft kept. Exit and run: {command}" => {
            "Diese Session lässt sich nicht öffnen; Entwurf behalten. Beenden und ausführen: {command}"
        }
        "Could not open this Session; draft kept. Exit and resume this Session." => {
            "Diese Session lässt sich nicht öffnen; Entwurf behalten. Beenden und Session fortsetzen."
        }
        "Could not open this Session; draft kept. Exit and start again." => {
            "Diese Session lässt sich nicht öffnen; Entwurf behalten. Beenden und neu starten."
        }
        "Could not open this Session · draft kept" => {
            "Diese Session lässt sich nicht öffnen · Entwurf behalten"
        }
        "Disconnected; draft kept. Exit and resume this Session." => {
            "Getrennt; Entwurf behalten. Beenden und Session fortsetzen."
        }
        "Cannot open this Session; draft kept." => {
            "Diese Session lässt sich nicht öffnen; Entwurf behalten."
        }
        "Disconnected; draft kept. Exit and run: {command}" => {
            "Getrennt; Entwurf behalten. Beenden und ausführen: {command}"
        }
        "Disconnected; command outcome unknown" => "Getrennt; Befehlsergebnis unbekannt",
        "Message queued" => "Nachricht eingereiht",
        "Run a shell command · Esc to exit" => "Shell-Befehl ausführen · Esc beenden",
        "! shell mode" => "! Shell-Modus",
        "!! shell mode · not sent to the model" => "!! Shell-Modus · nicht ans Modell gesendet",
        "Leave shell mode to quote a message" => "Shell-Modus verlassen, um zu zitieren",
        "A shell command is already running" => "Ein Shell-Befehl läuft bereits",
        "Running… · Ctrl+C to interrupt · {seconds}s" => {
            "Läuft… · Ctrl+C unterbrechen · {seconds}s"
        }
        "exit code {code}" => "Exit-Code {code}",
        "killed by {signal}" => "beendet durch {signal}",
        "interrupted" => "unterbrochen",
        "done" => "fertig",
        "failed: {reason}" => "Fehler: {reason}",
        "Shell output was not recorded: {reason}" => "Shell-Ausgabe nicht gespeichert: {reason}",
        "Shell: {reason}" => "Shell: {reason}",
        "Reading clipboard…" => "Lese Zwischenablage…",
        "Reading image…" => "Lese Bild…",
        "Wait for the image insertion before sending" => {
            "Vor Senden auf das Einfügen des Bildes warten"
        }
        "The image could not be read" => "Das Bild konnte nicht gelesen werden",
        "An image is still being inserted; paste again when it is in" => {
            "Ein Bild wird noch eingefügt; fügen Sie danach erneut ein"
        }
        "The clipboard is still being inserted; paste again when it is in" => {
            "Die Zwischenablage wird noch eingefügt; fügen Sie danach erneut ein"
        }
        "Clipboard: {reason}" => "Zwischenablage: {reason}",
        "Wait for clipboard insertion before sending" => "Vor Senden auf Zwischenablage warten",
        "A submission accepts at most 20 images" => "Pro Sendung höchstens 20 Bilder",
        "first frame" => "nur erstes Einzelbild",
        "re-encoded" => "neu kodiert",
        "The current model does not accept images; remove {label} to send" => {
            "Modell akzeptiert keine Bilder; {label} entfernen"
        }
        "Files" => "Dateien",
        "Searching…" => "Suche…",
        "type filter · enter select · esc back · closes at /" => {
            "Filter eingeben · enter wählen · esc zurück · schließt bei /"
        }
        "↑↓ select · enter/tab insert · esc close" => {
            "↑↓ wählen · enter/tab einfügen · esc schließen"
        }
        "not sent to the model" => "nicht ans Modell gesendet",
        "… {count} more lines" => "… {count} weitere Zeilen",
        "… {count} earlier lines" => "… {count} frühere Zeilen",
        "Interrupt requested; Ctrl+C again to exit" => {
            "Unterbrechung angefordert; erneut Ctrl+C zum Beenden"
        }
        "Press Ctrl+C again to exit" => "Erneut Ctrl+C zum Beenden",
        "User interrupted the run." => "Lauf vom Benutzer unterbrochen.",
        "Could not save the language: {error}" => "Sprache nicht gespeichert: {error}",
        "Language set to {locale}" => "Sprache auf {locale} gesetzt",
        "Language set to system default" => "Sprache auf Systemstandard gesetzt",
        "Connected {provider}" => "{provider} verbunden",
        "Opened {url}" => "{url} geöffnet",
        "Tool details not saved: {error}" => "Tool-Details nicht gespeichert: {error}",
        "Thinking details not saved: {error}" => "Denkdetails nicht gespeichert: {error}",
        "/{name} needs a session — send a message first" => {
            "/{name} braucht eine Session — erst Nachricht senden"
        }
        "Nothing is running" => "Nichts läuft",
        "No queued message" => "Keine Nachricht eingereiht",
        "Only in fullscreen (/tui)" => "Nur im Vollbild (/tui)",
        "new session" => "neue Session",
        "resumed {id} · {count} messages" => "{id} fortgesetzt · {count} Nachrichten",
        "Earlier messages · {key}" => "Frühere Nachrichten · {key}",
        "Clears terminal output from before Dim started" => {
            "Löscht die Terminalausgabe vor dem Start von Dim"
        }
        "Error: {message}" => "Fehler: {message}",
        "working…  {elapsed}" => "arbeitet…  {elapsed}",
        "thinking…  {elapsed}" => "denkt…  {elapsed}",
        "Ask anything... · Ctrl+J newline" => "Frage stellen… · Ctrl+J neue Zeile",
        "Earlier history · {id} · {count} messages" => {
            "Früherer Verlauf · {id} · {count} Nachrichten"
        }
        "No active session" => "Keine aktive Session",
        "answer required" => "Antwort nötig",
        "permission required" => "Freigabe nötig",
        "shift+← edit last · ctrl+s steer now" => {
            "shift+← bearbeiten (letzte) · ctrl+s jetzt steuern"
        }
        "+{count} more · shift+← edit last · ctrl+s steer now" => {
            "+{count} weitere · shift+← bearbeiten (letzte) · ctrl+s jetzt steuern"
        }
        "Queue ({count})" => "Warteschlange ({count})",
        "Thinking…" => "Denkt…",
        "Thought" => "Gedacht",
        "Thought for {duration}" => "{duration} nachgedacht",
        "Welcome to DIM {version}!" => "Willkommen bei DIM {version}!",
        "Type / for commands · Ctrl+P for the palette" => "/ Befehle · Ctrl+P Palette",
        "Workspace" => "Workspace",
        "Git branch" => "Git-Branch",
        "Bye!" => "Tschüss!",
        "DIM Web is ready" => "DIM Web ist bereit",
        "Opened in your browser" => "Im Browser geöffnet",
        "Open the sign-in link below" => "Anmeldelink unten öffnen",
        "Web" => "Web",
        "Sign-in link:" => "Anmeldelink:",
        "Resume" => "Fortsetzen",
        "Press Ctrl+C to stop the Web workspace." => "Ctrl+C beendet Web-Workspace.",
        "Feedback or ideas? Join us on Discord:" => "Feedback oder Ideen? Komm zu uns auf Discord:",
        "To resume this session:" => "Diese Session fortsetzen:",

        "start a new session" => "neue Session starten",
        "show or set the reasoning effort" => "Denkaufwand anzeigen/setzen",
        "show or set the priority service tier (on|off)" => {
            "Prioritäts-Tier anzeigen/setzen (on|off)"
        }
        "list agents or switch this session's agent" => {
            "Agents auflisten oder Session-Agent wechseln"
        }
        "list MCP servers, sign in or out (login|logout ID)" => {
            "MCP-Server auflisten, an- oder abmelden (login|logout ID)"
        }
        "resume a previous session" => "frühere Session fortsetzen",
        "turn the web interface on or off" => "Weboberfläche ein- oder ausschalten",
        "show the context window usage" => "Kontextfenster-Nutzung anzeigen",
        "interrupt the run" => "Lauf unterbrechen",
        "steer with the next queued message" => "mit nächster eingereihter Nachricht steuern",
        "scroll to the top" => "nach oben scrollen",
        "scroll to the bottom" => "nach unten scrollen",
        "pick an earlier message to edit or quote" => "frühere Nachricht bearbeiten oder zitieren",
        "cycle tool details and compaction summaries" => {
            "Werkzeugdetails und Kompaktierungszusammenfassungen durchschalten"
        }
        "switch between fullscreen and scrollback" => "Vollbild/Scrollback wechseln",
        "switch theme" => "Theme wechseln",
        "switch language" => "Sprache wechseln",
        "select a model" => "Modell wählen",
        "connect a provider" => "Provider verbinden",
        "sign in to DimAgent" => "bei DimAgent anmelden",
        "DimAgent account · usage · sign out" => "DimAgent-Konto · Nutzung · abmelden",
        "configure tool approvals" => "Tool-Freigaben konfigurieren",
        "choose ask or full access" => "Fragen oder Vollzugriff wählen",
        "open settings" => "Einstellungen öffnen",
        "exit" => "beenden",

        "Default for new sessions in {folder}: {model}" => {
            "Standardmodell für neue Sitzungen in {folder}: {model}"
        }
        "Default for new sessions: {model}" => "Standardmodell für neue Sitzungen: {model}",
        "Enter select · Esc clear/close" => "Enter wählen · Esc leeren/schließen",
        "esc close" => "esc schließen",
        "Suggestions" => "Vorschläge",
        "Skills" => "Skills",
        "Skill loaded: {name}" => "Skill geladen: {name}",
        "Hook context · {count} line" => "Hook-Kontext · {count} Zeile",
        "Hook context · {count} lines" => "Hook-Kontext · {count} Zeilen",
        "Stop hook follow-up · {count} line" => "Stop-Hook-Folgeeingabe · {count} Zeile",
        "Stop hook follow-up · {count} lines" => "Stop-Hook-Folgeeingabe · {count} Zeilen",
        "Commands" => "Befehle",
        "Command Palette" => "Befehlspalette",
        "No matches" => "Keine Treffer",

        "[Text: {preview} ({count} chars)]" => "[Text: {preview} ({count} Zeichen)]",
        "[... {count} lines]" => "[... {count} Zeilen]",
        "pasted text" => "eingefügter Text",

        "on" => "an",
        "off" => "aus",
        "Interface" => "Oberfläche",
        "Theme" => "Theme",
        "Language" => "Sprache",
        "Startup UI form" => "Start-Oberfläche",
        "Default send mode" => "Standard-Sendemodus",
        "fullscreen" => "Vollbild",
        "scrollback" => "Scrollback",
        "Tool details" => "Tool-Details",
        "Thinking details" => "Denkdetails",
        "expanded" => "ausgeklappt",
        "collapsed" => "eingeklappt",
        "Mouse" => "Maus",
        "Permissions" => "Berechtigungen",
        "Tool approvals" => "Tool-Freigaben",
        "Execution" => "Ausführung",
        "Models" => "Modelle",
        "Settings" => "Einstellungen",
        "↑↓ move · Enter select · ←→/Space change · Esc close" => {
            "↑↓ bewegen · Enter wählen · ←→/Space ändern · Esc schließen"
        }

        "↑↓ preview · Enter save · Esc restore" => {
            "↑↓ Vorschau · Enter speichern · Esc wiederherstellen"
        }
        "System default ({locale})" => "Systemstandard ({locale})",

        "↑↓ preview · Enter apply · Esc cancel" => {
            "↑↓ Vorschau · Enter anwenden · Esc abbrechen"
        }
        "System" => "System",
        "Could not save the theme: {error}" => "Theme nicht gespeichert: {error}",

        "Sessions" => "Sessions",
        "Recent sessions unavailable: {error}" => "Letzte Sessions nicht verfügbar: {error}",
        "An attachment is still being prepared; wait or cancel it before switching computers." => {
            "Ein Anhang wird noch vorbereitet; warte oder brich ab, bevor du den Computer wechselst."
        }
        "Two drafts are still here; clear one before opening the command palette." => {
            "Es sind noch zwei Entwürfe vorhanden; lösche einen, bevor du die Befehlspalette öffnest."
        }
        "Sessions · This workspace" => "Sessions · Dieser Arbeitsbereich",
        "Sessions · This repository" => "Sessions · Dieses Repository",
        "Sessions · All workspaces" => "Sessions · Alle Arbeitsbereiche",
        "No saved sessions in this workspace. Ctrl+S shows more." => {
            "Noch keine gespeicherten Sessions in diesem Arbeitsbereich. Ctrl+S zeigt mehr."
        }
        "Enter open · Ctrl+X delete · Ctrl+S scope · Ctrl+R refresh · Esc close" => {
            "Enter öffnen · Ctrl+X löschen · Ctrl+S Bereich · Ctrl+R aktualisieren · Esc schließen"
        }
        "Loading sessions..." => "Lade Sessions…",
        "No saved sessions yet." => "Noch keine gespeicherten Sessions.",
        "No matching sessions." => "Keine passenden Sessions.",
        "now" => "jetzt",
        "{count}m ago" => "vor {count} Min.",
        "{count}h ago" => "vor {count} Std.",
        "{count}d ago" => "vor {count} T.",

        "Select a model" => "Modell wählen",
        "Loading models..." => "Lade Modelle…",
        "No models available. Connect a provider first." => {
            "Keine Modelle. Erst Provider verbinden."
        }
        "No matching models." => "Keine passenden Modelle.",
        "current" => "aktuell",
        "Edit models" => "Modelle bearbeiten",
        "{provider}: 1 model unavailable · dimcode models {id}" => {
            "{provider}: 1 Modell nicht verfügbar · dimcode models {id}"
        }
        "{provider}: {count} models unavailable · dimcode models {id}" => {
            "{provider}: {count} Modelle nicht verfügbar · dimcode models {id}"
        }
        "{provider}: 1 model needs a window · dimcode models {id} --set-missing-limits" => {
            "{provider}: 1 Modell braucht ein Fenster · dimcode models {id} --set-missing-limits"
        }
        "{provider}: {count} models need a window · dimcode models {id} --set-missing-limits" => {
            "{provider}: {count} Modelle brauchen ein Fenster · dimcode models {id} --set-missing-limits"
        }
        "{provider}: no models · dimcode models {id} --refresh" => {
            "{provider}: keine Modelle · dimcode models {id} --refresh"
        }
        "{provider}: no models · add a model with provider.models.create" => {
            "{provider}: keine Modelle · mit provider.models.create ein Modell hinzufügen"
        }
        "{provider}: {unavailable} unavailable and {disabled} disabled · dimcode models {id}" => {
            "{provider}: {unavailable} nicht verfügbar und {disabled} deaktiviert · dimcode models {id}"
        }
        "{provider}: catalog unreadable · dimcode models {id}" => {
            "{provider}: Katalog nicht lesbar · dimcode models {id}"
        }
        "A model whose limits are undeclared cannot be selected; declare them with dimcode models {id} --set-missing-limits --context-window N --max-output-tokens N." => {
            "Ein Modell ohne deklarierte Grenzen kann nicht ausgewählt werden; deklariere sie mit dimcode models {id} --set-missing-limits --context-window N --max-output-tokens N."
        }
        "Declare them with dimcode models {provider} --set-limits {model} --context-window N --max-output-tokens N." => {
            "Deklariere sie mit dimcode models {provider} --set-limits {model} --context-window N --max-output-tokens N."
        }
        "No cached catalog. Sign in and run models PROVIDER --refresh." => {
            "Kein zwischengespeicherter Katalog. Melde dich an und führe models PROVIDER --refresh aus."
        }
        "Saved model preferences cleared" => "Gespeicherte Modellpräferenzen gelöscht",
        "{provider}: 1 model disabled · dimcode models {id}" => {
            "{provider}: 1 Modell deaktiviert · dimcode models {id}"
        }
        "{provider}: {count} models disabled · dimcode models {id}" => {
            "{provider}: {count} Modelle deaktiviert · dimcode models {id}"
        }
        "No models. Run dimcode models {id} --refresh to list them." => {
            "Keine Modelle. Mit dimcode models {id} --refresh auflisten."
        }
        "No models. The provider listed none." => {
            "Keine Modelle. Der Anbieter hat keine aufgelistet."
        }
        "Enter select · Esc back" => "Enter wählen · Esc zurück",
        "Subagent models" => "Subagent-Modelle",
        "Subagent models: {policy}" => "Subagent-Modelle: {policy}",
        "Fixed subagent model" => "Festes Subagent-Modell",
        "Agent choice (default)" => "Agent-Wahl (Standard)",
        "Agent choice" => "Agent-Wahl",
        "Inherit requesting branch" => "Vom anfragenden Zweig erben",
        "Fixed model" => "Festes Modell",
        "Applies to new members, including named Agents." => {
            "Gilt für neue Mitglieder, auch benannte Agents."
        }
        "Existing members keep their models." => "Bestehende Mitglieder behalten ihre Modelle.",
        "Conversation model" => "Gesprächsmodell",
        "Selected: {model}" => "Ausgewählt: {model}",
        "Model management" => "Modellverwaltung",
        "Manage models" => "Modelle verwalten",
        "1 provider" => "1 Provider",
        "{count} providers" => "{count} Provider",
        "ready" => "bereit",
        "no models" => "keine Modelle",
        "catalog unreadable" => "Katalog nicht lesbar",
        "{count} with missing limits" => "{count} ohne Limits",
        "{count} unavailable" => "{count} nicht verfügbar",
        "{count} disabled" => "{count} deaktiviert",
        "{count} without models" => "{count} ohne Modelle",
        "{count} unreadable" => "{count} nicht lesbar",
        "{unavailable} unavailable, {disabled} disabled" => {
            "{unavailable} nicht verfügbar, {disabled} deaktiviert"
        }
        "Enter select + default · ←/→ effort · Tab section · Esc clear/close" => {
            "Enter wählen + Standard · ←/→ Aufwand · Tab Abschnitt · Esc leeren/schließen"
        }
        "Enter change · Tab section · Esc clear/close" => {
            "Enter ändern · Tab Abschnitt · Esc leeren/schließen"
        }
        "Enter manage · Tab section · Esc clear/close" => {
            "Enter verwalten · Tab Abschnitt · Esc leeren/schließen"
        }
        "Enter manage · Esc back" => "Enter verwalten · Esc zurück",
        "unknown" => "unbekannt",
        "Subagent model policy saved" => "Subagent-Modellrichtlinie gespeichert",
        "Subagent model policy changed elsewhere; choose again to reread it" => {
            "Subagent-Modellrichtlinie extern geändert; neu wählen"
        }
        "Subagent model policy: {error}" => "Subagent-Modellrichtlinie: {error}",
        "drawing diagram… {count} lines" => "zeichne Diagramm… {count} Zeilen",
        "Task complete" => "Aufgabe erledigt",
        "Background task finished: {label}" => "Hintergrundaufgabe beendet: {label}",
        "Background task failed: {label}" => "Hintergrundaufgabe fehlgeschlagen: {label}",
        "Background task stopped: {label}" => "Hintergrundaufgabe gestoppt: {label}",
        "Background tasks" => "Hintergrundaufgaben",
        "Nothing runs in the background." => "Im Hintergrund läuft nichts.",
        "No matching tasks." => "Keine passenden Aufgaben.",
        "Permission needed: {tool}" => "Freigabe nötig: {tool}",
        "Question waiting for your answer" => "Frage wartet auf Antwort",
        "Notify when agent needs you" => "Benachrichtigen, wenn Agent Eingabe braucht",
        "Show ACP sessions" => "ACP-Sitzungen anzeigen",
        "Prompt suggestion" => "Prompthinweis",
        "Prompt suggestion: {error}" => "Prompthinweis: {error}",
        "Suggestions are paused in this session because offers went unused. Turn them off and on in /settings to resume." => {
            "Prompthinweise sind in dieser Sitzung pausiert, weil Vorschläge ungenutzt blieben. Zum Fortsetzen in /settings aus- und wieder einschalten."
        }
        "show the key bindings" => "Tastenbelegung anzeigen",
        "check for a newer version" => "nach einer neueren Version suchen",
        "Application keys" => "Anwendungstasten",
        "Enter submit when idle · Shift+Enter / Alt+Enter / Ctrl+J newline · ↑↓ history" => {
            "Enter sendet im Leerlauf · Shift+Enter / Alt+Enter / Ctrl+J neue Zeile · ↑↓ Verlauf"
        }
        "Running with a draft: Enter {default} · Ctrl+S {alternate}" => {
            "Lauf aktiv, mit Entwurf: Enter {default} · Ctrl+S {alternate}"
        }
        "Empty draft: {keys} steer first queued" => {
            "Leerer Entwurf: {keys} steuert mit der ersten Nachricht in der Warteschlange"
        }
        "Ctrl+P commands · Ctrl+O expand or collapse tools and thinking · Esc interrupt, queued messages return · Shift+← edit last queued" => {
            "Ctrl+P Befehle · Ctrl+O Werkzeuge und Denken aus- oder einklappen · Esc unterbrechen, eingereihte Nachrichten kommen zurück · Shift+← letzte eingereihte bearbeiten"
        }
        "Reading file" => "Datei wird gelesen",
        "Searching" => "Suche läuft",
        "Editing file" => "Datei wird bearbeitet",
        "Running command" => "Befehl wird ausgeführt",
        "Running tool" => "Werkzeug wird ausgeführt",
        "Ctrl+Enter interrupt and send now: the draft and every held message, as one message" => {
            "Ctrl+Enter sofort senden: Entwurf und alle zurückgehaltenen Nachrichten als eine Nachricht"
        }
        "Send now failed: {error}; the draft was kept" => {
            "Sofort senden fehlgeschlagen: {error}; der Entwurf bleibt erhalten"
        }
        "Send now failed: {error}" => "Sofort senden fehlgeschlagen: {error}",
        "Send now cancelled; the draft was kept" => {
            "Sofort senden abgebrochen; der Entwurf bleibt erhalten"
        }
        "Send now is still stopping the run; the draft was kept" => {
            "Sofort senden hält den Lauf noch an; der Entwurf bleibt erhalten"
        }
        "Send now is stopping the run; paste again when the draft is sent" => {
            "Sofort senden hält den Lauf an; füge wieder ein, wenn der Entwurf gesendet ist"
        }
        "Send now is waiting for the insertion before sending" => {
            "Sofort senden wartet auf das Einfügen, bevor es sendet"
        }
        "Ctrl+C clear, twice to exit · Ctrl+D exit on an empty draft" => {
            "Ctrl+C leeren, zweimal beenden · Ctrl+D beendet bei leerem Entwurf"
        }
        "Shift+Tab cycle permissions (composer focused)" => {
            "Shift+Tab Berechtigungen wechseln (Eingabefokus)"
        }
        "Shift+Tab newer target while picked · Esc return to composer" => {
            "Bei Auswahl Shift+Tab zum neueren Ziel · Esc zurück zur Eingabe"
        }
        "Permission unavailable" => "Berechtigung nicht verfügbar",
        "Fullscreen" => "Vollbild",
        "PageUp/PageDown scroll · Home/End top or bottom (empty draft) · Tab pick a message, e edit it, q quote it" => {
            "PageUp/PageDown scrollen · Home/End Anfang/Ende (bei leerem Entwurf) · Tab Nachricht wählen, e bearbeiten, q zitieren"
        }
        "wheel scroll · drag select and copy · click a link to open it, a tool group to expand it" => {
            "Mausrad scrollen · ziehen markiert+kopiert · Klick öffnet Link, klappt Tool-Gruppe aus"
        }
        "mouse off (/settings): the terminal selects and copies" => {
            "Maus aus (/settings): Terminal markiert und kopiert"
        }
        "Terminal-owned history" => "Terminal-eigener Verlauf",
        "scroll: {value}" => "scrollen: {value}",
        "search: {value}" => "suchen: {value}",
        "copy: {value}" => "kopieren: {value}",
        "terminal search" => "Terminal-Suche",
        "terminal scrollback" => "Terminal-Scrollback",
        "terminal copy" => "Terminal-Kopie",
        "drag to select" => "ziehen zum Markieren",
        "drag or {shortcut}" => "ziehen oder {shortcut}",
        "Compacting context…" => "Kontext wird komprimiert…",
        "Context compacted" => "Kontext komprimiert",
        "Context compaction skipped" => "Kontextkomprimierung übersprungen",
        "Context compaction failed" => "Kontextkomprimierung fehlgeschlagen",
        "Context compaction cancelled" => "Kontextkomprimierung abgebrochen",
        "Context" => "Kontext",
        "Context unavailable until the model answers" => {
            "Kontext erst nach der Modellantwort verfügbar"
        }
        "Context available after the next model request" => {
            "Kontext nach der nächsten Modellanfrage verfügbar"
        }
        "Context usage unavailable" => "Kontextnutzung nicht verfügbar",
        "near the compaction threshold" => "nahe der Komprimierungsschwelle",
        "This daemon does not support context compaction" => {
            "Dieser Daemon unterstützt keine Kontextkomprimierung"
        }
        "compact the context of the shown line" => "den Kontext der angezeigten Linie komprimieren",
        "follow or change the shown line's goal" => {
            "das Ziel der angezeigten Linie verfolgen oder ändern"
        }
        "◎ goal active" => "◎ Ziel aktiv",
        "◎ goal paused" => "◎ Ziel pausiert",
        "Context compacted without a new model summary" => {
            "Kontext ohne neue Modellzusammenfassung komprimiert"
        }
        "missing sections: {parts}" => "fehlende Abschnitte: {parts}",
        "insufficient space: {parts}" => "zu wenig Platz: {parts}",
        "system prompt" => "System-Prompt",
        "tools" => "Werkzeuge",
        "appended messages" => "angehängte Nachrichten",
        "keyed baseline" => "Baseline mit Schlüsseln",
        "pinned inputs" => "festgehaltene Eingaben",
        "digest" => "Digest",
        "summary" => "Zusammenfassung",
        "The first message was not sent; your new draft was kept." => {
            "Die erste Nachricht wurde nicht gesendet; Ihr neuer Entwurf wurde beibehalten."
        }
        "The App Server is still {server} because other clients are using it; this {client} client uses it too. Run `dimcode daemon stop` when they are done, and the next start runs {client}." => {
            "Der App Server ist weiterhin {server}, weil andere Clients ihn verwenden; dieser {client}-Client nutzt ihn ebenfalls. Führe `dimcode daemon stop` aus, wenn sie fertig sind; der nächste Start führt {client} aus."
        }
        "The App Server is still {server} because other clients are using it, and it speaks protocol v{protocol}, which this {client} client cannot use. No Session was started. Run `dimcode daemon stop` when they are done, and the next start runs {client}." => {
            "Der App Server ist weiterhin {server}, weil andere Clients ihn verwenden, und er spricht Protokoll v{protocol}, das dieser {client}-Client nicht nutzen kann. Es wurde keine Sitzung gestartet. Führe `dimcode daemon stop` aus, wenn sie fertig sind; der nächste Start führt {client} aus."
        }
        "The App Server is still {server} because other clients are using it (connections: {connections}, attached Sessions: {attached}, running turns: {running}), and it speaks protocol v{protocol}, which this {client} client cannot use. No Session was started. Run `dimcode daemon stop` when they are done, and the next start runs {client}." => {
            "Der App Server ist weiterhin {server}, weil andere Clients ihn verwenden (Verbindungen: {connections}, angehängte Sitzungen: {attached}, laufende Turns: {running}), und er spricht Protokoll v{protocol}, das dieser {client}-Client nicht nutzen kann. Es wurde keine Sitzung gestartet. Führe `dimcode daemon stop` aus, wenn sie fertig sind; der nächste Start führt {client} aus."
        }
        "The App Server is still {server} because other clients are using it (connections: {connections}, attached Sessions: {attached}, running turns: {running}); this {client} client uses it too. Run `dimcode daemon stop` when they are done, and the next start runs {client}." => {
            "Der App Server ist weiterhin {server}, weil andere Clients ihn verwenden (Verbindungen: {connections}, angehängte Sitzungen: {attached}, laufende Turns: {running}); dieser {client}-Client nutzt ihn ebenfalls. Führe `dimcode daemon stop` aus, wenn sie fertig sind; der nächste Start führt {client} aus."
        }
        "The App Server is still using a different build of {server}. Some features may be unavailable. After active work finishes, exit this client, run `{command}`, then reopen it." => {
            "Der App Server verwendet weiterhin einen anderen Build von {server}. Einige Funktionen sind möglicherweise nicht verfügbar. Beende nach Abschluss der laufenden Arbeit diesen Client, führe `{command}` aus und öffne ihn erneut."
        }
        "The App Server's build could not be verified as this client's. If features are missing after an update, wait for active work to finish, exit this client, run `{command}`, then reopen it." => {
            "Der Build des App Servers konnte nicht als der dieses Clients bestätigt werden. Fehlen nach einer Aktualisierung Funktionen, warte das Ende der laufenden Arbeit ab, beende diesen Client, führe `{command}` aus und öffne ihn erneut."
        }
        "Upgrading the local store from format v{from} to v{to}; this can take a while on a large store." => {
            "Der lokale Speicher wird von Format v{from} auf v{to} aktualisiert; bei einem großen Speicher kann das eine Weile dauern."
        }
        "Upgrading the local store · {seconds} s · {stage}" => {
            "Lokaler Speicher wird aktualisiert · {seconds} s · {stage}"
        }
        "moving retained images into Session files" => {
            "behaltene Bilder werden in Sitzungsdateien verschoben"
        }
        "updating the text index of the rows that changed" => {
            "der Textindex der geänderten Zeilen wird aktualisiert"
        }
        "checking and committing the upgraded store" => {
            "der aktualisierte Speicher wird geprüft und übergeben"
        }
        "A prompt save is still in progress" => "Ein Speichern der Prompts läuft noch",
        "Base prompt" => "Basis-Prompt",
        "Before/after comparison is unavailable for this record." => {
            "Für diesen Eintrag ist kein Vorher/Nachher-Vergleich verfügbar."
        }
        "Cancelling generation…" => "Erstellung wird abgebrochen…",
        "Changes" => "Änderungen",
        "Compaction prompt" => "Kompaktierungs-Prompt",
        "Could not open the share destination" => "Das Freigabeziel ließ sich nicht öffnen",
        "Could not save ZIP" => "ZIP konnte nicht gespeichert werden",
        "Default: current-session diagnostics only." => {
            "Standard: nur Diagnosedaten der aktuellen Sitzung."
        }
        "Draft a GitHub issue" => "GitHub-Issue entwerfen",
        "Email the ZIP to {email}" => "ZIP an {email} senden",
        "Enter apply · Esc back" => "Enter anwenden · Esc zurück",
        "This report contains error diagnostics only; session text is unavailable." => {
            "Dieser Bericht enthält nur Fehlerdiagnosedaten; Sitzungstext ist nicht verfügbar."
        }
        "Esc back · x stop agent · ↑↓ PgUp PgDn scroll · Home/End jump" => {
            "Esc zurück · x Agent stoppen · ↑↓ PgUp PgDn scrollen · Home/End springen"
        }
        "Esc back · ↑↓ PgUp PgDn scroll · Home/End jump" => {
            "Esc zurück · ↑↓ PgUp PgDn scrollen · Home/End springen"
        }
        "[x] Include chat context (redacted)" => "[x] Chat-Kontext einschließen (geschwärzt)",
        "[x] Include chat context (not redacted)" => {
            "[x] Chat-Kontext einschließen (nicht geschwärzt)"
        }
        "[ ] Include chat context" => "[ ] Chat-Kontext einschließen",
        "[x] Omit recent activity" => "[x] Letzte Aktivität weglassen",
        "[ ] Omit recent activity" => "[ ] Letzte Aktivität weglassen",
        "[x] Omit error codes" => "[x] Fehlercodes weglassen",
        "[ ] Omit error codes" => "[ ] Fehlercodes weglassen",
        "[x] Omit correlation IDs" => "[x] Korrelations-IDs weglassen",
        "[ ] Omit correlation IDs" => "[ ] Korrelations-IDs weglassen",
        "Save report ZIP locally" => "ZIP lokal speichern",
        "Includes app version, system info, and session diagnostics; recent activity is included when available." => {
            "Enthält App-Version, Systeminfos und Sitzungsdiagnosen; letzte Aktivität, wenn verfügbar."
        }
        "Includes app version, system info, provider errors, and recent activity when available. No chat text." => {
            "Enthält App-Version, Systeminfos, Anbieter-Fehlerdetails und letzte Aktivität, wenn verfügbar. Kein Chattext."
        }
        "No chat text is included; without it the team may be unable to debug the bug." => {
            "Kein Chattext enthalten; ohne ihn kann das Team den Fehler womöglich nicht analysieren."
        }
        "Built on your computer. Nothing is sent until you choose to share it." => {
            "Auf Ihrem Rechner erstellt. Nichts wird gesendet, bis Sie es teilen."
        }
        "Includes recent chat messages. Obvious secrets are removed; review before sharing." => {
            "Enthält letzte Chatnachrichten. Offensichtliche Geheimnisse werden entfernt; vor dem Teilen prüfen."
        }
        "Includes recent chat messages. Common credentials are still removed; other sensitive text stays. Review before sharing." => {
            "Enthält letzte Chatnachrichten. Gängige Zugangsdaten werden weiterhin entfernt; anderer sensibler Text bleibt. Vor dem Teilen prüfen."
        }
        "Review the preview before sharing: chat messages may contain sensitive information." => {
            "Prüfen Sie die Vorschau vor dem Teilen: Chat kann Sensibles enthalten."
        }
        "Recent activity · no records to include" => {
            "Letzte Aktivität · keine Einträge zum Aufnehmen"
        }
        "Recent activity · included in the diagnostics" => {
            "Letzte Aktivität · in den Diagnosedaten enthalten"
        }
        "Recent activity · not included in the report" => {
            "Letzte Aktivität · nicht im Bericht enthalten"
        }
        "Recent activity · could not be read" => "Letzte Aktivität · nicht lesbar",
        "Recent activity · unavailable" => "Letzte Aktivität · nicht verfügbar",
        "Recent activity · no records; only the error is included" => {
            "Letzte Aktivität · keine Einträge; nur der Fehler ist enthalten"
        }
        "Generate report" => "Bericht erstellen",
        "Nothing is uploaded. The ZIP stays on this computer until you share it." => {
            "Nichts wird hochgeladen. Die ZIP-Datei bleibt auf diesem Computer, bis du sie teilst."
        }
        "Generating report…" => "Bericht wird erstellt…",
        "Give feedback on Discord" => "Feedback auf Discord geben",
        "Input" => "Eingabe",
        "Invalid report ZIP" => "Ungültiges Bericht-ZIP",
        "Local generation does not call a model." => "Die lokale Generierung ruft kein Modell auf.",
        "Model · Generate locally" => "Modell · Lokal erstellen",
        "New" => "Neu",
        "No content changes." => "Keine inhaltlichen Änderungen.",
        "No session to report." => "Keine Sitzung zum Melden.",
        "Old" => "Alt",
        "Opened Discord" => "Discord geöffnet",
        "Opened GitHub issue draft" => "GitHub-Issue-Entwurf geöffnet",
        "Options" => "Optionen",
        "Prepare report again" => "Bericht erneut vorbereiten",
        "Preparing report…" => "Bericht wird vorbereitet…",
        "Prompt saved; applies to new Sessions" => "Prompt gespeichert; gilt für neue Sessions",
        "Prompt settings are not available" => "Prompt-Einstellungen sind nicht verfügbar",
        "Prompts" => "Prompts",
        "Read-only: this agent has finished." => "Schreibgeschützt: Dieser Agent ist fertig.",
        "Read-only: you can watch this agent or stop it." => {
            "Schreibgeschützt: Du kannst diesen Agenten beobachten oder stoppen."
        }
        "[x] Redact" => "[x] Schwärzen",
        "[ ] Redact" => "[ ] Schwärzen",
        "Redact is off. The ZIP may contain sensitive text from recent messages." => {
            "Schwärzen ist aus. Das ZIP kann sensiblen Text aus aktuellen Nachrichten enthalten."
        }
        "Refresh report plan" => "Berichtsplan aktualisieren",
        "Report ready" => "Bericht bereit",
        "Create an error report" => "Fehlerbericht erstellen",
        "More options…" => "Weitere Optionen…",
        "Collapse extra options" => "Weniger Optionen anzeigen",
        "[x] Sensitive values are redacted (off = keep originals for evaluation)" => {
            "[x] Sensible Werte sind geschwärzt (aus = Originale für die Auswertung behalten)"
        }
        "[ ] Not redacted — originals kept for evaluation" => {
            "[ ] Nicht geschwärzt — Originale für die Auswertung behalten"
        }
        "Save ZIP + email draft" => "ZIP speichern + Entwurf",
        "Sensitive values are automatically redacted; the report is built on your computer and nothing is sent until you choose to share it." => {
            "Sensible Werte werden automatisch geschwärzt; der Bericht entsteht auf deinem Rechner und nichts wird gesendet, bis du ihn teilst."
        }
        "The email draft is for investigating this issue only." => {
            "Der E-Mail-Entwurf ist nur zur Untersuchung dieses Problems."
        }
        "Redaction is off — originals are kept for evaluation; nothing is sent until you choose to share it." => {
            "Schwärzung ist aus — Originale bleiben für die Auswertung erhalten; nichts wird gesendet, bis du ihn teilst."
        }
        "Create a session report" => "Sitzungsbericht erstellen",
        "Resetting {field}; the old text is kept in {path}" => {
            "{field} wird zurückgesetzt; der alte Text bleibt in {path}"
        }
        "Result" => "Ergebnis",
        "Run /report to create a report." => "Führe /report aus, um einen Bericht zu erstellen.",
        "Running…" => "Läuft…",
        "Save ZIP" => "ZIP speichern",
        "Saved ZIP" => "ZIP gespeichert",
        "Only diagnostics are included. No chat text." => {
            "Es sind nur Diagnosedaten enthalten. Kein Gesprächstext."
        }
        "This report has no chat text." => "Dieser Bericht enthält keinen Gesprächstext.",
        "Conversation included; redaction does not remove all sensitive text." => {
            "Gespräch einbezogen; Schwärzen entfernt nicht den gesamten sensiblen Text."
        }
        "Conversation included without redaction." => "Gespräch ohne Schwärzung einbezogen.",
        "Conversation requested; check the updated preview." => {
            "Gespräch angefordert; prüfe die aktualisierte Vorschau."
        }
        "Report plan included conversation without permission." => {
            "Der Berichtsplan enthielt ein Gespräch ohne Berechtigung."
        }
        "[ ] Include conversation" => "[ ] Gespräch einbeziehen",
        "[x] Include conversation" => "[x] Gespräch einbeziehen",
        "Review the ZIP before sharing; it may contain sensitive text." => {
            "Prüfe die ZIP-Datei vor dem Teilen; sie kann sensible Daten enthalten."
        }
        "Preview ZIP files" => "ZIP-Dateien anzeigen",
        "Preview pending" => "Vorschau wird vorbereitet",
        "Preview unavailable" => "Vorschau nicht verfügbar",
        "↑↓/PgUp/PgDn scroll · Esc back" => "↑↓/PgUp/PgDn scrollen · Esc zurück",
        "PgUp/PgDn details · ↑↓ move · Enter select · Esc close" => {
            "PgUp/PgDn Details · ↑↓ bewegen · Enter auswählen · Esc schließen"
        }
        "PgUp/PgDn details · ↑↓ move · Enter/Space select · Esc close" => {
            "PgUp/PgDn Details · ↑↓ bewegen · Enter/Leertaste auswählen · Esc schließen"
        }
        "No plan preview was generated; the email draft needs a matching preview." => {
            "Es gibt keine Plan-Vorschau zum Abgleich; der E-Mail-Entwurf benötigt eine passende Vorschau."
        }
        "Generated files differ from the plan preview. Email is unavailable." => {
            "Erzeugte Dateien weichen von der Planvorschau ab. E-Mail ist nicht verfügbar."
        }
        "Email unavailable without matching plan and ZIP previews." => {
            "E-Mail ist ohne übereinstimmende Plan- und ZIP-Vorschauen nicht verfügbar."
        }
        "Preview report files" => "Berichtsdateien anzeigen",
        "Email is for investigating this report only, not regression testing." => {
            "Die E-Mail dient nur der Untersuchung dieses Berichts, nicht Regressionstests."
        }
        "Open email draft" => "E-Mail-Entwurf öffnen",
        "Email details" => "E-Mail-Angaben",
        "To: {email}" => "An: {email}",
        "Subject: {subject}" => "Betreff: {subject}",
        "Attach the saved ZIP manually. If no draft opens, use these details. Nothing was sent." => {
            "Hänge das gespeicherte ZIP manuell an. Wenn kein Entwurf geöffnet wird, nutze diese Angaben. Es wurde nichts gesendet."
        }
        "Could not launch email. Compose manually and attach the saved ZIP." => {
            "E-Mail konnte nicht geöffnet werden. Verfasse die Nachricht manuell und hänge das gespeicherte ZIP an."
        }
        "Compose manually and attach the saved ZIP. Nothing was sent." => {
            "Verfasse die Nachricht manuell und hänge das gespeicherte ZIP an. Es wurde nichts gesendet."
        }
        "Saved ZIP missing, unreadable, or changed. Save a new copy." => {
            "Gespeichertes ZIP fehlt, ist nicht lesbar oder wurde geändert. Speichere eine neue Kopie."
        }
        "Current model" => "Aktuelles Modell",
        "Mail purpose · email text only; it does not change the ZIP" => {
            "E-Mail-Zweck · nur im E-Mail-Text; ändert die ZIP nicht"
        }
        "Skills instructions" => "Skills-Anweisungen",
        "Some options were unsupported." => "Einige Optionen werden nicht unterstützt.",
        "Tab also picks tool headers · Enter/Space toggle the focused tool" => {
            "Tab wählt auch Tool-Kopfzeilen · Enter/Leertaste schaltet das fokussierte Tool um"
        }
        "This session is closed and cannot be resumed. Read its stored history with dimcode export {id} using the same --home." => {
            "Diese Sitzung ist geschlossen und lässt sich nicht fortsetzen. Lies ihren gespeicherten Verlauf mit dimcode export {id} und demselben --home."
        }
        "Turn Redact off to attach recent user/assistant text to ZIP; it may contain sensitive data." => {
            "Schalte Schwärzen aus, um aktuellen Text von Benutzer und Assistent an das ZIP anzuhängen; er kann sensible Daten enthalten."
        }
        "Updating report plan…" => "Berichtsplan wird aktualisiert…",
        "Usage: /report" => "Verwendung: /report",
        "Waiting for result…" => "Warte auf Ergebnis…",
        "ZIP contents: report.md, diagnostics.json" => "ZIP-Inhalt: report.md, diagnostics.json",
        "agent result" => "Agent-Ergebnis",
        "built-in" => "integriert",
        "custom" => "benutzerdefiniert",
        "create a local report for this session" => {
            "einen lokalen Bericht für diese Sitzung erstellen"
        }
        "skills replaces the marker and call shape; the skill tool and list stay · r reset" => {
            "skills ersetzt Markierung und Aufrufform; Skill-Tool und -Liste bleiben · r zurücksetzen"
        }
        "… {count} unchanged lines" => "… {count} unveränderte Zeilen",
        "↑↓ move · Enter edit · r reset · Esc close" => {
            "↑↓ bewegen · Enter bearbeiten · r zurücksetzen · Esc schließen"
        }
        "↑↓ move · Enter select · ←→/Space change · r reset · Esc close" => {
            "↑↓ bewegen · Enter wählen · ←→/Leertaste ändern · r zurücksetzen · Esc schließen"
        }
        "↑↓/Tab move · Enter select · Esc close" => {
            "↑↓/Tab bewegen · Enter wählen · Esc schließen"
        }
        "Permission mode" => "Berechtigungsmodus",
        "Related settings" => "Zugehörige Einstellungen",
        "open" => "öffnen",
        "User-wide command rules. Allow skips asks, never denials." => {
            "Befehlsregeln für alle Sitzungen. Erlauben überspringt Rückfragen, nie Ablehnungen."
        }
        "keep mode" => "Modus behalten",
        "use mode" => "Modus verwenden",
        "Current session; remembered for new sessions. {consequence}" => {
            "Aktuelle Sitzung; für neue Sitzungen gemerkt. {consequence}"
        }
        "↑↓/Tab move · Enter {action} · Esc close" => {
            "↑↓/Tab bewegen · Enter {action} · Esc schließen"
        }
        "Writes and commands denied; external reads may ask." => {
            "Schreibvorgänge und Befehle abgelehnt; externe Lesezugriffe können nachfragen."
        }
        "Files and commands run without prompts. Explicit denies remain." => {
            "Dateien und Befehle ohne Rückfragen. Ausdrückliche Ablehnungen bleiben."
        }
        "↑↓ move · Enter select · Esc close" => "↑↓ bewegen · Enter wählen · Esc schließen",
        "Sandbox is unavailable on this host: {reason}" => {
            "Sandbox ist auf diesem Host nicht verfügbar: {reason}"
        }
        "Off" => "Aus",
        "selected" => "ausgewählt",
        "Save" => "Speichern",
        "Reset to defaults" => "Auf Standard zurücksetzen",
        "Reload" => "Neu laden",
        "Discard edits and read the current settings" => {
            "Änderungen verwerfen und aktuelle Einstellungen lesen"
        }
        "Yes (y)" => "Ja (y)",
        "Cancel (n)" => "Abbrechen (n)",
        "y confirm · Enter/Esc cancel" => "y bestätigen · Enter/Esc abbrechen",
        "On" => "Ein",
        "Sandbox" => "Sandbox",
        "Network access" => "Netzwerkzugriff",
        "switch" => "umschalten",
        "Sandbox off" => "Sandbox aus",
        "No network" => "Kein Netzwerk",
        "Not used in Full access" => "Gilt nicht im Vollzugriff",
        "Not used while the sandbox is off" => "Gilt nicht bei ausgeschalteter Sandbox",
        "Command sandbox" => "Befehls-Sandbox",
        "Command sandbox · all sessions on this computer" => {
            "Befehls-Sandbox · alle Sitzungen auf diesem Computer"
        }
        "Command sandbox · all sessions on {computer}" => {
            "Befehls-Sandbox · alle Sitzungen auf {computer}"
        }
        "Confines commands in Workspace write and Auto review. Applies to new commands." => {
            "Begrenzt Befehle in den Modi Arbeitsbereich schreiben und Automatische Prüfung. Gilt für neue Befehle."
        }
        "Network access for sandboxed commands. Applies to new commands." => {
            "Netzwerkzugriff für Befehle in der Sandbox. Gilt für neue Befehle."
        }
        "The connected server is too old for Auto review. Update Dim there to use it." => {
            "Der verbundene Server ist zu alt für die automatische Prüfung. Aktualisiere Dim dort."
        }
        "Now: this server keeps commands inside its workspace in every mode." => {
            "Jetzt: Dieser Server hält Befehle in jedem Modus in seinem Arbeitsbereich."
        }
        "Confines commands in every mode on this server. Applies to new commands." => {
            "Begrenzt Befehle auf diesem Server in jedem Modus. Gilt für neue Befehle."
        }
        "Now: commands run without a sandbox, unless this server confines them to a workspace." => {
            "Jetzt: Befehle laufen ohne Sandbox, sofern dieser Server sie nicht auf einen Arbeitsbereich begrenzt."
        }
        "Now: commands run without a sandbox." => "Jetzt: Befehle laufen ohne Sandbox.",
        "Now: commands run without a sandbox; only file tools stay in the workspace." => {
            "Jetzt: Befehle laufen ohne Sandbox; nur Datei-Tools bleiben im Arbeitsbereich."
        }
        "Now: commands write only the workspace and granted paths, cannot read credentials, and can use the network." => {
            "Jetzt: Befehle schreiben nur in den Arbeitsbereich und freigegebene Pfade, können keine Zugangsdaten lesen und dürfen das Netzwerk nutzen."
        }
        "Now: commands write only the workspace and granted paths, cannot read credentials, and have no network." => {
            "Jetzt: Befehle schreiben nur in den Arbeitsbereich und freigegebene Pfade, können keine Zugangsdaten lesen und haben kein Netzwerk."
        }
        "Workspace and granted paths writable; other risks usually ask." => {
            "Arbeitsbereich und freigegebene Pfade beschreibbar; andere Risiken fragen meist nach."
        }
        "No sandbox" => "Keine Sandbox",
        "Commands refused" => "Befehle abgelehnt",
        "Write-only sandbox" => "Nur-Schreib-Sandbox",
        "On (write-only)" => "Ein (nur Schreiben)",
        "On (cannot turn off)" => "Ein (nicht abschaltbar)",
        "Off (refuses commands)" => "Aus (lehnt Befehle ab)",
        "keep on" => "aktiv lassen",
        "Now: new commands are refused because this server requires strict isolation that this write-only sandbox does not support." => {
            "Aktuell: Neue Befehle werden abgelehnt, da dieser Server eine strenge Isolation erfordert, die diese Nur-Schreib-Sandbox nicht unterstützt."
        }
        "Now: commands write only the workspace and granted paths and can use the network, but credential reads are not blocked on this host." => {
            "Aktuell: Befehle schreiben nur in den Arbeitsbereich und freigegebene Pfade und können das Netzwerk nutzen, aber das Lesen von Zugangsdaten wird auf diesem Host nicht blockiert."
        }
        "Now: new commands are refused because this write-only sandbox cannot disable network access." => {
            "Aktuell: Neue Befehle werden abgelehnt, da diese Nur-Schreib-Sandbox den Netzwerkzugriff nicht deaktivieren kann."
        }
        "Write-only confinement in Workspace write and Auto review (credential reads are not blocked). Applies to new commands." => {
            "Nur-Schreib-Beschränkung in „Arbeitsbereich schreiben“ und „Automatische Prüfung“ (Lesen von Zugangsdaten wird nicht blockiert). Gilt für neue Befehle."
        }
        "This write-only sandbox cannot disable network access; turning it off refuses commands. Turn it on to run commands." => {
            "Diese Nur-Schreib-Sandbox kann den Netzwerkzugriff nicht deaktivieren; im ausgeschalteten Zustand werden Befehle abgelehnt. Zum Ausführen einschalten."
        }
        "This write-only sandbox cannot disable network access; disabling it would refuse commands." => {
            "Diese Nur-Schreib-Sandbox kann den Netzwerkzugriff nicht deaktivieren; das Ausschalten würde Befehle ablehnen."
        }
        "Read only" => "Nur lesen",
        "Workspace write" => "Arbeitsbereich schreiben",
        "Auto review" => "Automatische Prüfung",
        "Auto-review model" => "Modell für automatische Prüfung",
        "Choose the model used for Auto review." => {
            "Wählen Sie das Modell für die automatische Prüfung."
        }
        "Safe asks are auto-reviewed; risky actions escalate to you with a summary." => {
            "Sichere Anfragen werden automatisch geprüft; riskante Aktionen werden mit Zusammenfassung vorgelegt."
        }
        "Loading auto-review settings…" => {
            "Einstellungen für automatische Prüfung werden geladen…"
        }
        "Follow session model" => "Sitzungsmodell verwenden",
        "Fast approval" => "Schnelle Freigabe",
        "Optional decision model for faster approval checks." => {
            "Optionales Entscheidungsmodell für schnellere Prüfungen."
        }
        "Auto-review model falls back to manual approval on error or timeout." => {
            "Bei Fehler oder Zeitüberschreitung erfolgt eine manuelle Freigabe."
        }
        "auto-approved" => "automatisch freigegeben",
        "auto-denied" => "automatisch abgelehnt",
        "Agent" => "Agent",
        "agent" => "Agent",
        "command" => "Befehl",
        "ended" => "beendet",
        "Signed in" => "Angemeldet",
        "Retry" => "Erneut versuchen",
        "Provider changed; review the retained draft and press Apply again" => {
            "Anbieter geändert; prüfe den behaltenen Entwurf und drücke erneut Anwenden"
        }
        "y allow · a always · n reject · ←→/Tab move · Enter confirm" => {
            "y erlauben · a immer · n ablehnen · ←→/Tab bewegen · Enter bestätigen"
        }
        "1 subagent" => "1 Subagent",
        "{count} subagents" => "{count} Subagenten",
        "1 loop" => "1 Schleife",
        "{count} loops" => "{count} Schleifen",
        "Loops unavailable" => "Schleifen nicht verfügbar",
        "{field}: {error} Your text is kept in {path}" => {
            "{field}: {error} Dein Text bleibt in {path}"
        }
        "{field}: {error}" => "{field}: {error}",
        "Prompts: {error}" => "Prompts: {error}",
        "Tools" => "Werkzeuge",
        "Tool mode" => "Werkzeugmodus",
        "Normal" => "Normal",
        "Code Mode" => "Code-Modus",
        "Shell" => "Shell",
        "Paused" => "Pausiert",
        "Pausing" => "Wird pausiert",
        "Resuming" => "Wird fortgesetzt",
        "Activities" => "Aktivitäten",
        "Only the first page of activities is shown" => {
            "Nur die erste Seite der Aktivitäten wird angezeigt"
        }
        "Final result" => "Endergebnis",
        "The preview is cut; the run archive holds the whole result" => {
            "Die Vorschau ist gekürzt; das Laufarchiv enthält das ganze Ergebnis"
        }
        "No result yet" => "Noch kein Ergebnis",
        "p pause · r resume · x stop workflow · Esc back" => {
            "p pausieren · r fortsetzen · x Workflow stoppen · Esc zurück"
        }
        "p pause · r resume · x stop workflow · Esc close" => {
            "p pausieren · r fortsetzen · x Workflow stoppen · Esc schließen"
        }
        "manage execution environments" => "Ausführungsumgebungen verwalten",
        "Environments" => "Umgebungen",
        "Enter default/attach · Ctrl+X detach · Ctrl+R refresh · Esc close" => {
            "Enter Standard/verbinden · Ctrl+X trennen · Ctrl+R aktualisieren · Esc schließen"
        }
        "Loading environments…" => "Umgebungen werden geladen…",
        "No environments available" => "Keine Umgebungen verfügbar",
        "No matching environments" => "Keine passenden Umgebungen",
        "New E2B sandbox" => "Neue E2B-Sandbox",
        "Session environments" => "Sitzungsumgebungen",
        "Available environments" => "Verfügbare Umgebungen",
        _ => return None,
    })
}
