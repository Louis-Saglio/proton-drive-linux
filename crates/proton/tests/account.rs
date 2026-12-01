//! The account's key chain against the fake server, whose keys are made with `proton_rpgp`
//! directly (cross-implementation check).

#![cfg(test)]

mod common;

use common::{CLIENT_UID, KEY_PASSPHRASE, alice, api, fast_policy};
use fake_proton::{
    FakeAddress, FakeAddressKey, FakeProton, FakeUser, address_key, legacy_address_key, user_key,
};
use pdrive_proton::account::{
    AccountKeys, KeyUnlockFailure, UnlockAccountKeysError, UnlockAddressKeyError,
    UnlockKeyChainError, fetch_user_info, unlock_account_keys,
};
use pdrive_proton::crypto::VerificationResult;
use pdrive_proton::session::{
    AccessToken, AuthenticatedClient, ClientUid, KeyPassphrase, MemorySessionStore, RefreshToken,
    Session, Uid,
};

fn client_with_passphrase(fake: &FakeProton, passphrase: &[u8]) -> AuthenticatedClient {
    let tokens = fake.open_session();
    let session = Session::new(
        Uid::new(tokens.uid),
        AccessToken::new(tokens.access_token),
        RefreshToken::new(tokens.refresh_token),
        KeyPassphrase::new(passphrase.to_vec()),
        ClientUid::new(CLIENT_UID.to_owned()).unwrap(),
    );
    AuthenticatedClient::new(
        api(fake, fast_policy()),
        Box::new(MemorySessionStore::new(session)),
    )
    .unwrap()
}

fn unlock(user: FakeUser) -> Result<AccountKeys, UnlockAccountKeysError> {
    let fake = FakeProton::start(user).unwrap();
    let client = client_with_passphrase(&fake, KEY_PASSPHRASE);
    let info = fetch_user_info(&client).unwrap();
    unlock_account_keys(&client, &info.keys)
}

fn address(id: &str, email: &str, status: i64, order: i64) -> FakeAddress {
    FakeAddress {
        id: id.to_owned(),
        email: email.to_owned(),
        status,
        order,
        keys: Vec::new(),
    }
}

#[test]
fn a_freshly_made_account_unlocks_entirely() {
    let fake = FakeProton::start(alice()).unwrap();
    let client = client_with_passphrase(&fake, KEY_PASSPHRASE);

    let info = fetch_user_info(&client).unwrap();
    let keys = unlock_account_keys(&client, &info.keys).unwrap();

    assert!(keys.failures().is_empty(), "{:?}", keys.failures());
    assert_eq!(keys.user_keys().len(), 1);
    assert_eq!(keys.address_key_count(), 1);
    let primary = keys.primary_address().unwrap();
    assert_eq!(primary.email().as_str(), "alice@proton.test");
    assert_eq!(
        primary.primary_key().unwrap().id().as_str(),
        "fake-address-key-1"
    );
    let paths: Vec<String> = fake
        .requests()
        .into_iter()
        .map(|request| request.path)
        .collect();
    assert_eq!(paths, ["core/v4/users", "core/v4/addresses"]);
}

#[test]
fn a_wrong_key_passphrase_is_reported_as_such() {
    let fake = FakeProton::start(alice()).unwrap();
    let client = client_with_passphrase(&fake, b"not-the-key-passphrase-of-alice");

    let info = fetch_user_info(&client).unwrap();
    let result = unlock_account_keys(&client, &info.keys);

    assert!(
        matches!(
            result,
            Err(UnlockAccountKeysError::KeyChain(
                UnlockKeyChainError::WrongKeyPassphrase
            ))
        ),
        "{result:?}"
    );
}

#[test]
fn a_token_signed_by_a_foreign_key_is_rejected_but_not_fatal() {
    let (_, stranger) = user_key("stranger", "mallory@proton.test", b"whatever").unwrap();
    let mut user = alice();
    let (alice_key, material) =
        user_key("fake-user-key-1", "alice@proton.test", KEY_PASSPHRASE).unwrap();
    user.user_keys = vec![alice_key];
    let mut primary = address("fake-address-1", "alice@proton.test", 1, 1);
    primary.keys = vec![address_key("planted", "alice@proton.test", &material, &stranger).unwrap()];
    user.addresses = vec![primary];

    let keys = unlock(user).unwrap();

    assert_eq!(keys.user_keys().len(), 1);
    assert_eq!(keys.address_key_count(), 0);
    assert!(matches!(
        keys.failures(),
        [KeyUnlockFailure::AddressKey {
            error: UnlockAddressKeyError::TokenSignature(VerificationResult::NoKey),
            ..
        }]
    ));
    assert!(keys.primary_address().unwrap().primary_key().is_none());
}

