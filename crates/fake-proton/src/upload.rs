//! Upload of a new file on the fake server (docs/protocol/06-upload-download.md § Upload of a new
//! file): the draft, its verification data, the block URLs, the storage, the commit, and the
//! deletion of drafts. Like the real server, the fake decrypts nothing; it checks what it can on
//! bytes, hashes, IDs and public keys, and is stricter than the real server where we are unsure.
//!
//! Rule sources as in `lib.rs`: `[V]` official code, `[R]` reported, `[O]` observed by pdrive's
//! real-account tests, `[S]` assumed, and then stricter than the real server is known to be. The
//! numbers refer to the rules of docs/protocol/08-server-behavior.md § Checks the real server
//! makes.

use std::collections::HashMap;
use std::hash::{BuildHasher, RandomState};
use std::sync::Arc;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use proton_rpgp::{AsPublicKeyRef as _, DEFAULT_PROFILE, DataEncoding, LockedPrivateKey, Verifier};
use serde_json::{Value, json};
use sha2::Digest as _;

use crate::drive::{
    FakeBlock, FakeDraft, FakeDrive, FakeFile, FakeLink, FakeRevision, RequestedBlock, realistic_id,
};
use crate::writes::{
    armored, batch_ids, email, find, find_mut, hash, holder_of, invalid, is_active_folder, item,
    now, object,
};
use crate::{FakeAddress, Reply, not_exists};

/// Path of the storage that receives blocks, relative to the base URL. [S] The real `BareURL`s
/// are on other hosts; the token alone says which block is sent.
pub(crate) const UPLOAD_PATH: &str = "storage/uploads";

/// [V] `BlockMaxSizeInBytes` (`driveTypes.ts:3314`, docs/protocol/08-server-behavior.md § Checks
/// the real server makes, rule 28).
const MAX_BLOCK_BYTES: usize = 5_300_000;

/// A storage token handed out by `POST drive/blocks`, and the slot it opens.
pub(crate) struct UploadToken {
    link_id: String,
    revision_id: String,
    index: u64,
    /// [V] upload tokens last 3 hours (`driveTypes.ts:3322-3324`); a test expires them at will.
    pub(crate) expired: bool,
}

/// 32 random bytes. The standard library's hasher seeds are plenty for a test value.
pub(crate) fn random_code() -> Vec<u8> {
    (0_u8..4)
        .flat_map(|part| RandomState::new().hash_one(part).to_le_bytes())
        .collect()
}

/// The version byte of the first `OpenPGP` packet of `bytes` (new format: tag, length, then the
/// body, whose first byte is the version for PKESK and SEIPD packets; RFC 9580 § 4.2.1).
#[must_use]
pub fn packet_version(bytes: &[u8]) -> Option<u8> {
    let first_length = *bytes.get(1)?;
    let length_octets = match first_length {
        0..=191 | 224..=254 => 1,
        192..=223 => 2,
        255 => 5,
    };
    bytes.get(1 + length_octets).copied()
}

/// [V] 2500 with the details both SDKs read to tell a draft from a committed node
/// (`driveTypes.ts:6949-6977`, docs/protocol/08-server-behavior.md § Checks the real server makes,
/// rule 9).
fn name_taken(holder: &FakeLink) -> Reply {
    let file = holder.file.as_ref();
    Reply {
        status: 422,
        body: json!({
            "Code": 2500,
            "Error": "A file or folder with that name already exists",
            "Details": {
                "ConflictLinkID": holder.link_id,
                "ConflictRevisionID": file
                    .and_then(|file| file.active_revision.as_ref())
                    .map(|revision| revision.revision_id.clone()),
                "ConflictDraftRevisionID": file
                    .and_then(|file| file.draft.as_ref())
                    .map(|draft| draft.revision_id.clone()),
                "ConflictDraftClientUID": file
                    .and_then(|file| file.draft.as_ref())
                    .and_then(|draft| draft.client_uid.clone()),
            },
        }),
        raw: None,
        headers: Vec::new(),
    }
}

/// `POST drive/v2/volumes/{v}/files`, fields as the JS SDK sends them
/// (`upload/apiService.ts:113-129`); answer `{ File: { ID, RevisionID, ClientUID } }` ([V]
/// `driveTypes.ts:5035-5049`). The file is a draft (state 0) until its revision is committed.
pub(crate) fn create_file(
    drive: &mut FakeDrive,
    emails: &[String],
    body: &Value,
    serial: u64,
) -> Reply {
    let fields = match object(
        body,
        &[
            "ParentLinkID",
            "Name",
            "Hash",
            "MIMEType",
            "ClientUID",
            "IntendedUploadSize",
            "NodeKey",
            "NodePassphrase",
            "NodePassphraseSignature",
            "ContentKeyPacket",
            "ContentKeyPacketSignature",
            "SignatureAddress",
        ],
    ) {
        Ok(fields) => fields,
        Err(reply) => return reply,
    };
    let checked = (|| {
        Ok::<_, Reply>((
            fields
                .get("ParentLinkID")
                .and_then(Value::as_str)
                .ok_or_else(|| invalid("Missing ParentLinkID"))?,
            armored(fields, "Name", "MESSAGE")?,
            hash(fields, "Hash")?,
            armored(fields, "NodeKey", "PRIVATE KEY BLOCK")?,
            armored(fields, "NodePassphrase", "MESSAGE")?,
            armored(fields, "NodePassphraseSignature", "SIGNATURE")?,
            armored(fields, "ContentKeyPacketSignature", "SIGNATURE")?,
            email(fields, "SignatureAddress", emails)?,
        ))
    })();
    let (
        parent,
        name,
        name_hash,
        node_key,
        passphrase,
        passphrase_signature,
        key_signature,
        signer,
    ) = match checked {
        Ok(values) => values,
        Err(reply) => return reply,
    };
    // [V] the API requires a media type (`GO1/file_upload.go:428-432`).
    let Some(media_type) = fields
        .get("MIMEType")
        .and_then(Value::as_str)
        .filter(|media_type| !media_type.is_empty())
    else {
        return invalid("Missing MIMEType");
    };
    let client_uid = match fields.get("ClientUID") {
        None | Some(Value::Null) => None,
        Some(Value::String(uid)) if !uid.is_empty() => Some(uid.clone()),
        Some(_) => return invalid("ClientUID is a string or null"),
    };
    if !matches!(fields.get("IntendedUploadSize"), None | Some(Value::Null))
        && fields
            .get("IntendedUploadSize")
            .and_then(Value::as_u64)
            .is_none()
    {
        return invalid("IntendedUploadSize is a size or null");
    }
    // [S] stricter: base64 of key packets, the first one a PKESK (tag 1, new format).
    let key_packet = match fields
        .get("ContentKeyPacket")
        .and_then(Value::as_str)
        .and_then(|packet| BASE64.decode(packet).ok())
    {
        Some(packet) if packet.first() == Some(&0xC1) && packet_version(&packet).is_some() => {
            packet
        }
        _ => return invalid("ContentKeyPacket is not base64 key packets"),
    };
    if !is_active_folder(drive, parent) {
        return not_exists();
    }
    // [V] drafts hold their name too (line 9).
    if let Some(holder) = holder_of(drive, parent, name_hash, None) {
        return name_taken(holder);
    }
    let link_id = realistic_id(&format!("fake-file-{serial}"));
    let revision_id = realistic_id(&format!("fake-draft-revision-{serial}"));
    let time = now();
    drive.links.push(FakeLink {
        link_id: link_id.clone(),
        parent_link_id: Some(parent.to_owned()),
        state: 0,
        create_time: time,
        modify_time: time,
        name: name.to_owned(),
        name_hash: Some(name_hash.to_owned()),
        node_key: node_key.to_owned(),
        node_passphrase: passphrase.to_owned(),
        node_passphrase_signature: passphrase_signature.to_owned(),
        signature_email: Some(signer.to_owned()),
        name_signature_email: Some(signer.to_owned()),
        folder: None,
        file: Some(FakeFile {
            active_revision: None,
            media_type: media_type.to_owned(),
            total_encrypted_size: 0,
            content_key_packet: BASE64.encode(key_packet),
            content_key_packet_signature: key_signature.to_owned(),
            draft: Some(FakeDraft::opened(revision_id.clone(), client_uid.clone())),
            obsolete_revisions: Vec::new(),
        }),
    });
    Reply::ok(json!({
        "Code": 1000,
        "File": { "ID": link_id, "RevisionID": revision_id, "ClientUID": client_uid },
    }))
}

