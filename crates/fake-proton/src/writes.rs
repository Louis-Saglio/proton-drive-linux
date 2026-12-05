//! Metadata writes of the fake server (docs/protocol/05-metadata-writes.md): create a folder,
//! rename, move, trash, restore. Like the real server, the fake never decrypts anything: it checks
//! the shape of what it receives and the rules it can check on hashes and IDs, and stores the
//! armored values.
//!
//! Rule sources as in `lib.rs`: `[V]` official code, `[R]` reported, `[O]` observed by pdrive's
//! real-account tests, `[S]` assumed, and then stricter than the real server is known to be.

use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{Map, Value, json};

use crate::drive::{FakeDrive, FakeFolder, FakeLink, realistic_id};
use crate::{MAX_LINKS_PER_BATCH, Reply, not_exists};

/// [V] 2500 "already exists", with the node that holds the name (`ConflictErrorDetailsDto`,
/// `driveTypes.ts:6948-6960`).
fn already_exists(conflict: &str) -> Reply {
    Reply {
        status: 422,
        body: json!({
            "Code": 2500,
            "Error": "A file or folder with that name already exists",
            "Details": { "ConflictLinkID": conflict },
        }),
        raw: None,
        headers: Vec::new(),
    }
}

/// [V] 2000: a requirement does not hold, e.g. a stale `OriginalHash`
/// (docs/protocol/05-metadata-writes.md § Rename).
fn out_of_sync(message: &str) -> Reply {
    Reply::error(422, 2000, message)
}

pub(crate) fn invalid(message: &str) -> Reply {
    Reply::error(422, 2001, message)
}

pub(crate) fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| {
            i64::try_from(elapsed.as_secs()).unwrap_or(i64::MAX)
        })
}

/// The body as a JSON object whose fields are all in `allowed`. [S] stricter: a field pdrive
/// misnames (`SignatureAddress` for `SignatureEmail`, docs/protocol/05-metadata-writes.md § Create
/// a folder) must not go unnoticed.
pub(crate) fn object<'a>(
    body: &'a Value,
    allowed: &[&str],
) -> Result<&'a Map<String, Value>, Reply> {
    let Some(fields) = body.as_object() else {
        return Err(Reply::error(400, 2001, "Body is not a JSON object"));
    };
    if let Some(unknown) = fields.keys().find(|key| !allowed.contains(&key.as_str())) {
        return Err(invalid(&format!("Unknown field {unknown} (fake-proton)")));
    }
    Ok(fields)
}

/// [S] An armored `OpenPGP` block of the given type (`MESSAGE`, `SIGNATURE`,
/// `PRIVATE KEY BLOCK`): the real server parses them, the fake only checks they are one.
pub(crate) fn armored<'a>(
    fields: &'a Map<String, Value>,
    name: &str,
    kind: &str,
) -> Result<&'a str, Reply> {
    let text = fields
        .get(name)
        .and_then(Value::as_str)
        .ok_or_else(|| invalid(&format!("Missing {name}")))?;
    let begin = format!("-----BEGIN PGP {kind}-----");
    let end = format!("-----END PGP {kind}-----");
    if text.trim_start().starts_with(&begin) && text.trim_end().ends_with(&end) {
        Ok(text)
    } else {
        Err(invalid(&format!("{name} is not an armored PGP {kind}")))
    }
}

/// [V] `Hash`: 64 lowercase hexadecimal characters (docs/protocol/04-nodes-and-keys.md § Name
/// hash).
pub(crate) fn hash<'a>(fields: &'a Map<String, Value>, name: &str) -> Result<&'a str, Reply> {
    let text = fields
        .get(name)
        .and_then(Value::as_str)
        .ok_or_else(|| invalid(&format!("Missing {name}")))?;
    if text.len() == 64
        && text
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        Ok(text)
    } else {
        Err(invalid(&format!("{name} is not a lowercase SHA-256 hex")))
    }
}

/// [S] stricter: a signature e-mail must be one of the account's addresses (the real server
/// answers 2001 for a wrong one, docs/protocol/01-api.md § Error codes).
pub(crate) fn email<'a>(
    fields: &'a Map<String, Value>,
    name: &str,
    emails: &[String],
) -> Result<&'a str, Reply> {
    let text = fields
        .get(name)
        .and_then(Value::as_str)
        .ok_or_else(|| invalid(&format!("Missing {name}")))?;
    if emails.iter().any(|known| known == text) {
        Ok(text)
    } else {
        Err(invalid(&format!("{name} is not an address of the account")))
    }
}

pub(crate) fn find<'a>(drive: &'a FakeDrive, link_id: &str) -> Option<&'a FakeLink> {
    drive.links.iter().find(|link| link.link_id == link_id)
}

