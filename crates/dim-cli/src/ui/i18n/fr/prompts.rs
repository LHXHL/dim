pub fn lookup(english: &str) -> Option<&'static str> {
    Some(match english {
        "Reasoning effort" => "Effort de raisonnement",
        "Loading reasoning efforts…" => "Chargement des efforts de raisonnement…",
        "Current: {value}" => "Actuel : {value}",
        "Model default" => "Valeur par défaut du modèle",
        "This model does not advertise reasoning efforts." => {
            "Ce modèle ne propose pas d’options d’effort de raisonnement."
        }
        "↑↓ move · 1-9 select · Enter apply · Esc cancel" => {
            "↑↓ déplacer · 1-9 choisir · Enter appliquer · Esc annuler"
        }
        "Model changed; reopen /effort to choose its reasoning effort." => {
            "Le modèle a changé ; rouvrez /effort pour choisir son effort de raisonnement."
        }
        "The agent is still running." => "Agent toujours en cours.",
        "AskUser is waiting for an answer." => "AskUser attend une réponse.",
        "A permission request is waiting." => "Demande d'autorisation en attente.",
        "Background work may still be active." => "Des tâches de fond peuvent être actives.",
        "Exit dimcode?" => "Quitter dimcode?",
        "Exit" => "Quitter",
        "Stay" => "Rester",
        "y exit · n stay · ←→ move · enter confirm" => {
            "y quitter · n rester · ←→ déplacer · enter valider"
        }
        "Update available" => "Mise à jour disponible",
        "Version {latest} is available (you have {current})." => {
            "Version {latest} disponible (actuelle: {current})."
        }
        "Update now" => "Mettre à jour",
        "To update, exit DimCode and run: {command}" => {
            "Pour mettre à jour, quittez DimCode et exécutez : {command}"
        }
        "Finish or stop the current work first (a running turn, shell command, or pending prompt)." => {
            "Terminez ou arrêtez d'abord le travail en cours (tour en cours, commande shell ou question en attente)."
        }
        "Waiting for this Session's state after the switch." => {
            "En attente de l'état de cette session après le changement."
        }
        "Waiting for the Session switch to finish." => {
            "En attente de la fin du changement de session."
        }
        "Checking for updates…" => "Recherche de mises à jour…",
        "DimCode {version} is up to date." => "DimCode {version} est à jour.",
        "Skip this version" => "Ignorer cette version",
        "Skipped {version}." => "{version} ignorée.",
        "Close" => "Fermer",
        "←→ move · Enter confirm · Esc close" => "←→ déplacer · Enter valider · Esc fermer",
        "Permission required" => "Autorisation requise",
        "Allow once" => "Autoriser une fois",
        "Allow always" => "Toujours autoriser",
        "Allow for this session" => "Autoriser pour cette session",
        "Allow for workspace" => "Autoriser pour cet espace",
        "y session · n reject · ←→/Tab move · Enter confirm" => {
            "y session · n refuser · ←→/Tab déplacer · Enter valider"
        }
        "Reject" => "Refuser",
        "Approve for me" => "Approuver pour moi",
        "Full access" => "Accès complet",
        "Run {tool}" => "Exécuter {tool}",
        "edit {count} replacement in {path}" => "edit {count} remplacement dans {path}",
        "edit {count} replacements in {path}" => "edit {count} remplacements dans {path}",
        "Changing the approvals mode from here is not yet available" => {
            "Mode d'approbation non modifiable ici pour l'instant"
        }
        "y allow · n reject · ←→/Tab move · Enter confirm" => {
            "y autoriser · n refuser · ←→/Tab déplacer · Enter valider"
        }
        "Enter submit · Tab edit · / commands · Esc decline" => {
            "Enter envoyer · Tab modifier · / commandes · Esc décliner"
        }
        "Space toggle · Tab next · / commands · Esc decline" => {
            "Space cocher · Tab suivante · / commandes · Esc décliner"
        }
        "1-9 select · Tab next · / commands · Esc decline" => {
            "1-9 choisir · Tab suivante · / commandes · Esc décliner"
        }
        "Question" => "Question",
        "↑↓ scroll" => "↑↓ défiler",
        "replacements {from}-{to} of {count}" => "remplacements {from}-{to} sur {count}",
        "Question on branch {branch}" => "Question de la branche {branch}",
        "Permission on branch {branch}" => "Permission sur la branche {branch}",
        "Sending answer…" => "Envoi…",
        "Question not ready; press Enter to send again" => {
            "Question pas prête; Enter pour renvoyer"
        }
        "Confirm" => "Confirmer",
        "Enter save · Esc back" => "Enter enregistrer · Esc retour",
        "Enter submit · 1-9 edit · Tab/←→ back · / commands · Esc decline" => {
            "Enter envoyer · 1-9 modifier · Tab/←→ retour · / commandes · Esc décliner"
        }
        "↑↓ move · Space toggle · Enter next · Tab/←→ switch · / commands · Esc decline" => {
            "↑↓ déplacer · Space cocher · Enter suivante · Tab/←→ changer · / commandes · Esc décliner"
        }
        "↑↓ move · 1-9 select · Enter next · Tab/←→ switch · / commands · Esc decline" => {
            "↑↓ déplacer · 1-9 choisir · Enter suivante · Tab/←→ changer · / commandes · Esc décliner"
        }
        "AskUserQuestion received an invalid payload." => "AskUserQuestion: données invalides.",
        "Missing answer for Q{index}" => "Réponse manquante pour Q{index}",
        "Type your own answer" => "Saisir votre réponse",
        "Review your answers and press Enter to submit." => {
            "Vérifier les réponses puis Enter pour envoyer."
        }
        "Not answered" => "Sans réponse",
        "Tool Approvals" => "Approbations d'outils",
        "Approval" => "Approbation",
        "Ask" => "Demander",
        "Ask before commands, network, outside writes and unclassified tools" => {
            "Demander avant les commandes, le réseau, les écritures hors espace et les outils non classés"
        }
        "full access" => "accès complet",
        "All tools run automatically, bypass permissions" => {
            "Tous les outils s'exécutent sans autorisation"
        }
        "approve for me" => "approuver pour moi",
        "Agent automatically reviews commands and tool actions. Unsafe commands ask for confirmation; routine actions pass automatically, safe, smart, and convenient." => {
            "L'agent examine les commandes et actions d'outils. Les commandes risquées demandent confirmation; les actions courantes passent automatiquement: sûr, intelligent et pratique."
        }
        "Default permissions" => "Autorisations par défaut",
        "default" => "défaut",
        "Read tools run automatically, write tools require confirmation" => {
            "Outils de lecture automatiques, écriture sur confirmation"
        }
        "current" => "actuel",
        "↑↓/Tab move · Enter apply · Esc back" => {
            "↑↓/Tab déplacer · Enter appliquer · Esc retour"
        }
        "Confirm Full Access" => "Confirmer l'accès complet",
        "Cancel" => "Annuler",
        "Tab switch  Enter confirm  Esc cancel" => "Tab changer  Enter valider  Esc annuler",
        "Full access reduces confirmation prompts and can run sensitive actions, file changes, or external commands directly. Use it only when you trust the current task." => {
            "L'accès complet réduit les confirmations et peut exécuter directement actions sensibles, modifications de fichiers ou commandes externes. À utiliser seulement si vous faites confiance à la tâche."
        }
        "ran" => "a exécuté",
        "running" => "exécute",
        "read" => "a lu",
        "reading" => "lit",
        "explored" => "a exploré",
        "exploring" => "explore",
        "edited" => "a modifié",
        "editing" => "modifie",
        "changed" => "a changé",
        "changing" => "change",
        "Ran code" => "a exécuté le code",
        "Code" => "Code",
        "Running code" => "exécute le code",
        "checked on" => "a vérifié",
        "checking on" => "vérifie",
        "Explored" => "Exploré",
        "Exploring" => "Exploration",
        "Edited" => "Modifié",
        "Editing" => "Modification",
        "Changed" => "Changé",
        "Changing" => "Changement",
        "1 file" => "1 fichier",
        "{count} files" => "{count} fichiers",
        "… {count} more" => "… {count} de plus",
        "1 web page" => "1 page web",
        "{count} web pages" => "{count} pages web",
        "1 skill" => "1 skill",
        "{count} skills" => "{count} skills",
        "1 search" => "1 recherche",
        "{count} searches" => "{count} recherches",
        "1 command" => "1 commande",
        "{count} commands" => "{count} commandes",
        "1 task" => "1 tâche",
        "{count} tasks" => "{count} tâches",
        "1 tool" => "1 outil",
        "{count} tools" => "{count} outils",
        "1 delegation rejected" => "1 délégation rejetée",
        "{count} delegations rejected" => "{count} délégations rejetées",
        "{files} and {pages}" => "{files} et {pages}",
        ", " => ", ",
        " · {count} failed" => " · {count} en échec",
        " · {count} rejected" => " · {count} rejeté",
        "Read" => "Lire",
        "List" => "Lister",
        "Grep" => "Grep",
        "Search the web" => "Chercher sur le web",
        "Read skill" => "Lire le skill",
        "Search git history" => "Fouiller l'historique git",
        "Edit" => "Modifier",
        "Write" => "Écrire",
        "Create" => "Créer",
        " (detached)" => " (détaché)",
        "Checked on background task" => "Tâche de fond vérifiée",
        "Waiting…" => "En attente…",
        "… +{count} lines" => "… +{count} lignes",
        "New members from main inherit this policy; existing members retain theirs." => {
            "Les nouveaux membres issus de main héritent de cette politique ; les membres existants gardent la leur."
        }
        "Subagent tool approval" => "Approbation d'outil du sous-agent",
        "Resolves to: {path}" => "Pointe vers : {path}",
        _ => return None,
    })
}