/// The draft revision `revision_id` of the file `link_id`: the first revision of a draft file,
/// or a new revision of an active one. [S] Nothing is uploaded to a trashed file.
fn draft_of<'a>(drive: &'a FakeDrive, link_id: &str, revision_id: &str) -> Option<&'a FakeDraft> {
    find(drive, link_id)
        .filter(|link| link.state != 2)
        .and_then(|link| link.file.as_ref())
        .and_then(|file| file.draft.as_ref())
        .filter(|draft| draft.revision_id == revision_id)
}

fn draft_of_mut<'a>(
    drive: &'a mut FakeDrive,
    link_id: &str,
    revision_id: &str,
) -> Option<&'a mut FakeDraft> {
    find_mut(drive, link_id)
        .filter(|link| link.state != 2)
        .and_then(|link| link.file.as_mut())
        .and_then(|file| file.draft.as_mut())
        .filter(|draft| draft.revision_id == revision_id)
}

/// [V] `POST drive/v2/volumes/{v}/files/{l}/revisions` (`upload/apiService.ts:149-156`,
/// `driveTypes.ts:5067-5093, 9740-9775`): a draft revision on an active file, answered
/// `{ Revision: { ID } }`. [V] One draft at a time: 409, 2500 with the open draft and its
/// client (rule 11, `NewRevisionDraftProvider.cs:83-111`; [O] our own open draft
/// named with our `ClientUID`). [V] 409 too when `CurrentRevisionID` is no longer the active
/// revision; [O] code 2511, **without** `Details` (nothing names the active
/// revision: the client must read the file again). [S] stricter: `CurrentRevisionID` is
/// required (the JS and C# SDKs always send it; only the Go clients do not).
pub(crate) fn create_revision(
    drive: &mut FakeDrive,
    link_id: &str,
    body: &Value,
    serial: u64,
) -> Reply {
    let fields = match object(
        body,
        &["CurrentRevisionID", "ClientUID", "IntendedUploadSize"],
    ) {
        Ok(fields) => fields,
        Err(reply) => return reply,
    };
    let Some(expected) = fields
        .get("CurrentRevisionID")
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty())
    else {
        return invalid("CurrentRevisionID is required (fake-proton)");
    };
    let client_uid = match fields.get("ClientUID") {
        None | Some(Value::Null) => None,
        Some(Value::String(uid)) if !uid.is_empty() => Some(uid.clone()),
        Some(_) => return invalid("ClientUID is a string or null"),
    };
    if !matches!(fields.get("IntendedUploadSize"), None | Some(Value::Null))
        && fields
            .get("IntendedUploadSize")
            .and_then(Value::as_u64)
            .is_none()
    {
        return invalid("IntendedUploadSize is a size or null");
    }
    // [V] a draft link has no revisions to add to (line 12); a trashed file [S] neither.
    let Some(link) = find_mut(drive, link_id).filter(|link| link.state == 1) else {
        return not_exists();
    };
    let link_id = link.link_id.clone();
    let Some(file) = link.file.as_mut() else {
        return not_exists();
    };
    let active = file
        .active_revision
        .as_ref()
        .map(|revision| revision.revision_id.clone());
    if let Some(draft) = &file.draft {
        return Reply {
            status: 409,
            body: json!({
                "Code": 2500,
                "Error": "Draft already exists on this revision",
                "Details": {
                    "ConflictLinkID": link_id,
                    "ConflictRevisionID": active,
                    "ConflictDraftRevisionID": draft.revision_id,
                    "ConflictDraftClientUID": draft.client_uid,
                },
            }),
            raw: None,
            headers: Vec::new(),
        };
    }
    if active.as_deref() != Some(expected) {
        return Reply::error(
            409,
            2511,
            "The submitted revision is no longer the active one (fake-proton)",
        );
    }
    let revision_id = realistic_id(&format!("fake-draft-revision-{serial}"));
    file.draft = Some(FakeDraft::opened(revision_id.clone(), client_uid));
    Reply::ok(json!({ "Code": 1000, "Revision": { "ID": revision_id } }))
}

