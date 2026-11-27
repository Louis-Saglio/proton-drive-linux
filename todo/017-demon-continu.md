# 017 — Démon continu (`pdrive daemon`) et unité systemd

Depends on: 015

## Objectif

Synchroniser en continu : changements locaux détectés par inotify, distants par les événements,
reprise propre après coupure réseau, veille, arrêt et redémarrage ; lancé par `systemd --user`.

## Contexte

- `ARCHITECTURE.md` § 7.1, § 10.
- Note 12 § 4.1 (B271 : sortie de veille), § 4.2 (B70, B98 : fichiers en cours d'écriture).
- Note 07 § 7.6–7.7 (backoff par nœud, hors-ligne, pause).

## Travail

1. Threads (§ 10) : contrôle (seul écrivain de la base, boucle déterministe pilotée par messages et
   minuteries), inotify, événements, travailleurs (4), canal `std::sync::mpsc`.
2. inotify : surveillance par dossier, ajout à la création, `IN_Q_OVERFLOW` → rescan complet ;
   limite `max_user_watches` atteinte → scans périodiques + avertissement ; rescan complet au
   démarrage et toutes les 6 h.
3. Stabilité avant envoi (2 s sans événement, deux `stat` concordants) ; détection de lecture
   « déchirée » après envoi.
4. Hors-ligne : passage à `Offline` sur absence de réponse, sondage 5 s → 5 min ; sortie de veille
   (saut entre horloges monotone et murale) → interrogation immédiate et rescan ; aucune déduction
   sur une panne. Backoff par élément en échec.
5. systemd : `packaging/pdrive.service` (`Type=notify`, `Restart=on-failure`,
   `WantedBy=default.target`), `READY=1`/`STOPPING=1` par `$NOTIFY_SOCKET`, arrêt propre sur
   `SIGTERM` (intentions conservées). Trousseau verrouillé ou session absente : attente et nouvel
   essai, état `NeedsAttention`.
6. Journalisation sur stderr avec préfixes de niveau `sd-daemon`, sans aucun secret.

## Critères d'acceptation

- Tests du démon (binaire, faux serveur, dossiers temporaires, horloges et délais réduits par
  configuration de test) : un fichier créé localement apparaît à distance ; un fichier créé à
  distance apparaît localement ; un fichier écrit en plusieurs fois n'est envoyé qu'une fois stable ;
  faux serveur arrêté puis relancé → `Offline` puis reprise sans perte ; `SIGTERM` pendant un envoi
  → redémarrage et convergence ; débordement inotify simulé → rescan.
- Le démon démarre sous `systemd-run --user --wait` dans un test `#[ignore]` (si disponible),
  sinon documenté.
- `./gate.sh` vert.

## Fichiers concernés

`crates/pdrive/src/daemon/`, `crates/pdrive/src/local/watch.rs`, `packaging/pdrive.service`,
`crates/pdrive/tests/daemon.rs`.