pub(crate) fn find_mut<'a>(drive: &'a mut FakeDrive, link_id: &str) -> Option<&'a mut FakeLink> {
    drive.links.iter_mut().find(|link| link.link_id == link_id)
}

/// [V] an active folder (docs/protocol/05-metadata-writes.md § Create a folder: 2501 "parent
/// inactive").
pub(crate) fn is_active_folder(drive: &FakeDrive, link_id: &str) -> bool {
    find(drive, link_id).is_some_and(|link| link.folder.is_some() && link.state == 1)
}

/// [V] `Hash` values are unique among the children of a folder (2500). Drafts hold their name
/// too ([V] `ConflictDraftRevisionID`). [S] a trashed node does not: the web client lets one
/// create a node of the same name after trashing one, and restoring then conflicts.
pub(crate) fn holder_of<'a>(
    drive: &'a FakeDrive,
    parent: &str,
    name_hash: &str,
    except: Option<&str>,
) -> Option<&'a FakeLink> {
    drive.links.iter().find(|link| {
        link.parent_link_id.as_deref() == Some(parent)
            && link.state != 2
            && link.name_hash.as_deref() == Some(name_hash)
            && Some(link.link_id.as_str()) != except
    })
}

/// `POST drive/v2/volumes/{v}/folders`, fields as both SDKs send them (`nodes/apiService.ts:
/// 536-574`, `apiService.test.ts:733-743`); answer `{ Folder: { ID } }` ([V] `types:4405-4417`).
pub(crate) fn create_folder(
    drive: &mut FakeDrive,
    emails: &[String],
    body: &Value,
    serial: u64,
) -> Reply {
    let fields = match object(
        body,
        &[
            "ParentLinkID",
            "NodeKey",
            "NodeHashKey",
            "NodePassphrase",
            "NodePassphraseSignature",
            "SignatureEmail",
            "Name",
            "Hash",
            "XAttr",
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
            armored(fields, "NodeKey", "PRIVATE KEY BLOCK")?,
            armored(fields, "NodeHashKey", "MESSAGE")?,
            armored(fields, "NodePassphrase", "MESSAGE")?,
            armored(fields, "NodePassphraseSignature", "SIGNATURE")?,
            email(fields, "SignatureEmail", emails)?,
            armored(fields, "Name", "MESSAGE")?,
            hash(fields, "Hash")?,
        ))
    })();
    let (parent, node_key, hash_key, passphrase, signature, signer, name, name_hash) = match checked
    {
        Ok(values) => values,
        Err(reply) => return reply,
    };
    let xattr = match fields.get("XAttr") {
        None | Some(Value::Null) => None,
        Some(_) => match armored(fields, "XAttr", "MESSAGE") {
            Ok(xattr) => Some(xattr.to_owned()),
            Err(reply) => return reply,
        },
    };
    if !is_active_folder(drive, parent) {
        return not_exists();
    }
    if let Some(holder) = holder_of(drive, parent, name_hash, None) {
        return already_exists(&holder.link_id);
    }
    let link_id = realistic_id(&format!("fake-created-{serial}"));
    let time = now();
    drive.links.push(FakeLink {
        link_id: link_id.clone(),
        parent_link_id: Some(parent.to_owned()),
        state: 1,
        create_time: time,
        modify_time: time,
        name: name.to_owned(),
        name_hash: Some(name_hash.to_owned()),
        node_key: node_key.to_owned(),
        node_passphrase: passphrase.to_owned(),
        node_passphrase_signature: signature.to_owned(),
        signature_email: Some(signer.to_owned()),
        name_signature_email: Some(signer.to_owned()),
        folder: Some(FakeFolder {
            node_hash_key: hash_key.to_owned(),
            xattr,
        }),
        file: None,
    });
    Reply::ok(json!({ "Code": 1000, "Folder": { "ID": link_id } }))
}