/// [V] `DELETE drive/v2/volumes/{v}/files/{l}/revisions/{r}` (`upload/apiService.ts:296-299`):
/// deletes a draft revision, or an obsolete one, for good; [V] never the active one (2511,
/// line 13), and [V] not the draft revision of a draft file, whose link is what gets deleted
/// (`driveTypes.ts:1011-1016`): [S] 2511 too.
pub(crate) fn delete_revision(
    drive: &mut FakeDrive,
    (link_id, revision_id): (&str, &str),
) -> Reply {
    let Some(file) = find_mut(drive, link_id)
        .filter(|link| link.state != 2)
        .and_then(|link| {
            let draft_link = link.is_draft();
            link.file.as_mut().map(|file| (draft_link, file))
        })
    else {
        return not_exists();
    };
    let (draft_link, file) = file;
    let active = file
        .active_revision
        .as_ref()
        .is_some_and(|revision| revision.revision_id == revision_id);
    let draft = file
        .draft
        .as_ref()
        .is_some_and(|draft| draft.revision_id == revision_id);
    if active || (draft && draft_link) {
        return Reply::error(
            422,
            2511,
            "The active revision, or the revision of a draft file, cannot be deleted",
        );
    }
    if draft {
        file.draft = None;
        return Reply::ok(json!({ "Code": 1000 }));
    }
    let before = file.obsolete_revisions.len();
    file.obsolete_revisions
        .retain(|revision| revision.revision_id != revision_id);
    if file.obsolete_revisions.len() == before {
        return not_exists();
    }
    Reply::ok(json!({ "Code": 1000 }))
}

/// [V] `GET …/links/{l}/revisions/{r}/verification` (`driveTypes.ts:5185-5194`, line 18).
/// `substitute`: a packet served instead of the file's own.
pub(crate) fn verification(
    drive: &FakeDrive,
    link_id: &str,
    revision_id: &str,
    substitute: Option<&str>,
) -> Reply {
    let Some(draft) = draft_of(drive, link_id, revision_id) else {
        return not_exists();
    };
    let key_packet = substitute.map(str::to_owned).or_else(|| {
        find(drive, link_id)
            .and_then(|link| link.file.as_ref())
            .map(|file| file.content_key_packet.clone())
    });
    Reply::ok(json!({
        "Code": 1000,
        "VerificationCode": BASE64.encode(&draft.verification_code),
        "ContentKeyPacket": key_packet,
    }))
}

/// [V] `POST drive/blocks` (`upload/apiService.ts:215-240`, `driveTypes.ts:5233-5330`): one
/// storage URL and token per announced block.
pub(crate) fn request_blocks(
    drive: &mut FakeDrive,
    tokens: &mut HashMap<String, UploadToken>,
    base_url: &str,
    serial: u64,
    body: &Value,
) -> Reply {
    let fields = match object(
        body,
        &[
            "AddressID",
            "VolumeID",
            "LinkID",
            "RevisionID",
            "BlockList",
            "ThumbnailList",
        ],
    ) {
        Ok(fields) => fields,
        Err(reply) => return reply,
    };
    let text = |name: &str| fields.get(name).and_then(Value::as_str).unwrap_or_default();
    // [S] stricter: the address of the share, and the volume, as the SDK sends them.
    if text("AddressID") != drive.share.address_id || text("VolumeID") != drive.volume_id {
        return invalid("AddressID or VolumeID is not the share's (fake-proton)");
    }
    let (link_id, revision_id) = (text("LinkID").to_owned(), text("RevisionID").to_owned());
    // [S] pdrive sends no thumbnails: the fake serves none.
    if fields.get("ThumbnailList").and_then(Value::as_array) != Some(&Vec::new()) {
        return invalid("ThumbnailList must be empty (fake-proton)");
    }
    let Some(list) = fields
        .get("BlockList")
        .and_then(Value::as_array)
        .filter(|list| !list.is_empty())
    else {
        return invalid("Missing BlockList");
    };
    let mut announced = Vec::with_capacity(list.len());
    for entry in list {
        let entry = match object(entry, &["Index", "EncSignature", "Verifier"]) {
            Ok(entry) => entry,
            Err(reply) => return reply,
        };
        let Some(index) = entry
            .get("Index")
            .and_then(Value::as_u64)
            .filter(|index| *index >= 1)
        else {
            return invalid("Index counts from 1");
        };
        let enc_signature = match armored(entry, "EncSignature", "MESSAGE") {
            Ok(signature) => signature.to_owned(),
            Err(reply) => return reply,
        };
        // [S] stricter: the verifier is required (SDK issue #74, line 20; the Go clients send
        // none and the schema says nullable).
        let verifier = entry
            .get("Verifier")
            .and_then(|verifier| object(verifier, &["Token"]).ok())
            .and_then(|verifier| verifier.get("Token"))
            .and_then(Value::as_str)
            .and_then(|token| BASE64.decode(token).ok())
            .filter(|token| token.len() == 32);
        let Some(verifier) = verifier else {
            return invalid("Missing or malformed Verifier.Token");
        };
        announced.push(RequestedBlock {
            index,
            verifier,
            enc_signature,
        });
    }
    let Some(draft) = draft_of_mut(drive, &link_id, &revision_id) else {
        return not_exists();
    };
    let mut links = Vec::with_capacity(announced.len());
    for block in announced {
        let token = realistic_id(&format!("fake-upload-token-{serial}-{}", block.index));
        tokens.insert(
            token.clone(),
            UploadToken {
                link_id: link_id.clone(),
                revision_id: revision_id.clone(),
                index: block.index,
                expired: false,
            },
        );
        links.push(json!({
            "Index": block.index,
            "BareURL": format!("{base_url}{UPLOAD_PATH}"),
            "Token": token,
            "URL": null,
        }));
        // [S] announcing an index again replaces it (the JS SDK does so for an expired token).
        draft
            .requested
            .retain(|requested| requested.index != block.index);
        draft.requested.push(block);
    }
    Reply::ok(json!({ "Code": 1000, "UploadLinks": links, "ThumbnailLinks": [] }))
}

