// What the hold sweep files: the diagnosing session's call, an incident, or a request to a persona.

/// A bead the sweep files: the diagnosing session's call, an incident, or a request to a persona.
pub enum FilingKind<'a> {
    Diagnosis { labels: &'a str, reference: &'a str },
    Incident { reference: &'a str },
    Request { persona: &'a str },
}

pub struct Filing<'a> {
    pub kind: FilingKind<'a>,
    pub title: &'a str,
    pub body: &'a str,
    pub repo: &'a str,
}