#[test]
fn a_signature_over_another_token_is_invalid() {
    let mut user = alice();
    let (alice_key, material) =
        user_key("fake-user-key-1", "alice@proton.test", KEY_PASSPHRASE).unwrap();
    user.user_keys = vec![alice_key];
    let first = address_key("first", "alice@proton.test", &material, &material).unwrap();
    let mut second = address_key("second", "alice@proton.test", &material, &material).unwrap();
    second.signature.clone_from(&first.signature);
    let mut primary = address("fake-address-1", "alice@proton.test", 1, 1);
    primary.keys = vec![first, second];
    user.addresses = vec![primary];

    let keys = unlock(user).unwrap();

    assert_eq!(keys.address_key_count(), 1);
    match keys.failures() {
        [
            KeyUnlockFailure::AddressKey {
                key_id,
                error: UnlockAddressKeyError::TokenSignature(VerificationResult::Invalid),
                ..
            },
        ] => assert_eq!(key_id.as_str(), "second"),
        other => panic!("{other:?}"),
    }
    assert_eq!(
        keys.primary_address()
            .unwrap()
            .primary_key()
            .unwrap()
            .id()
            .as_str(),
        "first"
    );
}

/// The address key that signs is the active one flagged `Primary`, as go-proton-api reads it
/// (`keyring.go:126-134`), wherever the API lists it; the first active key only when none is.
#[test]
fn the_address_key_flagged_primary_signs_even_when_it_is_not_listed_first() {
    let (alice_key, material) =
        user_key("fake-user-key-1", "alice@proton.test", KEY_PASSPHRASE).unwrap();
    let account = |primary_flags: [bool; 3]| {
        let mut user = alice();
        user.user_keys = vec![alice_key.clone()];
        let mut primary = address("fake-address-1", "alice@proton.test", 1, 1);
        primary.keys = ["inactive", "older", "current"]
            .into_iter()
            .zip(primary_flags)
            .map(|(id, flagged)| FakeAddressKey {
                primary: flagged,
                active: id != "inactive",
                ..address_key(id, "alice@proton.test", &material, &material).unwrap()
            })
            .collect();
        user.addresses = vec![primary];
        unlock(user).unwrap()
    };
    let signing_key = |keys: &AccountKeys| {
        keys.primary_address()
            .unwrap()
            .primary_key()
            .unwrap()
            .id()
            .as_str()
            .to_owned()
    };

    let flagged_second = account([false, false, true]);
    // An inactive key flagged primary is not a candidate: it is never unlocked.
    let flagged_inactive = account([true, false, false]);

    assert_eq!(flagged_second.address_key_count(), 2);
    assert_eq!(signing_key(&flagged_second), "current");
    assert_eq!(signing_key(&flagged_inactive), "older");
}

#[test]
fn a_token_for_another_key_cannot_be_decrypted() {
    let (_, stranger) = user_key("stranger", "mallory@proton.test", b"whatever").unwrap();
    let mut user = alice();
    let mut primary = address("fake-address-1", "alice@proton.test", 1, 1);
    primary.keys =
        vec![address_key("elsewhere", "alice@proton.test", &stranger, &stranger).unwrap()];
    user.addresses = vec![primary];

    let keys = unlock(user).unwrap();

    assert!(matches!(
        keys.failures(),
        [KeyUnlockFailure::AddressKey {
            error: UnlockAddressKeyError::TokenUndecryptable(_),
            ..
        }]
    ));
}

#[test]
fn legacy_keys_unlock_and_the_primary_address_is_the_first_enabled_by_order() {
    let mut user = alice();
    let generated = user.addresses.remove(0);
    let mut disabled = address("old", "old@proton.test", 0, 1);
    disabled.keys = vec![legacy_address_key("old-key", "old@proton.test", KEY_PASSPHRASE).unwrap()];
    let mut alias = address("alias", "alias@proton.test", 1, 3);
    alias.keys =
        vec![legacy_address_key("alias-key", "alias@proton.test", KEY_PASSPHRASE).unwrap()];
    let main = FakeAddress {
        order: 2,
        ..generated
    };
    // Listed out of order: the client sorts.
    user.addresses = vec![alias, main, disabled];

    let keys = unlock(user).unwrap();

    assert!(keys.failures().is_empty(), "{:?}", keys.failures());
    assert_eq!(keys.address_key_count(), 3);
    let emails: Vec<&str> = keys
        .addresses()
        .iter()
        .map(|address| address.email().as_str())
        .collect();
    assert_eq!(
        emails,
        ["old@proton.test", "alice@proton.test", "alias@proton.test"]
    );
    assert_eq!(
        keys.primary_address().unwrap().email().as_str(),
        "alice@proton.test"
    );
}

#[test]
fn debug_output_shows_no_key_material() {
    let fake = FakeProton::start(alice()).unwrap();
    let client = client_with_passphrase(&fake, KEY_PASSPHRASE);
    let info = fetch_user_info(&client).unwrap();
    let keys = unlock_account_keys(&client, &info.keys).unwrap();

    let shown = format!("{info:?} {keys:?}");

    assert!(!shown.contains("BEGIN PGP"), "{shown}");
    assert!(
        !shown.contains(std::str::from_utf8(KEY_PASSPHRASE).unwrap()),
        "{shown}"
    );
    assert!(shown.contains("<redacted>"));
}
