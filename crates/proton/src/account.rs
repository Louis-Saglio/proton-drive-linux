//! The Proton account behind the session: identity and storage.

use serde::Deserialize;

use crate::api::Route;
use crate::session::{AuthenticatedClient, RequestError};

/// Account name as Proton shows it (the username, or the address for accounts without one).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccountName(String);

impl AccountName {
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct ByteCount(u64);

impl ByteCount {
    #[must_use]
    pub fn new(bytes: u64) -> Self {
        Self(bytes)
    }

    #[must_use]
    pub fn get(self) -> u64 {
        self.0
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UserInfo {
    pub name: AccountName,
    /// Storage used by the whole account (all products share one quota).
    pub used_space: ByteCount,
    pub max_space: ByteCount,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct UsersResponse {
    user: RawUser,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct RawUser {
    name: Option<String>,
    email: Option<String>,
    used_space: u64,
    max_space: u64,
}

#[derive(Debug, thiserror::Error)]
pub enum FetchUserInfoError {
    #[error(transparent)]
    Request(RequestError),
    // Deliberately without the parser's message: it may quote values of the response.
    #[error("unexpected response from core/v4/users (line {line}, column {column})")]
    Unexpected { line: usize, column: usize },
    #[error("the Proton account has neither a name nor an address")]
    Nameless,
}

/// `GET core/v4/users`.
pub fn fetch_user_info(client: &AuthenticatedClient) -> Result<UserInfo, FetchUserInfoError> {
    let body = client
        .request(&Route::USERS, None)
        .map_err(FetchUserInfoError::Request)?;
    let response: UsersResponse =
        serde_json::from_slice(&body).map_err(|error| FetchUserInfoError::Unexpected {
            line: error.line(),
            column: error.column(),
        })?;
    let user = response.user;
    let name = [user.name, user.email]
        .into_iter()
        .flatten()
        .find(|candidate| !candidate.is_empty())
        .ok_or(FetchUserInfoError::Nameless)?;
    Ok(UserInfo {
        name: AccountName(name),
        used_space: ByteCount(user.used_space),
        max_space: ByteCount(user.max_space),
    })
}