/// The one part of a block upload: `multipart/form-data`, part `Block`, file name `blob` ([V]
/// docs/protocol/06-upload-download.md § Upload to storage (E6)). [S] Stricter than a real parser:
/// exactly the framing the SDKs send.
fn block_part<'a>(content_type: Option<&str>, body: &'a [u8]) -> Option<&'a [u8]> {
    let boundary = content_type?.strip_prefix("multipart/form-data; boundary=")?;
    let head = format!("--{boundary}\r\n");
    let tail = format!("\r\n--{boundary}--\r\n");
    let rest = body.strip_prefix(head.as_bytes())?;
    let rest = rest.strip_suffix(tail.as_bytes())?;
    let end_of_headers = rest.windows(4).position(|window| window == b"\r\n\r\n")?;
    let headers = std::str::from_utf8(rest.get(..end_of_headers)?).ok()?;
    let mut disposition = false;
    for line in headers.split("\r\n") {
        let (name, value) = line.split_once(": ")?;
        if name.eq_ignore_ascii_case("content-disposition") {
            disposition = value == "form-data; name=\"Block\"; filename=\"blob\"";
        } else if !name.eq_ignore_ascii_case("content-type") {
            return None;
        }
    }
    disposition
        .then(|| rest.get(end_of_headers + 4..))
        .flatten()
}

/// What the storage keeps of an uploaded block besides its hash and size.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum UploadedContent {
    Kept,
    /// For the memory measure of an upload: the files uploaded can no longer be downloaded.
    Discarded,
}

/// [V] `POST {BareURL}` with `pm-storage-token` (docs/protocol/06-upload-download.md § Upload to
/// storage (E6)): the block is stored with the SHA-256 the server computes itself (rule 22).
pub(crate) fn store_block(
    drive: Option<&mut FakeDrive>,
    tokens: &HashMap<String, UploadToken>,
    token: Option<&str>,
    content_type: Option<&str>,
    body: &[u8],
    content: UploadedContent,
) -> Reply {
    // [V] an expired or unknown token is HTTP 404 (`streamUploader.ts:538-558`).
    let expired = || Reply::error(404, 2501, "Invalid or expired storage token");
    let Some(issued) = token.and_then(|token| tokens.get(token)) else {
        return expired();
    };
    if issued.expired {
        return expired();
    }
    let Some(data) = block_part(content_type, body) else {
        return Reply::error(400, 2001, "Not a block upload (fake-proton)");
    };
    // [R] an empty block is refused: 400, 2003 « Upload file empty » (rclone #10347, line 23).
    if data.is_empty() {
        return Reply::error(400, 2003, "Upload file empty");
    }
    if data.len() > MAX_BLOCK_BYTES {
        return Reply::error(400, 2001, "Block too large");
    }
    let Some(drive) = drive else {
        return expired();
    };
    let key_packet_version = find(drive, &issued.link_id)
        .and_then(|link| link.file.as_ref())
        .and_then(|file| BASE64.decode(&file.content_key_packet).ok())
        .and_then(|packet| packet_version(&packet));
    let Some(draft) = draft_of_mut(drive, &issued.link_id, &issued.revision_id) else {
        return expired();
    };
    let Some(requested) = draft
        .requested
        .iter()
        .find(|requested| requested.index == issued.index)
    else {
        return expired();
    };
    // [V] the token is `code XOR the first 32 bytes of the block, zero-padded` (line 18);
    // [R] a wrong one: 422, 200501 (line 20).
    let mut expected = draft.verification_code.clone();
    for (slot, byte) in expected.iter_mut().zip(data) {
        *slot ^= byte;
    }
    if expected != requested.verifier {
        return Reply::error(
            422,
            200_501,
            "The verification token for a file block upload was rejected as invalid",
        );
    }
    // [R] the blocks follow the format of the content key: PKESK v6 with SEIPD v2, v3 with v1
    // (forum 53609, line 26). [S] checked on every block.
    let consistent = matches!(
        (key_packet_version, data.first(), packet_version(data)),
        (Some(6), Some(0xD2), Some(2)) | (Some(3), Some(0xD2), Some(1))
    );
    if !consistent {
        return Reply::error(
            422,
            2000,
            "The block is not in the format of the content key (fake-proton)",
        );
    }
    let block = FakeBlock {
        index: issued.index,
        hash: BASE64.encode(sha2::Sha256::digest(data)),
        size: u64::try_from(data.len()).unwrap_or(u64::MAX),
        data: Arc::new(match content {
            UploadedContent::Kept => data.to_vec(),
            UploadedContent::Discarded => Vec::new(),
        }),
        enc_signature: Some(requested.enc_signature.clone()),
    };
    // A block sent again (expired token, lost answer) replaces the first: it counts once.
    if let Some(previous) = draft.blocks.iter().position(|old| old.index == block.index) {
        draft.blocks.remove(previous);
    }
    draft.blocks.push(block);
    Reply::ok(json!({ "Code": 1000 }))
}

/// The public keys of the account's address `email`: what the real server holds to check what
/// that address signs.
fn address_public_keys(addresses: &[FakeAddress], email: &str) -> Vec<proton_rpgp::PublicKey> {
    addresses
        .iter()
        .filter(|address| address.email == email)
        .flat_map(|address| &address.keys)
        .filter_map(|key| {
            LockedPrivateKey::import(key.private_key.as_bytes(), DataEncoding::Armored).ok()
        })
        .map(|key| key.as_public_key().clone())
        .collect()
}

