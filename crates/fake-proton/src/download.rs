//! Reading content from the fake: the revision listing with its blocks
//! (docs/protocol/06-upload-download.md § Revision and blocks (E13)), the block storage (§ Block
//! (E14) of the same file) and the public keys of other users (`core/v4/keys/all`).
//!
//! Rule sources as in `lib.rs`: `[V]` official code, `[R]` reported, `[O]` observed by pdrive's
//! real-account tests, `[S]` assumed, and then stricter than the real server is known to be.

use std::collections::HashMap;

use serde_json::{Value, json};

use crate::drive::FakeDrive;
use crate::{FakeOtherUser, Reply, not_exists};

/// A storage token handed out with a block URL, and the block it opens.
pub(crate) struct IssuedToken {
    link_id: String,
    revision_id: String,
    index: u64,
    /// [V] tokens last 30 minutes (`driveTypes.ts:3322-3324`); a test expires them at will.
    pub(crate) expired: bool,
}

/// Path of the storage, relative to the base URL. [S] The real `BareURL`s are on other hosts;
/// the token alone says which block is asked for.
pub(crate) const STORAGE_PATH: &str = "storage/blocks";

/// Largest `PageSize` accepted. [S] The JS SDK asks for 20, the C# SDK for 10; the real limit is
/// not documented.
const MAX_PAGE_SIZE: u64 = 150;

/// `name=value&…`, percent-decoded. `None` if a parameter is not in `allowed` or repeated.
fn query_parameters<'a>(query: &str, allowed: &[&'a str]) -> Option<HashMap<&'a str, String>> {
    let mut parameters = HashMap::new();
    for parameter in query.split('&').filter(|parameter| !parameter.is_empty()) {
        let (name, value) = parameter.split_once('=')?;
        let name = allowed.iter().find(|allowed| **allowed == name)?;
        if parameters.insert(*name, percent_decode(value)?).is_some() {
            return None;
        }
    }
    Some(parameters)
}

fn percent_decode(value: &str) -> Option<String> {
    let bytes = value.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut position = 0;
    while let Some(&byte) = bytes.get(position) {
        if byte == b'%' {
            let digits = bytes.get(position + 1..position + 3)?;
            let text = std::str::from_utf8(digits).ok()?;
            decoded.push(u8::from_str_radix(text, 16).ok()?);
            position += 3;
        } else {
            // [S] stricter: a raw reserved character must have been encoded by the client.
            if !(byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~')) {
                return None;
            }
            decoded.push(byte);
            position += 1;
        }
    }
    String::from_utf8(decoded).ok()
}

