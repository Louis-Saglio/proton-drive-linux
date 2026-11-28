//! Opaque identifiers of the Drive API.
//!
//! Proton sends them as strings ("encrypted IDs", URL-safe base64). They end up in request paths,
//! so each one is checked once, when it is read from a response: a value that could change the
//! meaning of a path (`/`, `..`, `?`, empty) never becomes an identifier.

use std::fmt;

use serde::{Deserialize, Serialize};

/// Longest identifier accepted. Real ones are 88 characters; the bound only keeps a broken
/// response from producing absurd request paths.
const MAX_ID_LENGTH: usize = 256;

/// Whether `value` can be used as one path segment or query value: URL-safe base64 characters
/// and padding only, never empty.
pub(crate) fn is_opaque_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= MAX_ID_LENGTH
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'='))
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("`{0}` is not a Proton identifier (URL-safe base64 expected)")]
pub struct InvalidId(String);

macro_rules! opaque_id {
    ($(#[$meta:meta])* $name:ident) => {
        $(#[$meta])*
        #[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Deserialize, Serialize)]
        #[serde(try_from = "String")]
        pub struct $name(String);

        impl $name {
            pub fn new(value: String) -> Result<Self, InvalidId> {
                if is_opaque_id(&value) {
                    Ok(Self(value))
                } else {
                    // Bounded: an invalid value may be arbitrarily long.
                    Err(InvalidId(value.chars().take(MAX_ID_LENGTH).collect()))
                }
            }

            #[must_use]
            pub fn as_str(&self) -> &str {
                &self.0
            }
        }

        impl TryFrom<String> for $name {
            type Error = InvalidId;

            fn try_from(value: String) -> Result<Self, Self::Error> {
                Self::new(value)
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str(&self.0)
            }
        }
    };
}

opaque_id!(
    /// A Drive volume: the storage of one account ("My files" lives in the main one).
    VolumeId
);
opaque_id!(
    /// A share: the cryptographic entry point of a subtree (here, the root of "My files").
    ShareId
);
opaque_id!(
    /// A node (file or folder) of a volume.
    LinkId
);
opaque_id!(
    /// One revision of a file's content.
    RevisionId
);
opaque_id!(
    /// A position in a volume's event stream. Opaque and unordered (note 10 § 1.2): two event IDs
    /// are never compared for anything but equality.
    EventId
);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn real_looking_identifiers_are_accepted() {
        for value in [
            "fake-link-1",
            "Xj3k_9-aB==",
            "uP5tl6_5jg0xJZ8m4YVKz3ZQvNdf3p0HfRflgEDmCHZSG4oq1xQnU1Xb3Rh8nGK4bHcCr2rJ7UXKqb6Z0aQzqA==",
        ] {
            assert!(LinkId::new(value.to_owned()).is_ok(), "{value}");
        }
    }

    #[test]
    fn anything_that_could_change_a_path_is_refused() {
        for value in [
            "", "a/b", "..", "a?b=c", "a&b", "a b", "a%2Fb", "a#b", "é", "a\0b",
        ] {
            assert!(LinkId::new(value.to_owned()).is_err(), "{value:?}");
        }
        assert!(LinkId::new("a".repeat(MAX_ID_LENGTH + 1)).is_err());
    }

    #[test]
    fn deserialization_checks_the_identifier() {
        assert!(serde_json::from_str::<VolumeId>(r#""vol-1""#).is_ok());
        assert!(serde_json::from_str::<VolumeId>(r#""../mail""#).is_err());
    }
}
