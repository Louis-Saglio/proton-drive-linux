# Premier essai de `pdrive` sur ton compte

Document pour Louis. Il sera complété par le ticket 024 (connexion SRP + 2FA réelle, puis usage
normal : `pdrive login`, `init`, démon, `status`, waybar). Pour l'instant, il dit ce qui a déjà été
vérifié sur ton vrai compte pendant la nuit, avec la session importée, et comment le refaire.

## Ce qui a été vérifié sur le vrai compte

Toujours avec la session importée (`/path/to/live-session.json`), jamais par
une nouvelle connexion. Aucun nom de fichier, aucun identifiant ni aucun jeton n'est consigné ici.

| Date | Ticket | Vérifié | Résultat |
| --- | --- | --- | --- |
| 28/11/2026 | 001 | `core/v4/users` avec la session importée ; premier rafraîchissement sous l'identité `external-drive-pdrive@0.1.0-alpha` | Accepté ; la session a été réécrite aussitôt (jetons tournants), la requête rejouée avec succès. |
| 28/11/2026 | 002 | Déverrouillage de la chaîne de clés avec le mot de passe de clés importé | Toutes les clés actives déverrouillées (1 clé utilisateur, 5 clés d'adresse sur 5 adresses), clé de signature présente. |
| 28/11/2026 | 004 | Lecture seule de bout en bout : identité, clés, amorçage de « Mes fichiers », listing de la racine | 5 nœuds (5 fichiers actifs), 0 erreur de déchiffrement (noms, clés, attributs), toutes les signatures valides (clé de partage, racine, 5 clés de nœud, 5 noms, 4 attributs ; le 5e fichier n'a pas d'attributs étendus, voir plus bas). Aucun rafraîchissement nécessaire, 9 requêtes, 0,6 s. Le dossier `proton-drive-linux-tests/` n'existe pas encore (le ticket 005 le crée). |

Aucun contenu de fichier n'a été téléchargé ni déchiffré : seuls les noms et métadonnées ont été
lus, comme le permet le brief.

À savoir : un des fichiers de la racine n'a pas d'attributs étendus (taille, date et SHA-1 non
déclarés), sans doute parce qu'il a été envoyé par un ancien client Proton. `pdrive ls --long` le
montre avec une taille `?` ; la synchronisation ne supposera jamais que son contenu est connu.

## Refaire ces vérifications

Elles ne tournent jamais dans `./gate.sh` ; à lancer à la main, une à la fois :

```text
cargo --config 'env.PDRIVE_LIVE_SESSION="/path/to/live-session.json"' \
    test -p pdrive-proton --test live_read -- --ignored --test-threads=1 --nocapture
```

Le rapport n'imprime que des comptes, des types et la forme des réponses (noms de champs, jamais
leurs valeurs). Pour voir tes fichiers : `pdrive ls --long --session-file <fichier> /`.