/// [V] `GET drive/v2/volumes/{v}/files/{l}/revisions/{r}?PageSize=&FromBlockIndex=`
/// (`driveTypes.ts:6978-7071, 9294-9301`): the revision, and a page of its blocks from
/// `FromBlockIndex`, each with a storage URL and a fresh token.
pub(crate) fn revision(
    drive: &FakeDrive,
    tokens: &mut HashMap<String, IssuedToken>,
    base_url: &str,
    serial: u64,
    (link_id, revision_id): (&str, &str),
    query: &str,
) -> Reply {
    let Some(parameters) = query_parameters(query, &["PageSize", "FromBlockIndex"]) else {
        return Reply::error(
            400,
            2001,
            "Unknown or repeated query parameter (fake-proton)",
        );
    };
    let number = |name: &str, default: u64| match parameters.get(name) {
        None => Some(default),
        Some(text) => text.parse::<u64>().ok(),
    };
    let (Some(page_size), Some(from)) = (number("PageSize", 20), number("FromBlockIndex", 1))
    else {
        return Reply::error(400, 2001, "Invalid paging (fake-proton)");
    };
    if page_size == 0 || page_size > MAX_PAGE_SIZE || from == 0 {
        return Reply::error(400, 2001, "Invalid paging (fake-proton)");
    }
    let Some(link) = drive
        .links
        .iter()
        .find(|link| link.link_id == link_id && link.state != 0)
    else {
        return not_exists();
    };
    let Some(file) = link.file.as_ref() else {
        return not_exists();
    };
    // [V] `State`: 0 draft, 1 active, 2 obsolete (`driveTypes.ts:5111-5115`); [V] an obsolete
    // revision is read like the active one (`RegularRevisionUploadBackend.cs:267-280`); [S] a
    // draft revision of an active file too, with the blocks uploaded so far and nothing signed.
    let found = file
        .active_revision
        .iter()
        .map(|revision| (1, revision))
        .chain(file.obsolete_revisions.iter().map(|revision| (2, revision)))
        .find(|(_, revision)| revision.revision_id == revision_id)
        .map(|(state, revision)| {
            (
                state,
                revision.revision_id.clone(),
                &revision.blocks,
                revision.manifest_signature.clone(),
                revision.signature_email.clone(),
                revision.xattr.clone(),
                &revision.thumbnails[..],
                None,
            )
        })
        .or_else(|| {
            file.draft
                .as_ref()
                .filter(|draft| draft.revision_id == revision_id && link.state == 1)
                .map(|draft| {
                    (
                        0,
                        draft.revision_id.clone(),
                        &draft.blocks,
                        None,
                        None,
                        None,
                        &[][..],
                        draft.client_uid.clone(),
                    )
                })
        });
    let Some((
        state,
        found_id,
        found_blocks,
        manifest_signature,
        signature_email,
        xattr,
        thumbnails,
        client_uid,
    )) = found
    else {
        return not_exists();
    };
    // In the order stored: a test may disorder them to see the client catch it.
    let blocks: Vec<Value> = found_blocks
        .iter()
        .filter(|block| block.index >= from)
        .take(usize::try_from(page_size).unwrap_or(usize::MAX))
        .map(|block| {
            let token = crate::drive::realistic_id(&format!("fake-token-{serial}-{}", block.index));
            tokens.insert(
                token.clone(),
                IssuedToken {
                    link_id: link.link_id.clone(),
                    revision_id: found_id.clone(),
                    index: block.index,
                    expired: false,
                },
            );
            json!({
                "Index": block.index,
                "Hash": block.hash,
                "BareURL": format!("{base_url}{STORAGE_PATH}"),
                "Token": token,
                // [V] deprecated, still sent (`driveTypes.ts:7040-7052`); [O] strings
                // on our own uploads (the `EncSignature` and signer sent, and a full URL).
                "EncSignature": block.enc_signature,
                "SignatureEmail": block.enc_signature.as_ref().and(signature_email.clone()),
                "URL": format!("{base_url}{STORAGE_PATH}"),
            })
        })
        .collect();
    // [O] a draft revision is read with its uploader's `ClientUID` and empty signer
    // fields; a committed one with `ClientUID` null.
    let signer = if state == 0 {
        Some(String::new())
    } else {
        signature_email
    };
    Reply::ok(json!({
        "Code": 1000,
        "Revision": {
            "ID": found_id,
            "ClientUID": client_uid,
            "CreateTime": link.create_time,
            // [V] the encrypted size, that of this revision's blocks.
            "Size": found_blocks.iter().map(|block| block.size).sum::<u64>(),
            "State": state,
            "ManifestSignature": manifest_signature,
            "SignatureEmail": signer,
            // [O] the deprecated fields are still sent.
            "SignatureAddress": signer,
            "Thumbnail": 0,
            "ThumbnailHash": null,
            "ThumbnailSize": 0,
            "IsImported": false,
            "ThirdParty": false,
            "Sdk": false,
            "XAttr": xattr,
            "ChecksumVerified": true,
            "Thumbnails": thumbnails.iter().map(|thumbnail| json!({
                "ThumbnailID": thumbnail.thumbnail_id,
                "Type": thumbnail.kind,
                "Hash": thumbnail.hash,
                "Size": 1024,
            })).collect::<Vec<_>>(),
            "Blocks": blocks,
            "Photo": null,
        }
    }))
}

/// [V] `GET drive/v2/volumes/{v}/files/{l}/revisions` (`ListRevisionsResponseDto`,
/// `driveTypes.ts:5122-5176`): the file's revisions, without blocks. [O] the open
/// draft is listed, with its uploader's `ClientUID` (the JS SDK filters drafts out,
/// `nodes/apiService.ts:600-610`). [S] Order: obsolete ones oldest first, the active one, the
/// draft (pdrive does not depend on it). [S] The size is that of the revision's encrypted blocks.
pub(crate) fn revisions(drive: &FakeDrive, link_id: &str) -> Reply {
    let Some(link) = drive
        .links
        .iter()
        .find(|link| link.link_id == link_id && link.state != 0)
    else {
        return not_exists();
    };
    let Some(file) = link.file.as_ref() else {
        return not_exists();
    };
    let encrypted_size =
        |blocks: &[crate::drive::FakeBlock]| -> u64 { blocks.iter().map(|block| block.size).sum() };
    let committed = file
        .obsolete_revisions
        .iter()
        .map(|revision| (2, revision))
        .chain(file.active_revision.iter().map(|revision| (1, revision)))
        .map(|(state, revision)| {
            json!({
                "ID": revision.revision_id,
                "ManifestSignature": revision.manifest_signature,
                "Size": encrypted_size(&revision.blocks),
                "State": state,
                "XAttr": revision.xattr,
                "Thumbnail": 0,
                "ThumbnailHash": null,
                "ThumbnailSize": 0,
                "Thumbnails": [],
                "ChecksumVerified": false,
                // [O] null once committed, even for ours.
                "ClientUID": null,
                "IsImported": false,
                "ThirdParty": false,
                "Sdk": false,
                "CreateTime": link.create_time,
                "SignatureEmail": revision.signature_email,
                "SignatureAddress": revision.signature_email,
            })
        });
    let draft = file.draft.iter().map(|draft| {
        json!({
            "ID": draft.revision_id,
            "ManifestSignature": null,
            "Size": encrypted_size(&draft.blocks),
            "State": 0,
            "XAttr": null,
            "Thumbnail": 0,
            "ThumbnailHash": null,
            "ThumbnailSize": 0,
            "Thumbnails": [],
            "ChecksumVerified": false,
            "ClientUID": draft.client_uid,
            "IsImported": false,
            "ThirdParty": false,
            "Sdk": false,
            "CreateTime": link.create_time,
            "SignatureEmail": null,
            "SignatureAddress": null,
        })
    });
    Reply::ok(json!({
        "Code": 1000,
        "Revisions": committed.chain(draft).collect::<Vec<_>>(),
    }))
}