/// `PUT drive/v2/volumes/{v}/links/{l}/rename` ([V] `nodes/apiService.ts:350-386`).
pub(crate) fn rename(
    drive: &mut FakeDrive,
    emails: &[String],
    link_id: &str,
    body: &Value,
) -> Reply {
    let fields = match object(
        body,
        &[
            "Name",
            "NameSignatureEmail",
            "Hash",
            "OriginalHash",
            "MIMEType",
        ],
    ) {
        Ok(fields) => fields,
        Err(reply) => return reply,
    };
    let checked = (|| {
        Ok::<_, Reply>((
            armored(fields, "Name", "MESSAGE")?,
            email(fields, "NameSignatureEmail", emails)?,
            hash(fields, "Hash")?,
            // [V] `OriginalHash` is checked: required here, [S] stricter than `null` allowed.
            hash(fields, "OriginalHash")?,
        ))
    })();
    let (name, signer, name_hash, original) = match checked {
        Ok(values) => values,
        Err(reply) => return reply,
    };
    let Some(link) = find(drive, link_id) else {
        return not_exists();
    };
    // [S] only an active node is renamed.
    if link.state != 1 {
        return not_exists();
    }
    // [V] the root cannot be renamed this way: 2000 (docs/protocol/01-api.md § Error codes).
    let Some(parent) = link.parent_link_id.clone() else {
        return out_of_sync("The root cannot be renamed");
    };
    if link.name_hash.as_deref() != Some(original) {
        return out_of_sync("Node is out of date");
    }
    if let Some(holder) = holder_of(drive, &parent, name_hash, Some(link_id)) {
        return already_exists(&holder.link_id);
    }
    if let Some(link) = find_mut(drive, link_id) {
        name.clone_into(&mut link.name);
        link.name_hash = Some(name_hash.to_owned());
        link.name_signature_email = Some(signer.to_owned());
        link.modify_time = now();
    }
    Reply::ok(json!({ "Code": 1000 }))
}

/// `PUT drive/v2/volumes/{v}/links/{l}/move` ([V] `nodes/apiService.ts:388-431`).
pub(crate) fn move_node(
    drive: &mut FakeDrive,
    emails: &[String],
    link_id: &str,
    body: &Value,
) -> Reply {
    let fields = match object(
        body,
        &[
            "ParentLinkID",
            "NodePassphrase",
            "NodePassphraseSignature",
            "SignatureEmail",
            "Name",
            "NameSignatureEmail",
            "Hash",
            "OriginalHash",
            "ContentHash",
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
            armored(fields, "NodePassphrase", "MESSAGE")?,
            armored(fields, "Name", "MESSAGE")?,
            email(fields, "NameSignatureEmail", emails)?,
            hash(fields, "Hash")?,
            hash(fields, "OriginalHash")?,
        ))
    })();
    let (new_parent, passphrase, name, signer, name_hash, original) = match checked {
        Ok(values) => values,
        Err(reply) => return reply,
    };
    let Some(link) = find(drive, link_id) else {
        return not_exists();
    };
    if link.state != 1 {
        return not_exists();
    }
    if link.parent_link_id.is_none() {
        return out_of_sync("The root cannot be moved");
    }
    // [V] a node without signer (written through a public link) must be given one, and
    // [S] stricter: only such a node (`nodesManagement.ts:160-170`).
    let anonymous = link.signature_email.is_none();
    let signs =
        fields.contains_key("NodePassphraseSignature") || fields.contains_key("SignatureEmail");
    if anonymous != signs {
        return invalid("NodePassphraseSignature and SignatureEmail only for anonymous nodes");
    }
    if anonymous
        && (armored(fields, "NodePassphraseSignature", "SIGNATURE").is_err()
            || email(fields, "SignatureEmail", emails).is_err())
    {
        return invalid("Invalid NodePassphraseSignature or SignatureEmail");
    }
    // [S] `ContentHash` is null when present (the JS SDK never sets it on a move).
    if fields
        .get("ContentHash")
        .is_some_and(|value| !value.is_null())
    {
        return invalid("ContentHash must be null (fake-proton)");
    }
    if link.name_hash.as_deref() != Some(original) {
        return out_of_sync("Node is out of date");
    }
    if !is_active_folder(drive, new_parent) {
        return not_exists();
    }
    // [S] a folder cannot go into itself or below itself.
    let mut ancestor = Some(new_parent.to_owned());
    while let Some(current) = ancestor {
        if current == link_id {
            return out_of_sync("Cannot move a folder into itself");
        }
        ancestor = find(drive, &current).and_then(|link| link.parent_link_id.clone());
    }
    if let Some(holder) = holder_of(drive, new_parent, name_hash, Some(link_id)) {
        return already_exists(&holder.link_id);
    }
    let passphrase_signature = fields
        .get("NodePassphraseSignature")
        .and_then(Value::as_str)
        .map(str::to_owned);
    let key_signer = fields
        .get("SignatureEmail")
        .and_then(Value::as_str)
        .map(str::to_owned);
    if let Some(link) = find_mut(drive, link_id) {
        link.parent_link_id = Some(new_parent.to_owned());
        passphrase.clone_into(&mut link.node_passphrase);
        name.clone_into(&mut link.name);
        link.name_hash = Some(name_hash.to_owned());
        link.name_signature_email = Some(signer.to_owned());
        if let Some(signature) = passphrase_signature {
            link.node_passphrase_signature = signature;
        }
        if key_signer.is_some() {
            link.signature_email = key_signer;
        }
        link.modify_time = now();
    }
    Reply::ok(json!({ "Code": 1000 }))
}

