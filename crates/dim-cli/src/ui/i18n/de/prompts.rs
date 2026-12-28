pub fn lookup(english: &str) -> Option<&'static str> {
    Some(match english {
        "Reasoning effort" => "Denkaufwand",
        "Loading reasoning efforts…" => "Denkaufwand-Optionen werden geladen…",
        "Current: {value}" => "Aktuell: {value}",
        "Model default" => "Modellstandard",
        "This model does not advertise reasoning efforts." => {
            "Dieses Modell bietet keine Denkaufwand-Optionen an."
        }
        "↑↓ move · 1-9 select · Enter apply · Esc cancel" => {
            "↑↓ bewegen · 1-9 wählen · Enter anwenden · Esc abbrechen"
        }
        "Model changed; reopen /effort to choose its reasoning effort." => {
            "Modell geändert; /effort erneut öffnen, um den Denkaufwand zu wählen."
        }
        "The agent is still running." => "Der Agent läuft noch.",
        "AskUser is waiting for an answer." => "AskUser wartet auf Antwort.",
        "A permission request is waiting." => "Freigabeanfrage wartet.",
        "Background work may still be active." => "Hintergrundarbeit läuft evtl. noch.",
        "Exit dimcode?" => "dimcode beenden?",
        "Exit" => "Beenden",
        "Stay" => "Bleiben",
        "y exit · n stay · ←→ move · enter confirm" => {
            "y beenden · n bleiben · ←→ bewegen · enter bestätigen"
        }
        "Update available" => "Update verfügbar",
        "Version {latest} is available (you have {current})." => {
            "Version {latest} verfügbar (installiert: {current})."
        }
        "Update now" => "Jetzt aktualisieren",
        "To update, exit DimCode and run: {command}" => {
            "Zum Aktualisieren DimCode beenden und ausführen: {command}"
        }
        "Finish or stop the current work first (a running turn, shell command, or pending prompt)." => {
            "Beende oder stoppe zuerst die laufende Arbeit (laufender Turn, Shell-Befehl oder offene Rückfrage)."
        }
        "Waiting for this Session's state after the switch." => {
            "Warte auf den Zustand dieser Sitzung nach dem Wechsel."
        }
        "Waiting for the Session switch to finish." => {
            "Warte auf den Abschluss des Sitzungswechsels."
        }
        "Checking for updates…" => "Suche nach Updates…",
        "DimCode {version} is up to date." => "DimCode {version} ist aktuell.",
        "Skip this version" => "Version überspringen",
        "Skipped {version}." => "{version} übersprungen.",
        "Close" => "Schließen",
        "←→ move · Enter confirm · Esc close" => {
            "←→ bewegen · Enter bestätigen · Esc schließen"
        }
        "Permission required" => "Freigabe nötig",
        "Allow once" => "Einmal erlauben",
        "Allow always" => "Immer erlauben",
        "Allow for this session" => "Für diese Sitzung erlauben",
        "Allow for workspace" => "Für Arbeitsbereich erlauben",
        "y session · n reject · ←→/Tab move · Enter confirm" => {
            "y Sitzung · n ablehnen · ←→/Tab bewegen · Enter bestätigen"
        }
        "Reject" => "Ablehnen",
        "Approve for me" => "Für mich freigeben",
        "Full access" => "Vollzugriff",
        "Run {tool}" => "{tool} ausführen",
        "edit {count} replacement in {path}" => "edit {count} Ersetzung in {path}",
        "edit {count} replacements in {path}" => "edit {count} Ersetzungen in {path}",
        "Changing the approvals mode from here is not yet available" => {
            "Freigabemodus hier noch nicht änderbar"
        }
        "y allow · n reject · ←→/Tab move · Enter confirm" => {
            "y erlauben · n ablehnen · ←→/Tab bewegen · Enter bestätigen"
        }
        "Enter submit · Tab edit · / commands · Esc decline" => {
            "Enter senden · Tab bearbeiten · / Befehle · Esc ablehnen"
        }
        "Space toggle · Tab next · / commands · Esc decline" => {
            "Space umschalten · Tab weiter · / Befehle · Esc ablehnen"
        }
        "1-9 select · Tab next · / commands · Esc decline" => {
            "1-9 wählen · Tab weiter · / Befehle · Esc ablehnen"
        }
        "Question" => "Frage",
        "↑↓ scroll" => "↑↓ scrollen",
        "replacements {from}-{to} of {count}" => "Ersetzungen {from}-{to} von {count}",
        "Question on branch {branch}" => "Frage aus Zweig {branch}",
        "Permission on branch {branch}" => "Berechtigung für Zweig {branch}",
        "Sending answer…" => "Sende Antwort…",
        "Question not ready; press Enter to send again" => {
            "Frage nicht bereit; Enter sendet erneut"
        }
        "Confirm" => "Bestätigen",
        "Enter save · Esc back" => "Enter speichern · Esc zurück",
        "Enter submit · 1-9 edit · Tab/←→ back · / commands · Esc decline" => {
            "Enter senden · 1-9 bearbeiten · Tab/←→ zurück · / Befehle · Esc ablehnen"
        }
        "↑↓ move · Space toggle · Enter next · Tab/←→ switch · / commands · Esc decline" => {
            "↑↓ bewegen · Space umschalten · Enter weiter · Tab/←→ wechseln · / Befehle · Esc ablehnen"
        }
        "↑↓ move · 1-9 select · Enter next · Tab/←→ switch · / commands · Esc decline" => {
            "↑↓ bewegen · 1-9 wählen · Enter weiter · Tab/←→ wechseln · / Befehle · Esc ablehnen"
        }
        "AskUserQuestion received an invalid payload." => "AskUserQuestion: ungültige Daten.",
        "Missing answer for Q{index}" => "Antwort für F{index} fehlt",
        "Type your own answer" => "Eigene Antwort eingeben",
        "Review your answers and press Enter to submit." => {
            "Antworten prüfen und mit Enter senden."
        }
        "Not answered" => "Nicht beantwortet",
        "Tool Approvals" => "Tool-Freigaben",
        "Approval" => "Freigabe",
        "Ask" => "Fragen",
        "Ask before commands, network, outside writes and unclassified tools" => {
            "Vor Befehlen, Netzwerk, Schreiben außerhalb und nicht eingeordneten Tools fragen"
        }
        "full access" => "Vollzugriff",
        "All tools run automatically, bypass permissions" => {
            "Alle Tools laufen automatisch, ohne Freigabe"
        }
        "approve for me" => "für mich freigeben",
        "Agent automatically reviews commands and tool actions. Unsafe commands ask for confirmation; routine actions pass automatically, safe, smart, and convenient." => {
            "Agent prüft Befehle und Tool-Aktionen automatisch. Unsichere Befehle fragen nach; Routineaktionen laufen automatisch – sicher, smart, bequem."
        }
        "Default permissions" => "Standardberechtigungen",
        "default" => "Standard",
        "Read tools run automatically, write tools require confirmation" => {
            "Lese-Tools laufen automatisch, Schreib-Tools brauchen Bestätigung"
        }
        "current" => "aktuell",
        "↑↓/Tab move · Enter apply · Esc back" => {
            "↑↓/Tab bewegen · Enter anwenden · Esc zurück"
        }
        "Confirm Full Access" => "Vollzugriff bestätigen",
        "Cancel" => "Abbrechen",
        "Tab switch  Enter confirm  Esc cancel" => "Tab wechseln  Enter bestätigen  Esc abbrechen",
        "Full access reduces confirmation prompts and can run sensitive actions, file changes, or external commands directly. Use it only when you trust the current task." => {
            "Vollzugriff reduziert Rückfragen und kann sensible Aktionen, Dateiänderungen oder externe Befehle direkt ausführen. Nur bei vertrauenswürdiger Aufgabe nutzen."
        }
        "ran" => "ausgeführt",
        "running" => "führt aus",
        "read" => "gelesen",
        "reading" => "liest",
        "explored" => "erkundet",
        "exploring" => "erkundet",
        "edited" => "bearbeitet",
        "editing" => "bearbeitet",
        "changed" => "geändert",
        "changing" => "ändert",
        "Ran code" => "Code ausgeführt",
        "Code" => "Code",
        "Running code" => "Code wird ausgeführt",
        "checked on" => "geprüft",
        "checking on" => "prüft",
        "Explored" => "Erkundet",
        "Exploring" => "Erkundet",
        "Edited" => "Bearbeitet",
        "Editing" => "Bearbeitet",
        "Changed" => "Geändert",
        "Changing" => "Ändert",
        "1 file" => "1 Datei",
        "{count} files" => "{count} Dateien",
        "… {count} more" => "… {count} weitere",
        "1 web page" => "1 Webseite",
        "{count} web pages" => "{count} Webseiten",
        "1 skill" => "1 Skill",
        "{count} skills" => "{count} Skills",
        "1 search" => "1 Suche",
        "{count} searches" => "{count} Suchen",
        "1 command" => "1 Befehl",
        "{count} commands" => "{count} Befehle",
        "1 task" => "1 Aufgabe",
        "{count} tasks" => "{count} Aufgaben",
        "1 tool" => "1 Tool",
        "{count} tools" => "{count} Tools",
        "1 delegation rejected" => "1 Delegation abgelehnt",
        "{count} delegations rejected" => "{count} Delegationen abgelehnt",
        "{files} and {pages}" => "{files} und {pages}",
        ", " => ", ",
        " · {count} failed" => " · {count} fehlgeschlagen",
        " · {count} rejected" => " · {count} abgelehnt",
        "Read" => "Lesen",
        "List" => "Auflisten",
        "Grep" => "Grep",
        "Search the web" => "Websuche",
        "Read skill" => "Skill lesen",
        "Search git history" => "Git-Verlauf durchsuchen",
        "Edit" => "Bearbeiten",
        "Write" => "Schreiben",
        "Create" => "Erstellen",
        " (detached)" => " (im Hintergrund)",
        "Checked on background task" => "Hintergrundaufgabe geprüft",
        "Waiting…" => "Warte…",
        "… +{count} lines" => "… +{count} Zeilen",
        "New members from main inherit this policy; existing members retain theirs." => {
            "Neue Mitglieder von main erben diese Richtlinie; bestehende behalten ihre."
        }
        "Subagent tool approval" => "Subagent-Toolfreigabe",
        "Resolves to: {path}" => "Verweist auf: {path}",
        _ => return None,
    })
}
