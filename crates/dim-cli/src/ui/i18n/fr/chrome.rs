pub fn lookup(english: &str) -> Option<&'static str> {
    Some(match english {
        "Done" => "Terminé",
        "Account sharing changed." => "Le partage du compte a changé.",
        "Dim account remote access" => "Accès à distance via le compte Dim",
        "Add device" => "Ajouter un appareil",
        "Authorized devices" => "Appareils autorisés",
        "Allow connections" => "Autoriser les connexions",
        "Revoke all local pairings" => "Révoquer tous les jumelages locaux",
        "Disconnect LAN and Tailscale terminals and require pairing again?" => {
            "Déconnecter les terminaux LAN et Tailscale et exiger un nouveau jumelage ?"
        }
        "Account sharing is unavailable in this build." => {
            "Le partage via un compte est indisponible dans cette version."
        }
        "Authorize and enable" => "Autoriser et activer",
        "Enable a connection method first." => "Activez d’abord un mode de connexion.",
        "No authorized devices" => "Aucun appareil autorisé",
        "Lists Dim-account authorizations only; LAN and Tailscale pairings stay under their own method." => {
            "Liste uniquement les autorisations du compte Dim ; les appairages LAN et Tailscale restent dans leur méthode."
        }
        "Revoke access" => "Révoquer l’accès",
        "Device authorization" => "Autorisation de l’appareil",
        "Revoke access?" => "Révoquer l’accès ?",
        "Paired computers" => "Ordinateurs jumelés",
        "Paired computer" => "Ordinateur jumelé",
        "Pre-upgrade pairings (shared credential)" => {
            "Jumelages avant mise à jour (identifiant partagé)"
        }
        "Online" => "En ligne",
        "Offline" => "Hors ligne",
        "Removing" => "Suppression",
        "Never" => "Jamais",
        "LAN / Tailscale" => "LAN / Tailscale",
        "Lists computers paired via LAN or Tailscale." => {
            "Liste les ordinateurs jumelés via LAN ou Tailscale."
        }
        "No paired computers" => "Aucun ordinateur jumelé",
        "Method: {method}" => "Méthode : {method}",
        "Status: {status}" => "État : {status}",
        "Paired: {time}" => "Jumelé : {time}",
        "Last connected: {time}" => "Dernière connexion : {time}",
        "Remove computer" => "Retirer l’ordinateur",
        "Remove computer?" => "Retirer l’ordinateur ?",
        "Disconnects this computer and requires pairing again. Other paired computers stay connected." => {
            "Déconnecte cet ordinateur et impose un nouveau jumelage. Les autres ordinateurs jumelés restent connectés."
        }
        "Show QR code" => "Afficher le QR code",
        "Account invitation" => "Invitation du compte",
        "Generate a new code" => "Générer un nouveau code",
        "Device authorized" => "Appareil autorisé",
        "Enlarge the terminal to show the QR code." => {
            "Agrandissez le terminal pour afficher le QR code."
        }
        "Space toggle · Enter open · Esc back" => {
            "Espace basculer · Entrée ouvrir · Échap retour"
        }
        "↑↓ move · Enter select · Esc back" => {
            "↑↓ naviguer · Entrée sélectionner · Échap retour"
        }
        "Sharing helper stopped." => "Le processus de partage s’est arrêté.",
        "Your Dim plan has expired; Dim-hosted models are unavailable" => {
            "Votre abonnement Dim a expiré. Les modèles hébergés par Dim sont indisponibles."
        }
        "Renew your Dim plan: {url}" => "Renouvelez votre abonnement Dim : {url}",
        "Computers" => "Ordinateurs",
        "Reconnect {name}" => "Se reconnecter à {name}",
        "Resume this view" => "Reprendre cette vue",
        "Current" => "Actuel",
        "Ctrl+X forget pairing" => "Ctrl+X oublier le jumelage",
        "Forget the saved pairing for {name}?" => "Oublier le jumelage enregistré avec {name} ?",
        "Remembered" => "Mémorisé",
        "Pairing required" => "Jumelage requis",
        "New pairing code" => "Nouveau code de jumelage",
        "Pairing code" => "Code de jumelage",
        "Revoke all pairings" => "Révoquer tous les jumelages",
        "Disconnect all shared terminals and require pairing again?" => {
            "Déconnecter tous les terminaux partagés et exiger un nouveau jumelage ?"
        }
        "Valid for five minutes and one computer." => {
            "Valable cinq minutes pour un seul ordinateur."
        }
        "Pairing code expired." => "Le code de jumelage a expiré.",
        "Enter the pairing code shown on the other computer" => {
            "Saisissez le code de jumelage affiché sur l’autre ordinateur"
        }
        "Pairing code is invalid or expired. Generate a new code on the other computer." => {
            "Le code est invalide ou a expiré. Générez-en un nouveau sur l’autre ordinateur."
        }
        "Pairing was reset. Generate a new code on the other computer." => {
            "Le jumelage a été réinitialisé. Générez un nouveau code sur l’autre ordinateur."
        }
        "Add by address…" => "Ajouter par adresse…",
        "Connection method" => "Mode de connexion",
        "Backend" => "Moteur",
        "Allowed node or tag" => "Nœud ou étiquette autorisés",
        "Backend (system or node hostname)" => "Moteur (system ou nom du nœud)",
        "Pairing" => "Appairage",
        "Terminal" => "Terminal",
        "Ready" => "Disponible",
        "Starting…" => "Démarrage…",
        "Tailscale is not running" => "Tailscale est arrêté",
        "Sign in to Tailscale" => "Connectez-vous à Tailscale",
        "Tailscale node key expired" => "La clé du nœud Tailscale a expiré",
        "Choose an allowed node or tag" => "Choisissez un nœud ou une étiquette autorisés",
        "LAN or Tailscale" => "Réseau local ou Tailscale",
        "Connecting…" => "Connexion…",
        "New session…" => "Nouvelle session…",
        "Choose a directory" => "Choisir un dossier",
        "Drives" => "Lecteurs",
        "Parent" => "Dossier parent",
        "PROJECTS" => "PROJETS",
        "RECENT SESSIONS" => "SESSIONS RÉCENTES",
        "1 session · {time}" => "1 session · {time}",
        "{count} sessions · {time}" => "{count} sessions · {time}",
        "New session in this project" => "Nouvelle session dans ce projet",
        "Enter open · N new session · Esc back" => {
            "Entrée ouvrir · N nouvelle session · Échap retour"
        }
        "Enter open · Esc back" => "Entrée ouvrir · Échap retour",
        "Enter open · Ctrl+S start here · Esc back" => {
            "Entrée ouvrir · Ctrl+S démarrer ici · Échap retour"
        }
        "Set TS_AUTHKEY for embedded node" => "Définissez TS_AUTHKEY pour le nœud intégré",
        "No other computers found." => "Aucun autre ordinateur trouvé.",
        "Other computer: enable sharing (dimcode share enable). LAN discovery uses mDNS on the same network. For Tailscale, run dimcode share method tailscale on, dimcode share tailscale allow <node|tag>, and tag the host with tag:dim-share." => {
            "Autre ordinateur : activez le partage (dimcode share enable). La découverte LAN utilise mDNS sur le même réseau. Pour Tailscale, exécutez dimcode share method tailscale on, dimcode share tailscale allow <node|tag> et ajoutez l’étiquette tag:dim-share à l’hôte."
        }
        "This computer: start Tailscale (tailscaled) to discover or reach Tailscale computers." => {
            "Cet ordinateur : démarrez Tailscale (tailscaled) pour découvrir ou joindre les ordinateurs Tailscale."
        }
        "This computer: sign in to Tailscale (tailscale up) to discover or reach Tailscale computers." => {
            "Cet ordinateur : connectez-vous à Tailscale (tailscale up) pour découvrir ou joindre les ordinateurs Tailscale."
        }
        "This computer: renew the expired Tailscale node key (tailscale up)." => {
            "Cet ordinateur : renouvelez la clé de nœud Tailscale expirée (tailscale up)."
        }
        "This computer: set TS_AUTHKEY to enroll the embedded Tailscale node, or switch backend to system." => {
            "Cet ordinateur : définissez TS_AUTHKEY pour inscrire le nœud Tailscale intégré, ou basculez le moteur sur system."
        }
        "This computer: Tailscale is ready; peers need tag:dim-share in ACLs for discovery, or use Add by address…." => {
            "Cet ordinateur : Tailscale est prêt ; les pairs doivent porter tag:dim-share dans les ACL pour être découverts, ou utilisez Ajouter par adresse…."
        }
        "This computer: Tailscale is not running. Start Tailscale (tailscaled) or configure an embedded backend with dimcode share tailscale backend <hostname>." => {
            "Cet ordinateur : Tailscale n’est pas en cours d’exécution. Démarrez Tailscale (tailscaled) ou configurez un moteur intégré avec dimcode share tailscale backend <hostname>."
        }
        "This computer: Tailscale is not signed in. Run tailscale up, or set TS_AUTHKEY for an embedded node." => {
            "Cet ordinateur : Tailscale n’est pas connecté. Exécutez tailscale up ou définissez TS_AUTHKEY pour un nœud intégré."
        }
        "This computer: Tailscale node key expired. Run tailscale up to renew it." => {
            "Cet ordinateur : la clé du nœud Tailscale a expiré. Exécutez tailscale up pour la renouveler."
        }
        "This computer: enter the other computer's MagicDNS name instead of a raw Tailscale IPv6 address." => {
            "Cet ordinateur : saisissez le nom MagicDNS de l’autre ordinateur plutôt qu’une adresse IPv6 Tailscale brute."
        }
        "This computer: enter a Tailscale MagicDNS name or IPv4 address (for example, host.tailnet.ts.net or 100.x.y.z)." => {
            "Cet ordinateur : saisissez un nom MagicDNS Tailscale ou une adresse IPv4 (par exemple host.tailnet.ts.net ou 100.x.y.z)."
        }
        "This computer: embedded Tailscale node needs TS_AUTHKEY to sign in." => {
            "Cet ordinateur : le nœud Tailscale intégré nécessite TS_AUTHKEY pour se connecter."
        }
        "Other computer: Tailscale sharing is off. Run dimcode share enable and dimcode share method tailscale on." => {
            "Autre ordinateur : le partage Tailscale est désactivé. Exécutez dimcode share enable et dimcode share method tailscale on."
        }
        "Other computer: allow this computer with dimcode share tailscale allow <this node or tag>." => {
            "Autre ordinateur : autorisez cet ordinateur avec dimcode share tailscale allow <ce nœud ou cette étiquette>."
        }
        "Other computer: Tailscale host not found. Check its MagicDNS name or IPv4 address and ensure both computers are on the same tailnet." => {
            "Autre ordinateur : hôte Tailscale introuvable. Vérifiez son nom MagicDNS ou son adresse IPv4 et assurez-vous que les deux ordinateurs sont sur le même tailnet."
        }
        "Other computer: could not connect over Tailscale. On the other computer, run dimcode share enable, dimcode share method tailscale on, and dimcode share tailscale allow <this node or tag>." => {
            "Autre ordinateur : connexion via Tailscale impossible. Sur l’autre ordinateur, exécutez dimcode share enable, dimcode share method tailscale on et dimcode share tailscale allow <ce nœud ou cette étiquette>."
        }
        "Other computer: incompatible Dim sharing version. Update dimcode on both computers." => {
            "Autre ordinateur : version de partage Dim incompatible. Mettez à jour dimcode sur les deux ordinateurs."
        }
        "Other computer: saved computer identity changed. Press Ctrl+X on the computer to forget its pairing, then pair again." => {
            "Autre ordinateur : l’identité enregistrée de l’ordinateur a changé. Appuyez sur Ctrl+X pour oublier son appairage, puis appairez-le à nouveau."
        }
        "Live now" => "En cours",
        "Live now ({count})" => "En cours ({count})",
        "Loading live sessions..." => "Chargement des sessions en cours...",
        "No sessions are running on this computer." => {
            "Aucune session n’est en cours sur cet ordinateur."
        }
        "No sessions are running on {name}." => "Aucune session n’est en cours sur {name}.",
        "Live sessions are not available on this server version." => {
            "Les sessions en cours ne sont pas disponibles sur cette version du serveur."
        }
        "Enter attach · Ctrl+R refresh · Esc back" => {
            "Entrée joindre · Ctrl+R actualiser · Échap retour"
        }
        "attached" => "connectée",
        "(current)" => "(actuelle)",
        "Enter a path…" => "Saisir un chemin…",
        "Computer address" => "Adresse de l’ordinateur",
        "Directory path" => "Chemin du dossier",
        "Remember on this computer" => "Mémoriser sur cet ordinateur",
        "Enter confirm · Esc back" => "Entrée confirmer · Échap retour",
        "choose a computer and session" => "choisir un ordinateur et une session",
        "Finding computers…" => "Recherche des ordinateurs…",
        "No computers" => "Aucun ordinateur",
        "This computer" => "Cet ordinateur",
        "Remote access" => "Accès à distance",
        "Allow connections to this computer" => "Autoriser les connexions à cet ordinateur",
        "Computer name" => "Nom de l’ordinateur",
        "Addresses" => "Adresses",
        "y confirm · Esc cancel" => "y confirmer · Échap annuler",
        "Enter save · Esc cancel" => "Entrée enregistrer · Échap annuler",
        "Loading…" => "Chargement…",
        "Beginning of conversation" => "Début de la conversation atteint",
        "Tab / Enter complete" => "Tab / Enter compléter",
        "Queue" => "File d’attente",
        "Export session" => "Exporter la session",
        "Enter steer · x delete held · Esc close" => {
            "Enter orienter · x supprimer le message retenu · Esc fermer"
        }
        "No queued messages." => "Aucun message en file d’attente.",
        "Held · awaiting application" => "Retenu · en attente d’application",
        "Held" => "Retenu",
        "Unread" => "Non lu",
        "Enter export · Esc cancel" => "Enter exporter · Esc annuler",
        "Messages with attachments stay queued; use /queue to steer or delete them" => {
            "Les messages avec pièces jointes restent en file ; utilisez /queue pour orienter ou les supprimer"
        }
        "/queue · Shift+← edit last · empty: {key} steer · Ctrl+Enter send now" => {
            "/queue · Shift+← modifier le dernier · brouillon vide : {key} pour orienter · Ctrl+Enter envoie aussitôt"
        }
        "+{count} more · {hint}" => "+{count} de plus · {hint}",
        "steer or delete queued messages" => "orienter avec les messages en file ou les supprimer",
        "export this conversation" => "exporter cette conversation",
        "copy the last assistant message as Markdown" => {
            "copier le dernier message de l’assistant en Markdown"
        }
        "No assistant message to copy." => "Aucun message de l’assistant à copier.",
        "Copied the last assistant message as Markdown." => {
            "Le dernier message de l’assistant a été copié en Markdown."
        }
        "Copy request sent to terminal." => "Demande de copie envoyée au terminal.",
        "Could not copy: clipboard unavailable." => {
            "Échec de la copie : le presse-papiers est indisponible."
        }
        "Usage: /copy" => "Utilisation : /copy",
        "The centre moved before /copy ran; nothing was copied" => {
            "La vue a changé avant l’exécution de /copy. Rien n’a été copié."
        }
        "That message has already left the queue." => "Ce message a déjà quitté la file d’attente.",
        "Exported {format}: {path}" => "Exporté en {format} : {path}",
        "Enter output / interrupt member · x stop command · Esc close" => {
            "Enter sortie / interrompre membre · x arrêter commande · Esc fermer"
        }
        "Enter output / interrupt member · x stop command · Ctrl+X stop all · Esc close" => {
            "Enter sortie / interrompre membre · x arrêter commande · Ctrl+X tout arrêter · Esc fermer"
        }
        "Loading branch history... Stop-all unavailable" => {
            "Chargement de l'historique… Arrêt global indisponible"
        }
        "Branch history failed; reopen to retry" => "Échec de l'historique; rouvrir pour réessayer",
        "Branch history is incomplete; stop-all unavailable" => {
            "Historique incomplet; arrêt global indisponible"
        }
        "Running" => "En cours",
        "Lines" => "Lignes",
        "Enter show · p continue from here · x end it · Esc close" => {
            "Enter afficher · p continuer ici · x terminer · Esc fermer"
        }
        "Main line" => "ligne principale",
        "Start" => "origine",
        "the default branch and the lines it continues from stay open; continue on another line first" => {
            "La branche par défaut et les lignes dont elle continue restent ouvertes ; continuez d'abord sur une autre ligne"
        }
        "The old default branch stays open and keeps the lines it opened. The root keeps its own right to open a line in either direction." => {
            "L'ancienne branche par défaut reste ouverte et conserve les lignes qu'elle a ouvertes. La racine garde son propre droit d'ouvrir une ligne dans les deux sens."
        }
        "The old default branch stays open and keeps the lines it opened. The two lines swap the right to open a line." => {
            "L'ancienne branche par défaut reste ouverte et conserve les lignes qu'elle a ouvertes. Les deux lignes échangent le droit d'en ouvrir une."
        }
        "This session has no lines." => "Cette session n'a aucune ligne.",
        "No matching lines." => "Aucune ligne correspondante.",
        "the session itself" => "la session elle-même",
        "working" => "en travail",
        "ended itself" => "s'est terminée",
        "ended by an operation" => "terminée par une opération",
        "ended with {id}" => "terminée avec {id}",
        "creation failed" => "création échouée",
        "shown" => "affichée",
        "line" => "ligne",
        "line {id}" => "ligne {id}",
        "jump to a message of the shown line" => "aller à un message de la ligne affichée",
        "Timeline" => "Chronologie",
        "Enter actions · Esc close" => "Enter actions · Esc fermer",
        "Timeline actions" => "Actions de chronologie",
        "↑↓ select · Enter confirm · Esc cancel" => {
            "↑↓ choisir · Enter confirmer · Esc annuler"
        }
        "Jump to message" => "Aller au message",
        "Edit as a new draft" => "Modifier comme nouveau brouillon",
        "Quote message" => "Citer le message",
        "Create branch from here" => "Créer une branche ici",
        "Before this message" => "Avant ce message",
        "Fork session" => "Forker la session",
        "1. Create fork" => "1. Créer le fork",
        "2. Cancel" => "2. Annuler",
        "Creates a new session; the current session stays unchanged." => {
            "Crée une session ; la session actuelle reste inchangée."
        }
        "No messages yet." => "Aucun message pour l'instant.",
        "Already on screen above; /tui jumps to it" => "Déjà plus haut ; /tui y va directement",
        "{count} earlier messages · Enter or click to load" => {
            "{count} messages antérieurs · Enter ou clic pour charger"
        }
        "follow, talk to and end this session's lines" => {
            "suivre, dialoguer et terminer les lignes de cette session"
        }
        "End line {id}?" => "Terminer la ligne {id} ?",
        "y end it" => "y terminer",
        "n cancel" => "n annuler",
        "main is the session itself; a line ends, main does not" => {
            "main est la session elle-même ; une ligne se termine, pas main"
        }
        "Line has ended:" => "La ligne est terminée :",
        "Esc close" => "Esc fermer",
        "/{name} needs {argument}" => "/{name} nécessite {argument}",
        "/{name} takes text only; remove {label} to send" => {
            "/{name} n’accepte que du texte ; retirez {label} pour envoyer"
        }
        "e edit · b branch · f fork" => "e modifier · b branche · f fork",
        "[Copy]" => "[Copier]",
        "[Copy with attachments]" => "[Copier avec pièces jointes]",
        "e edit" => "e modifier",
        "Fork the session before “{message}”?" => "Forker la session avant « {message} » ?",
        "Fork the session after the last turn?" => "Forker la session après le dernier tour ?",
        "⑂ new line from {id} · Esc cancel" => "⑂ nouvelle ligne depuis {id} · Échap annuler",
        "⑂ new line from {id}" => "⑂ nouvelle ligne depuis {id}",
        "Title (optional)" => "Titre (facultatif)",
        "Task" => "Tâche",
        "Tab switch field · Enter open · Esc cancel" => {
            "Tab changer de champ · Entrée ouvrir · Échap annuler"
        }
        "Line title must be a single line" => "Le titre de la ligne doit tenir sur une seule ligne",
        "Line title must be at most {limit} characters" => {
            "Le titre de la ligne ne doit pas dépasser {limit} caractères"
        }
        "A fork copies main; b opens a line here" => "Un fork copie main ; b ouvre une ligne ici",
        "A line opens from text; images and files were not included" => {
            "Une ligne s'ouvre avec du texte ; images et fichiers non inclus"
        }
        "No finished turn to cut at yet" => "Aucun tour terminé où couper pour l'instant",
        "forked {id} · {count} messages" => "{id} forkée · {count} messages",
        "after message {count}" => "après le message {count}",
        "open a line from the end of the shown line" => {
            "ouvrir une ligne depuis la fin de la ligne affichée"
        }
        "fork the session at its last finished turn" => {
            "forker la session à son dernier tour terminé"
        }
        "rename this session" => "renommer cette session",
        "Renamed to {title}" => "Renommée en {title}",
        "The Session is now untitled." => "La session n'a plus de titre.",
        "The report preview expired. Prepare it again." => {
            "L'aperçu du rapport a expiré. Préparez-le à nouveau."
        }
        "This daemon does not support renaming Sessions" => {
            "Ce démon ne prend pas en charge le renommage des sessions"
        }
        "Renaming failed" => "Échec du renommage",
        "Delete \"{name}\"?" => "Supprimer « {name} » ?",
        "Deleted {name}." => "{name} supprimée.",
        "Nothing was removed: no stored Session {name}." => {
            "Rien n'a été supprimé : aucune session enregistrée {name}."
        }
        "Delete failed" => "Échec de la suppression",
        "This daemon does not support deleting Sessions" => {
            "Ce démon ne prend pas en charge la suppression des sessions"
        }
        "Starting" => "Démarrage",
        "Delegation result" => "Résultat de délégation",
        "Enter details · x stop selected · Ctrl+X stop all · Esc close" => {
            "Enter détails · x arrêter sélection · Ctrl+X tout arrêter · Esc fermer"
        }
        "x interrupt member · Esc back" => "x interrompre membre · Esc retour",
        "read-only" => "lecture seule",
        "Member Session" => "Session membre",
        "Loading conversation..." => "Chargement…",
        "No conversation yet" => "Aucune conversation",
        "Observing conversation" => "En observation",
        "Conversation unavailable" => "Conversation indisponible",
        "Session closed" => "Session fermée",
        "Member conversation" => "Conversation du membre",
        "x stop command · Esc back" => "x arrêter commande · Esc retour",
        "x stop command · Esc close" => "x arrêter commande · Esc fermer",
        "x stop workflow · Esc close" => "x arrêter workflow · Esc fermer",
        "Esc back" => "Esc retour",
        "Tail preview - last 2,000 lines / 50 KiB" => "Aperçu - 2 000 dernières lignes / 50 KiB",
        "Loading output..." => "Chargement…",
        "No output yet" => "Aucune sortie",
        "Live output unavailable" => "Sortie en direct indisponible",
        "Live output unavailable in this profile" => "Sortie en direct indisponible dans ce profil",
        "Output read failed" => "Échec de lecture",
        "Completed" => "Terminé",
        "Failed" => "Échec",
        "Cancelled" => "Annulé",
        "workflow" => "workflow",
        "Stopping" => "Arrêt…",
        "Stopped" => "Arrêté",
        "Interrupted" => "Interrompu",
        "last observed" => "dernier état",
        "Loading Workflow runs... Stop-all unavailable" => {
            "Chargement des exécutions… Arrêt global indisponible"
        }
        "Workflow: last observed; refresh failed, reopen to retry" => {
            "Workflow: dernier état; échec d'actualisation, rouvrir pour réessayer"
        }
        "Workflow runs unavailable; reopen to retry" => {
            "Exécutions indisponibles; rouvrir pour réessayer"
        }
        "The selected Workflow run is no longer available" => "Exécution sélectionnée indisponible",
        "Workflow inventory is incomplete; stop-all unavailable" => {
            "Liste incomplète; arrêt global indisponible"
        }
        "Workflow stop unavailable" => "Arrêt du workflow indisponible",
        "Run no longer available; last observed record" => {
            "Exécution indisponible; dernier état observé"
        }
        "x stop workflow · Esc back" => "x arrêter workflow · Esc retour",
        "Run" => "Exécution",
        "Source" => "Source",
        "Stages" => "Étapes",
        "result" => "résultat",
        "Log" => "Journal",
        "Report" => "Rapport",
        "waiting" => "en attente",
        "launching" => "lancement",
        "completed" => "terminé",
        "failed" => "échec",
        "stopped" => "arrêté",
        "skipped" => "ignoré",
        "lost" => "perdu",
        "none" => "aucun",
        "pending" => "en attente",
        "delivered" => "remis",
        "undeliverable" => "non remis",
        "Agent is starting; no member Session to stop yet" => {
            "Agent en démarrage; aucune session à arrêter"
        }
        "Provider members are controlled by the leader; no stop here" => {
            "Membres fournisseur gérés par le leader; arrêt impossible"
        }
        "Provider members have no conversation to open here" => {
            "Membres fournisseur: aucune conversation à ouvrir"
        }
        "That delegation is no longer in this transcript" => {
            "Délégation absente de la transcription"
        }
        "Member model" => "Modèle du membre",
        "No model observed" => "Aucun modèle observé",
        "Observing member..." => "Observation du membre…",
        "{model} (observation unavailable)" => "{model} (observation indisponible)",
        "{model} (Session closed)" => "{model} (session fermée)",
        "{model} (last observed)" => "{model} (dernier observé)",
        "Agent: {name}" => "Agent: {name}",
        "Provider member: {name}" => "Membre fournisseur: {name}",
        "Task: {task}" => "Tâche: {task}",
        "Activity: {activity}" => "Activité: {activity}",
        "Activity: not observed on this attachment" => "Activité: non observée ici",
        "Result: {result}" => "Résultat: {result}",
        "Controlled by the leader" => "Géré par le leader",
        "› Open member conversation" => "› Ouvrir la conversation",
        "Not started" => "Non démarré",
        "Reason: {reason}" => "Raison: {reason}",
        "Copied to clipboard" => "Copié",
        "Copy shortened for privacy." => "Copie abrégée pour protéger votre vie privée.",
        "Opened link" => "Lien ouvert",
        "Link: {url}" => "Lien: {url}",
        "Not available" => "Indisponible",
        "Compaction window" => "Fenêtre de compaction",
        "Enter edit · r reset" => "Entrée modifier · r réinitialiser",
        "↑↓ move · Esc close" => "↑↓ déplacer · Esc fermer",
        "Compaction window: {error}" => "Fenêtre de compaction : {error}",
        "Enter save the saved preference · Esc cancel" => {
            "Entrée enregistrer la préférence sauvegardée · Échap annuler"
        }
        "set at startup" => "défini au démarrage",
        "raised to the floor" => "relevé au plancher",
        "over capacity" => "au-delà de la capacité",
        "{effective} · saved {literal} ({reason})" => {
            "{effective} · sauvegardé {literal} ({reason})"
        }
        "Compaction settings are not available" => {
            "Les réglages de compaction ne sont pas disponibles"
        }
        "Compaction window {configured} raised to the shaping floor {tokens} for the current model" => {
            "Fenêtre de compaction {configured} relevée au plancher de mise en forme {tokens} pour le modèle actuel"
        }
        "files changed  {count}" => "fichiers modifiés  {count}",
        "active session" => "session active",
        "new-session draft" => "brouillon de nouvelle session",
        "Tool approvals: {title} ({target})" => "Approbations d'outils: {title} ({target})",
        "Reconnecting to App Server…" => "Reconnexion à l'App Server…",
        "Reconnecting to App Server… draft kept" => {
            "Reconnexion à l'App Server… brouillon conservé"
        }
        "Reconnected to App Server." => "Reconnecté à l'App Server.",
        "Reconnected to App Server; previous turn interrupted. Continue below." => {
            "Reconnecté à l'App Server; le tour précédent a été interrompu. Continuez ci-dessous."
        }
        "Disconnected · draft kept" => "Déconnecté · brouillon conservé",
        "The App Server closed this interface: {reason}" => {
            "L'App Server a fermé l'interface: {reason}"
        }
        "Could not open this Session; draft kept. Exit and run: {command}" => {
            "Impossible d'ouvrir cette session; brouillon conservé. Quitter et lancer: {command}"
        }
        "Could not open this Session; draft kept. Exit and resume this Session." => {
            "Impossible d'ouvrir cette session; brouillon conservé. Quitter et reprendre la session."
        }
        "Could not open this Session; draft kept. Exit and start again." => {
            "Impossible d'ouvrir cette session; brouillon conservé. Quitter et recommencer."
        }
        "Could not open this Session · draft kept" => {
            "Impossible d'ouvrir cette session · brouillon conservé"
        }
        "Disconnected; draft kept. Exit and resume this Session." => {
            "Déconnecté; brouillon conservé. Quitter et reprendre la session."
        }
        "Cannot open this Session; draft kept." => {
            "Impossible d'ouvrir cette session; brouillon conservé."
        }
        "Disconnected; draft kept. Exit and run: {command}" => {
            "Déconnecté; brouillon conservé. Quitter et lancer: {command}"
        }
        "Disconnected; command outcome unknown" => "Déconnecté; résultat de commande inconnu",
        "Message queued" => "Message en file",
        "Run a shell command · Esc to exit" => "Lancer une commande shell · Esc quitter",
        "! shell mode" => "! mode shell",
        "!! shell mode · not sent to the model" => "!! mode shell · non envoyé au modèle",
        "Leave shell mode to quote a message" => "Quitter le mode shell pour citer",
        "A shell command is already running" => "Commande shell déjà en cours",
        "Running… · Ctrl+C to interrupt · {seconds}s" => {
            "En cours… · Ctrl+C interrompre · {seconds}s"
        }
        "exit code {code}" => "code de sortie {code}",
        "killed by {signal}" => "tué par {signal}",
        "interrupted" => "interrompu",
        "done" => "terminé",
        "failed: {reason}" => "échec: {reason}",
        "Shell output was not recorded: {reason}" => "Sortie shell non enregistrée: {reason}",
        "Shell: {reason}" => "Shell: {reason}",
        "Reading clipboard…" => "Lecture du presse-papiers…",
        "Reading image…" => "Lecture de l'image…",
        "Wait for the image insertion before sending" => {
            "Attendez l'insertion de l'image avant d'envoyer"
        }
        "The image could not be read" => "L'image n'a pas pu être lue",
        "An image is still being inserted; paste again when it is in" => {
            "Une image est en cours d'insertion ; collez à nouveau une fois terminée"
        }
        "The clipboard is still being inserted; paste again when it is in" => {
            "Le presse-papiers est en cours d'insertion ; collez à nouveau une fois terminé"
        }
        "Clipboard: {reason}" => "Presse-papiers: {reason}",
        "Wait for clipboard insertion before sending" => "Attendre le collage avant d'envoyer",
        "A submission accepts at most 20 images" => "20 images max par envoi",
        "first frame" => "première image seulement",
        "re-encoded" => "réencodée",
        "The current model does not accept images; remove {label} to send" => {
            "Le modèle n'accepte pas les images; retirer {label} pour envoyer"
        }
        "Files" => "Fichiers",
        "Searching…" => "Recherche…",
        "type filter · enter select · esc back · closes at /" => {
            "saisir filtre · enter choisir · esc retour · ferme à /"
        }
        "↑↓ select · enter/tab insert · esc close" => {
            "↑↓ choisir · enter/tab insérer · esc fermer"
        }
        "not sent to the model" => "non envoyé au modèle",
        "… {count} more lines" => "… {count} lignes de plus",
        "… {count} earlier lines" => "… {count} lignes avant",
        "Interrupt requested; Ctrl+C again to exit" => {
            "Interruption demandée; Ctrl+C encore pour quitter"
        }
        "Press Ctrl+C again to exit" => "Ctrl+C encore pour quitter",
        "User interrupted the run." => "Interrompu par l'utilisateur.",
        "Could not save the language: {error}" => "Langue non enregistrée: {error}",
        "Language set to {locale}" => "Langue: {locale}",
        "Language set to system default" => "Langue: système",
        "Connected {provider}" => "{provider} connecté",
        "Opened {url}" => "{url} ouvert",
        "Tool details not saved: {error}" => "Détails non enregistrés: {error}",
        "Thinking details not saved: {error}" => "Détails de réflexion non enregistrés: {error}",
        "/{name} needs a session — send a message first" => {
            "/{name} requiert une session — envoyer d'abord un message"
        }
        "Nothing is running" => "Rien en cours",
        "No queued message" => "Aucun message en file",
        "Only in fullscreen (/tui)" => "Plein écran uniquement (/tui)",
        "new session" => "nouvelle session",
        "resumed {id} · {count} messages" => "{id} repris · {count} messages",
        "Earlier messages · {key}" => "Messages précédents · {key}",
        "Clears terminal output from before Dim started" => {
            "Efface la sortie du terminal antérieure au lancement de Dim"
        }
        "Error: {message}" => "Erreur: {message}",
        "working…  {elapsed}" => "travail…  {elapsed}",
        "thinking…  {elapsed}" => "réflexion…  {elapsed}",
        "Ask anything... · Ctrl+J newline" => "Posez une question… · Ctrl+J nouvelle ligne",
        "Earlier history · {id} · {count} messages" => {
            "Historique antérieur · {id} · {count} messages"
        }
        "No active session" => "Aucune session active",
        "answer required" => "réponse requise",
        "permission required" => "autorisation requise",
        "shift+← edit last · ctrl+s steer now" => {
            "shift+← modifier la dernière · ctrl+s orienter maintenant"
        }
        "+{count} more · shift+← edit last · ctrl+s steer now" => {
            "+{count} autres · shift+← modifier la dernière · ctrl+s orienter maintenant"
        }
        "Queue ({count})" => "File ({count})",
        "Thinking…" => "Réflexion…",
        "Thought" => "Réflexion",
        "Thought for {duration}" => "Réflexion de {duration}",
        "Welcome to DIM {version}!" => "Bienvenue dans DIM {version}!",
        "Type / for commands · Ctrl+P for the palette" => {
            "Tapez / pour les commandes · Ctrl+P pour la palette"
        }
        "Workspace" => "Espace de travail",
        "Git branch" => "Branche Git",
        "Bye!" => "Au revoir!",
        "DIM Web is ready" => "DIM Web est prêt",
        "Opened in your browser" => "Ouvert dans le navigateur",
        "Open the sign-in link below" => "Ouvrir le lien ci-dessous",
        "Web" => "Web",
        "Sign-in link:" => "Lien de connexion:",
        "Resume" => "Reprendre",
        "Press Ctrl+C to stop the Web workspace." => "Ctrl+C pour arrêter l'espace Web.",
        "Feedback or ideas? Join us on Discord:" => {
            "Un avis ou une idée ? Rejoignez-nous sur Discord :"
        }
        "To resume this session:" => "Pour reprendre la session:",

        "start a new session" => "démarrer une session",
        "show or set the reasoning effort" => "voir ou régler l'effort de raisonnement",
        "show or set the priority service tier (on|off)" => {
            "voir ou régler le niveau prioritaire (on|off)"
        }
        "list agents or switch this session's agent" => "lister ou changer l'agent de la session",
        "list MCP servers, sign in or out (login|logout ID)" => {
            "lister les serveurs MCP, (dé)connexion (login|logout ID)"
        }
        "resume a previous session" => "reprendre une session",
        "turn the web interface on or off" => "activer ou désactiver l'interface web",
        "show the context window usage" => "voir l'usage du contexte",
        "interrupt the run" => "interrompre l'exécution",
        "steer with the next queued message" => "orienter avec le message en file",
        "scroll to the top" => "défiler en haut",
        "scroll to the bottom" => "défiler en bas",
        "pick an earlier message to edit or quote" => "choisir un message à modifier ou citer",
        "cycle tool details and compaction summaries" => {
            "alterner les détails des outils et les résumés de compactage"
        }
        "switch between fullscreen and scrollback" => "basculer plein écran / défilement",
        "switch theme" => "changer de thème",
        "switch language" => "changer de langue",
        "select a model" => "choisir un modèle",
        "connect a provider" => "connecter un fournisseur",
        "sign in to DimAgent" => "se connecter à DimAgent",
        "DimAgent account · usage · sign out" => "compte DimAgent · usage · déconnexion",
        "configure tool approvals" => "configurer les approbations",
        "choose ask or full access" => "choisir demander ou accès complet",
        "open settings" => "ouvrir les paramètres",
        "exit" => "quitter",

        "Default for new sessions in {folder}: {model}" => {
            "Modèle par défaut des nouvelles sessions dans {folder} : {model}"
        }
        "Default for new sessions: {model}" => "Modèle par défaut des nouvelles sessions : {model}",
        "Enter select · Esc clear/close" => "Enter choisir · Esc effacer/fermer",
        "esc close" => "esc fermer",
        "Suggestions" => "Suggestions",
        "Skills" => "Skills",
        "Skill loaded: {name}" => "Skill chargé: {name}",
        "Hook context · {count} line" => "Contexte du hook · {count} ligne",
        "Hook context · {count} lines" => "Contexte du hook · {count} lignes",
        "Stop hook follow-up · {count} line" => "Suite du hook Stop · {count} ligne",
        "Stop hook follow-up · {count} lines" => "Suite du hook Stop · {count} lignes",
        "Commands" => "Commandes",
        "Command Palette" => "Palette de commandes",
        "No matches" => "Aucun résultat",

        "[Text: {preview} ({count} chars)]" => "[Texte: {preview} ({count} car.)]",
        "[... {count} lines]" => "[… {count} lignes]",
        "pasted text" => "texte collé",

        "on" => "activé",
        "off" => "désactivé",
        "Interface" => "Interface",
        "Theme" => "Thème",
        "Language" => "Langue",
        "Startup UI form" => "Mode au démarrage",
        "Default send mode" => "Mode d’envoi par défaut",
        "fullscreen" => "plein écran",
        "scrollback" => "défilement",
        "Tool details" => "Détails d'outils",
        "Thinking details" => "Détails de réflexion",
        "expanded" => "dépliés",
        "collapsed" => "repliés",
        "Mouse" => "Souris",
        "Permissions" => "Autorisations",
        "Tool approvals" => "Approbations d'outils",
        "Execution" => "Exécution",
        "Models" => "Modèles",
        "Settings" => "Paramètres",
        "↑↓ move · Enter select · ←→/Space change · Esc close" => {
            "↑↓ déplacer · Enter choisir · ←→/Space changer · Esc fermer"
        }

        "↑↓ preview · Enter save · Esc restore" => {
            "↑↓ aperçu · Enter enregistrer · Esc restaurer"
        }
        "System default ({locale})" => "Système ({locale})",

        "↑↓ preview · Enter apply · Esc cancel" => {
            "↑↓ aperçu · Enter appliquer · Esc annuler"
        }
        "System" => "Système",
        "Could not save the theme: {error}" => "Thème non enregistré: {error}",

        "Sessions" => "Sessions",
        "Recent sessions unavailable: {error}" => "Sessions récentes indisponibles : {error}",
        "An attachment is still being prepared; wait or cancel it before switching computers." => {
            "Une pièce jointe est encore en préparation ; attendez ou annulez avant de changer d’ordinateur."
        }
        "Two drafts are still here; clear one before opening the command palette." => {
            "Deux brouillons sont encore là ; effacez-en un avant d’ouvrir la palette de commandes."
        }
        "Sessions · This workspace" => "Sessions · Cet espace de travail",
        "Sessions · This repository" => "Sessions · Ce dépôt",
        "Sessions · All workspaces" => "Sessions · Tous les espaces de travail",
        "No saved sessions in this workspace. Ctrl+S shows more." => {
            "Aucune session enregistrée dans cet espace de travail. Ctrl+S en affiche d'autres."
        }
        "Enter open · Ctrl+X delete · Ctrl+S scope · Ctrl+R refresh · Esc close" => {
            "Enter ouvrir · Ctrl+X supprimer · Ctrl+S portée · Ctrl+R actualiser · Esc fermer"
        }
        "Loading sessions..." => "Chargement…",
        "No saved sessions yet." => "Aucune session enregistrée.",
        "No matching sessions." => "Aucun résultat.",
        "now" => "maintenant",
        "{count}m ago" => "il y a {count} min",
        "{count}h ago" => "il y a {count} h",
        "{count}d ago" => "il y a {count} j",

        "Select a model" => "Choisir un modèle",
        "Loading models..." => "Chargement…",
        "No models available. Connect a provider first." => {
            "Aucun modèle. Connecter d'abord un fournisseur."
        }
        "No matching models." => "Aucun résultat.",
        "current" => "actuel",
        "Edit models" => "Modifier les modèles",
        "{provider}: 1 model unavailable · dimcode models {id}" => {
            "{provider}: 1 modèle indisponible · dimcode models {id}"
        }
        "{provider}: {count} models unavailable · dimcode models {id}" => {
            "{provider}: {count} modèles indisponibles · dimcode models {id}"
        }
        "{provider}: 1 model needs a window · dimcode models {id} --set-missing-limits" => {
            "{provider} : 1 modèle a besoin d’une fenêtre · dimcode models {id} --set-missing-limits"
        }
        "{provider}: {count} models need a window · dimcode models {id} --set-missing-limits" => {
            "{provider} : {count} modèles ont besoin d’une fenêtre · dimcode models {id} --set-missing-limits"
        }
        "{provider}: no models · dimcode models {id} --refresh" => {
            "{provider}: aucun modèle · dimcode models {id} --refresh"
        }
        "{provider}: no models · add a model with provider.models.create" => {
            "{provider}: aucun modèle · ajoutez un modèle avec provider.models.create"
        }
        "{provider}: {unavailable} unavailable and {disabled} disabled · dimcode models {id}" => {
            "{provider}: {unavailable} indisponibles et {disabled} désactivés · dimcode models {id}"
        }
        "{provider}: catalog unreadable · dimcode models {id}" => {
            "{provider}: catalogue illisible · dimcode models {id}"
        }
        "A model whose limits are undeclared cannot be selected; declare them with dimcode models {id} --set-missing-limits --context-window N --max-output-tokens N." => {
            "Un modèle dont les limites ne sont pas déclarées ne peut pas être sélectionné ; déclarez-les avec dimcode models {id} --set-missing-limits --context-window N --max-output-tokens N."
        }
        "Declare them with dimcode models {provider} --set-limits {model} --context-window N --max-output-tokens N." => {
            "Déclarez-les avec dimcode models {provider} --set-limits {model} --context-window N --max-output-tokens N."
        }
        "No cached catalog. Sign in and run models PROVIDER --refresh." => {
            "Aucun catalogue en cache. Connectez-vous et exécutez models PROVIDER --refresh."
        }
        "Saved model preferences cleared" => "Préférences de modèle enregistrées effacées",
        "{provider}: 1 model disabled · dimcode models {id}" => {
            "{provider}: 1 modèle désactivé · dimcode models {id}"
        }
        "{provider}: {count} models disabled · dimcode models {id}" => {
            "{provider}: {count} modèles désactivés · dimcode models {id}"
        }
        "No models. Run dimcode models {id} --refresh to list them." => {
            "Aucun modèle. Lancez dimcode models {id} --refresh pour les afficher."
        }
        "No models. The provider listed none." => {
            "Aucun modèle. Le fournisseur n'en a listé aucun."
        }
        "Enter select · Esc back" => "Enter choisir · Esc retour",
        "Subagent models" => "Modèles des sous-agents",
        "Subagent models: {policy}" => "Modèles des sous-agents: {policy}",
        "Fixed subagent model" => "Modèle de sous-agent fixe",
        "Agent choice (default)" => "Choix de l'agent (défaut)",
        "Agent choice" => "Choix de l'agent",
        "Inherit requesting branch" => "Hériter de la branche appelante",
        "Fixed model" => "Modèle fixe",
        "Applies to new members, including named Agents." => {
            "S'applique aux nouveaux membres, agents nommés inclus."
        }
        "Existing members keep their models." => "Les membres existants gardent leur modèle.",
        "Conversation model" => "Modèle de conversation",
        "Selected: {model}" => "Sélectionné : {model}",
        "Model management" => "Gestion des modèles",
        "Manage models" => "Gérer les modèles",
        "1 provider" => "1 fournisseur",
        "{count} providers" => "{count} fournisseurs",
        "ready" => "prêt",
        "no models" => "aucun modèle",
        "catalog unreadable" => "catalogue illisible",
        "{count} with missing limits" => "{count} sans limites",
        "{count} unavailable" => "{count} indisponibles",
        "{count} disabled" => "{count} désactivés",
        "{count} without models" => "{count} sans modèle",
        "{count} unreadable" => "{count} illisibles",
        "{unavailable} unavailable, {disabled} disabled" => {
            "{unavailable} indisponibles, {disabled} désactivés"
        }
        "Enter select + default · ←/→ effort · Tab section · Esc clear/close" => {
            "Enter choisir + défaut · ←/→ effort · Tab section · Esc effacer/fermer"
        }
        "Enter change · Tab section · Esc clear/close" => {
            "Enter modifier · Tab section · Esc effacer/fermer"
        }
        "Enter manage · Tab section · Esc clear/close" => {
            "Enter gérer · Tab section · Esc effacer/fermer"
        }
        "Enter manage · Esc back" => "Enter gérer · Esc retour",
        "unknown" => "inconnu",
        "Subagent model policy saved" => "Politique des sous-agents enregistrée",
        "Subagent model policy changed elsewhere; choose again to reread it" => {
            "Politique des sous-agents modifiée ailleurs; choisir à nouveau pour relire"
        }
        "Subagent model policy: {error}" => "Politique des sous-agents: {error}",
        "drawing diagram… {count} lines" => "dessin du diagramme… {count} lignes",
        "Task complete" => "Tâche terminée",
        "Background task finished: {label}" => "Tâche d'arrière-plan terminée : {label}",
        "Background task failed: {label}" => "Tâche d'arrière-plan échouée : {label}",
        "Background task stopped: {label}" => "Tâche d'arrière-plan arrêtée : {label}",
        "Background tasks" => "Tâches d'arrière-plan",
        "Nothing runs in the background." => "Rien ne s'exécute en arrière-plan.",
        "No matching tasks." => "Aucune tâche correspondante.",
        "Permission needed: {tool}" => "Autorisation requise: {tool}",
        "Question waiting for your answer" => "Question en attente de réponse",
        "Notify when agent needs you" => "Notifier si l'agent vous attend",
        "Show ACP sessions" => "Afficher les sessions ACP",
        "Prompt suggestion" => "Suggestion de prompt",
        "Prompt suggestion: {error}" => "Suggestion de prompt: {error}",
        "Suggestions are paused in this session because offers went unused. Turn them off and on in /settings to resume." => {
            "Les suggestions sont en pause dans cette session parce que des propositions sont restées inutilisées. Désactivez puis réactivez dans /settings pour reprendre."
        }
        "show the key bindings" => "afficher les raccourcis",
        "check for a newer version" => "rechercher une version plus récente",
        "Application keys" => "Raccourcis de l'app",
        "Enter submit when idle · Shift+Enter / Alt+Enter / Ctrl+J newline · ↑↓ history" => {
            "Enter envoie au repos · Shift+Enter / Alt+Enter / Ctrl+J nouvelle ligne · ↑↓ historique"
        }
        "Running with a draft: Enter {default} · Ctrl+S {alternate}" => {
            "Exécution en cours avec brouillon : Enter {default} · Ctrl+S {alternate}"
        }
        "Empty draft: {keys} steer first queued" => {
            "Brouillon vide : {keys} transmet le premier message en attente à l’exécution"
        }
        "Ctrl+P commands · Ctrl+O expand or collapse tools and thinking · Esc interrupt, queued messages return · Shift+← edit last queued" => {
            "Ctrl+P commandes · Ctrl+O déplier ou replier outils et réflexion · Esc interrompre, les messages en file reviennent · Shift+← modifier la dernière en file"
        }
        "Reading file" => "Lecture du fichier",
        "Searching" => "Recherche en cours",
        "Editing file" => "Modification du fichier",
        "Running command" => "Commande en cours",
        "Running tool" => "Outil en cours",
        "Ctrl+Enter interrupt and send now: the draft and every held message, as one message" => {
            "Ctrl+Enter interrompt et envoie aussitôt : le brouillon et tous les messages retenus en un seul"
        }
        "Send now failed: {error}; the draft was kept" => {
            "Échec de l’envoi immédiat : {error} ; le brouillon est conservé"
        }
        "Send now failed: {error}" => "Échec de l’envoi immédiat : {error}",
        "Send now cancelled; the draft was kept" => {
            "Envoi immédiat annulé ; le brouillon est conservé"
        }
        "Send now is still stopping the run; the draft was kept" => {
            "L'envoi immédiat arrête encore l'exécution ; le brouillon est conservé"
        }
        "Send now is stopping the run; paste again when the draft is sent" => {
            "L'envoi immédiat arrête l'exécution ; collez à nouveau quand le brouillon est envoyé"
        }
        "Send now is waiting for the insertion before sending" => {
            "L'envoi immédiat attend l'insertion avant d'envoyer"
        }
        "Ctrl+C clear, twice to exit · Ctrl+D exit on an empty draft" => {
            "Ctrl+C effacer, deux fois pour quitter · Ctrl+D quitter si brouillon vide"
        }
        "Shift+Tab cycle permissions (composer focused)" => {
            "Shift+Tab changer les permissions (zone de saisie active)"
        }
        "Shift+Tab newer target while picked · Esc return to composer" => {
            "Sélection active : Shift+Tab vers une cible plus récente · Esc retour à la saisie"
        }
        "Permission unavailable" => "Autorisation indisponible",
        "Fullscreen" => "Plein écran",
        "PageUp/PageDown scroll · Home/End top or bottom (empty draft) · Tab pick a message, e edit it, q quote it" => {
            "PageUp/PageDown défiler · Home/End haut ou bas (brouillon vide) · Tab choisir un message, e modifier, q citer"
        }
        "wheel scroll · drag select and copy · click a link to open it, a tool group to expand it" => {
            "molette défiler · glisser sélectionner et copier · clic: ouvrir un lien, déplier un groupe d'outils"
        }
        "mouse off (/settings): the terminal selects and copies" => {
            "souris désactivée (/settings): le terminal sélectionne et copie"
        }
        "Terminal-owned history" => "Historique du terminal",
        "scroll: {value}" => "défiler: {value}",
        "search: {value}" => "rechercher: {value}",
        "copy: {value}" => "copier: {value}",
        "terminal search" => "recherche du terminal",
        "terminal scrollback" => "défilement du terminal",
        "terminal copy" => "copie du terminal",
        "drag to select" => "glisser pour sélectionner",
        "drag or {shortcut}" => "glisser ou {shortcut}",
        "Compacting context…" => "Compression du contexte…",
        "Context compacted" => "Contexte compressé",
        "Context compaction skipped" => "Compression du contexte ignorée",
        "Context compaction failed" => "La compression du contexte a échoué",
        "Context compaction cancelled" => "Compression du contexte annulée",
        "Context" => "Contexte",
        "Context unavailable until the model answers" => {
            "Contexte indisponible avant la réponse du modèle"
        }
        "Context available after the next model request" => {
            "Contexte disponible après la prochaine requête au modèle"
        }
        "Context usage unavailable" => "Utilisation du contexte indisponible",
        "near the compaction threshold" => "proche du seuil de compression",
        "This daemon does not support context compaction" => {
            "Ce démon ne prend pas en charge la compression du contexte"
        }
        "compact the context of the shown line" => "compresser le contexte de la ligne affichée",
        "follow or change the shown line's goal" => {
            "suivre ou modifier l'objectif de la ligne affichée"
        }
        "◎ goal active" => "◎ objectif actif",
        "◎ goal paused" => "◎ objectif en pause",
        "Context compacted without a new model summary" => {
            "Contexte compacté sans nouveau résumé du modèle"
        }
        "missing sections: {parts}" => "sections manquantes : {parts}",
        "insufficient space: {parts}" => "espace insuffisant: {parts}",
        "system prompt" => "invite système",
        "tools" => "outils",
        "appended messages" => "messages ajoutés",
        "keyed baseline" => "base à clés",
        "pinned inputs" => "entrées épinglées",
        "digest" => "condensé",
        "summary" => "résumé",
        "The first message was not sent; your new draft was kept." => {
            "Le premier message n'a pas été envoyé ; votre nouveau brouillon a été conservé."
        }
        "The App Server is still {server} because other clients are using it; this {client} client uses it too. Run `dimcode daemon stop` when they are done, and the next start runs {client}." => {
            "L'App Server est toujours {server} car d'autres clients l'utilisent ; ce client {client} l'utilise aussi. Exécutez `dimcode daemon stop` lorsqu'ils ont terminé ; le prochain démarrage exécutera {client}."
        }
        "The App Server is still {server} because other clients are using it, and it speaks protocol v{protocol}, which this {client} client cannot use. No Session was started. Run `dimcode daemon stop` when they are done, and the next start runs {client}." => {
            "L'App Server est toujours {server} car d'autres clients l'utilisent, et il parle le protocole v{protocol}, que ce client {client} ne peut pas utiliser. Aucune session n'a été démarrée. Exécutez `dimcode daemon stop` lorsqu'ils ont terminé ; le prochain démarrage exécutera {client}."
        }
        "The App Server is still {server} because other clients are using it (connections: {connections}, attached Sessions: {attached}, running turns: {running}), and it speaks protocol v{protocol}, which this {client} client cannot use. No Session was started. Run `dimcode daemon stop` when they are done, and the next start runs {client}." => {
            "L'App Server est toujours {server} car d'autres clients l'utilisent (connexions : {connections}, sessions attachées : {attached}, tours en cours : {running}), et il parle le protocole v{protocol}, que ce client {client} ne peut pas utiliser. Aucune session n'a été démarrée. Exécutez `dimcode daemon stop` lorsqu'ils ont terminé ; le prochain démarrage exécutera {client}."
        }
        "The App Server is still {server} because other clients are using it (connections: {connections}, attached Sessions: {attached}, running turns: {running}); this {client} client uses it too. Run `dimcode daemon stop` when they are done, and the next start runs {client}." => {
            "L'App Server est toujours {server} car d'autres clients l'utilisent (connexions : {connections}, sessions attachées : {attached}, tours en cours : {running}) ; ce client {client} l'utilise aussi. Exécutez `dimcode daemon stop` lorsqu'ils ont terminé ; le prochain démarrage exécutera {client}."
        }
        "The App Server is still using a different build of {server}. Some features may be unavailable. After active work finishes, exit this client, run `{command}`, then reopen it." => {
            "L'App Server utilise toujours une autre compilation de {server}. Certaines fonctionnalités peuvent être indisponibles. Une fois le travail en cours terminé, quittez ce client, exécutez `{command}`, puis rouvrez-le."
        }
        "The App Server's build could not be verified as this client's. If features are missing after an update, wait for active work to finish, exit this client, run `{command}`, then reopen it." => {
            "La compilation de l'App Server n'a pas pu être confirmée comme celle de ce client. Si des fonctionnalités manquent après une mise à jour, attendez la fin du travail en cours, quittez ce client, exécutez `{command}`, puis rouvrez-le."
        }
        "Upgrading the local store from format v{from} to v{to}; this can take a while on a large store." => {
            "Mise à niveau du magasin local du format v{from} vers v{to} ; cela peut prendre un certain temps sur un grand magasin."
        }
        "Upgrading the local store · {seconds} s · {stage}" => {
            "Mise à niveau du magasin local · {seconds} s · {stage}"
        }
        "moving retained images into Session files" => {
            "déplacement des images conservées vers des fichiers de session"
        }
        "updating the text index of the rows that changed" => {
            "mise à jour de l'index de texte des lignes modifiées"
        }
        "checking and committing the upgraded store" => {
            "vérification et validation du magasin mis à niveau"
        }
        "A prompt save is still in progress" => "Un enregistrement de prompt est encore en cours",
        "Base prompt" => "Prompt de base",
        "Before/after comparison is unavailable for this record." => {
            "La comparaison avant/après n'est pas disponible pour cet enregistrement."
        }
        "Cancelling generation…" => "Annulation de la génération…",
        "Changes" => "Modifications",
        "Compaction prompt" => "Prompt de compaction",
        "Could not open the share destination" => "Impossible d'ouvrir la destination de partage",
        "Could not save ZIP" => "Impossible d'enregistrer le ZIP",
        "Default: current-session diagnostics only." => {
            "Par défaut : diagnostics de la session actuelle uniquement."
        }
        "Draft a GitHub issue" => "Rédiger une issue GitHub",
        "Email the ZIP to {email}" => "Envoyer le ZIP par e-mail à {email}",
        "Enter apply · Esc back" => "Enter appliquer · Esc retour",
        "This report contains error diagnostics only; session text is unavailable." => {
            "Ce rapport contient uniquement le diagnostic de l'erreur ; le texte de la session n'est pas disponible."
        }
        "Esc back · x stop agent · ↑↓ PgUp PgDn scroll · Home/End jump" => {
            "Esc retour · x arrêter l'agent · ↑↓ PgUp PgDn défiler · Home/End aller"
        }
        "Esc back · ↑↓ PgUp PgDn scroll · Home/End jump" => {
            "Esc retour · ↑↓ PgUp PgDn défiler · Home/End aller"
        }
        "[x] Include chat context (redacted)" => "[x] Inclure le contexte du chat (masqué)",
        "[x] Include chat context (not redacted)" => "[x] Inclure le contexte du chat (non masqué)",
        "[ ] Include chat context" => "[ ] Inclure le contexte du chat",
        "[x] Omit recent activity" => "[x] Omettre l'activité récente",
        "[ ] Omit recent activity" => "[ ] Omettre l'activité récente",
        "[x] Omit error codes" => "[x] Omettre les codes d'erreur",
        "[ ] Omit error codes" => "[ ] Omettre les codes d'erreur",
        "[x] Omit correlation IDs" => "[x] Omettre les IDs de corrélation",
        "[ ] Omit correlation IDs" => "[ ] Omettre les IDs de corrélation",
        "Save report ZIP locally" => "Enregistrer le ZIP",
        "Includes app version, system info, and session diagnostics; recent activity is included when available." => {
            "Inclut version de l'app, système, diagnostics de session et activité récente si disponible."
        }
        "Includes app version, system info, provider errors, and recent activity when available. No chat text." => {
            "Inclut version de l'app, système, détails d'erreur du fournisseur et activité récente si disponible. Sans chat."
        }
        "No chat text is included; without it the team may be unable to debug the bug." => {
            "Aucun texte de chat inclus ; sans lui, l'équipe pourrait ne pas pouvoir diagnostiquer le bug."
        }
        "Built on your computer. Nothing is sent until you choose to share it." => {
            "Généré sur votre ordinateur. Rien n'est envoyé avant que vous choisissiez de le partager."
        }
        "Includes recent chat messages. Obvious secrets are removed; review before sharing." => {
            "Inclut vos récents messages de chat. Les secrets évidents sont masqués ; à vérifier avant de partager."
        }
        "Includes recent chat messages. Common credentials are still removed; other sensitive text stays. Review before sharing." => {
            "Inclut vos récents messages de chat. Les identifiants courants sont toujours retirés ; le reste du texte sensible reste. À vérifier avant de partager."
        }
        "Review the preview before sharing: chat messages may contain sensitive information." => {
            "Vérifiez l'aperçu avant de partager : le chat peut contenir des informations sensibles."
        }
        "Recent activity · no records to include" => {
            "Activité récente · aucun enregistrement à inclure"
        }
        "Recent activity · included in the diagnostics" => {
            "Activité récente · incluse dans les diagnostics"
        }
        "Recent activity · not included in the report" => {
            "Activité récente · non incluse dans le rapport"
        }
        "Recent activity · could not be read" => "Activité récente · illisible",
        "Recent activity · unavailable" => "Activité récente · indisponible",
        "Recent activity · no records; only the error is included" => {
            "Activité récente · aucun enregistrement ; seule l'erreur est incluse"
        }
        "Generate report" => "Générer le rapport",
        "Nothing is uploaded. The ZIP stays on this computer until you share it." => {
            "Rien n'est envoyé. Le ZIP reste sur cet ordinateur jusqu'à ce que vous le partagiez."
        }
        "Generating report…" => "Génération du rapport…",
        "Give feedback on Discord" => "Donner un avis sur Discord",
        "Input" => "Entrée",
        "Invalid report ZIP" => "ZIP de rapport non valide",
        "Local generation does not call a model." => "La génération locale n'appelle aucun modèle.",
        "Model · Generate locally" => "Modèle · Générer localement",
        "New" => "Nouveau",
        "No content changes." => "Aucune modification de contenu.",
        "No session to report." => "Aucune session à signaler.",
        "Old" => "Ancien",
        "Opened Discord" => "Discord ouvert",
        "Opened GitHub issue draft" => "Brouillon d'issue GitHub ouvert",
        "Options" => "Options",
        "Prepare report again" => "Préparer le rapport à nouveau",
        "Preparing report…" => "Préparation du rapport…",
        "Prompt saved; applies to new Sessions" => {
            "Prompt enregistré ; s'applique aux nouvelles sessions"
        }
        "Prompt settings are not available" => "Les paramètres de prompt ne sont pas disponibles",
        "Prompts" => "Prompts",
        "Read-only: this agent has finished." => "Lecture seule : cet agent a terminé.",
        "Read-only: you can watch this agent or stop it." => {
            "Lecture seule : vous pouvez suivre cet agent ou l'arrêter."
        }
        "[x] Redact" => "[x] Masquer",
        "[ ] Redact" => "[ ] Masquer",
        "Redact is off. The ZIP may contain sensitive text from recent messages." => {
            "Le masquage est désactivé. Le ZIP peut contenir du texte sensible des messages récents."
        }
        "Refresh report plan" => "Actualiser le plan du rapport",
        "Report ready" => "Rapport prêt",
        "Create an error report" => "Créer un rapport d'erreur",
        "More options…" => "Plus d'options…",
        "Collapse extra options" => "Replier les autres options",
        "[x] Sensitive values are redacted (off = keep originals for evaluation)" => {
            "[x] Les valeurs sensibles sont masquées (désactivé = conserver les originaux pour l'évaluation)"
        }
        "[ ] Not redacted — originals kept for evaluation" => {
            "[ ] Non masqué — originaux conservés pour l'évaluation"
        }
        "Save ZIP + email draft" => "ZIP + brouillon",
        "Sensitive values are automatically redacted; the report is built on your computer and nothing is sent until you choose to share it." => {
            "Les valeurs sensibles sont masquées automatiquement ; le rapport est généré sur votre ordinateur et rien n'est envoyé avant que vous choisissiez de le partager."
        }
        "The email draft is for investigating this issue only." => {
            "Le brouillon d'e-mail sert uniquement à investiguer ce problème."
        }
        "Redaction is off — originals are kept for evaluation; nothing is sent until you choose to share it." => {
            "Masquage désactivé — les originaux sont conservés pour l'évaluation ; rien n'est envoyé avant le partage."
        }
        "Create a session report" => "Créer un rapport de session",
        "Resetting {field}; the old text is kept in {path}" => {
            "Réinitialisation de {field} ; l'ancien texte est conservé dans {path}"
        }
        "Result" => "Résultat",
        "Run /report to create a report." => "Exécutez /report pour créer un rapport.",
        "Running…" => "En cours…",
        "Save ZIP" => "Enregistrer le ZIP",
        "Saved ZIP" => "ZIP enregistré",
        "Only diagnostics are included. No chat text." => {
            "Seul le diagnostic est inclus. Aucun texte de conversation."
        }
        "This report has no chat text." => "Ce rapport ne contient aucun texte de conversation.",
        "Conversation included; redaction does not remove all sensitive text." => {
            "Conversation incluse ; le masquage ne supprime pas tout le texte sensible."
        }
        "Conversation included without redaction." => "Conversation incluse sans masquage.",
        "Conversation requested; check the updated preview." => {
            "Conversation demandée ; vérifiez l'aperçu mis à jour."
        }
        "Report plan included conversation without permission." => {
            "Le plan du rapport a inclus une conversation sans autorisation."
        }
        "[ ] Include conversation" => "[ ] Inclure la conversation",
        "[x] Include conversation" => "[x] Inclure la conversation",
        "Review the ZIP before sharing; it may contain sensitive text." => {
            "Vérifiez le ZIP avant de le partager ; il peut contenir des informations sensibles."
        }
        "Preview ZIP files" => "Prévisualiser les fichiers ZIP",
        "Preview pending" => "Aperçu en attente",
        "Preview unavailable" => "Aperçu indisponible",
        "↑↓/PgUp/PgDn scroll · Esc back" => "↑↓/PgUp/PgDn défiler · Esc revenir",
        "PgUp/PgDn details · ↑↓ move · Enter select · Esc close" => {
            "PgUp/PgDn détails · ↑↓ déplacer · Enter sélectionner · Esc fermer"
        }
        "PgUp/PgDn details · ↑↓ move · Enter/Space select · Esc close" => {
            "PgUp/PgDn détails · ↑↓ déplacer · Enter/Espace sélectionner · Esc fermer"
        }
        "No plan preview was generated; the email draft needs a matching preview." => {
            "Aucun aperçu du plan à comparer ; le brouillon d'e-mail nécessite un aperçu correspondant."
        }
        "Generated files differ from the plan preview. Email is unavailable." => {
            "Les fichiers générés diffèrent de l'aperçu du plan. L'e-mail n'est pas disponible."
        }
        "Email unavailable without matching plan and ZIP previews." => {
            "L'e-mail n'est pas disponible sans aperçus concordants du plan et du ZIP."
        }
        "Preview report files" => "Aperçu des fichiers du rapport",
        "Email is for investigating this report only, not regression testing." => {
            "L'e-mail sert uniquement à examiner ce rapport, pas aux tests de régression."
        }
        "Open email draft" => "Ouvrir le brouillon d'e-mail",
        "Email details" => "Détails de l'e-mail",
        "To: {email}" => "À : {email}",
        "Subject: {subject}" => "Objet : {subject}",
        "Attach the saved ZIP manually. If no draft opens, use these details. Nothing was sent." => {
            "Joignez le ZIP enregistré manuellement. Si aucun brouillon ne s'ouvre, utilisez ces détails. Rien n'a été envoyé."
        }
        "Could not launch email. Compose manually and attach the saved ZIP." => {
            "Impossible d'ouvrir l'e-mail. Rédigez le message manuellement et joignez le ZIP enregistré."
        }
        "Compose manually and attach the saved ZIP. Nothing was sent." => {
            "Rédigez le message manuellement et joignez le ZIP enregistré. Rien n'a été envoyé."
        }
        "Saved ZIP missing, unreadable, or changed. Save a new copy." => {
            "Le ZIP enregistré est absent, illisible ou a changé. Enregistrez une nouvelle copie."
        }
        "Current model" => "Modèle actuel",
        "Mail purpose · email text only; it does not change the ZIP" => {
            "Objet de l'e-mail · texte de l'e-mail uniquement ; ne modifie pas le ZIP"
        }
        "Skills instructions" => "Instructions des skills",
        "Some options were unsupported." => "Certaines options ne sont pas prises en charge.",
        "Tab also picks tool headers · Enter/Space toggle the focused tool" => {
            "Tab choisit aussi les en-têtes d'outil · Enter/Espace ouvre ou ferme l'outil ciblé"
        }
        "This session is closed and cannot be resumed. Read its stored history with dimcode export {id} using the same --home." => {
            "Cette session est fermée et ne peut pas être reprise. Lisez son historique enregistré avec dimcode export {id} en utilisant le même --home."
        }
        "Turn Redact off to attach recent user/assistant text to ZIP; it may contain sensitive data." => {
            "Désactivez Masquer pour joindre le texte récent de l'utilisateur et de l'assistant au ZIP ; il peut contenir des données sensibles."
        }
        "Updating report plan…" => "Mise à jour du plan du rapport…",
        "Usage: /report" => "Utilisation: /report",
        "Waiting for result…" => "En attente du résultat…",
        "ZIP contents: report.md, diagnostics.json" => {
            "Contenu du ZIP : report.md, diagnostics.json"
        }
        "agent result" => "résultat d'agent",
        "built-in" => "intégré",
        "custom" => "personnalisé",
        "create a local report for this session" => "créer un rapport local pour cette session",
        "skills replaces the marker and call shape; the skill tool and list stay · r reset" => {
            "skills remplace le marqueur et la forme d'appel ; l'outil skill et la liste restent · r réinitialiser"
        }
        "… {count} unchanged lines" => "… {count} lignes inchangées",
        "↑↓ move · Enter edit · r reset · Esc close" => {
            "↑↓ déplacer · Enter modifier · r réinitialiser · Esc fermer"
        }
        "↑↓ move · Enter select · ←→/Space change · r reset · Esc close" => {
            "↑↓ déplacer · Enter choisir · ←→/Espace changer · r réinitialiser · Esc fermer"
        }
        "↑↓/Tab move · Enter select · Esc close" => {
            "↑↓/Tab déplacer · Enter choisir · Esc fermer"
        }
        "Permission mode" => "Mode d'autorisation",
        "Related settings" => "Paramètres associés",
        "open" => "ouvrir",
        "User-wide command rules. Allow skips asks, never denials." => {
            "Règles de commande pour tout l'utilisateur. Autoriser saute les demandes, jamais les refus."
        }
        "keep mode" => "garder le mode",
        "use mode" => "utiliser le mode",
        "Current session; remembered for new sessions. {consequence}" => {
            "Session actuelle ; mémorisé pour les nouvelles sessions. {consequence}"
        }
        "↑↓/Tab move · Enter {action} · Esc close" => {
            "↑↓/Tab déplacer · Enter {action} · Esc fermer"
        }
        "Writes and commands denied; external reads may ask." => {
            "Écritures et commandes refusées ; les lectures externes peuvent demander."
        }
        "Files and commands run without prompts. Explicit denies remain." => {
            "Fichiers et commandes sans confirmation. Les refus explicites restent."
        }
        "↑↓ move · Enter select · Esc close" => "↑↓ déplacer · Enter choisir · Esc fermer",
        "Sandbox is unavailable on this host: {reason}" => {
            "Le bac à sable n'est pas disponible sur cet hôte : {reason}"
        }
        "Off" => "Désactivé",
        "selected" => "sélectionné",
        "Save" => "Enregistrer",
        "Reset to defaults" => "Réinitialiser aux valeurs par défaut",
        "Reload" => "Recharger",
        "Discard edits and read the current settings" => {
            "Abandonner les modifications et lire les paramètres actuels"
        }
        "Yes (y)" => "Oui (y)",
        "Cancel (n)" => "Annuler (n)",
        "y confirm · Enter/Esc cancel" => "y confirmer · Enter/Esc annuler",
        "On" => "Activé",
        "Sandbox" => "Bac à sable",
        "Network access" => "Accès réseau",
        "switch" => "basculer",
        "Sandbox off" => "Bac à sable désactivé",
        "No network" => "Sans réseau",
        "Not used in Full access" => "Sans effet en Accès complet",
        "Not used while the sandbox is off" => "Sans effet quand le bac à sable est désactivé",
        "Command sandbox" => "Bac à sable des commandes",
        "Command sandbox · all sessions on this computer" => {
            "Bac à sable des commandes · toutes les sessions de cet ordinateur"
        }
        "Command sandbox · all sessions on {computer}" => {
            "Bac à sable des commandes · toutes les sessions de {computer}"
        }
        "Confines commands in Workspace write and Auto review. Applies to new commands." => {
            "Limite les commandes dans les modes écriture dans l'espace de travail et vérification automatique. S'applique aux nouvelles commandes."
        }
        "Network access for sandboxed commands. Applies to new commands." => {
            "Accès réseau des commandes dans le bac à sable. S'applique aux nouvelles commandes."
        }
        "The connected server is too old for Auto review. Update Dim there to use it." => {
            "Le serveur connecté est trop ancien pour la vérification automatique. Mettez Dim à jour sur cet ordinateur."
        }
        "Now: this server keeps commands inside its workspace in every mode." => {
            "Actuellement : ce serveur limite les commandes à son espace de travail dans tous les modes."
        }
        "Confines commands in every mode on this server. Applies to new commands." => {
            "Limite les commandes dans tous les modes sur ce serveur. S'applique aux nouvelles commandes."
        }
        "Now: commands run without a sandbox, unless this server confines them to a workspace." => {
            "Actuellement : les commandes s'exécutent sans bac à sable, sauf si ce serveur les limite à un espace de travail."
        }
        "Now: commands run without a sandbox." => {
            "Actuellement : les commandes s'exécutent sans bac à sable."
        }
        "Now: commands run without a sandbox; only file tools stay in the workspace." => {
            "Actuellement : les commandes s'exécutent sans bac à sable ; seuls les outils de fichiers restent dans l'espace de travail."
        }
        "Now: commands write only the workspace and granted paths, cannot read credentials, and can use the network." => {
            "Actuellement : les commandes n'écrivent que dans l'espace de travail et les chemins autorisés, ne peuvent pas lire les identifiants et peuvent utiliser le réseau."
        }
        "Now: commands write only the workspace and granted paths, cannot read credentials, and have no network." => {
            "Actuellement : les commandes n'écrivent que dans l'espace de travail et les chemins autorisés, ne peuvent pas lire les identifiants et n'ont pas de réseau."
        }
        "Workspace and granted paths writable; other risks usually ask." => {
            "Écriture dans l'espace de travail et les chemins autorisés ; les autres risques demandent généralement confirmation."
        }
        "No sandbox" => "Sans bac à sable",
        "Commands refused" => "Commandes refusées",
        "Write-only sandbox" => "Bac à sable écriture seule",
        "On (write-only)" => "Activé (écriture seule)",
        "On (cannot turn off)" => "Activé (non désactivable)",
        "Off (refuses commands)" => "Désactivé (refuse les commandes)",
        "keep on" => "laisser activé",
        "Now: new commands are refused because this server requires strict isolation that this write-only sandbox does not support." => {
            "Actuellement : les nouvelles commandes sont refusées car ce serveur exige une isolation stricte non prise en charge par ce bac à sable en écriture seule."
        }
        "Now: commands write only the workspace and granted paths and can use the network, but credential reads are not blocked on this host." => {
            "Actuellement : les commandes n'écrivent que dans l'espace de travail et les chemins autorisés et peuvent utiliser le réseau, mais la lecture des identifiants n'est pas bloquée sur cet hôte."
        }
        "Now: new commands are refused because this write-only sandbox cannot disable network access." => {
            "Actuellement : les nouvelles commandes sont refusées car ce bac à sable en écriture seule ne peut pas désactiver l'accès réseau."
        }
        "Write-only confinement in Workspace write and Auto review (credential reads are not blocked). Applies to new commands." => {
            "Confinement en écriture seule dans Écriture de l'espace de travail et Révision automatique (la lecture des identifiants n'est pas bloquée). S'applique aux nouvelles commandes."
        }
        "This write-only sandbox cannot disable network access; turning it off refuses commands. Turn it on to run commands." => {
            "Ce bac à sable en écriture seule ne peut pas désactiver l'accès réseau ; le désactiver refuse les commandes. Activez-le pour exécuter des commandes."
        }
        "This write-only sandbox cannot disable network access; disabling it would refuse commands." => {
            "Ce bac à sable en écriture seule ne peut pas désactiver l'accès réseau ; le désactiver refuserait les commandes."
        }
        "Read only" => "Lecture seule",
        "Workspace write" => "Écriture espace de travail",
        "Auto review" => "Vérification automatique",
        "Auto-review model" => "Modèle de vérification automatique",
        "Choose the model used for Auto review." => {
            "Choisissez le modèle utilisé pour la vérification automatique."
        }
        "Safe asks are auto-reviewed; risky actions escalate to you with a summary." => {
            "Les demandes sûres sont validées automatiquement ; les actions risquées vous sont soumises avec un résumé."
        }
        "Loading auto-review settings…" => {
            "Chargement des paramètres de vérification automatique…"
        }
        "Follow session model" => "Suivre le modèle de la session",
        "Fast approval" => "Approbation rapide",
        "Optional decision model for faster approval checks." => {
            "Modèle de décision facultatif pour accélérer les vérifications."
        }
        "Auto-review model falls back to manual approval on error or timeout." => {
            "En cas d'erreur ou d'expiration, une approbation manuelle est demandée."
        }
        "auto-approved" => "approuvé automatiquement",
        "auto-denied" => "refusé automatiquement",
        "Agent" => "Agent",
        "agent" => "agent",
        "command" => "commande",
        "ended" => "terminée",
        "Signed in" => "Connecté",
        "Retry" => "Réessayer",
        "Provider changed; review the retained draft and press Apply again" => {
            "Fournisseur modifié ; vérifiez le brouillon conservé et appuyez de nouveau sur Appliquer"
        }
        "y allow · a always · n reject · ←→/Tab move · Enter confirm" => {
            "y autoriser · a toujours · n refuser · ←→/Tab déplacer · Enter confirmer"
        }
        "1 subagent" => "1 sous-agent",
        "{count} subagents" => "{count} sous-agents",
        "1 loop" => "1 boucle",
        "{count} loops" => "{count} boucles",
        "Loops unavailable" => "Boucles indisponibles",
        "{field}: {error} Your text is kept in {path}" => {
            "{field} : {error} Votre texte est conservé dans {path}"
        }
        "{field}: {error}" => "{field} : {error}",
        "Prompts: {error}" => "Prompts : {error}",
        "Tools" => "Outils",
        "Tool mode" => "Mode d'outil",
        "Normal" => "Normal",
        "Code Mode" => "Mode code",
        "Shell" => "Shell",
        "Paused" => "En pause",
        "Pausing" => "Mise en pause",
        "Resuming" => "Reprise",
        "Activities" => "Activités",
        "Only the first page of activities is shown" => {
            "Seule la première page d'activités est affichée"
        }
        "Final result" => "Résultat final",
        "The preview is cut; the run archive holds the whole result" => {
            "L'aperçu est tronqué ; l'archive de l'exécution garde le résultat complet"
        }
        "No result yet" => "Pas encore de résultat",
        "p pause · r resume · x stop workflow · Esc back" => {
            "p pause · r reprendre · x arrêter le flux · Esc retour"
        }
        "p pause · r resume · x stop workflow · Esc close" => {
            "p pause · r reprendre · x arrêter le flux · Esc fermer"
        }
        "manage execution environments" => "gérer les environnements d'exécution",
        "Environments" => "Environnements",
        "Enter default/attach · Ctrl+X detach · Ctrl+R refresh · Esc close" => {
            "Enter défaut/attacher · Ctrl+X détacher · Ctrl+R actualiser · Esc fermer"
        }
        "Loading environments…" => "Chargement des environnements…",
        "No environments available" => "Aucun environnement disponible",
        "No matching environments" => "Aucun environnement correspondant",
        "New E2B sandbox" => "Nouveau sandbox E2B",
        "Session environments" => "Environnements de la session",
        "Available environments" => "Environnements disponibles",
        _ => return None,
    })
}