/// [V] `GET {BareURL}` with `pm-storage-token`: the raw encrypted block
/// (`apiService.ts:215-221`). [V] An expired or unknown token is HTTP 404
/// (`fileDownloader.ts:331-339`). A token serves the block of the revision it was issued for,
/// whichever state that revision is in now: [`revision`] issues tokens for obsolete and draft
/// revisions too, and a revision that becomes obsolete during a download is still readable.
pub(crate) fn storage(
    drive: Option<&FakeDrive>,
    tokens: &HashMap<String, IssuedToken>,
    token: Option<&str>,
) -> Reply {
    let expired = || Reply::error(404, 2501, "Invalid or expired storage token");
    let Some(issued) = token.and_then(|token| tokens.get(token)) else {
        return expired();
    };
    if issued.expired {
        return expired();
    }
    let block = drive.and_then(|drive| {
        let file = drive
            .links
            .iter()
            .find(|link| link.link_id == issued.link_id)
            .and_then(|link| link.file.as_ref())?;
        let committed = file
            .active_revision
            .iter()
            .chain(&file.obsolete_revisions)
            .find(|revision| revision.revision_id == issued.revision_id)
            .map(|revision| &revision.blocks);
        let draft = || {
            file.draft
                .as_ref()
                .filter(|draft| draft.revision_id == issued.revision_id)
                .map(|draft| &draft.blocks)
        };
        committed
            .or_else(draft)?
            .iter()
            .find(|block| block.index == issued.index)
    });
    match block {
        Some(block) => Reply::bytes(block.data.to_vec()),
        None => expired(),
    }
}

/// [V] `GET core/v4/keys/all?Email=…&InternalOnly=1` (`accountApi.ts:248-267`): the public keys
/// of a Proton address; [V] 33102 for an address Proton does not know (`accountApi.ts:7-8`).
pub(crate) fn public_keys(others: &[FakeOtherUser], query: &str) -> Reply {
    let Some(parameters) = query_parameters(query, &["Email", "InternalOnly"]) else {
        return Reply::error(
            400,
            2001,
            "Unknown or repeated query parameter (fake-proton)",
        );
    };
    // [S] stricter: pdrive, like the SDK, only ever asks for Proton addresses.
    if parameters.get("InternalOnly").map(String::as_str) != Some("1") {
        return Reply::error(400, 2001, "InternalOnly=1 expected (fake-proton)");
    }
    let Some(email) = parameters.get("Email") else {
        return Reply::error(400, 2001, "Missing Email");
    };
    let Some(user) = others
        .iter()
        .find(|user| user.email.eq_ignore_ascii_case(email))
    else {
        return Reply::error(422, 33_102, "This address does not exist");
    };
    Reply::ok(json!({
        "Code": 1000,
        "Address": {
            "Keys": user.public_keys.iter().map(|(armored, flags)| json!({
                "Flags": flags,
                "PublicKey": armored,
                "Source": 0,
            })).collect::<Vec<_>>(),
            "SignedKeyList": null,
        },
        "CatchAll": null,
        "Unverified": null,
        "Warnings": [],
        "ProtonMX": true,
        "IsProton": 1,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn query_values_are_percent_decoded_and_strict() {
        let parameters = query_parameters(
            "Email=jo%2Bdrive%40proton.me&InternalOnly=1",
            &["Email", "InternalOnly"],
        )
        .unwrap();
        assert_eq!(parameters.get("Email").unwrap(), "jo+drive@proton.me");
        assert!(query_parameters("Email=a@b", &["Email"]).is_none());
        assert!(query_parameters("Other=1", &["Email"]).is_none());
        assert!(query_parameters("Email=a&Email=b", &["Email"]).is_none());
        assert!(query_parameters("Email=%4", &["Email"]).is_none());
    }
}
