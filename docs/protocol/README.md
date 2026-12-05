# Proton Drive protocol

What a client must send to, and expect from, Proton's Drive API: routes, payloads, the key
hierarchy, the cryptographic formats, authentication, transfers, events, error codes, and how the
real server behaves. Proton publishes no specification: everything here is read from the official
SDKs and clients (pinned to the commit that was read), reported by third parties, or observed on
the real service.

Reading order:

1. [API conventions](01-api.md): hosts, headers, envelope, error codes, rate limits, rules for
   third-party clients.
2. [Authentication and account keys](02-authentication.md): SRP, second factor, key passphrase,
   unlocking the account keys, session refresh, human verification.
3. [Cryptography](03-cryptography.md): the OpenPGP profile, the primitives every other file refers
   to (P1 to P10), where AEAD is used, the announced "Crypto v2".
4. [Volumes, shares, nodes and keys](04-nodes-and-keys.md): the key hierarchy, bootstrap of "My
   files", reading and decrypting nodes, names, extended attributes.
5. [Metadata writes](05-metadata-writes.md): create a folder, rename, move, copy, trash, restore,
   delete.
6. [Upload and download](06-upload-download.md): revisions, blocks, verification token,
   manifest, drafts, the "small file" path.
7. [Events](07-events.md): the volume event stream and what it guarantees.
8. [Server behavior](08-server-behavior.md): the checks the real server makes, the incidents
   third-party clients met, and what remains unknown.

## Evidence markers

Every claim that is not obvious carries one marker:

- **[V]** read in the cited source: code, the API types Proton generates from its OpenAPI
  description (`driveTypes.ts`, `coreTypes.ts`, `api-*-types.ts`), or a README.
- **[O]** observed on the real service, by pdrive's tests on a real account or by a third-party
  client's published capture.
- **[R]** reported by a third party (forum post, issue, changelog), not verified.
- **[S]** deduced or assumed, not observed.

The generated API types describe what the API documentation announces, not always what the server
accepts. Where they and the code of both SDKs disagree, the SDKs are followed and the divergence is
noted.

## Sources

Links point to the exact commit that was read. The main ones: the official SDK
([ProtonDriveApps/sdk](https://github.com/ProtonDriveApps/sdk), TypeScript `js/` and C# `cs/`,
MIT), its official CLI (`cli/`) and account module (`account/`), the official Windows client
(`windows-drive`, GPL-3.0), the web clients (`WebClients`, GPL-3.0), Proton's Rust and Go crypto
libraries (`proton-crypto-rs`, `go-srp`, `gopenpgp`, `dotnet-crypto`), `go-proton-api`, and the
third-party clients built on it (`Proton-API-Bridge`, rclone's `protondrive` backend and its forks).
GPL code is described in prose: only names, fields, paths and constants are quoted from it.

Forum citations "thread 53609" refer to
[forum.rclone.org/t/53609](https://forum.rclone.org/t/53609),
where Proton engineers stated rules for third-party clients between March and September 2026;
these posts do not bind Proton. "rclone #N" is an issue of
[rclone/rclone](https://github.com/rclone/rclone/issues).