/// [V] `PUT drive/v2/volumes/{v}/files/{l}/revisions/{r}` (`upload/apiService.ts:267-277`,
/// `driveTypes.ts:4940-4983`, line 24): the draft revision becomes the active one, the draft
/// file an active one; [V] the revision it replaces, if any, becomes obsolete (line 25).
pub(crate) fn commit(
    drive: &mut FakeDrive,
    addresses: &[FakeAddress],
    (link_id, revision_id): (&str, &str),
    body: &Value,
) -> Reply {
    let emails: Vec<String> = addresses
        .iter()
        .map(|address| address.email.clone())
        .collect();
    let fields = match object(
        body,
        &[
            "ManifestSignature",
            "SignatureAddress",
            "XAttr",
            "ChecksumVerified",
            "Photo",
        ],
    ) {
        Ok(fields) => fields,
        Err(reply) => return reply,
    };
    let checked = (|| {
        Ok::<_, Reply>((
            armored(fields, "ManifestSignature", "SIGNATURE")?,
            email(fields, "SignatureAddress", &emails)?,
            armored(fields, "XAttr", "MESSAGE")?,
        ))
    })();
    let (manifest_signature, signer, xattr) = match checked {
        Ok(values) => values,
        Err(reply) => return reply,
    };
    if !fields
        .get("ChecksumVerified")
        .is_some_and(Value::is_boolean)
        || !fields.get("Photo").is_some_and(Value::is_null)
    {
        return invalid("ChecksumVerified is a boolean, Photo null");
    }
    let Some(draft) = draft_of(drive, link_id, revision_id) else {
        // [V] 2501 for a file that is not a draft (any more) (`driveTypes.ts:9350-9366`).
        return not_exists();
    };
    // [V] indices consecutive from 1 (line 21); [S] stricter: every block announced was
    // uploaded, and nothing else.
    let mut blocks = draft.blocks.clone();
    blocks.sort_by_key(|block| block.index);
    let mut announced: Vec<u64> = draft.requested.iter().map(|block| block.index).collect();
    announced.sort_unstable();
    let uploaded: Vec<u64> = blocks.iter().map(|block| block.index).collect();
    if uploaded != (1..=u64::try_from(blocks.len()).unwrap_or(0)).collect::<Vec<_>>()
        || announced != uploaded
    {
        return Reply::error(
            422,
            2000,
            "Blocks are missing or not consecutive from 1 (fake-proton)",
        );
    }
    // [S] stricter: the manifest signature verifies, by the signer's address, over the SHA-256
    // the fake computed of the blocks it received (docs/protocol/06-upload-download.md § Manifest).
    let mut manifest = Vec::new();
    for block in &blocks {
        manifest.extend(BASE64.decode(&block.hash).unwrap_or_default());
    }
    let keys = address_public_keys(addresses, signer);
    let verified = Verifier::new(DEFAULT_PROFILE.clone())
        .with_verification_keys(keys.iter())
        .verify_detached(
            &manifest,
            manifest_signature.as_bytes(),
            DataEncoding::Armored,
        )
        .is_ok();
    if !verified {
        return Reply::error(
            422,
            2000,
            "The manifest signature does not verify (fake-proton)",
        );
    }
    let encrypted_size: u64 = blocks.iter().map(|block| block.size).sum();
    let time = now();
    if let Some(link) = find_mut(drive, link_id) {
        link.state = 1;
        link.modify_time = time;
        if let Some(file) = link.file.as_mut() {
            file.draft = None;
            file.total_encrypted_size = encrypted_size;
            let superseded = file.active_revision.replace(FakeRevision {
                revision_id: revision_id.to_owned(),
                xattr: Some(xattr.to_owned()),
                signature_email: Some(signer.to_owned()),
                manifest_signature: Some(manifest_signature.to_owned()),
                thumbnails: Vec::new(),
                blocks,
            });
            file.obsolete_revisions.extend(superseded);
        }
    }
    Reply::ok(json!({ "Code": 1000 }))
}