/// The `LinkIDs` of a batch body. [S] stricter: no duplicate, no empty batch, at most the
/// JS SDK's batch.
pub(crate) fn batch_ids(body: &Value) -> Result<Vec<String>, Reply> {
    let fields = object(body, &["LinkIDs"])?;
    let ids: Vec<String> = fields
        .get("LinkIDs")
        .and_then(Value::as_array)
        .ok_or_else(|| invalid("Missing LinkIDs"))?
        .iter()
        .map(|id| {
            id.as_str()
                .map(str::to_owned)
                .ok_or_else(|| invalid("LinkIDs are strings"))
        })
        .collect::<Result<_, _>>()?;
    if ids.is_empty() || ids.len() > MAX_LINKS_PER_BATCH {
        return Err(Reply::error(
            400,
            2001,
            "Too many or too few LinkIDs (fake-proton)",
        ));
    }
    let mut seen: Vec<&String> = Vec::new();
    for id in &ids {
        if seen.contains(&id) {
            return Err(invalid("Duplicate LinkID (fake-proton)"));
        }
        seen.push(id);
    }
    Ok(ids)
}

/// One entry of a multi-status answer ([V] `types:6940-6947`).
pub(crate) fn item(
    link_id: &str,
    code: i64,
    message: Option<&str>,
    conflict: Option<&str>,
) -> Value {
    let response = match (message, conflict) {
        (None, _) => json!({ "Code": code }),
        (Some(message), None) => json!({ "Code": code, "Error": message, "Details": {} }),
        (Some(message), Some(conflict)) => json!({
            "Code": code, "Error": message, "Details": { "ConflictLinkID": conflict },
        }),
    };
    json!({ "LinkID": link_id, "Response": response })
}

/// `POST drive/v2/volumes/{v}/trash_multiple` ([V] `nodes/apiService.ts:476-488`), answered
/// node by node in 1001. A trashed folder takes its subtree along: [S] its descendants keep
/// their own state but can no longer be listed (their folder is not active).
pub(crate) fn trash(drive: &mut FakeDrive, body: &Value) -> Reply {
    let ids = match batch_ids(body) {
        Ok(ids) => ids,
        Err(reply) => return reply,
    };
    let time = now();
    let responses: Vec<Value> = ids
        .iter()
        .map(|id| match find_mut(drive, id) {
            None => item(id, 2501, Some("The requested item does not exist"), None),
            // [S] the root of a share is never trashed.
            Some(link) if link.parent_link_id.is_none() => {
                item(id, 2011, Some("Cannot trash the root"), None)
            }
            // [S] trashing what is not active: an error (the real behaviour is unknown,
            // docs/protocol/05-metadata-writes.md § Trash, restore, delete).
            Some(link) if link.state != 1 => item(id, 2501, Some("The item is not active"), None),
            Some(link) => {
                link.state = 2;
                link.modify_time = time;
                item(id, 1000, None, None)
            }
        })
        .collect();
    Reply::ok(json!({ "Code": 1001, "Responses": responses }))
}

/// `PUT drive/v2/volumes/{v}/trash/restore_multiple` ([V] `nodes/apiService.ts:494-506`),
/// "to original location" ([V] `types:1421-1425`).
pub(crate) fn restore(drive: &mut FakeDrive, body: &Value) -> Reply {
    let ids = match batch_ids(body) {
        Ok(ids) => ids,
        Err(reply) => return reply,
    };
    let time = now();
    let mut responses = Vec::with_capacity(ids.len());
    for id in &ids {
        let Some(link) = find(drive, id) else {
            responses.push(item(
                id,
                2501,
                Some("The requested item does not exist"),
                None,
            ));
            continue;
        };
        // [S] restoring what is not in the trash: 2511 (incompatible state).
        if link.state != 2 {
            responses.push(item(id, 2511, Some("The item is not in the trash"), None));
            continue;
        }
        let parent = link.parent_link_id.clone().unwrap_or_default();
        let name_hash = link.name_hash.clone().unwrap_or_default();
        // [S] back where it was only if that folder is active and the name is free.
        if !is_active_folder(drive, &parent) {
            responses.push(item(
                id,
                2501,
                Some("The parent folder is not active"),
                None,
            ));
            continue;
        }
        if let Some(holder) = holder_of(drive, &parent, &name_hash, Some(id)) {
            let holder = holder.link_id.clone();
            responses.push(item(
                id,
                2500,
                Some("A file or folder with that name already exists"),
                Some(&holder),
            ));
            continue;
        }
        if let Some(link) = find_mut(drive, id) {
            link.state = 1;
            link.modify_time = time;
        }
        responses.push(item(id, 1000, None, None));
    }
    Reply::ok(json!({ "Code": 1001, "Responses": responses }))
}
