//! What the store tells people when a request fails: sentences for the screen,
//! not the engine's log lines.

use fluxmail_proto::{AddressError, Failure, FailureKind};

/// A command sent before the backend opened.
pub(super) const NOT_READY: &str = "FluxMail is not ready yet.";

pub(super) fn address_error(error: AddressError) -> String {
    match error {
        AddressError::Empty => "Enter an email address.",
        AddressError::Whitespace => "An email address cannot contain spaces.",
        AddressError::TooLong => "That email address is too long.",
        AddressError::At => "An email address has exactly one @.",
        AddressError::EmptyLocalPart => "Add the part before the @.",
        AddressError::InvalidDomain => "The part after the @ is not a valid domain.",
    }
    .to_owned()
}

pub(crate) fn failure(failure: &Failure) -> String {
    match failure.kind {
        FailureKind::Conflict => "That address is already added.".to_owned(),
        FailureKind::NotFound => "That account no longer exists.".to_owned(),
        FailureKind::InvalidInput => sentence(&failure.message),
        FailureKind::Unavailable => {
            format!("FluxMail couldn’t reach its storage: {}.", failure.message)
        }
        FailureKind::Internal => format!("Something went wrong inside FluxMail: {}.", failure.message),
    }
}

/// The engine words its messages as lowercase fragments; the screen shows a
/// sentence.
fn sentence(message: &str) -> String {
    let mut chars = message.chars();
    let Some(first) = chars.next() else {
        return String::new();
    };
    let mut text: String = first.to_uppercase().chain(chars).collect();
    if !text.ends_with('.') {
        text.push('.');
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn engine_fragments_become_sentences() {
        assert_eq!(
            sentence("the display name is longer than 128 characters"),
            "The display name is longer than 128 characters."
        );
        assert_eq!(sentence("Already a sentence."), "Already a sentence.");
        assert_eq!(sentence(""), "");
    }

    #[test]
    fn a_duplicate_reads_as_already_added() {
        let conflict = Failure::new(FailureKind::Conflict, "an account for a@b.co already exists");
        assert_eq!(failure(&conflict), "That address is already added.");
    }
}