/// [V] `POST drive/v2/volumes/{v}/delete_multiple`, « can only be done for draft links »
/// (`driveTypes.ts:585-590`, line 14), answered link by link in 1001. [S] anything but a draft:
/// 2511, and nothing deleted.
pub(crate) fn delete_drafts(drive: &mut FakeDrive, body: &Value) -> Reply {
    let ids = match batch_ids(body) {
        Ok(ids) => ids,
        Err(reply) => return reply,
    };
    let responses: Vec<Value> = ids
        .iter()
        .map(|id| match find(drive, id) {
            None => item(id, 2501, Some("The requested item does not exist"), None),
            Some(link) if !link.is_draft() => item(
                id,
                2511,
                Some("Only draft links can be deleted (fake-proton)"),
                None,
            ),
            Some(_) => {
                drive.links.retain(|link| link.link_id != *id);
                item(id, 1000, None, None)
            }
        })
        .collect();
    Reply::ok(json!({ "Code": 1001, "Responses": responses }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{DriveBuilder, FakeUser, KeyMaterial};

    const EMAIL: &str = "alice@proton.test";
    const MESSAGE: &str = "-----BEGIN PGP MESSAGE-----\nx\n-----END PGP MESSAGE-----";
    const SIGNATURE: &str = "-----BEGIN PGP SIGNATURE-----\nx\n-----END PGP SIGNATURE-----";
    const KEY: &str =
        "-----BEGIN PGP PRIVATE KEY BLOCK-----\nx\n-----END PGP PRIVATE KEY BLOCK-----";
    const BASE: &str = "http://127.0.0.1:1/";

    struct World {
        drive: FakeDrive,
        key: KeyMaterial,
        addresses: Vec<FakeAddress>,
        tokens: HashMap<String, UploadToken>,
        serial: u64,
    }

    fn world() -> World {
        let (user, key) =
            FakeUser::generated_with_address_key("alice", EMAIL, b"passphrase").unwrap();
        let drive = DriveBuilder::new(&key, "fake-address-1", EMAIL)
            .unwrap()
            .build();
        World {
            drive,
            key,
            addresses: user.addresses,
            tokens: HashMap::new(),
            serial: 0,
        }
    }

    /// A key packet that reads as a PKESK of `version`, and a block that reads as a SEIPD packet
    /// of `version`: the fake checks shapes, never decrypts.
    fn key_packet(version: u8) -> String {
        BASE64.encode([0xC1, 3, version, 0, 0])
    }

    fn block(version: u8, filler: u8) -> Vec<u8> {
        let mut data = vec![0xD2, 40, version];
        data.extend([filler; 40]);
        data
    }

    fn framed(data: &[u8]) -> Vec<u8> {
        let mut body =
            b"--b\r\nContent-Disposition: form-data; name=\"Block\"; filename=\"blob\"\r\n\
                         Content-Type: application/octet-stream\r\n\r\n"
                .to_vec();
        body.extend_from_slice(data);
        body.extend_from_slice(b"\r\n--b--\r\n");
        body
    }

    impl World {
        fn root(&self) -> String {
            self.drive.root_link_id.clone()
        }

        fn create(&mut self, hash: &str, client_uid: &Value, packet: &str) -> Reply {
            self.serial += 1;
            let body = json!({
                "ParentLinkID": self.root(),
                "Name": MESSAGE,
                "Hash": hash,
                "MIMEType": "application/octet-stream",
                "ClientUID": client_uid,
                "IntendedUploadSize": null,
                "NodeKey": KEY,
                "NodePassphrase": MESSAGE,
                "NodePassphraseSignature": SIGNATURE,
                "ContentKeyPacket": packet,
                "ContentKeyPacketSignature": SIGNATURE,
                "SignatureAddress": EMAIL,
            });
            create_file(&mut self.drive, &[EMAIL.to_owned()], &body, self.serial)
        }

        /// A draft, and its link and revision.
        fn draft(&mut self, hash: &str) -> (String, String) {
            let reply = self.create(hash, &json!("client-1"), &key_packet(6));
            assert_eq!(reply.status, 200, "{}", reply.body);
            (
                reply.body["File"]["ID"].as_str().unwrap().to_owned(),
                reply.body["File"]["RevisionID"]
                    .as_str()
                    .unwrap()
                    .to_owned(),
            )
        }

        fn code(&self, link: &str, revision: &str) -> Vec<u8> {
            let reply = verification(&self.drive, link, revision, None);
            BASE64
                .decode(reply.body["VerificationCode"].as_str().unwrap())
                .unwrap()
        }

        fn request(&mut self, ids: (&str, &str), entry: &Value) -> Reply {
            self.serial += 1;
            let body = json!({
                "AddressID": "fake-address-1",
                "VolumeID": self.drive.volume_id,
                "LinkID": ids.0,
                "RevisionID": ids.1,
                "BlockList": [entry],
                "ThumbnailList": [],
            });
            request_blocks(&mut self.drive, &mut self.tokens, BASE, self.serial, &body)
        }

        /// Announces `data` as block `index` with the right token; returns the storage token.
        fn announce(&mut self, ids: (&str, &str), index: u64, data: &[u8]) -> String {
            let mut token = self.code(ids.0, ids.1);
            for (slot, byte) in token.iter_mut().zip(data) {
                *slot ^= byte;
            }
            let reply = self.request(
                ids,
                &json!({
                    "Index": index,
                    "EncSignature": MESSAGE,
                    "Verifier": { "Token": BASE64.encode(token) },
                }),
            );
            assert_eq!(reply.status, 200, "{}", reply.body);
            reply.body["UploadLinks"][0]["Token"]
                .as_str()
                .unwrap()
                .to_owned()
        }

        fn store(&mut self, token: &str, data: &[u8]) -> Reply {
            store_block(
                Some(&mut self.drive),
                &self.tokens,
                Some(token),
                Some("multipart/form-data; boundary=b"),
                &framed(data),
                UploadedContent::Kept,
            )
        }

        fn commit(&mut self, ids: (&str, &str), manifest: &[u8]) -> Reply {
            let signature = String::from_utf8(
                proton_rpgp::Signer::new(DEFAULT_PROFILE.clone())
                    .with_signing_key(&self.key.0)
                    .sign_detached(manifest, DataEncoding::Armored)
                    .unwrap(),
            )
            .unwrap();
            let body = json!({
                "ManifestSignature": signature,
                "SignatureAddress": EMAIL,
                "XAttr": MESSAGE,
                "ChecksumVerified": false,
                "Photo": null,
            });
            commit(&mut self.drive, &self.addresses, ids, &body)
        }
    }

    fn manifest(blocks: &[&[u8]]) -> Vec<u8> {
        blocks
            .iter()
            .flat_map(|data| sha2::Sha256::digest(data).to_vec())
            .collect()
    }

    fn code_of(reply: &Reply) -> i64 {
        reply.body["Code"].as_i64().unwrap_or_default()
    }

    const HASH: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

    #[test]
    fn a_complete_upload_becomes_an_active_file() {
        let mut world = world();
        let (link, revision) = world.draft(HASH);
        let ids = (link.as_str(), revision.as_str());
        let (first, second) = (block(2, 1), block(2, 2));
        let token = world.announce(ids, 1, &first);
        assert_eq!(world.store(&token, &first).status, 200);
        let token = world.announce(ids, 2, &second);
        assert_eq!(world.store(&token, &second).status, 200);

        let reply = world.commit(ids, &manifest(&[&first, &second]));

        assert_eq!(reply.status, 200, "{}", reply.body);
        let file = find(&world.drive, &link).unwrap();
        assert_eq!(file.state, 1);
        let revision = file
            .file
            .as_ref()
            .unwrap()
            .active_revision
            .as_ref()
            .unwrap();
        assert_eq!(revision.blocks.len(), 2);
        assert_eq!(*revision.blocks[1].data, second);
        // Committed once: a second commit finds no draft.
        assert_eq!(
            code_of(&world.commit(ids, &manifest(&[&first, &second]))),
            2501
        );
    }

    #[test]
    fn a_block_sent_again_counts_once_in_the_encrypted_size() {
        let mut world = world();
        let (link, revision) = world.draft(HASH);
        let ids = (link.as_str(), revision.as_str());
        let data = block(2, 1);
        let token = world.announce(ids, 1, &data);
        assert_eq!(world.store(&token, &data).status, 200);
        // Its answer lost, the block is announced and sent again.
        let token = world.announce(ids, 1, &data);
        assert_eq!(world.store(&token, &data).status, 200);

        let reply = world.commit(ids, &manifest(&[&data]));

        assert_eq!(reply.status, 200, "{}", reply.body);
        let size = u64::try_from(data.len()).unwrap();
        let file = find(&world.drive, &link).unwrap().file.clone().unwrap();
        assert_eq!(file.total_encrypted_size, size);
        let listed = crate::download::revision(
            &world.drive,
            &mut HashMap::new(),
            BASE,
            world.serial,
            ids,
            "",
        );
        assert_eq!(listed.body["Revision"]["Size"], size);
    }

    #[test]
    fn drafts_are_checked_and_hold_their_name() {
        let mut world = world();
        world.draft(HASH);

        let taken = world.create(HASH, &json!("client-2"), &key_packet(6));
        assert_eq!(code_of(&taken), 2500);
        assert!(taken.body["Details"]["ConflictDraftRevisionID"].is_string());
        assert_eq!(taken.body["Details"]["ConflictDraftClientUID"], "client-1");
        assert!(taken.body["Details"]["ConflictRevisionID"].is_null());

        let other = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
        assert_eq!(
            code_of(&world.create(other, &json!(7), &key_packet(6))),
            2001
        );
        assert_eq!(
            code_of(&world.create(other, &json!(null), "not base64!")),
            2001
        );
        assert_eq!(
            code_of(&world.create(other, &json!(null), &key_packet(6))),
            1000
        );
    }

    #[test]
    fn blocks_must_come_with_a_verifier_from_index_1() {
        let mut world = world();
        let (link, revision) = world.draft(HASH);
        let ids = (link.as_str(), revision.as_str());
        let token = BASE64.encode([0_u8; 32]);
        for entry in [
            json!({ "Index": 1, "EncSignature": MESSAGE }),
            json!({ "Index": 1, "EncSignature": MESSAGE, "Verifier": { "Token": "AAAA" } }),
            json!({ "Index": 0, "EncSignature": MESSAGE, "Verifier": { "Token": token } }),
            json!({ "Index": 1, "EncSignature": "x", "Verifier": { "Token": token } }),
            json!({ "Index": 1, "Size": 3, "EncSignature": MESSAGE, "Verifier": { "Token": token } }),
        ] {
            assert_eq!(code_of(&world.request(ids, &entry)), 2001, "{entry}");
        }
        let entry = json!({ "Index": 1, "EncSignature": MESSAGE, "Verifier": { "Token": token } });
        assert_eq!(code_of(&world.request(ids, &entry)), 1000);
        assert_eq!(
            code_of(&world.request((&link, "other-revision"), &entry)),
            2501
        );
    }

    #[test]
    fn the_storage_checks_the_token_the_size_and_the_format() {
        let mut world = world();
        let (link, revision) = world.draft(HASH);
        let ids = (link.as_str(), revision.as_str());
        let data = block(2, 9);
        let token = world.announce(ids, 1, &data);

        // Another block than the one the token was computed for.
        let wrong = world.store(&token, &block(2, 8));
        assert_eq!((wrong.status, code_of(&wrong)), (422, 200_501));
        assert_eq!(code_of(&world.store(&token, b"")), 2003);
        assert_eq!(
            world.store(&token, &vec![0xD2; MAX_BLOCK_BYTES + 1]).status,
            400
        );
        // A SEIPD v1 block in a file whose content key is in a PKESK v6.
        let v1 = block(1, 9);
        let token_v1 = world.announce(ids, 1, &v1);
        assert_eq!(code_of(&world.store(&token_v1, &v1)), 2000);
        assert_eq!(world.store("unknown", &data).status, 404);
        let framing = store_block(
            Some(&mut world.drive),
            &world.tokens,
            Some(&token),
            Some("application/octet-stream"),
            &data,
            UploadedContent::Kept,
        );
        assert_eq!(framing.status, 400);
        for issued in world.tokens.values_mut() {
            issued.expired = true;
        }
        assert_eq!(world.store(&token, &data).status, 404);
    }

    #[test]
    fn a_commit_needs_every_block_and_a_manifest_signed_over_them() {
        let mut world = world();
        let (link, revision) = world.draft(HASH);
        let ids = (link.as_str(), revision.as_str());
        let (first, third) = (block(2, 1), block(2, 3));
        let token = world.announce(ids, 1, &first);
        world.store(&token, &first);
        // Announced, never uploaded.
        world.announce(ids, 2, &block(2, 2));
        assert_eq!(code_of(&world.commit(ids, &manifest(&[&first]))), 2000);
        // Uploaded, but block 2 is missing.
        let token = world.announce(ids, 3, &third);
        world.store(&token, &third);
        assert_eq!(
            code_of(&world.commit(ids, &manifest(&[&first, &third]))),
            2000
        );

        let mut world = self::world();
        let (link, revision) = world.draft(HASH);
        let ids = (link.as_str(), revision.as_str());
        let token = world.announce(ids, 1, &first);
        world.store(&token, &first);
        // Signed over other hashes than those of the blocks received.
        assert_eq!(code_of(&world.commit(ids, &manifest(&[&third]))), 2000);
        let mut unsigned = json!({
            "SignatureAddress": EMAIL,
            "XAttr": MESSAGE,
            "ChecksumVerified": false,
            "Photo": null,
        });
        assert_eq!(
            code_of(&commit(&mut world.drive, &world.addresses, ids, &unsigned)),
            2001
        );
        unsigned["ManifestSignature"] = json!("");
        assert_eq!(
            code_of(&commit(&mut world.drive, &world.addresses, ids, &unsigned)),
            2001
        );
        assert_eq!(code_of(&world.commit(ids, &manifest(&[&first]))), 1000);
    }

    impl World {
        /// A committed file of one block, and its link and active revision.
        fn committed(&mut self, hash: &str) -> (String, String) {
            let (link, revision) = self.draft(hash);
            let data = block(2, 1);
            let token = self.announce((&link, &revision), 1, &data);
            assert_eq!(self.store(&token, &data).status, 200);
            let reply = self.commit((&link, &revision), &manifest(&[&data]));
            assert_eq!(reply.status, 200, "{}", reply.body);
            (link, revision)
        }

        fn new_revision(&mut self, link: &str, body: &Value) -> Reply {
            self.serial += 1;
            create_revision(&mut self.drive, link, body, self.serial)
        }
    }

    #[test]
    fn a_new_revision_is_opened_only_on_the_current_one_and_one_at_a_time() {
        let mut world = world();
        let (link, first) = world.committed(HASH);
        let on = |revision: &str, client: &str| json!({ "CurrentRevisionID": revision, "ClientUID": client, "IntendedUploadSize": null });

        // Stale or missing `CurrentRevisionID`: nothing opened. Stale: 409/2511 with no details,
        // as the real server answers.
        let stale = world.new_revision(&link, &on("other-revision", "client-1"));
        assert_eq!((stale.status, code_of(&stale)), (409, 2511));
        assert_eq!(stale.body["Details"], json!({}));
        let missing = world.new_revision(&link, &json!({ "ClientUID": "client-1" }));
        assert_eq!(code_of(&missing), 2001);
        assert_eq!(
            code_of(&world.new_revision(&link, &json!({ "CurrentRevisionID": first, "Size": 1 }))),
            2001
        );
        assert_eq!(
            code_of(&world.new_revision("unknown", &on(&first, "c"))),
            2501
        );
        let file = |world: &World| find(&world.drive, &link).unwrap().file.clone().unwrap();
        assert!(file(&world).draft.is_none());

        let opened = world.new_revision(&link, &on(&first, "client-1"));
        assert_eq!(opened.status, 200, "{}", opened.body);
        let second = opened.body["Revision"]["ID"].as_str().unwrap().to_owned();
        // A second draft: refused, naming the open one and its client.
        let again = world.new_revision(&link, &on(&first, "client-2"));
        assert_eq!((again.status, code_of(&again)), (409, 2500));
        assert_eq!(
            again.body["Details"]["ConflictDraftRevisionID"],
            second.as_str()
        );
        assert_eq!(again.body["Details"]["ConflictDraftClientUID"], "client-1");
        assert_eq!(again.body["Details"]["ConflictRevisionID"], first.as_str());
        // The file stays active, its revision unchanged, while the draft is filled.
        assert_eq!(find(&world.drive, &link).unwrap().state, 1);
        assert_eq!(
            file(&world).active_revision.unwrap().revision_id,
            first.as_str()
        );

        let data = block(2, 7);
        let token = world.announce((&link, &second), 1, &data);
        assert_eq!(world.store(&token, &data).status, 200);
        let reply = world.commit((&link, &second), &manifest(&[&data]));
        assert_eq!(reply.status, 200, "{}", reply.body);
        let committed = file(&world);
        assert_eq!(committed.active_revision.unwrap().revision_id, second);
        assert_eq!(committed.obsolete_revisions.len(), 1);
        assert_eq!(committed.obsolete_revisions[0].revision_id, first);
        assert!(committed.draft.is_none());
    }

    #[test]
    fn a_revision_keeps_the_format_of_the_file() {
        let mut world = world();
        let (link, first) = world.committed(HASH);
        let opened = world.new_revision(
            &link,
            &json!({ "CurrentRevisionID": first, "ClientUID": null, "IntendedUploadSize": null }),
        );
        let second = opened.body["Revision"]["ID"].as_str().unwrap().to_owned();
        // A SEIPD v1 block in a file whose content key is in a PKESK v6 (line 26).
        let v1 = block(1, 3);
        let token = world.announce((&link, &second), 1, &v1);
        assert_eq!(code_of(&world.store(&token, &v1)), 2000);
    }

    #[test]
    fn only_draft_and_obsolete_revisions_are_deleted() {
        let mut world = world();
        let (link, first) = world.committed(HASH);
        let body = json!({ "CurrentRevisionID": first, "ClientUID": "c", "IntendedUploadSize": 1 });
        let second = world.new_revision(&link, &body).body["Revision"]["ID"]
            .as_str()
            .unwrap()
            .to_owned();
        assert_eq!(
            code_of(&delete_revision(&mut world.drive, (&link, &first))),
            2511
        );
        assert_eq!(
            code_of(&delete_revision(&mut world.drive, (&link, &second))),
            1000
        );
        assert!(
            find(&world.drive, &link)
                .unwrap()
                .file
                .as_ref()
                .unwrap()
                .draft
                .is_none()
        );
        assert_eq!(
            code_of(&delete_revision(&mut world.drive, (&link, &second))),
            2501
        );
        // The draft revision of a draft file: the link is what gets deleted.
        let (draft_link, draft_revision) = world.draft("b".repeat(64).as_str());
        assert_eq!(
            code_of(&delete_revision(
                &mut world.drive,
                (&draft_link, &draft_revision)
            )),
            2511
        );
        // An obsolete revision can be deleted, as on the real server: a client must never ask.
        let third = world.new_revision(&link, &body).body["Revision"]["ID"]
            .as_str()
            .unwrap()
            .to_owned();
        let data = block(2, 4);
        let token = world.announce((&link, &third), 1, &data);
        world.store(&token, &data);
        world.commit((&link, &third), &manifest(&[&data]));
        assert_eq!(
            code_of(&delete_revision(&mut world.drive, (&link, &first))),
            1000
        );
    }

    #[test]
    fn only_drafts_are_deleted() {
        let mut world = world();
        let (draft, _) = world.draft(HASH);
        let root = world.root();
        let reply = delete_drafts(&mut world.drive, &json!({ "LinkIDs": [draft, root] }));
        assert_eq!(code_of(&reply), 1001);
        assert_eq!(reply.body["Responses"][0]["Response"]["Code"], 1000);
        assert_eq!(reply.body["Responses"][1]["Response"]["Code"], 2511);
        assert!(find(&world.drive, &draft).is_none());
        assert!(find(&world.drive, &world.root()).is_some());
    }

    #[test]
    fn packet_versions_follow_the_length_encoding() {
        assert_eq!(packet_version(&[0xC1, 10, 6]), Some(6));
        assert_eq!(packet_version(&[0xD2, 0xC5, 0xFF, 2]), Some(2));
        assert_eq!(packet_version(&[0xD2, 0xFF, 0, 0x40, 0, 0, 2]), Some(2));
        assert_eq!(packet_version(&[0xD2, 0xEA, 1]), Some(1));
        assert_eq!(packet_version(&[0xD2]), None);
    }

    #[test]
    fn only_the_sdks_framing_is_a_block() {
        let content_type = Some("multipart/form-data; boundary=b");
        let body = b"--b\r\nContent-Disposition: form-data; name=\"Block\"; filename=\"blob\"\r\n\
                     Content-Type: application/octet-stream\r\n\r\nDATA\r\n--b--\r\n";
        assert_eq!(block_part(content_type, body), Some(&b"DATA"[..]));
        assert_eq!(
            block_part(Some("multipart/form-data; boundary=c"), body),
            None
        );
        assert_eq!(block_part(None, body), None);
        let other_name = b"--b\r\nContent-Disposition: form-data; name=\"File\"; filename=\"blob\"\r\n\r\nDATA\r\n--b--\r\n";
        assert_eq!(block_part(content_type, other_name), None);
        let unterminated =
            b"--b\r\nContent-Disposition: form-data; name=\"Block\"; filename=\"blob\"\r\n\r\nDATA";
        assert_eq!(block_part(content_type, unterminated), None);
    }
}
