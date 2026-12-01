use crate::fetch::Unreachable;

/// What a lookup learned about the network along the way: whether anything
/// answered at all, and the last failure. A lookup that found nothing is an
/// error only when nothing answered.
#[derive(Default)]
pub(crate) struct Tally {
    answered: bool,
    failure: Option<Unreachable>,
}

impl Tally {
    /// Records `result` and returns what it holds. A server that answered
    /// with nothing usable counts as an answer, a failed exchange does not.
    pub(crate) fn note<T>(&mut self, result: Result<Option<T>, Unreachable>) -> Option<T> {
        match result {
            Ok(found) => {
                self.answered = true;
                found
            }
            Err(failure) => {
                self.failure = Some(failure);
                None
            }
        }
    }

    /// The failure to report: the last one, when no source answered.
    pub(crate) fn into_failure(self) -> Option<Unreachable> {
        if self.answered { None } else { self.failure }
    }
}
